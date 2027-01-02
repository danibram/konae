use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use konae_backup::database_log::{AppCutPackage, HeadClaim, Recovery};
use tokio::sync::RwLock;

use crate::limits::{Guards, trusted_proxies};
use crate::{
    AppState, LockMap, accounts, app_recovery::leftovers, copies, domain, env, execution, file_store, functions, heap,
    hosts, installation, load_deployments, mail, path, runtime, schedule, security,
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
        let execution_mode =
            execution::ExecutionMode::parse(std::env::var("KONAE_EXECUTION_MODE").ok().as_deref(), &bind)?;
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
    pub _lock: file_store::KernelLock,
    copy_config: Option<copies::CopyConfig>,
    #[cfg(unix)]
    _restore_listener: Option<tokio_util::sync::DropGuard>,
    _transfer_cleanup: Option<tokio_util::sync::DropGuard>,
    _app_closer: tokio_util::sync::DropGuard,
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
        if copies::disk::selected() {
            copies::disk::spawn(self.state.clone());
        }
        if let Some(config) = self.copy_config.take() {
            copies::spawn_schedule(self.state.clone(), config);
        }
    }
}

fn idle_timeout(value: &str) -> Result<Option<std::time::Duration>> {
    let seconds = value.trim().parse::<u64>().context("KONAE_APP_IDLE_SECONDS must be a non-negative integer.")?;
    Ok((seconds > 0).then(|| std::time::Duration::from_secs(seconds)))
}

pub async fn start_locked(
    startup: &Startup,
    lock: file_store::KernelLock,
    installation: installation::Installation,
    mail_key: &str,
    own_origins: Vec<String>,
    audit: Option<runtime::AuditSink>,
) -> Result<Running> {
    check_port(startup).await?;
    tokio::fs::create_dir_all(crate::layout::apps(&startup.data_root)).await?;
    if crate::app_recovery::StorageConfig::from_env()?.is_some() {
        let old = leftovers::find(&startup.data_root, std::time::SystemTime::now())?;
        tokio::task::spawn_blocking(|| leftovers::remove(old));
    }
    let schedule_clock = schedule::Clock::from_env(&startup.bind)?;
    let (mut state, copy_config) = state_from_env(startup, installation, mail_key, own_origins, audit).await?;
    if state.deployments.read().await.values().any(|deployment| crate::modules::is_on(&deployment.modules, "documents"))
    {
        state.documents.check().await?;
    }
    let deployments = state
        .deployments
        .read()
        .await
        .values()
        .filter(|deployment| {
            !state.app_recovery.protects(&deployment.id) || !installation::app_catalog::enabled(&state)
        })
        .cloned()
        .collect::<Vec<_>>();
    for deployment in deployments {
        prepare_functions(&state, &deployment).await?;
    }
    path::load(&state);
    let own_hosts = domain::Rules::of(&state).installation_hosts;
    for deployment in
        state.deployments.read().await.values().filter(|deployment| own_hosts.contains(&deployment.hostname))
    {
        eprintln!(
            "Not serving apps/{}: {} is this installation's own host. Move the app with hostname_set.",
            deployment.id, deployment.hostname
        );
    }

    let idle = idle_timeout(&env("KONAE_APP_IDLE_SECONDS", "60"))?;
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
    functions::background::spawn(&state);
    let app_closer = state.start_app_closer(idle);
    Ok(Running {
        #[cfg(unix)]
        _restore_listener: copies::live::listen(&state)?,
        _transfer_cleanup: copies::disk::selected().then(|| crate::transfers::start_cleanup(&state)),
        state,
        _lock: lock,
        copy_config,
        _app_closer: app_closer,
        _ftps: ftps,
        _smtp: smtp,
    })
}

async fn prepare_published(
    runtime: &functions::runtime::Runtime,
    root: &Path,
    id: &str,
) -> Result<Option<functions::PreparedPin>> {
    let Some(artifact) = functions::read_artifact(&crate::layout::server(root, id))? else { return Ok(None) };
    functions::prepare_artifact_for(runtime, Some(&artifact)).await.map(Some)
}

/// Takes no data directory lock, so an operator can fill the cache for a new
/// version while the current Kernel serves the same directory.
pub(super) async fn prepare_published_functions(root: &Path) -> Result<()> {
    ensure!(functions::runtime::wasm_selected(), "prepare-functions needs the StarlingMonkey runner.");
    let runtime = functions::runtime::Runtime::from_env()?;
    let mut refused = Vec::new();
    for id in published_folders(root)? {
        match prepare_published(&runtime, root, &id).await {
            Ok(Some(_)) => println!("Prepared functions for apps/{id}."),
            Ok(None) => {}
            Err(error) => {
                eprintln!("Could not prepare functions for apps/{id}: {error:#}");
                refused.push(id);
            }
        }
    }
    ensure!(refused.is_empty(), "This version cannot serve functions for: {}.", refused.join(", "));
    Ok(())
}

async fn prepare_functions(state: &AppState, deployment: &crate::Deployment) -> Result<()> {
    if deployment.server.as_ref().is_none_or(|server| server.manifest.functions.is_empty()) {
        return Ok(());
    }
    let id = &deployment.id;
    let prepared = prepare_published(&state.functions, &state.data_root, id)
        .await
        .and_then(|pin| pin.context("Published Server Artifact is missing"));
    match prepared {
        Ok(pin) => state.functions.retain_prepared(id, pin),
        Err(error) if error.is::<functions::ConfigurationError>() && !installation::app_catalog::enabled(state) => {
            return Err(error);
        }
        Err(error) => {
            state.functions.block_preparation(id);
            eprintln!("Not serving functions for apps/{id}: {error:#}");
        }
    }
    Ok(())
}

