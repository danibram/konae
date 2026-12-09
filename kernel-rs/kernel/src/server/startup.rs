use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::sync::RwLock;
use tokio::io::AsyncReadExt;
use sha2::{Digest, Sha256};

use crate::limits::{Guards, trusted_proxies};
use crate::{
    AppState, LockMap, accounts, copies, domain, env, execution,
    file_store, functions, heap, hosts, installation, load_deployments, mail, path, runtime,
    schedule, security,
};

pub struct Startup {
    pub port: u16,
    pub bind: String,
    pub hosts: hosts::Hosts,
    pub data_root: PathBuf,
    pub execution_mode: execution::ExecutionMode,
}

impl Startup {
    pub fn from_env() -> Result<Self> {
        let bind = env("KONAE_BIND", "127.0.0.1");
        let execution_mode = execution::ExecutionMode::parse(std::env::var("KONAE_EXECUTION_MODE").ok().as_deref(), &bind)?;
        Ok(Self {
            port: env("KONAE_KERNEL_PORT", "8787").parse::<u16>()?,
            bind,
            hosts: hosts::from_env()?,
            data_root: PathBuf::from(env("KONAE_DATA_DIR", "/data")),
            execution_mode,
        })
    }
}

pub struct Running {
    pub state: AppState,
    pub _lock: std::fs::File,
    copy_config: Option<copies::CopyConfig>,
    _ftps: Option<crate::ftps::Runtime>,
    _smtp: Option<crate::file_intake::SmtpRuntime>,
}

pub async fn start(
    startup: &Startup,
    installation: installation::Installation,
    mail_key: &str,
    own_origins: Vec<String>,
    audit: Option<runtime::AuditSink>,
) -> Result<Running> {
    let lock = file_store::hold_kernel_lock(&startup.data_root)?;
    let mut running = start_locked(startup, lock, installation, mail_key, own_origins, audit).await?;
    running.start_copies();
    Ok(running)
}

impl Running {
    pub fn start_copies(&mut self) {
        if let Some(config) = self.copy_config.take() {
            copies::spawn_schedule(self.state.clone(), config);
        }
    }
}

pub async fn start_locked(
    startup: &Startup,
    lock: std::fs::File,
    installation: installation::Installation,
    mail_key: &str,
    own_origins: Vec<String>,
    audit: Option<runtime::AuditSink>,
) -> Result<Running> {
    tokio::fs::create_dir_all(crate::layout::apps(&startup.data_root)).await?;
    let schedule_clock = schedule::Clock::from_env(&startup.bind)?;
    let (mut state, copy_config) = state_from_env(startup, installation, mail_key, own_origins, audit).await?;
    if state.deployments.read().await.values().any(|deployment| crate::modules::is_on(&deployment.modules, "documents")) {
        state.documents.check().await?;
    }
    let deployments = state.deployments.read().await.values()
        .filter(|deployment| deployment.server.as_ref().is_some_and(|server| !server.manifest.functions.is_empty()))
        .cloned().collect::<Vec<_>>();
    for deployment in deployments {
        let id = &deployment.id;
        let prepared = async {
            let artifact = functions::read_artifact(&crate::layout::server(&state.data_root, id))?
                .context("Published Server Artifact is missing")?;
            functions::prepare_artifact_for(&state.functions, Some(&artifact)).await
        }.await;
        match prepared {
            Ok(pin) => state.functions.retain_prepared(id, pin),
            Err(error) if error.is::<functions::ConfigurationError>() => return Err(error),
            Err(error) => {
                state.functions.block_preparation(id);
                eprintln!("Not serving functions for apps/{id}: {error:#}");
            }
        }
    }
    path::load(&state);
    let deployed_apps: Vec<_> = state.deployments.read().await.values().cloned().collect();
    for deployment in deployed_apps {
        if let Err(error) = crate::files::reconcile_ftps_uploads(&state, &deployment).await {
            eprintln!("Could not recover FTPS uploads for apps/{}: {error:#}", deployment.id);
        }
    }
    let own_hosts = domain::Rules::of(&state).installation_hosts;
    for deployment in state.deployments.read().await.values().filter(|deployment| own_hosts.contains(&deployment.hostname)) {
        eprintln!("Not serving apps/{}: {} is this installation's own host. Move the app with hostname_set.", deployment.id, deployment.hostname);
    }

    let ftps = crate::ftps::start(&state).await?;
    let smtp = crate::file_intake::start_email(&mut state).await?;
    schedule::spawn(state.clone(), schedule_clock);
    if let Some(queue) = state.accounts.queue.clone() {


        if let Some(mailbox) = queue.local_mailbox().filter(|_| security::https(&state)) {
            eprintln!(
                "WARNING: {} serves over https with KONAE_MAIL_TRANSPORT=development. No email leaves this server. Invitations, confirmation and recovery links and notices all go to {} instead. Set KONAE_MAIL_TRANSPORT to resend or smtp.",
                state.public_origin,
                mailbox.display()
            );
        }
        mail::spawn_worker(queue, state.copies.clone(), state.clone());
    }
    crate::modules::start_durable_work(&state);
    Ok(Running { state, _lock: lock, copy_config, _ftps: ftps, _smtp: smtp })
}

