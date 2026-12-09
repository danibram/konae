use std::{fs, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use konae_backup::{
    CopyKey, SqliteSnapshot,
    database_log::{Database, Recovery, Repository},
};

use super::AppRecovery;
use crate::file_store::{S3Settings, Vars};

pub const INSTALLATION_ID: &str = "installation";
const MARKER: &str = ".s3-storage-enrollment";
pub(crate) const CONVERSION: &str = ".s3-storage-conversion";
const SETTINGS: &[&str] = &[
    "KONAE_STORAGE_SECRET",
    "KONAE_STORAGE_BOOTSTRAP",
    "KONAE_STORAGE_S3_BUCKET",
    "KONAE_STORAGE_S3_ENDPOINT",
    "KONAE_STORAGE_S3_REGION",
    "KONAE_STORAGE_S3_ACCESS_KEY",
    "KONAE_STORAGE_S3_SECRET_KEY",
    "KONAE_STORAGE_S3_PATH_STYLE",
];

#[derive(Clone)]
pub struct StorageConfig {
    pub bootstrap: bool,
    pub s3: S3Settings,
    pub key: Arc<CopyKey>,
}

pub fn valid_app_identity(id: &str) -> bool {
    let auxiliary_id = id.strip_prefix("aux-").and_then(|tail| tail.rsplit_once('-'))
        .is_some_and(|(digest, kind)| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            && super::auxiliary::KINDS.iter().any(|store| store.name() == kind));
    crate::runtime::valid_app_id(id) && id != INSTALLATION_ID && !auxiliary_id
}

impl StorageConfig {
    pub fn from_env() -> Result<Option<Self>> {
        Self::parse(&|name| std::env::var(name).ok())
    }

    fn parse(get: Vars<'_>) -> Result<Option<Self>> {
        if !SETTINGS.iter().any(|name| get(name).is_some()) {
            return Ok(None);
        }
        ensure!(
            !super::config::has_legacy_settings(get),
            "KONAE_STORAGE settings cannot be combined with KONAE_DURABILITY settings. Convert the legacy app explicitly before enabling installation storage."
        );
        let required = |name| {
            get(name)
                .filter(|v| !v.trim().is_empty())
                .with_context(|| format!("{name} is required for installation storage."))
        };
        let secret = required("KONAE_STORAGE_SECRET")?;
        ensure!(
            secret.len() >= 32,
            "KONAE_STORAGE_SECRET must be at least 32 bytes."
        );
        Ok(Some(Self {
            bootstrap: super::config::flag(get, "KONAE_STORAGE_BOOTSTRAP", false)?,
            s3: S3Settings {
                bucket: required("KONAE_STORAGE_S3_BUCKET")?,
                endpoint: required("KONAE_STORAGE_S3_ENDPOINT")?,
                region: get("KONAE_STORAGE_S3_REGION").unwrap_or_else(|| "us-east-1".into()),
                access_key: required("KONAE_STORAGE_S3_ACCESS_KEY")?,
                secret_key: required("KONAE_STORAGE_S3_SECRET_KEY")?,
                path_style: super::config::flag(get, "KONAE_STORAGE_S3_PATH_STYLE", true)?,
            },
            key: Arc::new(CopyKey::derive(&secret)),
        }))
    }

    pub(crate) fn app_config(&self, app_id: String) -> Result<super::config::Config> {
        ensure!(
            valid_app_identity(&app_id),
            "Invalid app ID for installation storage."
        );
        Ok(super::config::Config {
            app_id,
            bootstrap: self.bootstrap,
            s3: self.s3.clone(),
            key: self.key.clone(),
        })
    }

    pub fn repository(&self, identity: &str) -> Result<Repository> {
        Repository::new(
            crate::file_store::s3_client(&self.s3),
            self.s3.bucket.clone(),
            identity,
            self.key.clone(),
            Duration::from_secs(15),
        )
    }
}

pub fn validate_admission(root: &Path, config: Option<&StorageConfig>) -> Result<()> {
    if let Some(config) = config {
        ensure!(
            super::config::enrolled_app(root)?.is_none() || conversion_completed(root, config)? ,
            "This directory has legacy app durability enrollment. Convert it explicitly before enabling installation storage."
        );
        if root.join(MARKER).exists() {
            let expected = enrollment(config);
            let mut actual: serde_json::Value =
                serde_json::from_slice(&fs::read(root.join(MARKER))?)?;
            let pending = actual
                .as_object_mut()
                .context("Invalid storage enrollment.")?
                .remove("pending")
                .map(|value| value.as_bool().context("Invalid enrollment phase."))
                .transpose()?
                .unwrap_or(false);
            ensure!(
                actual == expected,
                "Installation storage configuration does not match its enrollment."
            );
            ensure!(
                !config.bootstrap || pending,
                "Unset KONAE_STORAGE_BOOTSTRAP after enrollment and recover the S3 head."
            );
        }
    } else {
        ensure!(
            !root.join(MARKER).exists() && !root.join(CONVERSION).exists(),
            "This installation requires its KONAE_STORAGE configuration before opening local databases."
        );
    }
    Ok(())
}

fn enrollment(config: &StorageConfig) -> serde_json::Value {
    serde_json::json!({"version": 1, "bucket": config.s3.bucket, "endpoint": config.s3.endpoint, "identity": INSTALLATION_ID})
}

fn conversion_document(config: &StorageConfig, app: &str, completed: bool) -> serde_json::Value {
    serde_json::json!({"repository": enrollment(config), "key": config.key.fingerprint(), "app": app, "completed": completed})
}

fn conversion_completed(root: &Path, config: &StorageConfig) -> Result<bool> {
    let path = root.join(CONVERSION);
    if !path.try_exists()? { return Ok(false); }
    let app = super::config::enrolled_app(root)?.context("Legacy enrollment is missing.")?;
    let mut actual: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    actual.as_object_mut().context("Invalid storage conversion marker.")?.remove("attempt");
    Ok(actual == conversion_document(config, &app, true))
}

pub(crate) async fn begin_conversion(root: &Path, config: &StorageConfig, app: &str) -> Result<bool> {
    ensure!(super::config::enrolled_app(root)?.as_deref() == Some(app), "The data directory must be enrolled in the named legacy app.");
    let path = root.join(CONVERSION);
    let mut pending = conversion_document(config, app, false);
    if path.try_exists()? {
        let mut actual: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        actual.as_object_mut().context("Invalid storage conversion marker.")?.remove("attempt");
        ensure!(actual == pending || actual == conversion_document(config, app, true), "Conversion must use the original app, endpoint, bucket and secret.");
        return Ok(actual["completed"].as_bool() == Some(true));
    }
    ensure!(!config.repository(INSTALLATION_ID)?.has_head().await?, "The bucket already holds an unrelated installation database.");
    pending["attempt"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
    write_marker(root, CONVERSION, &pending)?;
    Ok(false)
}

fn conversion_binding(root: &Path) -> Result<String> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(root.join(CONVERSION))?)?;
    Ok(value["attempt"].as_str().context("Storage conversion attempt is missing.")?.to_owned())
}