pub async fn state_from_env(
    startup: &Startup,
    installation: installation::Installation,
    mail_key: &str,
    own_origins: Vec<String>,
    audit: Option<runtime::AuditSink>,
) -> Result<(AppState, Option<copies::CopyConfig>)> {
    heap::limit_from_env()?;
    Box::pin(state_from_configuration(startup, installation, mail_key, own_origins, audit, None)).await
}

async fn state_from_configuration(
    startup: &Startup,
    installation: installation::Installation,
    mail_key: &str,
    own_origins: Vec<String>,
    audit: Option<runtime::AuditSink>,
    conversion: Option<&crate::app_recovery::StorageConfig>,
) -> Result<(AppState, Option<copies::CopyConfig>)> {
    let replica = copies::disk::Replica::from_env()?;
    let data_root = startup.data_root.clone();
    let public_origin = startup.hosts.public_origin.clone();
    tokio::fs::create_dir_all(crate::layout::apps(&data_root)).await?;
    let durability = crate::app_recovery::configuration()?;
    // A conversion writes a layout that the bucket does not have yet.
    let storage = match conversion {
        Some(_) => crate::app_recovery::StorageConfig::from_env()?,
        None => crate::app_recovery::StorageConfig::settled(&data_root).await?,
    };
    if storage.is_some() {
        crate::import::require_local_imports_resolved(&data_root)?;
    }
    if storage.is_none() {
        crate::app_recovery::validate_admission(&data_root, durability.as_ref())?;
    }
    if conversion.is_none() {
        crate::app_recovery::storage::validate_admission(&data_root, storage.as_ref())?;
        if let Some(config) = &storage {
            config.require_enforced_conditions().await?;
        }
        if let Some(config) = &durability {
            config.repository()?.require_enforced_conditions().await?;
        }
    }
    let app_recovery = crate::app_recovery::AppRecovery::default();
    if storage.is_some() && conversion.is_none() {
        app_recovery.configure_cache(&data_root, &env("KONAE_STORAGE_CACHE_BYTES", "21474836480"))?;
    }
    if let Some(config) = storage.as_ref().filter(|config| config.bootstrap) {
        copies::CopyConfig::from_env(&data_root, true)?;
        if !startup.execution_mode.is_test() {
            file_store::Files::open(&data_root, file_store::FileLimits::from_env()?, Some(config.s3.clone())).await?;
        }
    }
    if storage.as_ref().is_none_or(|config| config.bootstrap) {
        installation::database::migrate(&data_root)?;
        // Restored images use DELETE. Switch before workers can hold a read lock.
        installation::database::open(&data_root)?.execute_batch("PRAGMA journal_mode=WAL;")?;
        installation::source_objects::bootstrap_all(&data_root).await?;
        if let Some(config) = storage.as_ref() {
            installation::configuration::preserve(&data_root, config).await?;
            for id in published_folders(&data_root)? {
                crate::app_recovery::storage::begin_app_enrollment(&data_root, &id)?;
            }
        }
    }
    if conversion.is_none() {
        crate::app_recovery::start_installation(&data_root, &app_recovery, HeadClaim::Startup).await?;
    }
    if let Some(config) = storage.as_ref() {
        if conversion.is_none() && installation::historical_restore::resume(&data_root, &app_recovery, config).await? {
            anyhow::bail!("Historical restore completed. Restart before serving the recovered installation.");
        }
        installation::configuration::restore(&data_root, config).await?;
    }
    if storage.as_ref().is_some_and(|config| !config.bootstrap) {
        crate::copies::operation::retire_recovered_mail(&data_root)?;
    }
    let recovered_mail_key = if storage.is_some() && crate::program() == "kernel" {
        Some(crate::operator::mail_key(&data_root)?)
    } else {
        None
    };
    let account_settings = accounts::AccountSettings::from_env(
        &data_root,
        recovered_mail_key.as_deref().unwrap_or(mail_key),
        &public_origin,
        &installation,
        startup.execution_mode,
    )?;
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
            Some(config) => {
                file_store::Files::open(&data_root, file_store::FileLimits::from_env()?, Some(config.s3.clone()))
                    .await?
            }
            None => match conversion {
                Some(target) => file_store::Files::conversion_source(&data_root, &target.s3).await?,
                None => file_store::Files::from_env(&data_root).await?,
            },
        }
    };
    let mut copies = copies::CopyStatus::open(
        copy_config.as_ref(),
        &copies::status_directory(&data_root),
        copy_settings.as_ref().map_or("", |settings| settings.endpoint.as_str()),
        copy_settings.as_ref().map_or("", |settings| settings.bucket.as_str()),
    );
    copies.replica = replica;
    let copy_s3 = copy_settings.map(|settings| (file_store::s3_client(&settings), settings.bucket));
    let otlp = functions::otlp::Exporter::from_env()?;
    let state = AppState {
        execution_mode: startup.execution_mode,
        deployments: Arc::new(RwLock::new(Default::default())),
        db_locks: LockMap::default(),
        app_recovery,
        pending_views: Default::default(),
        app_lifecycle: crate::app_lifecycle::AppLifecycle::default(),
        copy_s3,
        data_root: data_root.clone(),
        files,
        copies: Arc::new(copies),
        public_origin: public_origin.clone(),
        own_origins,
        host_suffix: startup.hosts.host_suffix.clone(),
        reserved_host_namespace: None,
        path_origin: startup.hosts.path_origin.clone(),
        guards: Arc::new(Guards::new(trusted_proxies(&std::env::var("KONAE_TRUSTED_PROXIES").unwrap_or_default())?)),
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
        installation::app_catalog::initialize(&state).await?;
        if config.bootstrap {
            let deployments = load_deployments(&data_root, &public_origin).await?;
            *state.deployments.write().await = deployments;
            for id in published_folders(&data_root)? {
                enroll_storage_app(&state, &id, HeadClaim::Startup).await?;
            }
        } else {
            let catalog = crate::app_recovery::storage::list_apps(&data_root)?;
            installation::app_catalog::backfill_legacy(&state, &catalog).await?;
            let mut catalog = prepare_catalogued_apps(&state).await?;
            installation::database::retire_recovered_work(&data_root, &state.installation, &state.pending_views)?;
            crate::import::resume_pending(&state).await?;
            let deleted = installation::app_catalog::deleted_apps(&state).await?;
            installation::source_objects::restore_all(&data_root, &deleted, state.app_recovery.resumed_installation())
                .await?;
            quarantine_unlisted_publications(&data_root, &catalog)?;
            crate::copies::operation::retire_recovered_publications(&data_root)?;
            let unreconciled = installation::app_catalog::pending_changes(&state)
                .await?
                .into_iter()
                .collect::<std::collections::HashSet<_>>();
            catalog.retain(|app| !deleted.contains(app) && !unreconciled.contains(app));
            let deployments =
                crate::deployments::load_catalogued_deployments(&data_root, &public_origin, &catalog).await;
            *state.deployments.write().await = deployments;
        }
        return Ok((state, copy_config));
    }
    crate::import::recover_local_imports(&state).await?;
    match durability.as_ref() {
        Some(config) if config.bootstrap => {
            let deployments = load_deployments(&data_root, &public_origin).await?;
            *state.deployments.write().await = deployments;
            let deployment = crate::deployment_by_id(&state, &config.app_id)
                .await
                .with_context(|| format!("Bootstrap app {} is not installed on this volume.", config.app_id))?;
            if conversion.is_none() && crate::modules::is_on(&deployment.modules, "auth") {
                crate::open_auth(&state, &deployment).map_err(|failure| anyhow::anyhow!(failure.to_string()))?;
            }
            bootstrap_app(&state, config).await?;
        }
        Some(config) => {
            let repository = config.repository()?;
            recover_app(&state, config, repository, HeadClaim::Startup).await?;
            let deployments =
                crate::deployments::load_deployments_after_recovery(&data_root, &public_origin, Some(&config.app_id))
                    .await?;
            *state.deployments.write().await = deployments;
            let deployment = crate::deployment_by_id(&state, &config.app_id)
                .await
                .with_context(|| format!("Recovered app {} has no Installed deployment record.", config.app_id))?;
            if crate::modules::is_on(&deployment.modules, "auth") {
                crate::open_auth(&state, &deployment).map_err(|failure| anyhow::anyhow!(failure.to_string()))?;
                state
                    .app_recovery
                    .publish_app_cut(&state, &config.app_id)
                    .await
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
        if crate::layout::record(root, &id).is_file() {
            ids.push(id);
        }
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
    let catalog = catalog.iter().map(String::as_str).collect::<std::collections::HashSet<_>>();
    for entry in std::fs::read_dir(crate::layout::apps(root))? {
        let entry = entry?;
        let id = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
        if catalog.contains(id.as_str()) || !crate::layout::record(root, &id).is_file() {
            continue;
        }
        leftovers::set_aside_app(root, &id)?;
    }
    Ok(())
}

/// Enrolls every app of a staged volume while its installation database is
/// still a local file. The caller creates the installation head afterwards.
pub(crate) async fn enroll_staged_apps(
    startup: &Startup,
    installation: installation::Installation,
    target: &crate::app_recovery::StorageConfig,
) -> Result<AppState> {
    heap::limit_from_env()?;
    crate::app_recovery::storage::validate_admission(&startup.data_root, Some(target))?;
    // Enrollment sends no email. Creating the `mail-key` file here would change the saved configuration.
    let mail_key = "enrollment-sends-no-email";
    Ok(Box::pin(state_from_configuration(startup, installation, mail_key, Vec::new(), None, Some(target))).await?.0)
}

pub(crate) async fn convert_storage(startup: &Startup, installation: installation::Installation) -> Result<()> {
    use crate::app_recovery::{StorageConfig, auxiliary, storage};
    let root = &startup.data_root;
    let _lock = file_store::hold_while_stopped(root, "storage-convert")?;
    ensure!(!startup.execution_mode.is_test(), "Use the stopped installation's live configuration to convert storage.");
    ensure!(StorageConfig::from_env()?.is_none(), "Use the original DURABILITY settings to convert storage.");
    let legacy = crate::app_recovery::configuration()?
        .context("Set the original KONAE_DURABILITY settings before converting.")?;
    ensure!(!legacy.bootstrap, "Unset KONAE_DURABILITY_BOOTSTRAP before converting.");
    let target = StorageConfig { bootstrap: false, s3: legacy.s3.clone(), key: legacy.key.clone(), copy_objects: None };
    heap::limit_from_env()?;
    target.require_enforced_conditions().await?;
    if storage::begin_conversion(root, &target, &legacy.app_id).await? {
        return Ok(());
    }

    if target.repository(crate::app_recovery::Store::Installation)?.has_head().await? {
        return storage::finish_conversion(root, &crate::app_recovery::AppRecovery::default(), &target, &legacy.app_id)
            .await;
    }
    installation::database::migrate(root)?;
    installation::source_objects::capture_conversion_draft(root, &legacy.app_id, &target).await?;
    let mail_key = crate::operator::mail_key(root)?;
    let (state, _) =
        Box::pin(state_from_configuration(startup, installation, &mail_key, Vec::new(), None, Some(&target))).await?;
    installation::source_objects::bootstrap_configured(root, &target, Some(&legacy.app_id)).await?;
    installation::configuration::preserve(root, &target).await?;
    file_store::convert_files(root, state.files.store.as_ref(), &target.s3).await?;
    copies::convert_targets(&state, &target).await?;

    let mut target_state = state.clone();
    target_state.files = file_store::Files::open(root, state.files.limits, Some(target.s3.clone())).await?;
    for entry in std::fs::read_dir(crate::layout::apps(root))? {
        let entry = entry?;
        let id = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
        if !crate::layout::record(root, &id).is_file() {
            continue;
        }
        storage::begin_app_enrollment(root, &id)?;
        if id != legacy.app_id {
            let config = target.app_config(id.clone())?;
            let repository = config.repository()?;
            if repository.has_head().await? {
                recover_app(&target_state, &config, repository, HeadClaim::WhenFree).await?;
            } else {
                if !crate::layout::database(root, &id).is_file() {
                    crate::initialize_database(&crate::layout::database(root, &id))?;
                }
                bootstrap_app(&target_state, &config).await?;
            }
        }
        auxiliary::enroll_app(root, &state.app_recovery, &target, &id, HeadClaim::WhenFree).await?;
        storage::register_app(root, &id)?;
    }
    storage::prepare_conversion_seed(root)?;
    storage::finish_conversion(root, &state.app_recovery, &target, &legacy.app_id).await
}

pub async fn enroll_storage_app(state: &AppState, id: &str, claim: HeadClaim) -> Result<()> {
    let Some(config) = crate::app_recovery::StorageConfig::from_env()? else { return Ok(()) };
    if state.app_recovery.protects(id) {
        return state.app_recovery.allow_store_change(id, "finish app enrollment");
    }
    let database = crate::layout::database(&state.data_root, id);
    if !database.is_file() {
        crate::initialize_database(&database)?;
    }
    let repository = config.app_repository(&state.data_root, crate::app_recovery::Store::App(id))?;
    let earlier = repository.head_version().await?;
    crate::app_recovery::storage::begin_app_enrollment(&state.data_root, id)?;
    if let Err(failure) = seed_storage_app(state, id, claim, &config).await {
        // Without a head of its own the app did not start, so a later release can enroll it.
        if repository.head_version().await.is_ok_and(|current| current == earlier) {
            installation::app_catalog::clear_unconfirmed(state, id).await?;
            crate::deployments::publication::retire_without_cut(&state.data_root, id)?;
            crate::app_recovery::storage::cancel_app_enrollment(&state.data_root, id)?;
        }
        return Err(failure);
    }
    state.app_lifecycle.enrolled(id);
    Ok(())
}

async fn seed_storage_app(
    state: &AppState,
    id: &str,
    claim: HeadClaim,
    config: &crate::app_recovery::StorageConfig,
) -> Result<()> {
    let app = config.app_config(id.to_owned())?;
    bootstrap_app(state, &app).await?;
    let _installing = state.app_lifecycle.install_guard(id).await?;
    crate::app_recovery::auxiliary::enroll_app(&state.data_root, &state.app_recovery, config, id, claim).await?;
    crate::app_recovery::storage::register_app(&state.data_root, id)?;
    installation::app_catalog::recover(state, &[id.to_owned()]).await?;
    Ok(())
}

async fn prepare_catalogued_apps(state: &AppState) -> Result<Vec<String>> {
    let catalog = crate::app_recovery::storage::list_apps(&state.data_root)?;
    let pending = crate::app_recovery::storage::pending_app_enrollments(&state.data_root)?
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    let deleted = installation::app_catalog::deleted_apps(state).await?;
    for id in &catalog {
        if pending.contains(id) || deleted.contains(id) {
            state.app_recovery.mark_unavailable(id);
        } else {
            state.app_recovery.mark_dormant(id);
        }
    }
    // A staged route or schedule only becomes visible once verified against the app cut.
    for id in installation::app_catalog::pending_changes(state).await? {
        if let Err(error) = state.open_app(&id).await {
            eprintln!("App {id} could not reconcile its pending catalog change: {error:#}");
        }
    }
    Ok(catalog)
}

pub(crate) async fn open_storage_app(state: &AppState, id: &str, ordinary_reopen: bool) -> Result<()> {
    let storage = crate::app_recovery::StorageConfig::from_env()
        .and_then(|config| {
            config.context("The app is registered for installation storage, but storage configuration is missing.")
        })
        .map_err(crate::app_lifecycle::PermanentOpenFailure::new)?;
    let pending = crate::app_recovery::storage::app_enrollment(&state.data_root, id)?
        .with_context(|| format!("App {id} is not enrolled in installation storage."))?;
    let ordinary_reopen = ordinary_reopen && !pending;
    ensure!(!installation::app_catalog::is_deleted(state, id).await?, "App {id} has a deletion tombstone.");
    let config = storage.app_config(id.to_owned())?;
    let repository = storage.app_repository(&state.data_root, crate::app_recovery::Store::App(id))?;
    if state.app_recovery.database(id).is_some() {
        // A platform operation may have already recovered the app before the
        // first routed request acquires its lifecycle slot. Reuse its active
        // writer instead of installing a second one for the same database.
        state.app_recovery.verify_available(id).await?;
        installation::app_catalog::recover(state, &[id.to_owned()]).await?;
    } else {
        state.app_lifecycle.record_app_head_read();
        if pending && !repository.has_head().await? {
            ensure!(
                enrollment_source_matches(&state.data_root, id).await?,
                "App {id} is waiting for its S3 enrollment to finish. Its original database and published sources are needed."
            );
            installation::app_catalog::clear_unconfirmed(state, id).await?;
            seed_storage_app(state, id, HeadClaim::WhenFree, &storage).await?;
        } else {
            recover_storage_app(state, &config, repository, HeadClaim::ReadOnly, ordinary_reopen).await?;
            let _installing = state.app_lifecycle.install_guard(id).await?;
            if pending {
                crate::app_recovery::auxiliary::enroll_app(
                    &state.data_root,
                    &state.app_recovery,
                    &storage,
                    id,
                    HeadClaim::Startup,
                )
                .await?;
            } else {
                crate::app_recovery::auxiliary::open_app(
                    &state.data_root,
                    &state.app_recovery,
                    &storage,
                    id,
                    HeadClaim::ReadOnly,
                    ordinary_reopen,
                )
                .await?;
            }
            if !ordinary_reopen {
                crate::deployments::publication::retire_without_cut(&state.data_root, id)?;
            }
            if pending {
                crate::app_recovery::storage::register_app(&state.data_root, id)?;
            }
            installation::app_catalog::recover(state, &[id.to_owned()]).await?;
        }
    }
    ensure!(
        !installation::app_catalog::is_deleted(state, id).await?,
        "App {id} was marked for deletion while opening."
    );
    crate::calls::retire_recovered_outcomes(&state.data_root, id)?;
    state.app_recovery.verify_available(id).await?;
    state.pending_views.flush(&state.data_root, id);
    let deployment = crate::deployments::load_recovered_deployment(&state.data_root, &state.public_origin, id).await?;
    prepare_functions(state, &deployment).await?;
    let mut live = state.deployments.write().await;
    live.retain(|_, current| current.id != id);
    live.insert(deployment.hostname.clone(), deployment.clone());
    drop(live);
    if !ordinary_reopen {
        crate::files::reconcile_ftps_uploads(state, &deployment).await?;
    }
    Ok(())
}

async fn bootstrap_app(state: &AppState, config: &crate::app_recovery::config::Config) -> Result<()> {
    let database_path = crate::layout::database(&state.data_root, &config.app_id);
    ensure!(database_path.is_file(), "Bootstrap app {} has no local business database to seed.", config.app_id);
    let repository = match crate::app_recovery::StorageConfig::from_env()? {
        Some(storage) => {
            let repository =
                storage.app_repository(&state.data_root, crate::app_recovery::Store::App(&config.app_id))?;
            if storage.may_start_again() { repository.starting_again()? } else { repository }
        }
        None => config.repository()?,
    };
    let cut = crate::app_recovery::repository::prepare(
        &repository,
        &state.data_root,
        &config.app_id,
        state.files.store.as_ref(),
        None,
    )
    .await?;
    let staging = crate::temporary::TemporaryDirectory::create(&state.data_root, leftovers::APP_BOOTSTRAP_STAGING)?;
    let staging = &staging.0;
    let replayed_database = staging.join("database.sqlite");
    let seed_image = staging.join("seed.sqlite");
    let snapshot = konae_backup::SqliteSnapshot::pin(&database_path)?;
    snapshot.materialize(&seed_image, || Ok(()))?;
    if installation::app_catalog::enabled(state) {
        installation::app_catalog::prepare(state, &config.app_id, &cut).await?;
    }
    let recovery = repository.seed_recovery(&seed_image, cut, &replayed_database).await?;
    finish_recovery(state, config, repository, recovery, staging, RecoveryMode::Bootstrap).await
}

pub(crate) async fn recover_app(
    state: &AppState,
    config: &crate::app_recovery::config::Config,
    repository: konae_backup::database_log::Repository,
    claim: HeadClaim,
) -> Result<()> {
    recover_storage_app(state, config, repository, claim, false).await
}

async fn recover_storage_app(
    state: &AppState,
    config: &crate::app_recovery::config::Config,
    repository: konae_backup::database_log::Repository,
    claim: HeadClaim,
    ordinary_reopen: bool,
) -> Result<()> {
    state.app_lifecycle.record_recovery_open();
    let staging = crate::temporary::TemporaryDirectory::create(&state.data_root, leftovers::APP_STAGING)?;
    let staging = &staging.0;
    let replayed_database = staging.join("database.sqlite");
    let recovery = state.app_recovery.recover_database(&repository, &config.app_id, &replayed_database, claim).await?;
    let reference = recovery.app_cut_ref().context("Durable head has no app cut.")?;
    let manifest: serde_json::Value = serde_json::from_slice(
        recovery.app_cut_manifest().context("Durable head has no authenticated app-cut manifest.")?,
    )
    .context("Authenticated app-cut manifest is invalid JSON.")?;
    ensure!(
        manifest["metadata"]["appId"].as_str() == Some(config.app_id.as_str()),
        "Durable head names a different app."
    );
    ensure!(
        manifest["metadata"]["publishedRevision"].as_u64() == Some(reference.published_revision),
        "Durable head and app-cut revision differ."
    );
    ensure!(
        manifest["metadata"]["permissionsSha256"].as_str() == Some(reference.permissions_sha256.as_str()),
        "Durable head and app-cut permissions differ."
    );
    let mode = if claim == HeadClaim::ReadOnly
        && state.files.store.kind() == "s3"
        && (crate::layout::dist(&state.data_root, &config.app_id).is_dir()
            || manifest["metadata"]["publishedBuild"].is_object())
    {
        RecoveryMode::Installed { ordinary_reopen }
    } else {
        RecoveryMode::Restore
    };
    finish_recovery(state, config, repository, recovery, staging, mode).await
}

#[derive(Clone, Copy, PartialEq)]
enum RecoveryMode {
    Bootstrap,
    Restore,
    Installed { ordinary_reopen: bool },
}

struct VerifiedFolder {
    package: AppCutPackage,
    guard: crate::app_lifecycle::InstallGuard,
}

async fn try_reopen(state: &AppState, app: &str, mut recovery: Recovery) -> Result<(Recovery, Option<VerifiedFolder>)> {
    let guard = state.app_lifecycle.install_guard(app).await?;
    let root = state.data_root.clone();
    let app = app.to_owned();
    tokio::task::spawn_blocking(move || {
        let local = recovery.reuse_app_cut(|package, database| {
            crate::app_recovery::repository::validate_reopened(&root, &app, package, database).is_ok()
        })?;
        Ok((recovery, local.map(|package| VerifiedFolder { package, guard })))
    })
    .await?
}

async fn finish_recovery(
    state: &AppState,
    config: &crate::app_recovery::config::Config,
    repository: konae_backup::database_log::Repository,
    mut recovery: Recovery,
    staging: &Path,
    mode: RecoveryMode,
) -> Result<()> {
    if crate::app_recovery::StorageConfig::from_env()?.is_none()
        && !state.data_root.join(crate::app_recovery::storage::CONVERSION).exists()
    {
        crate::app_recovery::enroll(&state.data_root, &config.app_id)?;
    }
    let remote_files = matches!(mode, RecoveryMode::Installed { .. });
    let ordinary_reopen = matches!(mode, RecoveryMode::Installed { ordinary_reopen: true });
    // A pending auxiliary database still needs its authenticated seed from the cut.
    let can_keep_folder =
        remote_files && crate::app_recovery::auxiliary::all_confirmed(&state.data_root, &config.app_id)?;
    let local = if can_keep_folder {
        let (returned, local) = try_reopen(state, &config.app_id, recovery).await?;
        recovery = returned;
        local
    } else {
        None
    };
    let (materialized, package, validated) = if let Some(VerifiedFolder { package, guard }) = local {
        (state.data_root.clone(), package, Some(guard))
    } else {
        let target = staging.join("materialized");
        let package = if remote_files {
            crate::app_recovery::repository::materialize_publication(
                &mut recovery,
                &state.data_root,
                &target,
                &config.app_id,
            )
            .await?
        } else {
            crate::app_recovery::repository::materialize_validated_cut(&mut recovery, &target, &config.app_id).await?
        };
        (target, package, None)
    };
    let publication = match crate::app_recovery::StorageConfig::from_env()? {
        Some(storage) if mode != RecoveryMode::Bootstrap => {
            crate::deployments::publication::RecoveredPublication::read(
                &state.data_root,
                &materialized,
                &config.app_id,
                &storage,
                package.metadata["sourcesDigest"].as_str().context("Confirmed app cut has no sources digest.")?,
            )
            .await?
        }
        _ => None,
    };
    if !ordinary_reopen && validated.is_none() {
        crate::app_recovery::repository::invalidate_ftps_tickets(&crate::layout::secrets(
            &materialized,
            &config.app_id,
        ))?;
    }
    // Waking an unchanged app must not upload every private file again.
    if !remote_files && state.files.store.kind() == "s3" {
        let replayed_database = recovery.destination().to_owned();
        crate::app_recovery::repository::publish_file_blobs(
            &repository,
            &materialized,
            &config.app_id,
            &replayed_database,
            &package,
            state.files.store.as_ref(),
            Some(&mut recovery),
        )
        .await?;
    }

    let app_folder = crate::layout::folder(&state.data_root, &config.app_id);
    let (_installing, keep_folder) = match validated {
        Some(guard) => (guard, true),
        None => {
            let guard = state.app_lifecycle.install_guard(&config.app_id).await?;
            let matches = can_keep_folder
                && crate::app_recovery::repository::matches_reopened_cut(&state.data_root, &config.app_id, &package)
                    .unwrap_or(false);
            (guard, matches)
        }
    };
    if keep_folder {
        // The confirmed folder and build are unchanged. Keep both in place
        // instead of accumulating a second full app in quarantine per wake.
        let path = crate::layout::database(&state.data_root, &config.app_id);
        let clean = ordinary_reopen || state.app_recovery.resumed_database(&recovery);
        let previous = if clean || crate::app_recovery::storage::same_image(&path, recovery.destination()) {
            staging
        } else {
            &state.data_root
        };
        crate::app_recovery::storage::quarantine_database(previous, leftovers::APP_QUARANTINE, &path)?;
        recovery.relocate_database(&path)?;
        recovery.mark_app_cut_ready().await?;
        let database = konae_backup::database_log::Database::open_recovered(recovery).await?;
        state.app_recovery.install(&state.data_root, config.app_id.clone(), repository, database)?;
        if let Some(publication) = publication {
            publication.complete(state)?;
        }
        return Ok(());
    }
    let quarantine = state.data_root.join(leftovers::APP_QUARANTINE);
    std::fs::create_dir_all(&quarantine)?;
    let previous_app = quarantine.join(format!("{}-{}", config.app_id, uuid::Uuid::new_v4()));
    let moved_previous = if app_folder.exists() {
        ensure!(app_folder.is_dir(), "Installed app path is not a directory.");
        std::fs::rename(&app_folder, &previous_app)?;
        true
    } else {
        false
    };
    let install = async {
        crate::app_recovery::repository::install(&crate::layout::folder(&materialized, &config.app_id), &app_folder)?;
        crate::import::restore_backup_records(&state.data_root, &config.app_id)?;
        if moved_previous {
            crate::deployments::retain_recovered_build(&previous_app, &app_folder, &config.app_id).await?;
        }
        if remote_files && !app_folder.join("dist").exists() && package.metadata["publishedBuild"].is_object() {
            crate::app_recovery::build::restore(
                &repository,
                &state.data_root,
                &config.app_id,
                &package.metadata["publishedBuild"],
            )
            .await?;
        }
        let database_path = crate::layout::database(&state.data_root, &config.app_id);
        recovery.relocate_database(&database_path)?;
        recovery.mark_app_cut_ready().await?;
        let database = konae_backup::database_log::Database::open_recovered(recovery).await?;
        state.app_recovery.install(&state.data_root, config.app_id.clone(), repository, database)?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(failure) = install {
        let _ = std::fs::remove_dir_all(&app_folder);
        if moved_previous && let Err(rollback) = std::fs::rename(&previous_app, &app_folder) {
            return Err(failure).context(format!(
                    "Recovered app could not be installed, and the previous app remains in quarantine at {} because rollback failed: {rollback}",
                    previous_app.display(),
                ));
        }
        return Err(failure);
    }
    crate::routing::reload_addresses(state);
    if let Some(publication) = publication {
        publication.complete(state)?;
    }
    Ok(())
}

#[cfg(unix)]
fn inherited_listener(fd: i32, address: std::net::SocketAddr) -> Result<tokio::net::TcpListener> {
    use std::os::fd::FromRawFd;
    ensure!(fd >= 3, "KONAE_LISTEN_FD must name an inherited TCP listener.");
    #[cfg(target_os = "linux")]
    {
        let mut accepting: libc::c_int = 0;
        let mut len = std::mem::size_of_val(&accepting) as libc::socklen_t;
        // SAFETY: getsockopt receives a writable integer and its exact length.
        let status = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ACCEPTCONN,
                (&mut accepting as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        ensure!(status == 0 && accepting != 0, "KONAE_LISTEN_FD does not name a listening socket.");
    }
    // SAFETY: duplicate the listener so Rust owns only the new descriptor.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if copy < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let listener = unsafe { std::net::TcpListener::from_raw_fd(copy) };
    ensure!(listener.local_addr()? == address, "Inherited socket does not match KONAE_BIND and KONAE_KERNEL_PORT.");
    #[cfg(not(target_os = "linux"))]
    // SAFETY: Darwin lacks SO_ACCEPTCONN. listen is idempotent on a TCP listener.
    if unsafe { libc::listen(copy, libc::SOMAXCONN) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: only change the inheritance flag on this process's descriptor.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    listener.set_nonblocking(true)?;
    Ok(tokio::net::TcpListener::from_std(listener)?)
}

/// Opening the storage takes it from another server, so a start that cannot listen stops before that.
async fn check_port(startup: &Startup) -> Result<()> {
    if std::env::var_os("KONAE_LISTEN_FD").is_none() {
        bind(startup).await?;
    }
    Ok(())
}

pub async fn bind(startup: &Startup) -> Result<tokio::net::TcpListener> {
    let (host, port) = (startup.bind.as_str(), startup.port);
    #[cfg(unix)]
    if let Some(fd) = std::env::var_os("KONAE_LISTEN_FD") {
        let fd = fd.to_string_lossy().parse().context("Invalid KONAE_LISTEN_FD.")?;
        let ip = host.parse().context("An inherited socket requires a numeric KONAE_BIND.")?;
        return inherited_listener(fd, std::net::SocketAddr::new(ip, port));
    }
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
        let startup = Startup {
            port,
            bind: "127.0.0.1".into(),
            hosts: hosts::resolve(|_| None).unwrap(),
            data_root: PathBuf::new(),
            execution_mode: execution::ExecutionMode::Live,
        };
        let message = bind(&startup).await.unwrap_err().to_string();
        assert!(message.contains(&format!("Port {port} on 127.0.0.1 is already in use")), "{message}");
        assert!(message.contains("KONAE_KERNEL_PORT") && message.contains("--port"), "{message}");
    }

    #[tokio::test]
    async fn a_start_on_a_taken_port_stops_before_it_opens_the_storage() {
        let held = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = std::env::temp_dir().join(format!("konae-taken-port-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let startup = Startup {
            port: held.local_addr().unwrap().port(),
            bind: "127.0.0.1".into(),
            hosts: hosts::resolve(|_| None).unwrap(),
            data_root: root.clone(),
            execution_mode: execution::ExecutionMode::Live,
        };
        let lock = file_store::hold_kernel_lock(&root).unwrap();
        let started = start_locked(&startup, lock, installation::Installation::kernel(), "key", Vec::new(), None).await;
        assert!(started.err().unwrap().to_string().contains("is already in use"));
        assert!(!crate::layout::apps(&root).exists() && !root.join("konae.sqlite").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn another_bind_failure_keeps_the_system_text_and_the_address() {
        let startup = Startup {
            port: 0,
            bind: "256.0.0.1".into(),
            hosts: hosts::resolve(|_| None).unwrap(),
            data_root: PathBuf::new(),
            execution_mode: execution::ExecutionMode::Live,
        };
        let message = bind(&startup).await.unwrap_err().to_string();
        assert!(message.starts_with("Could not listen on 256.0.0.1:0: "), "{message}");
    }

    #[test]
    fn idle_timeout_accepts_a_short_window_or_an_explicit_opt_out() {
        assert_eq!(super::idle_timeout("60").unwrap().unwrap().as_secs(), 60);
        assert!(super::idle_timeout("0").unwrap().is_none());
        assert!(super::idle_timeout("-1").is_err());
    }

    #[tokio::test]
    async fn large_catalogs_resolve_routes_without_opening_sleeping_apps() -> anyhow::Result<()> {
        for count in [1, 100, 1_000, 10_000] {
            let root = std::env::temp_dir().join(format!("konae-catalog-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root)?;
            let state = AppState::for_test(&root);
            crate::installation::app_catalog::tombstone(&state, "previously-deleted").await?;
            let mut db = rusqlite::Connection::open(root.join("konae.sqlite"))?;
            let tx = db.transaction()?;
            tx.execute_batch(
                "CREATE TABLE installation_storage_apps(app_id TEXT PRIMARY KEY NOT NULL);
                 CREATE TABLE installation_storage_pending_apps(app_id TEXT PRIMARY KEY NOT NULL);",
            )?;
            tx.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
                 INSERT INTO installation_storage_apps SELECT printf('idle_%05d', i) FROM n",
                [count],
            )?;
            tx.execute_batch(
                "INSERT INTO installation_app_catalog(app_id, hostname, publication_revision, publication_cut)
                 SELECT app_id, replace(app_id,'_','-') || '.test', 1, 'fixture' FROM installation_storage_apps;
                 INSERT INTO installation_app_routes(kind,address,app_id,pending,serves)
                 SELECT 'host', hostname, app_id, 0, 1 FROM installation_app_catalog WHERE deleted_at_ms IS NULL;",
            )?;
            tx.commit()?;
            drop(db);
            let start = std::time::Instant::now();
            let catalog = prepare_catalogued_apps(&state).await?;
            let prepared = start.elapsed();
            assert_eq!(catalog.len(), count as usize);
            assert!(catalog.iter().all(|id| state.app_recovery.dormant(id)));
            assert!(crate::installation::app_catalog::timed_apps(&state, crate::now_ms()).await?.is_empty());
            for index in [1, count] {
                let host = format!("idle-{index:05}.test");
                let route = crate::installation::app_catalog::route(&state, "host", &host).await?;
                assert_eq!(route, Some(format!("idle_{index:05}")));
            }
            assert_eq!(state.app_lifecycle.startup_observation(), (0, 0));
            println!("catalog rows={count} preparation_us={} opens=0 head_reads=0", prepared.as_micros());
            drop(state);
            std::fs::remove_dir_all(&root)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn catalog_preparation_leaves_populated_apps_dormant_without_head_reads() {
        let root = std::env::temp_dir().join(format!("konae-idle-startup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let installation = rusqlite::Connection::open(root.join("konae.sqlite")).unwrap();
        installation.execute_batch(
            "CREATE TABLE installation_storage_apps(app_id TEXT PRIMARY KEY NOT NULL);
             CREATE TABLE installation_storage_pending_apps(app_id TEXT PRIMARY KEY NOT NULL);
             CREATE TABLE installation_app_catalog(
                app_id TEXT PRIMARY KEY NOT NULL, publication_revision INTEGER, publication_cut TEXT,
                schedules TEXT, hostname TEXT, next_schedule_ms INTEGER, next_cron_ms INTEGER,
                pending_cut TEXT, deleted_at_ms INTEGER);
             INSERT INTO installation_storage_apps VALUES('fixture-idle-a'),('fixture-idle-b');
             INSERT INTO installation_storage_pending_apps VALUES('fixture-pending');
             INSERT INTO installation_app_catalog(app_id,hostname) VALUES('fixture-idle-a','a.test'),('fixture-idle-b','b.test');"
        ).unwrap();
        drop(installation);

        let state = AppState::for_test(&root);
        let catalog = prepare_catalogued_apps(&state).await.unwrap();
        assert_eq!(catalog.len(), 3);
        assert!(crate::installation::app_catalog::timed_apps(&state, crate::now_ms()).await.unwrap().is_empty());
        assert!(catalog.iter().all(|app| state.app_recovery.protects(app)));
        assert_eq!(state.app_lifecycle.startup_observation(), (0, 0));
        state.app_recovery.mark_dormant(crate::app_recovery::storage::INSTALLATION_ID);
        let service = crate::stack(state.clone(), axum::Router::new());
        let request = axum::http::Request::get("/")
            .header(axum::http::header::HOST, "a.test")
            .body(axum::body::Body::empty())
            .unwrap();
        let failure = crate::routing::deployment_for_request(&state, request.headers(), "/").await.err().unwrap();
        assert!(format!("{failure:#}").contains("installation_app_routes"), "{failure:#}");
        let response = tower::ServiceExt::oneshot(service, request).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod function_tests {
    use super::*;
    use crate::functions::tests::{publish, release};
    use std::{
        fs,
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    struct Server(Child);

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[tokio::test]
    #[ignore = "requires the Konae binary, preparer and a real function worker"]
    async fn startup_refuses_one_apps_functions_and_keeps_serving_without_its_cache_entry() {
        let runner = std::env::var_os("KONAE_TEST_FUNCTION_WORKER").unwrap();
        let helper = std::env::var_os("KONAE_TEST_FUNCTION_PREPARER")
            .or_else(|| std::env::var_os("KONAE_FUNCTIONS_PREPARER"))
            .unwrap();
        let konae = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("konae");
        let root = std::env::temp_dir().join(format!("konae-function-startup-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let cache = root.join("wasm-cache");
        fs::create_dir(&cache).unwrap();
        let state = AppState::for_test(&root);
        let bad = publish(
            &state,
            &release("bad", "Math.random(); export function handle() { return new Response('unexpected'); }"),
        )
        .await;
        let good =
            publish(&state, &release("good", "export function handle() { return new Response('ready'); }")).await;

        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let origin = format!("http://127.0.0.1:{port}");
        let log = root.join("stderr");
        let wasm = std::env::var("KONAE_FUNCTIONS_RUNNER_KIND").as_deref() != Ok("deno");
        let mut command = Command::new(&konae);
        command
            .env_clear()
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
        if wasm {
            let _serving = file_store::hold_kernel_lock(&root).unwrap();
            let warmed = Command::new(&konae)
                .arg("prepare-functions")
                .env_clear()
                .envs(command.get_envs().filter_map(|(name, value)| Some((name, value?))))
                .output()
                .unwrap();
            let refusal = String::from_utf8_lossy(&warmed.stderr);
            assert!(!warmed.status.success());
            assert!(refusal.contains("cannot serve functions for: bad"), "{refusal}");
            assert_eq!(String::from_utf8_lossy(&warmed.stdout), "Prepared functions for apps/good.\n");
            assert!(
                fs::read_dir(&cache).unwrap().any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".alias-"))
            );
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
            let alias = fs::read_dir(&cache)
                .unwrap()
                .map(|entry| entry.unwrap())
                .find(|entry| entry.file_name().to_string_lossy().starts_with(".alias-"))
                .unwrap()
                .path();
            fs::remove_file(&alias).unwrap();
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