pub async fn state_from_env(
    startup: &Startup,
    installation: installation::Installation,
    mail_key: &str,
    own_origins: Vec<String>,
    audit: Option<runtime::AuditSink>,
) -> Result<(AppState, Option<copies::CopyConfig>)> {
    heap::limit_from_env()?;
    state_from_configuration(startup, installation, mail_key, own_origins, audit, None).await
}

async fn state_from_configuration(
    startup: &Startup,
    installation: installation::Installation,
    mail_key: &str,
    own_origins: Vec<String>,
    audit: Option<runtime::AuditSink>,
    conversion: Option<&crate::app_recovery::StorageConfig>,
) -> Result<(AppState, Option<copies::CopyConfig>)> {

    let data_root = startup.data_root.clone();
    let public_origin = startup.hosts.public_origin.clone();
    tokio::fs::create_dir_all(crate::layout::apps(&data_root)).await?;
    let durability = crate::app_recovery::configuration()?;
    let storage = crate::app_recovery::StorageConfig::from_env()?;
    if storage.is_some() {
        crate::import::require_local_imports_resolved(&data_root)?;
    }
    if storage.is_none() {
        crate::app_recovery::validate_admission(&data_root, durability.as_ref())?;
    }
    if conversion.is_none() {
        crate::app_recovery::storage::validate_admission(&data_root, storage.as_ref())?;
    }
    let app_recovery = crate::app_recovery::AppRecovery::default();
    if let Some(config) = storage.as_ref().filter(|config| config.bootstrap) {
        copies::CopyConfig::from_env(&data_root, true)?;
        if !startup.execution_mode.is_test() {
            file_store::Files::open(&data_root, file_store::FileLimits::from_env()?, Some(config.s3.clone())).await?;
        }
    }
    if storage.as_ref().is_none_or(|config| config.bootstrap) {
        installation::database::migrate(&data_root)?;
        drop(installation::database::open(&data_root)?);
        installation::source_objects::bootstrap_all(&data_root).await?;
        if let Some(config) = storage.as_ref() {
            installation::configuration::preserve(&data_root, config).await?;
            for id in published_folders(&data_root)? {
                crate::app_recovery::storage::begin_app_enrollment(&data_root, &id)?;
            }
        }
    }
    if conversion.is_none() {
        crate::app_recovery::start_installation_at_startup(&data_root, &app_recovery).await?;
    }
    if let Some(config) = storage.as_ref() {
        if installation::historical_restore::resume(&data_root, &app_recovery, config).await? {
            anyhow::bail!("Historical restore completed. Restart before serving the recovered installation.");
        }
        installation::configuration::restore(&data_root, config).await?;
    }
    if storage.as_ref().is_some_and(|config| !config.bootstrap) {
        crate::copies::operation::retire_recovered_mail(&data_root)?;
    }
    let recovered_mail_key = if storage.is_some() && crate::program() == "kernel" {
        Some(crate::operator::mail_key(&data_root)?)
    } else { None };
    let account_settings = accounts::AccountSettings::from_env(&data_root, recovered_mail_key.as_deref().unwrap_or(mail_key), &public_origin, &installation, startup.execution_mode)?;
    let (copy_settings, copy_config) = if startup.execution_mode.is_test() {
        (None, None)
    } else {
        let settings = match storage.as_ref() {
            Some(config) => Some(config.s3.clone()),
            None => file_store::S3Settings::copies(&file_store::env_var)?,
        };
        let config = copies::CopyConfig::from_env(&data_root, settings.is_some())?;
        (settings, config)
    };
    let files = if startup.execution_mode.is_test() {
        file_store::Files::new(Arc::new(file_store::LocalFolder::new(&data_root)), file_store::FileLimits::from_env()?)
    } else {
        match storage.as_ref() {
            Some(config) => file_store::Files::open(&data_root, file_store::FileLimits::from_env()?, Some(config.s3.clone())).await?,
            None => match conversion {
                Some(target) => file_store::Files::conversion_source(&data_root, &target.s3).await?,
                None => file_store::Files::from_env(&data_root).await?,
            },
        }
    };
    let copies = copies::CopyStatus::open(
        copy_config.as_ref(),
        &copies::status_directory(&data_root),
        copy_settings.as_ref().map_or("", |settings| settings.endpoint.as_str()),
        copy_settings.as_ref().map_or("", |settings| settings.bucket.as_str()),
    );
    let copy_s3 = copy_settings.map(|settings| (file_store::s3_client(&settings), settings.bucket));
    let otlp = functions::otlp::Exporter::from_env()?;
    let state = AppState {
        execution_mode: startup.execution_mode,
        deployments: Arc::new(RwLock::new(Default::default())),
        db_locks: LockMap::default(),
        app_recovery,
        copy_s3,
        data_root: data_root.clone(),
        files,
        copies: Arc::new(copies),
        public_origin: public_origin.clone(),
        own_origins,
        host_suffix: startup.hosts.host_suffix.clone(),
        reserved_host_namespace: None,
        path_origin: startup.hosts.path_origin.clone(),
        guards: Arc::new(Guards::new(trusted_proxies(
            &std::env::var("KONAE_TRUSTED_PROXIES").unwrap_or_default(),
        )?)),
        accounts: account_settings,
        functions: Arc::new(functions::runtime::Runtime::from_env()?),
        email_webhooks: Arc::default(),
        ocr: crate::ocr::configured(&data_root)?,
        documents: crate::documents::local_renderer(&data_root),
        dispatcher: Arc::new(execution::Dispatcher::default()),
        otlp,
        audit,
        installation: Arc::new(installation),
    };

    if let Some(config) = storage.as_ref() {
        if config.bootstrap {
            let deployments = load_deployments(&data_root, &public_origin).await?;
            *state.deployments.write().await = deployments;
            for id in published_folders(&data_root)? {
                enroll_storage_app_at_startup(&state, &id).await?;
            }
        } else {
            let pending = crate::app_recovery::storage::pending_app_enrollments(&data_root)?;
            let mut recovered_cuts = std::collections::BTreeSet::new();
            for id in crate::app_recovery::storage::list_apps(&data_root)? {
                let app = config.app_config(id.clone())?;
                let repository = durability_repository(&app)?;
                if pending.contains(&id) && !repository.has_head().await? {
                    if enrollment_source_matches(&data_root, &id).await? {
                        enroll_storage_app_at_startup(&state, &id).await?;
                    } else {
                        state.app_recovery.mark_unavailable(&id);
                        eprintln!("App {id} is waiting for its S3 enrollment to finish. Its original database and published sources are needed.");
                    }
                    continue;
                }
                recover_app(&state, &app, repository, true).await?;
                recovered_cuts.insert(id.clone());
                if pending.contains(&id) {
                    crate::app_recovery::auxiliary::enroll_app_at_startup(&data_root, &state.app_recovery, config, &id).await?;
                } else {
                    crate::app_recovery::auxiliary::recover_app_at_startup(&data_root, &state.app_recovery, config, &id).await?;
                }
                crate::app_recovery::storage::register_app(&data_root, &id)?;
            }
            crate::deployments::publication::retire_without_cut(&data_root, &recovered_cuts)?;
            installation::database::retire_recovered_work(&data_root, &state.installation)?;
            crate::import::resume_pending(&state).await?;
            for id in crate::app_recovery::storage::list_apps(&data_root)? {
                if state.app_recovery.ensure_available(&id).is_ok() { crate::calls::retire_recovered_outcomes(&data_root, &id)?; }
            }
            installation::source_objects::restore_all(&data_root).await?;
            let catalog = crate::app_recovery::storage::list_apps(&data_root)?;
            quarantine_unlisted_publications(&data_root, &catalog)?;
            crate::copies::operation::retire_recovered_publications(&data_root)?;
            let mut deployments = load_deployments(&data_root, &public_origin).await?;
            deployments.retain(|_, app| catalog.contains(&app.id) && state.app_recovery.ensure_available(&app.id).is_ok());
            *state.deployments.write().await = deployments;
        }
        return Ok((state, copy_config));
    }
    crate::import::recover_local_imports(&state).await?;
    match durability.as_ref() {
        Some(config) if config.bootstrap => {
            let deployments = load_deployments(&data_root, &public_origin).await?;
            *state.deployments.write().await = deployments;
            let deployment = state.deployments.read().await.values()
                .find(|deployment| deployment.id == config.app_id)
                .cloned()
                .with_context(|| format!("Bootstrap app {} is not installed on this volume.", config.app_id))?;
            if conversion.is_none() && crate::modules::is_on(&deployment.modules, "auth") {
                crate::open_auth(&state, &deployment)
                    .map_err(|failure| anyhow::anyhow!(failure.to_string()))?;
            }
            bootstrap_app(&state, config).await?;
        }
        Some(config) => {
            let repository = durability_repository(config)?;
            recover_app(&state, config, repository, true).await?;
            let deployments = startup_deployments(&data_root, &public_origin, Some(&config.app_id)).await?;
            *state.deployments.write().await = deployments;
            let deployment = state.deployments.read().await.values()
                .find(|deployment| deployment.id == config.app_id)
                .cloned()
                .with_context(|| format!("Recovered app {} has no Installed deployment record.", config.app_id))?;
            if crate::modules::is_on(&deployment.modules, "auth") {
                crate::open_auth(&state, &deployment)
                    .map_err(|failure| anyhow::anyhow!(failure.to_string()))?;
                state.app_recovery.publish_app_cut(&data_root, &config.app_id, state.files.store.as_ref()).await
                    .context("Could not publish the recovered app identity schema.")?;
            }
        }
        None => {
            *state.deployments.write().await = load_deployments(&data_root, &public_origin).await?;
        }
    }
    Ok((state, copy_config))
}