pub(crate) fn prepare_conversion_seed(root: &Path) -> Result<()> {
    let db = crate::installation::database::open(root)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS installation_storage_conversion(id INTEGER PRIMARY KEY CHECK(id=1), binding TEXT NOT NULL)")?;
    db.execute("INSERT INTO installation_storage_conversion VALUES (1,?1) ON CONFLICT(id) DO UPDATE SET binding=excluded.binding", [conversion_binding(root)?])?;
    Ok(())
}

pub(crate) async fn finish_conversion(root: &Path, stores: &AppRecovery, config: &StorageConfig, app: &str) -> Result<()> {
    let mut installation = config.clone();
    installation.bootstrap = !installation.repository(INSTALLATION_ID)?.has_head().await?;
    start_configured_installation(root, stores, &installation, false).await?;
    let db = crate::installation::database::open(root)?;
    let observed: String = db.query_row("SELECT binding FROM installation_storage_conversion WHERE id=1", [], |row| row.get(0))?;
    db.verify_read()?;
    ensure!(observed == conversion_binding(root)?, "The remote installation belongs to a different conversion.");
    drop(db);
    ensure!(list_apps(root)?.iter().any(|id| id == app), "The converted installation has no enrolled legacy app.");
    let mut completed = conversion_document(config, app, true);
    completed["attempt"] = serde_json::json!(conversion_binding(root)?);
    write_marker(root, CONVERSION, &completed)
}

