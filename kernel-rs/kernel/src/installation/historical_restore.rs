use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use konae_backup::{
    SqliteSnapshot,
    database_log::{Database, HeadClaim, PreparedAppCut},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::database;
use crate::{
    AppState,
    app_recovery::{
        AppRecovery, StorageConfig,
        auxiliary::{self, Kind},
    },
    layout,
};

const TABLE: &str = "installation_historical_restore";
const KINDS: [Kind; 3] = [Kind::Identity, Kind::Usage, Kind::Secrets];

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    version: u8,
    operation: String,
    package: PreparedAppCut,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u8,
    operation: String,
    stores: Vec<Target>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    identity: String,
    app: String,
    image: String,
    cut: Option<PreparedAppCut>,
}

fn install(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_historical_restore (
        id INTEGER PRIMARY KEY CHECK(id=1), pending TEXT NOT NULL, phase TEXT NOT NULL)",
    )?;
    Ok(())
}

struct ConfirmedRestore(Pending);

impl ConfirmedRestore {
    fn register(root: &Path, pending: Pending) -> Result<Self> {
        phase(root, &pending, "prepared")?;
        Ok(Self(pending))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InterruptAfter {
    Store(usize),
    InstallationReplacement,
}

fn read_pending(root: &Path) -> Result<Option<ConfirmedRestore>> {
    let db = database::open(root)?;
    let pending = if crate::table_exists(&db, TABLE)? {
        db.query_row(
            "SELECT pending FROM installation_historical_restore WHERE id=1",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|value| serde_json::from_str::<Pending>(&value))
        .transpose()?
    } else {
        None
    };
    db.verify_read()?;
    if let Some(pending) = &pending {
        ensure!(
            pending.version == 1 && uuid::Uuid::parse_str(&pending.operation).is_ok(),
            "Historical restore control is invalid. Keep the installation stopped and inspect konae.sqlite."
        );
    }
    Ok(pending.map(ConfirmedRestore))
}

fn write_pending(db: &Connection, pending: &Pending, phase: &str) -> Result<()> {
    install(db)?;
    db.execute(
        "INSERT INTO installation_historical_restore(id,pending,phase) VALUES(1,?1,?2)
        ON CONFLICT(id) DO UPDATE SET pending=excluded.pending,phase=excluded.phase",
        params![serde_json::to_string(pending)?, phase],
    )?;
    Ok(())
}

fn phase(root: &Path, pending: &Pending, name: &str) -> Result<()> {
    let db = database::open(root)?;
    write_pending(&db, pending, name)?;
    db.verify_read()
}

pub async fn publish(state: AppState, staged_root: &Path) -> Result<()> {
    let config =
        StorageConfig::from_env()?.context("Historical S3 restore needs installation storage.")?;
    publish_configured(&state, staged_root, &config, test_stop_after()).await
}

async fn publish_configured(
    state: &AppState,
    staged_root: &Path,
    config: &StorageConfig,
    stop_after: Option<InterruptAfter>,
) -> Result<()> {
    require_writer(&state.data_root, &state.app_recovery).await?;
    ensure!(
        !config.bootstrap,
        "Unset KONAE_STORAGE_BOOTSTRAP before restoring a historical copy."
    );
    ensure!(
        read_pending(&state.data_root)?.is_none(),
        "A historical restore is pending. Start the Kernel to finish that operation before selecting another copy."
    );
    let staging = RestoreStaging::check(&state.data_root, staged_root)?;
    let plan = staging.prepare(config).await?;
    let operation = plan.operation.clone();
    let fingerprint = crate::digest(serde_json::to_vec(&plan)?.as_slice());
    let repository = config.repository("installation")?;
    let package = repository
        .prepare_app_cut(
            &staging.0,
            json!({
                "publishedRevision": 0, "permissionsSha256": fingerprint,
                "historicalRestore": plan,
            }),
            0,
            &fingerprint,
        )
        .await?;
    let pending = Pending {
        version: 1,
        operation,
        package,
    };

    let confirmed = ConfirmedRestore::register(&state.data_root, pending)?;
    apply(
        &state.data_root,
        &state.app_recovery,
        config,
        &confirmed,
        stop_after,
    )
    .await
}

struct RestoreStaging(PathBuf);

impl RestoreStaging {
    fn check(root: &Path, staged_root: &Path) -> Result<Self> {
        ensure!(
            crate::recovery::hold(staged_root).is_none(),
            "The historical copy still needs its revocation record. No S3 heads were replaced."
        );
        let staged_root = staged_root.canonicalize()?;
        ensure!(
            !root.canonicalize()?.starts_with(&staged_root),
            "Historical restore needs a separate verified staging directory."
        );
        Ok(Self(staged_root))
    }

    async fn prepare(&self, config: &StorageConfig) -> Result<Plan> {
        let staged_root = &self.0;
        database::migrate(staged_root)?;
        ensure!(
            database::path(staged_root).is_file(),
            "The historical copy has no installation database."
        );
        ensure!(
            read_pending(staged_root)?.is_none(),
            "The historical copy contains an unfinished restore. Resolve that operation before using this copy."
        );
        super::source_objects::preserve_historical(staged_root).await?;
        super::configuration::preserve_historical(staged_root, config).await?;

        let operation = uuid::Uuid::new_v4().to_string();
        let stores = prepare_targets(staged_root, config).await?;
        rebuild_catalog(staged_root, &stores)?;
        remove_regenerable_files(staged_root, &stores)?;
        close_image(&database::path(staged_root))?;
        for target in &stores {
            close_image(&staged_root.join(&target.image))?;
        }
        let legacy_calls = staged_root.join(crate::calls::CALLS_DATABASE);
        if legacy_calls.is_file() {
            close_image(&legacy_calls)?;
        }
        let plan = Plan {
            version: 1,
            operation,
            stores,
        };
        validate_plan(&plan)?;
        Ok(plan)
    }
}

pub async fn resume(root: &Path, stores: &AppRecovery, config: &StorageConfig) -> Result<bool> {
    require_writer(root, stores).await?;
    let Some(confirmed) = read_pending(root)? else {
        return Ok(false);
    };
    apply(root, stores, config, &confirmed, test_stop_after()).await.with_context(|| format!(
        "Historical restore {} remains pending. Keep the installation stopped, restore S3 access and start again to resume the same target.", confirmed.0.operation))?;
    Ok(true)
}

async fn require_writer(root: &Path, stores: &AppRecovery) -> Result<()> {
    ensure!(
        stores.database("installation").is_some()
            && crate::app_recovery::protects_path(&database::path(root)),
        "Historical restore requires the recovered installation writer before it can record an operation."
    );
    stores.verify_available("installation").await
}

async fn prepare_targets(root: &Path, config: &StorageConfig) -> Result<Vec<Target>> {
    let mut apps = Vec::new();
    if layout::apps(root).is_dir() {
        for entry in fs::read_dir(layout::apps(root))? {
            let entry = entry?;
            let id = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Invalid historical app ID."))?;
            ensure!(
                entry.file_type()?.is_dir() && crate::runtime::valid_app_id(&id),
                "Invalid historical app folder."
            );
            if layout::record(root, &id).is_file() {
                apps.push(id);
            }
        }
    }
    apps.sort();
    let files = crate::file_store::LocalFolder::new(root);
    let mut targets = Vec::new();
    for app in apps {
        let repository = config.repository(&app)?;
        ensure!(
            repository.has_head().await?,
            "Historical app {app} has no existing S3 head. Refusing to seed a missing store."
        );
        for kind in KINDS {
            let identity = auxiliary::identity(&app, kind)?;
            ensure!(
                config.repository(&identity)?.has_head().await?,
                "Historical app {app} has no existing {} S3 head. Refusing to seed a missing store.",
                kind.name()
            );
            let path = auxiliary::path(root, &app, kind)?;
            if !path.try_exists()? {
                fs::create_dir_all(path.parent().context("Auxiliary path has no parent.")?)?;
                match kind {
                    Kind::Identity => {
                        crate::auth::AuthService::open(path.clone())?;
                    }
                    _ => {
                        Connection::open(&path)?.execute_batch("VACUUM")?;
                    }
                }
            }
        }
        let cut =
            crate::app_recovery::repository::prepare(&repository, root, &app, &files, None).await?;
        targets.push(Target {
            identity: app.clone(),
            app: app.clone(),
            image: relative(root, &layout::database(root, &app))?,
            cut: Some(cut),
        });
        for kind in KINDS {
            targets.push(Target {
                identity: auxiliary::identity(&app, kind)?,
                app: app.clone(),
                image: relative(root, &auxiliary::path(root, &app, kind)?)?,
                cut: None,
            });
        }
    }
    Ok(targets)
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .to_str()
        .context("Historical image path must be UTF-8.")?
        .to_owned())
}

fn validate_plan(plan: &Plan) -> Result<()> {
    ensure!(
        plan.version == 1 && uuid::Uuid::parse_str(&plan.operation).is_ok(),
        "Invalid historical restore plan."
    );
    let mut identities = HashSet::new();
    for target in &plan.stores {
        ensure!(
            crate::runtime::valid_app_id(&target.app)
                && target.identity != "installation"
                && identities.insert(target.identity.clone()),
            "Historical restore has an invalid or repeated store."
        );
        if target.cut.is_some() {
            ensure!(
                target.identity == target.app
                    && target.image == format!("apps/{}/data/database.sqlite", target.app),
                "Historical app image belongs to a different store."
            );
        } else {
            let kind = KINDS
                .into_iter()
                .find(|kind| {
                    auxiliary::identity(&target.app, *kind).ok().as_deref()
                        == Some(&target.identity)
                })
                .context("Historical auxiliary identity is invalid.")?;
            ensure!(
                target.image == format!("apps/{}/data/{}.sqlite", target.app, kind.name()),
                "Historical auxiliary image belongs to a different store."
            );
        }
    }
    for target in plan.stores.iter().filter(|target| target.cut.is_some()) {
        for kind in KINDS {
            ensure!(
                identities.contains(&auxiliary::identity(&target.app, kind)?),
                "Historical app is missing an auxiliary target."
            );
        }
    }
    for target in &plan.stores {
        ensure!(
            identities.contains(&target.app),
            "Historical auxiliary store has no main app target."
        );
    }
    Ok(())
}

fn rebuild_catalog(root: &Path, targets: &[Target]) -> Result<()> {
    let mut db = database::open(root)?;
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS installation_storage_apps(app_id TEXT PRIMARY KEY NOT NULL);
        CREATE TABLE IF NOT EXISTS installation_storage_pending_apps(app_id TEXT PRIMARY KEY NOT NULL);
        CREATE TABLE IF NOT EXISTS installation_storage_auxiliary(app_id TEXT NOT NULL, kind TEXT NOT NULL,
            state TEXT NOT NULL, PRIMARY KEY(app_id,kind));
        DELETE FROM installation_storage_apps; DELETE FROM installation_storage_pending_apps;
        DELETE FROM installation_storage_auxiliary;")?;
    for target in targets.iter().filter(|target| target.cut.is_some()) {
        tx.execute(
            "INSERT INTO installation_storage_apps(app_id) VALUES(?1)",
            [&target.app],
        )?;
        for kind in KINDS {
            tx.execute("INSERT INTO installation_storage_auxiliary(app_id,kind,state) VALUES(?1,?2,'confirmed')",
                params![target.app, kind.name()])?;
        }
    }
    tx.commit()?;
    db.verify_read()
}

fn remove_regenerable_files(root: &Path, targets: &[Target]) -> Result<()> {
    for target in targets.iter().filter(|target| target.cut.is_some()) {
        for path in [
            layout::dist(root, &target.app),
            layout::server(root, &target.app),
        ] {
            if path.try_exists()? {
                fs::remove_dir_all(path)?;
            }
        }
    }
    for name in database::LEGACY {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = root.join(format!("{name}{suffix}"));
            if path.try_exists()? {
                fs::remove_file(path)?;
            }
        }
    }
    Ok(())
}