fn published_folders(root: &Path) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(crate::layout::apps(root))? {
        let entry = entry?;
        let id = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
        if crate::layout::record(root, &id).is_file() { ids.push(id); }
    }
    ids.sort();
    Ok(ids)
}

async fn enrollment_source_matches(root: &Path, id: &str) -> Result<bool> {
    if !crate::layout::database(root, id).is_file() || !crate::layout::record(root, id).is_file() {
        return Ok(false);
    }
    let Some(source) = installation::source_objects::read_released(root, id).await? else { return Ok(false) };
    let expected = crate::sources::decode_document(&source)?;
    let digest = crate::sources::digest(expected.iter().map(|(name, bytes)| (name.as_str(), bytes.as_slice())));
    let record: crate::Installed = serde_json::from_slice(&std::fs::read(crate::layout::record(root, id))?)?;
    Ok(record.source_digest.as_deref() == Some(digest.as_str())
        && crate::sources::digest_folder(&crate::layout::sources(root, id)).await? == digest)
}

fn quarantine_unlisted_publications(root: &Path, catalog: &[String]) -> Result<()> {
    for entry in std::fs::read_dir(crate::layout::apps(root))? {
        let entry = entry?;
        let id = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
        if catalog.contains(&id) || !crate::layout::record(root, &id).is_file() { continue; }
        let quarantine = root.join(".s3-app-quarantine");
        std::fs::create_dir_all(&quarantine)?;
        std::fs::rename(entry.path(), quarantine.join(format!("{id}-{}", uuid::Uuid::new_v4())))?;
    }
    Ok(())
}