fn enroll(root: &Path, config: &StorageConfig) -> Result<()> {
    write_enrollment(root, config, false)
}

fn write_enrollment(root: &Path, config: &StorageConfig, pending: bool) -> Result<()> {
    let mut value = enrollment(config);
    if pending {
        value["pending"] = serde_json::json!(true);
    }
    write_marker(root, MARKER, &value)
}

fn write_marker(root: &Path, name: &str, value: &serde_json::Value) -> Result<()> {
    use std::io::Write;
    let temporary = root.join(format!(".s3-enrollment-{}", uuid::Uuid::new_v4()));
    let mut file = fs::File::create_new(&temporary)?;
    file.write_all(&serde_json::to_vec(&value)?)?;
    file.sync_all()?;
    fs::rename(&temporary, root.join(name))?;
    fs::File::open(root)?.sync_all()?;
    Ok(())
}

pub async fn start_installation(root: &Path, stores: &AppRecovery) -> Result<()> {
    open_installation(root, stores, false).await
}

pub async fn start_installation_at_startup(root: &Path, stores: &AppRecovery) -> Result<()> {
    open_installation(root, stores, true).await
}

async fn open_installation(root: &Path, stores: &AppRecovery, at_startup: bool) -> Result<()> {
    let config = StorageConfig::from_env()?;
    validate_admission(root, config.as_ref())?;
    let Some(config) = config else {
        return Ok(());
    };
    start_configured_installation(root, stores, &config, at_startup).await
}