fn close_image(path: &Path) -> Result<()> {
    let image = path.with_extension(format!("closed-{}", uuid::Uuid::new_v4()));
    SqliteSnapshot::pin(path)?.materialize(&image, || Ok(()))?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let sidecar = PathBuf::from(sidecar);
        if sidecar.try_exists()? {
            fs::remove_file(sidecar)?;
        }
    }
    fs::rename(image, path)?;
    Ok(())
}

async fn apply(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    confirmed: &ConfirmedRestore,
    stop_after: Option<InterruptAfter>,
) -> Result<()> {
    let pending = &confirmed.0;
    let scratch = root.join(format!(".historical-work-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&scratch)?;
    let _cleanup = Scratch(scratch.clone());
    let staged = scratch.join("target");
    let package = config
        .repository("installation")?
        .materialize_prepared(&pending.package, &staged)
        .await?;
    let plan: Plan = serde_json::from_value(package.metadata["historicalRestore"].clone())?;
    validate_plan(&plan)?;
    ensure!(
        plan.operation == pending.operation,
        "Historical restore package belongs to another operation."
    );
    super::configuration::verify_saved(&staged, config)
        .await
        .context("The historical installation configuration could not be verified.")?;
    let mut writers = Vec::new();
    for (index, target) in plan.stores.iter().enumerate() {
        phase(root, pending, &format!("replacing {}", target.identity))?;
        writers.push(
            replace_store(stores, config, target, &staged, &scratch)
                .await
                .with_context(|| {
                    format!(
                        "Historical restore {} stopped at store {}. Start again to resume.",
                        pending.operation, target.identity
                    )
                })?,
        );
        ensure!(
            stop_after != Some(InterruptAfter::Store(index + 1)),
            "Injected historical restore interruption after store {}.",
            index + 1
        );
    }
    replace_installation_with_control(root, stores, &staged, confirmed).await?;
    ensure!(
        stop_after != Some(InterruptAfter::InstallationReplacement)
            && stop_after != Some(InterruptAfter::Store(plan.stores.len() + 1)),
        "Injected historical restore interruption after installation replacement."
    );
    {
        let db = database::open(root)?;
        let removed = db.execute(
            "DELETE FROM installation_historical_restore WHERE id=1 AND pending=?1",
            [serde_json::to_string(pending)?],
        )?;
        ensure!(
            removed == 1,
            "Historical restore control changed before completion."
        );
        db.verify_read()?;
    }
    drop(writers);
    Ok(())
}

async fn replace_installation_with_control(
    root: &Path,
    stores: &AppRecovery,
    staged: &Path,
    confirmed: &ConfirmedRestore,
) -> Result<()> {
    let pending = &confirmed.0;
    phase(root, pending, "replacing installation")?;
    let image = database::path(staged);
    {
        let db = Connection::open_with_flags(&image, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        write_pending(&db, pending, "installation replaced")?;
    }
    let installation = stores
        .database("installation")
        .context("Installation recovery writer is missing.")?;
    installation.replace_image(image).await?;
    installation.verify_reader().await
}

async fn replace_store(
    stores: &AppRecovery,
    config: &StorageConfig,
    target: &Target,
    staged: &Path,
    scratch: &Path,
) -> Result<Database> {
    let database = if let Some(database) = stores.database(&target.identity) {
        database
    } else {
        let repository = config.repository(&target.identity)?;
        let directory = scratch.join(&target.identity);
        fs::create_dir(&directory)?;
        let mut recovery = repository
            .begin_recovery(&directory.join("current.sqlite"), HeadClaim::WhenFree)
            .await?;
        ensure!(
            recovery.app_cut_ref().is_some() == target.cut.is_some(),
            "Historical target does not match the existing S3 store kind."
        );
        if recovery.app_cut_ref().is_some() {
            let current = directory.join("current-cut");
            let package = recovery.materialize_app_cut(&current).await?;
            crate::app_recovery::repository::validate_restored(
                &current,
                &target.app,
                &package,
                recovery.destination(),
            )?;
            recovery.mark_app_cut_ready().await?;
        }
        Database::open_recovered(recovery).await?
    };
    ensure!(
        database.app_cut_ref().await?.is_some() == target.cut.is_some(),
        "Historical target does not match the existing S3 store kind."
    );
    let image = staged.join(&target.image);
    match target.cut.clone() {
        Some(cut) => database.replace_with_app_cut(image, cut).await?,
        None => database.replace_image(image).await?,
    }
    database.verify_reader().await?;
    Ok(database)
}

fn test_stop_after() -> Option<InterruptAfter> {
    #[cfg(any(test, feature = "testing"))]
    return std::env::var("KONAE_TEST_HISTORICAL_RESTORE_STOP_AFTER_STORE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map(InterruptAfter::Store);
    #[cfg(not(any(test, feature = "testing")))]
    None
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, time::Duration};

    async fn seed_historical_app(root: &Path) -> Result<()> {
        let id = "historical_app";
        let schema = "CREATE TABLE IF NOT EXISTS fixture(value TEXT);";
        let source = json!({"id": id, "name": "Historical", "slug": id,
            "manifest": {"version": 1, "routing": "spa"},
            "files": {"index.html": "historical page", "schema.sql": schema,
                "public/readme.sqlite": "an opaque source file"}, "directories": [], "updatedAt": 1});
        let settings = crate::Settings::new(id, "Historical", id, &source["manifest"]);
        settings.write(root).await?;
        crate::sources::write(root, id, &source).await?;
        let mut deployment = settings.deployment(
            crate::Installed {
                hostname: format!("{id}.localhost"),
                created_at: 1,
                released_at: Some(2),
                source_digest: Some(
                    crate::sources::digest_folder(&layout::sources(root, id)).await?,
                ),
                actions: "{\"version\":1,\"actions\":{}}".into(),
                artifact_version: "v1".into(),
                released: None,
            },
            "http://localhost",
        );
        deployment.released_schema = schema.into();
        crate::write_record_for_test(root, &deployment);
        fs::create_dir_all(layout::files(root, id))?;
        fs::write(layout::files(root, id).join("index.json"), b"[]")?;
        for path in [
            database::path(root),
            layout::database(root, id),
            layout::identity(root, id),
            layout::usage(root, id),
            layout::secrets(root, id),
        ] {
            if path == layout::identity(root, id) {
                crate::auth::AuthService::open(&path)?;
            }
            Connection::open(path)?.execute_batch(&format!(
                "{schema} INSERT INTO fixture VALUES('historical');"
            ))?;
        }
        Ok(())
    }

    async fn recover_installation(root: &Path, config: &StorageConfig) -> Result<AppRecovery> {
        fs::create_dir_all(root)?;
        let repository = config.repository("installation")?;
        let recovered = repository.begin_recovery(&database::path(root), HeadClaim::WhenFree).await?;
        let writer = Database::open_recovered(recovered).await?;
        let stores = AppRecovery::default();
        stores.install_database(
            "installation".into(),
            database::path(root),
            repository,
            writer,
        )?;
        Ok(stores)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3 from with-minio-tmpfs.py"]
    async fn interrupted_restore_survives_disk_loss_and_replaces_latest_heads() -> Result<()> {
        ensure!(
            StorageConfig::from_env()?.is_none(),
            "Run this fixture without installation storage environment variables."
        );
        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(
            endpoint.starts_with("http://127.0.0.1:"),
            "Historical restore test requires loopback S3."
        );
        let config = StorageConfig {
            bootstrap: false,
            key: Arc::new(konae_backup::CopyKey::derive(
                "isolated historical restore fixture secret",
            )),
            s3: crate::file_store::S3Settings {
                endpoint,
                bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
                access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
                region: "us-east-1".into(),
                path_style: true,
            },
        };
        let root = std::env::temp_dir().join(format!("historical-s3-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = Scratch(root.clone());
        let historical = root.join("historical");
        seed_historical_app(&historical).await?;
        let historical_clients = br#"{"version":1,"clients":[]}"#;
        fs::write(historical.join("mcp-app-clients.json"), historical_clients)?;
        super::super::configuration::preserve(&historical, &config).await?;
        fs::remove_file(historical.join("mcp-app-clients.json"))?;
        let configuration_reference: String = Connection::open(database::path(&historical))?
            .query_row("SELECT reference FROM installation_configuration WHERE id=1", [], |row| row.get(0))?;
        let live = root.join("live");
        fs::create_dir(&live)?;
        let state = AppState::for_test(&live);
        let app = "historical_app";
        let main_repository = config.repository(app)?;
        let cut = crate::app_recovery::repository::prepare(
            &main_repository,
            &historical,
            app,
            &crate::file_store::LocalFolder::new(&historical),
            None,
        )
        .await?;
        let mut seeds = vec![
            (
                "installation".to_owned(),
                database::path(&historical),
                database::path(&live),
                None,
            ),
            (
                app.to_owned(),
                layout::database(&historical, app),
                layout::database(&live, app),
                Some(cut),
            ),
        ];
        for kind in KINDS {
            seeds.push((
                auxiliary::identity(app, kind)?,
                auxiliary::path(&historical, app, kind)?,
                auxiliary::path(&live, app, kind)?,
                None,
            ));
        }
        for (index, (identity, original, path, cut)) in seeds.into_iter().enumerate() {
            let seed = root.join(format!("seed-{index}.sqlite"));
            SqliteSnapshot::pin(&original)?.materialize(&seed, || Ok(()))?;
            Connection::open(&seed)?.execute("UPDATE fixture SET value='newer'", [])?;
            fs::create_dir_all(path.parent().unwrap())?;
            let repository = config.repository(&identity)?;
            let writer = match cut {
                Some(cut) => {
                    Database::create_with_app_cut(repository.clone(), seed, path.clone(), cut)
                        .await?
                }
                None => Database::create(repository.clone(), seed, path.clone()).await?,
            };
            state
                .app_recovery
                .install_database(identity, path, repository, writer)?;
        }
        fs::write(live.join("mcp-app-clients.json"), br#"{"version":1,"clients":["current"]}"#)?;
        super::super::configuration::preserve(&live, &config).await?;
        crate::app_recovery::storage::register_app(&live, "app_created_after_copy")?;
        crate::app_recovery::storage::begin_app_enrollment(&live, "app_pending_after_copy")?;
        database::open(&live)?.execute_batch("CREATE TABLE installation_storage_auxiliary(
            app_id TEXT,kind TEXT,state TEXT,PRIMARY KEY(app_id,kind));
            INSERT INTO installation_storage_auxiliary VALUES('app_created_after_copy','identity','confirmed');")?;
        let interrupted =
            publish_configured(&state, &historical, &config, Some(InterruptAfter::Store(1)))
                .await
                .unwrap_err();
        assert!(
            interrupted
                .to_string()
                .contains("Injected historical restore interruption"),
            "{interrupted:#}"
        );
        assert!(read_pending(&live)?.is_some());
        assert_eq!(
            database::open(&live)?.query_row("SELECT value FROM fixture", [], |row| row
                .get::<_, String>(0))?,
            "newer"
        );
        drop(state);
        fs::remove_dir_all(&live)?;
        fs::remove_dir_all(&historical)?;
        tokio::time::sleep(Duration::from_secs(16)).await;

        let resumed = root.join("resumed");
        let stores = recover_installation(&resumed, &config).await?;
        let pending = read_pending(&resumed)?.context("Disk loss erased the restore journal.")?;
        let repository = config.repository("installation")?;
        let configuration = repository.read_source_object(&configuration_reference).await?;
        crate::file_store::s3_client(&config.s3)
            .delete_object()
            .bucket(&config.s3.bucket)
            .key(format!("sqlite-wal/v1/installation/sources/{configuration_reference}"))
            .send()
            .await?;
        let error = apply(&resumed, &stores, &config, &pending, None).await.unwrap_err();
        assert!(error.to_string().contains("historical installation configuration"), "{error:#}");
        assert!(read_pending(&resumed)?.is_some());
        assert_eq!(repository.put_source_object(&configuration).await?, configuration_reference);
        let mut unavailable = config.clone();
        unavailable.s3.secret_key = "wrong-fixture-secret".into();
        assert!(
            apply(&resumed, &stores, &unavailable, &pending, None)
                .await
                .is_err()
        );
        assert!(read_pending(&resumed)?.is_some());
        let interrupted = apply(
            &resumed,
            &stores,
            &config,
            &pending,
            Some(InterruptAfter::InstallationReplacement),
        )
        .await
        .unwrap_err();
        assert!(
            interrupted.to_string().contains("installation replacement"),
            "{interrupted:#}"
        );
        assert!(read_pending(&resumed)?.is_some());
        drop(stores);
        fs::remove_dir_all(&resumed)?;
        tokio::time::sleep(Duration::from_secs(16)).await;

        let completed = root.join("completed");
        let stores = recover_installation(&completed, &config).await?;
        assert!(resume(&completed, &stores, &config).await?);
        super::super::configuration::restore(&completed, &config).await?;
        assert_eq!(fs::read(completed.join("mcp-app-clients.json"))?, historical_clients);
        assert!(read_pending(&completed)?.is_none());
        assert_eq!(
            crate::app_recovery::storage::list_apps(&completed)?,
            vec![app]
        );
        assert_eq!(database::open(&completed)?.query_row(
            "SELECT count(*) FROM installation_storage_auxiliary WHERE app_id='historical_app' AND state='confirmed'",
            [], |row| row.get::<_, i64>(0))?, 3);
        assert_eq!(database::open(&completed)?.query_row(
            "SELECT count(*) FROM installation_storage_auxiliary WHERE app_id<>'historical_app'",
            [], |row| row.get::<_, i64>(0))?, 0);
        assert_eq!(
            database::open(&completed)?
                .query_row("SELECT value FROM fixture", [], |row| row
                    .get::<_, String>(0))?,
            "historical"
        );
        drop(stores);
        fs::remove_dir_all(&completed)?;
        tokio::time::sleep(Duration::from_secs(16)).await;

        let latest = root.join("latest");
        let stores = recover_installation(&latest, &config).await?;
        assert!(!resume(&latest, &stores, &config).await?);
        assert_eq!(
            database::open(&latest)?.query_row("SELECT value FROM fixture", [], |row| row
                .get::<_, String>(0))?,
            "historical"
        );
        for identity in std::iter::once(app.to_owned()).chain(
            KINDS
                .into_iter()
                .map(|kind| auxiliary::identity(app, kind).unwrap()),
        ) {
            let path = latest.join(format!("{identity}.sqlite"));
            let recovery = config.repository(&identity)?.begin_recovery(&path, HeadClaim::WhenFree).await?;
            assert_eq!(
                Connection::open_with_flags(
                    recovery.destination(),
                    OpenFlags::SQLITE_OPEN_READ_ONLY
                )?
                .query_row("SELECT value FROM fixture", [], |row| row
                    .get::<_, String>(0))?,
                "historical"
            );
        }
        drop(stores);
        Ok(())
    }

    #[test]
    fn target_paths_cannot_cross_app_boundaries() {
        let mut plan = Plan {
            version: 1,
            operation: uuid::Uuid::new_v4().to_string(),
            stores: vec![],
        };
        assert!(validate_plan(&plan).is_ok());
        plan.stores.push(Target {
            identity: auxiliary::identity("first", Kind::Identity).unwrap(),
            app: "first".into(),
            image: "apps/second/data/identity.sqlite".into(),
            cut: None,
        });
        assert!(
            validate_plan(&plan)
                .unwrap_err()
                .to_string()
                .contains("different store")
        );
        plan.stores[0].image = "apps/first/data/identity.sqlite".into();
        assert!(
            validate_plan(&plan)
                .unwrap_err()
                .to_string()
                .contains("no main app")
        );
    }

    #[test]
    fn normalization_keeps_committed_wal_rows_in_the_image() -> Result<()> {
        let root = std::env::temp_dir().join(format!("historical-image-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = Scratch(root.clone());
        let path = root.join("fixture.sqlite");
        let db = Connection::open(&path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('historical');")?;
        drop(db);
        close_image(&path)?;
        let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(
            db.query_row("SELECT value FROM fixture", [], |row| row
                .get::<_, String>(0))?,
            "historical"
        );
        Ok(())
    }
}