pub(crate) async fn convert_storage(startup: &Startup, installation: installation::Installation) -> Result<()> {
    use crate::app_recovery::{StorageConfig, auxiliary, storage};
    let root = &startup.data_root;
    let _lock = file_store::hold_while_stopped(root, "storage-convert")?;
    ensure!(!startup.execution_mode.is_test(), "Use the stopped installation's live configuration to convert storage.");
    ensure!(StorageConfig::from_env()?.is_none(), "Use the original DURABILITY settings to convert storage.");
    let legacy = crate::app_recovery::configuration()?.context("Set the original KONAE_DURABILITY settings before converting.")?;
    ensure!(!legacy.bootstrap, "Unset KONAE_DURABILITY_BOOTSTRAP before converting.");
    let target = StorageConfig { bootstrap: false, s3: legacy.s3.clone(), key: legacy.key.clone() };
    heap::limit_from_env()?;
    if storage::begin_conversion(root, &target, &legacy.app_id).await? { return Ok(()); }

    if target.repository(storage::INSTALLATION_ID)?.has_head().await? {
        return storage::finish_conversion(root, &crate::app_recovery::AppRecovery::default(), &target, &legacy.app_id).await;
    }
    installation::database::migrate(root)?;
    installation::source_objects::capture_conversion_draft(root, &legacy.app_id, &target).await?;
    let mail_key = crate::operator::mail_key(root)?;
    let (state, _) = state_from_configuration(startup, installation, &mail_key, Vec::new(), None, Some(&target)).await?;
    installation::source_objects::bootstrap_configured(root, &target, Some(&legacy.app_id)).await?;
    installation::configuration::preserve(root, &target).await?;
    file_store::convert_files(root, state.files.store.as_ref(), &target.s3).await?;
    copies::convert_targets(&state, &target).await?;

    let mut target_state = state.clone();
    target_state.files = file_store::Files::open(root, state.files.limits, Some(target.s3.clone())).await?;
    for entry in std::fs::read_dir(crate::layout::apps(root))? {
        let entry = entry?;
        let id = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
        if !crate::layout::record(root, &id).is_file() { continue; }
        storage::begin_app_enrollment(root, &id)?;
        if id != legacy.app_id {
            let config = target.app_config(id.clone())?;
            let repository = durability_repository(&config)?;
            if repository.has_head().await? {
                recover_app(&target_state, &config, repository, false).await?;
            } else {
                if !crate::layout::database(root, &id).is_file() {
                    crate::initialize_database(&crate::layout::database(root, &id))?;
                }
                bootstrap_app(&target_state, &config).await?;
            }
        }
        auxiliary::enroll_app(root, &state.app_recovery, &target, &id).await?;
        storage::register_app(root, &id)?;
    }
    storage::prepare_conversion_seed(root)?;
    storage::finish_conversion(root, &state.app_recovery, &target, &legacy.app_id).await
}