async fn start_configured_installation(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    at_startup: bool,
) -> Result<()> {
    fs::create_dir_all(root)?;
    let repository = config.repository(INSTALLATION_ID)?;
    let staging = root.join(format!(".s3-installation-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&staging)?;
    let _cleanup = Staging(staging.clone());
    let destination = root.join("konae.sqlite");
    let restored = staging.join("restored.sqlite");
    let mut recovery = if config.bootstrap {
        seed_with_pending_enrollment(root, config, &repository, &staging, &destination, &restored)
            .await?
    } else if at_startup {
        repository.begin_recovery_at_startup(&restored).await?
    } else {
        repository.begin_recovery(&restored).await?
    };
    recovery.verify_lease().await?;
    enroll(root, &config)?;
    quarantine_previous_installation(root)?;
    recovery.relocate_database(&destination)?;
    let database = Database::open_recovered(recovery).await?;
    stores.install_database(INSTALLATION_ID.into(), destination, repository, database)?;
    stores.verify_available(INSTALLATION_ID).await
}

async fn seed_with_pending_enrollment(
    root: &Path,
    config: &StorageConfig,
    repository: &Repository,
    staging: &Path,
    destination: &Path,
    restored: &Path,
) -> Result<Recovery> {
    ensure!(
        destination.is_file(),
        "Migrate or initialize konae.sqlite before storage bootstrap."
    );
    let seed = staging.join("seed.sqlite");
    SqliteSnapshot::pin(destination)?.materialize(&seed, || Ok(()))?;
    write_enrollment(root, config, true)?;
    repository.seed_database_recovery(&seed, restored).await
        .context("Bootstrap did not finish. Retry bootstrap only if no head was created; otherwise unset KONAE_STORAGE_BOOTSTRAP and recover.")
}

fn quarantine_previous_installation(root: &Path) -> Result<()> {
    let quarantine = root
        .join(".s3-installation-quarantine")
        .join(uuid::Uuid::new_v4().to_string());
    fs::create_dir_all(&quarantine)?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let name = format!("konae.sqlite{suffix}");
        let previous = root.join(&name);
        if previous.try_exists()? {
            fs::rename(previous, quarantine.join(name))?;
        }
    }
    fs::File::open(root)?.sync_all()?;
    Ok(())
}

pub fn begin_app_enrollment(root: &Path, app_id: &str) -> Result<()> {
    ensure!(
        valid_app_identity(app_id),
        "Invalid storage app ID."
    );
    let connection = super::open_read_write(&root.join("konae.sqlite"))?;
    connection.execute_batch("CREATE TABLE IF NOT EXISTS installation_storage_pending_apps (app_id TEXT PRIMARY KEY NOT NULL)")?;
    connection.execute(
        "INSERT OR IGNORE INTO installation_storage_pending_apps(app_id) VALUES (?1)",
        [app_id],
    )?;
    connection.verify_read()
}

pub fn pending_app_enrollments(root: &Path) -> Result<Vec<String>> {
    let connection = super::open_read_only(&crate::installation::database::path(root))?;
    let apps = list_catalog(&connection, AppCatalog::Pending)?;
    connection.verify_read()?;
    Ok(apps)
}

pub fn register_app(root: &Path, app_id: &str) -> Result<()> {
    ensure!(
        valid_app_identity(app_id),
        "Invalid storage app ID."
    );
    let mut connection = super::open_read_write(&root.join("konae.sqlite"))?;
    let transaction = connection.transaction()?;
    transaction.execute_batch("CREATE TABLE IF NOT EXISTS installation_storage_apps (app_id TEXT PRIMARY KEY NOT NULL); CREATE TABLE IF NOT EXISTS installation_storage_pending_apps (app_id TEXT PRIMARY KEY NOT NULL);")?;
    transaction.execute(
        "INSERT OR IGNORE INTO installation_storage_apps(app_id) VALUES (?1)",
        [app_id],
    )?;
    transaction.execute(
        "DELETE FROM installation_storage_pending_apps WHERE app_id=?1",
        [app_id],
    )?;
    transaction.commit()?;
    connection.verify_read()
}

pub fn list_apps(root: &Path) -> Result<Vec<String>> {
    let mut connection = super::open_read_only(&crate::installation::database::path(root))?;
    let snapshot = connection.transaction()?;
    let mut apps = list_catalog(&snapshot, AppCatalog::Confirmed)?;
    apps.extend(list_catalog(&snapshot, AppCatalog::Pending)?);
    snapshot.commit()?;
    connection.verify_read()?;
    apps.sort();
    apps.dedup();
    Ok(apps)
}

#[derive(Clone, Copy)]
enum AppCatalog {
    Confirmed,
    Pending,
}

impl AppCatalog {
    fn table(self) -> &'static str {
        match self {
            Self::Confirmed => "installation_storage_apps",
            Self::Pending => "installation_storage_pending_apps",
        }
    }
}

pub(crate) fn delete_app(db: &rusqlite::Connection, app: &str) -> Result<()> {
    for catalog in [AppCatalog::Confirmed, AppCatalog::Pending] {
        let table = catalog.table();
        if crate::table_exists(db, table)? {
            db.execute(&format!("DELETE FROM {table} WHERE app_id=?1"), [app])?;
        }
    }
    Ok(())
}

fn list_catalog(connection: &rusqlite::Connection, catalog: AppCatalog) -> Result<Vec<String>> {
    let table = catalog.table();
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1)",
        [table],
        |row| row.get(0),
    )?;
    let apps = if exists {
        connection
            .prepare(&format!("SELECT app_id FROM {table} ORDER BY app_id"))?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?
    } else {
        Vec::new()
    };
    for id in &apps {
        ensure!(
            crate::runtime::valid_app_id(id),
            "Invalid app ID in installation storage catalog."
        );
    }
    Ok(apps)
}