pub async fn enroll_storage_app(state: &AppState, id: &str) -> Result<()> {
    enroll_storage_app_at(state, id, false).await
}

pub(crate) async fn enroll_storage_app_at_startup(state: &AppState, id: &str) -> Result<()> {
    enroll_storage_app_at(state, id, true).await
}

async fn enroll_storage_app_at(state: &AppState, id: &str, at_startup: bool) -> Result<()> {
    let Some(config) = crate::app_recovery::StorageConfig::from_env()? else { return Ok(()) };
    if state.app_recovery.protects(id) {
        return state.app_recovery.allow_store_change(id, "finish app enrollment");
    }
    let app = config.app_config(id.to_owned())?;
    let database = crate::layout::database(&state.data_root, id);
    if !database.is_file() { crate::initialize_database(&database)?; }
    crate::app_recovery::storage::begin_app_enrollment(&state.data_root, id)?;
    bootstrap_app(state, &app).await?;
    if at_startup {
        crate::app_recovery::auxiliary::enroll_app_at_startup(&state.data_root, &state.app_recovery, &config, id).await?;
    } else {
        crate::app_recovery::auxiliary::enroll_app(&state.data_root, &state.app_recovery, &config, id).await?;
    }
    crate::app_recovery::storage::register_app(&state.data_root, id)?;
    Ok(())
}

fn durability_repository(config: &crate::app_recovery::config::Config) -> Result<konae_backup::database_log::Repository> {
    konae_backup::database_log::Repository::new(
        file_store::s3_client(&config.s3),
        config.s3.bucket.clone(),
        &config.app_id,
        config.key.clone(),
        Duration::from_secs(15),
    )
}

async fn bootstrap_app(state: &AppState, config: &crate::app_recovery::config::Config) -> Result<()> {
    let database_path = crate::layout::database(&state.data_root, &config.app_id);
    ensure!(database_path.is_file(), "Bootstrap app {} has no local business database to seed.", config.app_id);
    let repository = durability_repository(config)?;
    let cut = crate::app_recovery::repository::prepare(
        &repository,
        &state.data_root,
        &config.app_id,
        state.files.store.as_ref(),
        None,
    ).await?;
    let staging = state.data_root.join(format!(".s3-app-bootstrap-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&staging)?;
    let _cleanup = RemoveStaging(staging.clone());
    let replayed_database = staging.join("database.sqlite");
    let seed_image = staging.join("seed.sqlite");
    let snapshot = konae_backup::SqliteSnapshot::pin(&database_path)?;
    snapshot.materialize(&seed_image, || Ok(()))?;
    let recovery = repository.seed_recovery(&seed_image, cut, &replayed_database).await?;
    if crate::app_recovery::StorageConfig::from_env()?.is_none() && !state.data_root.join(crate::app_recovery::storage::CONVERSION).exists() {
        crate::app_recovery::enroll(&state.data_root, &config.app_id)?;
    }
    finish_recovery(state, config, repository, recovery, &staging, &replayed_database, false).await
}

async fn recover_app(
    state: &AppState,
    config: &crate::app_recovery::config::Config,
    repository: konae_backup::database_log::Repository,
    at_startup: bool,
) -> Result<()> {
    let staging = state.data_root.join(format!(".s3-app-recovery-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&staging)?;
    let _cleanup = RemoveStaging(staging.clone());
    let replayed_database = staging.join("database.sqlite");
    let recovery = if at_startup {
        repository.begin_recovery_at_startup(&replayed_database).await?
    } else {
        repository.begin_recovery(&replayed_database).await?
    };
    let reference = recovery.app_cut_ref().context("Durable head has no app cut.")?;
    let manifest: serde_json::Value = serde_json::from_slice(
        recovery.app_cut_manifest().context("Durable head has no authenticated app-cut manifest.")?,
    ).context("Authenticated app-cut manifest is invalid JSON.")?;
    ensure!(manifest["metadata"]["appId"].as_str() == Some(config.app_id.as_str()), "Durable head names a different app.");
    ensure!(manifest["metadata"]["publishedRevision"].as_u64() == Some(reference.published_revision), "Durable head and app-cut revision differ.");
    ensure!(manifest["metadata"]["permissionsSha256"].as_str() == Some(reference.permissions_sha256.as_str()), "Durable head and app-cut permissions differ.");
    if crate::app_recovery::StorageConfig::from_env()?.is_none() && !state.data_root.join(crate::app_recovery::storage::CONVERSION).exists() {
        crate::app_recovery::enroll(&state.data_root, &config.app_id)?;
    }
    finish_recovery(state, config, repository, recovery, &staging, &replayed_database, true).await
}

async fn finish_recovery(
    state: &AppState,
    config: &crate::app_recovery::config::Config,
    repository: konae_backup::database_log::Repository,
    mut recovery: konae_backup::database_log::Recovery,
    staging: &Path,
    replayed_database: &Path,
    recovering: bool,
) -> Result<()> {
    let materialized = staging.join("materialized");
    let package = recovery.materialize_app_cut(&materialized).await?;
    crate::app_recovery::repository::validate_restored(
        &materialized,
        &config.app_id,
        &package,
        replayed_database,
    )?;
    let publication = match crate::app_recovery::StorageConfig::from_env()? {
        Some(storage) if recovering => crate::deployments::publication::RecoveredPublication::read(
            &state.data_root, &materialized, &config.app_id, &storage,
            package.metadata["sourcesDigest"].as_str().context("Confirmed app cut has no sources digest.")?,
        ).await?,
        _ => None,
    };
    crate::app_recovery::repository::invalidate_ftps_tickets(
        &crate::layout::secrets(&materialized, &config.app_id),
    )?;
    if state.files.store.kind() == "s3" {
        publish_restore_blobs(state, config, &mut recovery, &materialized, replayed_database, &package).await?;
    }

    let app_folder = crate::layout::folder(&state.data_root, &config.app_id);
    let quarantine = state.data_root.join(".s3-app-quarantine");
    std::fs::create_dir_all(&quarantine)?;
    let previous_app = quarantine.join(format!("{}-{}", config.app_id, uuid::Uuid::new_v4()));
    let moved_previous = if app_folder.exists() {
        ensure!(app_folder.is_dir(), "Installed app path is not a directory.");
        std::fs::rename(&app_folder, &previous_app)?;
        true
    } else {
        false
    };
    let previous_build = previous_app.clone();
    let app_folder_on_error = app_folder.clone();
    let previous_app_on_error = previous_app.clone();
    let install = async move {
        crate::app_recovery::repository::install(
            &crate::layout::folder(&materialized, &config.app_id),
            &app_folder,
        )?;
        if moved_previous {
            crate::deployments::retain_recovered_build(&previous_build, &app_folder, &config.app_id).await?;
        }
        let database_path = crate::layout::database(&state.data_root, &config.app_id);
        recovery.relocate_database(&database_path)?;
        recovery.mark_app_cut_ready().await?;
        let database = konae_backup::database_log::Database::open_recovered(recovery).await?;
        state.app_recovery.install(
            &state.data_root,
            config.app_id.clone(),
            repository,
            database,
        )?;
        Ok::<_, anyhow::Error>(())
    }.await;
    if let Err(failure) = install {
        let _ = std::fs::remove_dir_all(&app_folder_on_error);
        if moved_previous {
            if let Err(rollback) = std::fs::rename(&previous_app_on_error, &app_folder_on_error) {
                return Err(failure).context(format!(
                    "Recovered app could not be installed, and the previous app remains in quarantine at {} because rollback failed: {rollback}",
                    previous_app_on_error.display(),
                ));
            }
        }
        return Err(failure);
    }
    if let Some(publication) = publication {
        publication.complete(state)?;
    }
    Ok(())
}

async fn publish_restore_blobs(
    state: &AppState,
    config: &crate::app_recovery::config::Config,
    recovery: &mut konae_backup::database_log::Recovery,
    materialized: &Path,
    replayed_database: &Path,
    package: &konae_backup::database_log::AppCutPackage,
) -> Result<()> {
    for blob in crate::app_recovery::repository::verified_file_blobs(
        materialized,
        &config.app_id,
        replayed_database,
        package,
    )? {
        recovery.renew().await?;
        state.files.store.put(&config.app_id, &blob.id, &blob.path).await?;
        let mut stored = state.files.store.get(&config.app_id, &blob.id, None).await?
            .with_context(|| format!("Restored Files blob {} is absent from its FileStore.", blob.id))?;
        ensure!(stored.length == blob.size, "Restored Files blob {} changed size in its FileStore.", blob.id);
        let mut digest = Sha256::new();
        let mut size = 0u64;
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let count = stored.reader.read(&mut buffer).await?;
            if count == 0 { break; }
            size = size.checked_add(count as u64).context("Restored Files size overflow.")?;
            digest.update(&buffer[..count]);
        }
        ensure!(size == blob.size && hex::encode(digest.finalize()) == blob.sha256, "Restored Files blob {} changed in its FileStore.", blob.id);
        recovery.renew().await?;
    }
    recovery.verify_lease().await?;
    Ok(())
}

struct RemoveStaging(PathBuf);

impl Drop for RemoveStaging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn startup_deployments(
    root: &Path,
    public_origin: &str,
    protected_app: Option<&str>,
) -> Result<std::collections::HashMap<String, crate::Deployment>> {
    let Some(protected_app) = protected_app else {
        return load_deployments(root, public_origin).await;
    };
    let mut result = std::collections::HashMap::new();
    let mut entries = tokio::fs::read_dir(crate::layout::apps(root)).await?;
    let mut protected_loaded = false;
    while let Some(entry) = entries.next_entry().await? {
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if id == protected_app {
            let installed: crate::Installed = serde_json::from_slice(
                &tokio::fs::read(crate::layout::record(root, &id)).await?,
            ).context("Recovered Installed record is invalid.")?;
            let settings = crate::Settings::read(root, &id)?;
            ensure!(settings.id == id, "Recovered app settings name a different app.");
            let deployment = settings.deployment(installed, public_origin);
            result.insert(deployment.hostname.clone(), deployment);
            protected_loaded = true;
            continue;
        }
        if tokio::fs::read(crate::layout::record(root, &id)).await.is_err() {
            continue;
        }
        if let Err(error) = crate::folder::decide_app_modules(root, &id, crate::folder::ModuleSource::Installed).await {
            eprintln!("konae: skipping apps/{id}: {error:#}");
            continue;
        }
        let installed: crate::Installed = match tokio::fs::read(crate::layout::record(root, &id)).await
            .map_err(anyhow::Error::from)
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(anyhow::Error::from)) {
            Ok(installed) => installed,
            Err(error) => {
                eprintln!("konae: skipping apps/{id}: {error:#}");
                continue;
            }
        };
        let settings = match crate::Settings::read(root, &id) {
            Ok(settings) => settings,
            Err(error) => {
                eprintln!("konae: skipping apps/{id}: {} is not readable: {error:#}", crate::layout::settings(root, &id).display());
                continue;
            }
        };
        let deployment = settings.deployment(installed, public_origin);
        result.insert(deployment.hostname.clone(), deployment);
    }
    ensure!(protected_loaded, "Recovered app {protected_app} has no Installed deployment record.");
    Ok(result)
}

pub async fn bind(startup: &Startup) -> Result<tokio::net::TcpListener> {
    let (host, port) = (startup.bind.as_str(), startup.port);
    tokio::net::TcpListener::bind((host, port)).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::AddrInUse {
            anyhow::anyhow!("Port {port} on {host} is already in use. Another Konae or Kernel may hold it. Set KONAE_KERNEL_PORT to a free port, or pass --port to konae dev.")
        } else {
            anyhow::anyhow!("Could not listen on {host}:{port}: {error}")
        }
    })
}