struct Staging(std::path::PathBuf);
impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(name: &str) -> Option<String> {
        Some(
            match name {
                "KONAE_STORAGE_SECRET" => "installation storage test secret 123456",
                "KONAE_STORAGE_S3_BUCKET" => "test",
                "KONAE_STORAGE_S3_ENDPOINT" => "http://localhost:9000",
                "KONAE_STORAGE_S3_ACCESS_KEY" => "test",
                "KONAE_STORAGE_S3_SECRET_KEY" => "test-password",
                _ => return None,
            }
            .into(),
        )
    }

    #[test]
    fn configuration_requires_explicit_storage_and_refuses_legacy_mixture() -> Result<()> {
        assert!(StorageConfig::parse(&|_| None)?.is_none());
        assert!(
            StorageConfig::parse(&|n| (n == "KONAE_FILES_S3_BUCKET").then(|| "legacy".into()))?
                .is_none()
        );
        assert!(StorageConfig::parse(&settings)?.is_some());
        assert!(
            StorageConfig::parse(&|n| if n == "KONAE_DURABILITY_APP_ID" {
                Some("app_test".into())
            } else {
                settings(n)
            })
            .is_err()
        );
        assert!(
            StorageConfig::parse(&|n| if n == "KONAE_STORAGE_SECRET" {
                None
            } else {
                settings(n)
            })
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn enrollment_refuses_local_fallback_bootstrap_and_different_bucket() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-storage-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let mut config = StorageConfig::parse(&settings)?.unwrap();
        enroll(&root, &config)?;
        assert!(validate_admission(&root, Some(&config)).is_ok());
        assert!(validate_admission(&root, None).is_err());
        config.bootstrap = true;
        assert!(validate_admission(&root, Some(&config)).is_err());
        write_enrollment(&root, &config, true)?;
        assert!(validate_admission(&root, Some(&config)).is_ok());
        assert!(validate_admission(&root, None).is_err());
        config.bootstrap = false;
        config.s3.bucket = "another".into();
        assert!(validate_admission(&root, Some(&config)).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn catalog_snapshot_keeps_an_app_visible_while_its_enrollment_is_confirmed() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-storage-catalog-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = Staging(root.clone());
        let database = crate::installation::database::path(&root);
        rusqlite::Connection::open(&database)?.execute_batch("PRAGMA journal_mode=WAL;")?;
        let app = "app_pending";
        begin_app_enrollment(&root, app)?;

        let mut reader = super::super::open_read_only(&database)?;
        let snapshot = reader.transaction()?;
        assert!(list_catalog(&snapshot, AppCatalog::Confirmed)?.is_empty());
        register_app(&root, app)?;
        assert_eq!(list_catalog(&snapshot, AppCatalog::Pending)?, [app]);
        snapshot.commit()?;
        reader.verify_read()?;

        assert_eq!(list_apps(&root)?, [app]);
        assert!(pending_app_enrollments(&root)?.is_empty());
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3 from tests/smoke/with-minio.py"]
    async fn installation_recovers_confirmed_rows_and_keeps_stores_independent() -> Result<()> {
        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(
            endpoint.starts_with("http://127.0.0.1:"),
            "Test requires loopback S3."
        );
        let mut config = StorageConfig {
            bootstrap: true,
            s3: S3Settings {
                endpoint,
                region: "us-east-1".into(),
                path_style: true,
                bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
                access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
            },
            key: Arc::new(CopyKey::derive("isolated installation storage test secret")),
        };
        let root =
            std::env::temp_dir().join(format!("konae-recover-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = Staging(root.clone());
        let original = root.join("original");
        fs::create_dir(&original)?;
        let path = original.join("konae.sqlite");
        rusqlite::Connection::open(&path)?.execute_batch("CREATE TABLE fixture(value TEXT);")?;
        let stores = AppRecovery::default();
        start_configured_installation(&original, &stores, &config, false).await?;
        {
            let connection = super::super::open_read_write(&path)?;
            connection.execute("INSERT INTO fixture VALUES ('confirmed')", [])?;
            connection.verify_read()?;
        }
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut readers = Vec::new();
        for _ in 0..2 {
            let path = path.clone();
            let barrier = barrier.clone();
            readers.push(tokio::spawn(async move {
                barrier.wait().await;
                let connection = super::super::open_read_write(&path)?;
                let count: i64 =
                    connection.query_row("SELECT count(*) FROM fixture", [], |row| row.get(0))?;
                ensure!(count == 1, "Concurrent opener saw unexpected rows.");
                connection.verify_read()
            }));
        }
        tokio::time::timeout(Duration::from_secs(30), async move {
            for reader in readers {
                reader.await??;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        let app_path = original.join("app.sqlite");
        let seed = original.join("app-seed.sqlite");
        rusqlite::Connection::open(&seed)?.execute_batch("CREATE TABLE fixture(value TEXT);")?;
        let repository = config.repository("app_test")?;
        assert!(!repository.has_head().await?);
        let database = Database::create(repository.clone(), seed, app_path.clone()).await?;
        assert!(repository.has_head().await?);
        stores.install_database("app_test".into(), app_path.clone(), repository, database)?;
        {
            let installation = super::super::open_read_write(&path)?;
            let app = super::super::open_read_write(&app_path)?;
            app.execute("INSERT INTO fixture VALUES ('independent')", [])?;
            installation.execute("INSERT INTO fixture VALUES ('second')", [])?;
        }
        {
            let identity = original.join("identity.sqlite");
            let mut connection = super::super::open_read_write(&identity)?;
            connection.execute_batch("CREATE TABLE challenges(value TEXT);")?;
            connection.attach_protected(&path, "outbox")?;
            let transaction = connection.transaction()?;
            transaction.execute("INSERT INTO challenges VALUES ('challenge')", [])?;
            transaction.execute("INSERT INTO outbox.fixture VALUES ('attached')", [])?;
            transaction.commit()?;
            connection.verify_read()?;
        }
        begin_app_enrollment(&original, "app_test")?;
        assert_eq!(pending_app_enrollments(&original)?, vec!["app_test"]);
        assert_eq!(list_apps(&original)?, vec!["app_test"]);
        register_app(&original, "app_test")?;
        assert!(pending_app_enrollments(&original)?.is_empty());
        assert_eq!(list_apps(&original)?, vec!["app_test"]);
        let source_repository = config.repository(INSTALLATION_ID)?;
        let reference = source_repository
            .put_source_object(b"source fixture")
            .await?;
        assert_eq!(
            source_repository.read_source_object(&reference).await?,
            b"source fixture"
        );
        config.bootstrap = false;
        let second = root.join("second");
        assert!(
            start_configured_installation(&second, &AppRecovery::default(), &config, false)
                .await
                .is_err()
        );
        stores.mark_unavailable("app_test");
        assert!(stores.ensure_available("app_test").is_err());
        stores.verify_available(INSTALLATION_ID).await?;
        drop(stores);
        fs::remove_dir_all(&original)?;
        tokio::time::sleep(Duration::from_secs(16)).await;
        let recovered = AppRecovery::default();
        let empty = root.join("empty");
        start_configured_installation(&empty, &recovered, &config, false).await?;
        let connection = super::super::open_read_only(&empty.join("konae.sqlite"))?;
        let rows: i64 =
            connection.query_row("SELECT count(*) FROM fixture", [], |row| row.get(0))?;
        assert_eq!(rows, 3);
        connection.verify_read()?;
        drop(connection);
        drop(recovered);
        Ok(())
    }
}