#[cfg(test)]
mod bind_tests {
    use super::*;

    #[tokio::test]
    async fn a_taken_port_is_refused_with_its_number_and_how_to_pick_another() {
        let held = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = held.local_addr().unwrap().port();
        let startup = Startup { port, bind: "127.0.0.1".into(), hosts: hosts::resolve(|_| None).unwrap(), data_root: PathBuf::new(), execution_mode: execution::ExecutionMode::Live };
        let message = bind(&startup).await.unwrap_err().to_string();
        assert!(message.contains(&format!("Port {port} on 127.0.0.1 is already in use")), "{message}");
        assert!(message.contains("KONAE_KERNEL_PORT") && message.contains("--port"), "{message}");
    }

    #[tokio::test]
    async fn another_bind_failure_keeps_the_system_text_and_the_address() {
        let startup = Startup { port: 0, bind: "256.0.0.1".into(), hosts: hosts::resolve(|_| None).unwrap(), data_root: PathBuf::new(), execution_mode: execution::ExecutionMode::Live };
        let message = bind(&startup).await.unwrap_err().to_string();
        assert!(message.starts_with("Could not listen on 256.0.0.1:0: "), "{message}");
    }
}

#[cfg(test)]
mod function_tests {
    use super::*;
    use crate::functions::tests::{publish, release};
    use std::{fs, process::{Child, Command, Stdio}, time::{Duration, Instant}};

    struct Server(Child);

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[tokio::test]
    #[ignore = "requires the Konae binary, preparer and a real function worker"]
    async fn startup_refuses_one_apps_functions_and_repairs_a_cold_cache_miss() {
        let runner = std::env::var_os("KONAE_TEST_FUNCTION_WORKER").unwrap();
        let helper = std::env::var_os("KONAE_TEST_FUNCTION_PREPARER")
            .or_else(|| std::env::var_os("KONAE_FUNCTIONS_PREPARER")).unwrap();
        let konae = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("konae");
        let root = std::env::temp_dir().join(format!("konae-function-startup-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let cache = root.join("wasm-cache");
        fs::create_dir(&cache).unwrap();
        let state = AppState::for_test(&root);
        let bad = publish(&state, &release("bad", "Math.random(); export function handle() { return new Response('unexpected'); }")).await;
        let good = publish(&state, &release("good", "export function handle() { return new Response('ready'); }")).await;

        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let origin = format!("http://127.0.0.1:{port}");
        let log = root.join("stderr");
        let wasm = std::env::var("KONAE_FUNCTIONS_RUNNER_KIND").as_deref() != Ok("deno");
        let mut command = Command::new(&konae);
        command.env_clear()
            .env("KONAE_DATA_DIR", &root)
            .env("KONAE_BIND", "127.0.0.1")
            .env("KONAE_KERNEL_PORT", port.to_string())
            .env("KONAE_PUBLIC_ORIGIN", &origin)
            .env("KONAE_EXECUTION_MODE", "test")
            .env("KONAE_MAIL_TRANSPORT", "development")
            .env("KONAE_FUNCTIONS_RUNNER", runner)
            .env("KONAE_FUNCTIONS_PREPARER", helper)
            .env("KONAE_FUNCTIONS_WASM_CACHE", &cache)
            .env("KONAE_FUNCTIONS_DEVELOPMENT", "1")
            .env("KONAE_FUNCTIONS_TIMEOUT_MS", "5000")
            .stdout(Stdio::null())
            .stderr(fs::File::create(&log).unwrap());
        if !wasm {
            command.env("KONAE_FUNCTIONS_RUNNER_KIND", "deno");
        }
        let mut server = Server(command.spawn().unwrap());
        let client = reqwest::Client::builder().timeout(Duration::from_secs(8)).no_proxy().build().unwrap();
        let get = |host: &str, path: &str| client.get(format!("{origin}{path}")).header("Host", host);
        let deadline = Instant::now() + Duration::from_secs(285);
        loop {
            if get("localhost", "/_konae/health").send().await.is_ok() {
                break;
            }
            assert!(server.0.try_wait().unwrap().is_none(), "{}", fs::read_to_string(&log).unwrap());
            assert!(Instant::now() < deadline, "{}", fs::read_to_string(&log).unwrap());
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let refused = get(&bad.hostname, "/api/orders").send().await.unwrap();
        assert_eq!(refused.status(), 503);
        let page = get(&bad.hostname, "/").send().await.unwrap();
        assert_eq!(page.status(), 200);
        assert!(page.text().await.unwrap().contains("<p>public</p>"));
        assert!(fs::read_to_string(&log).unwrap().contains("Not serving functions for apps/bad"));

        if wasm {
            let alias = fs::read_dir(&cache).unwrap().map(|entry| entry.unwrap())
                .find(|entry| entry.file_name().to_string_lossy().starts_with(".alias-")).unwrap().path();
            fs::remove_file(&alias).unwrap();
            assert_eq!(get(&good.hostname, "/api/orders").send().await.unwrap().status(), 503);
            let deadline = Instant::now() + Duration::from_secs(185);
            while !alias.exists() {
                assert!(Instant::now() < deadline, "{}", fs::read_to_string(&log).unwrap());
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        let reply = get(&good.hostname, "/api/orders").send().await.unwrap();
        let status = reply.status();
        let body = reply.text().await.unwrap();
        println!("GET {} /api/orders -> {status} {body}", good.hostname);
        assert_eq!(status, 200);
        assert_eq!(body, "ready");
        drop(server);
        fs::remove_dir_all(root).unwrap();
    }
}
