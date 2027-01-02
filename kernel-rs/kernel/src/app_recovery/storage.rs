use std::{fs, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use konae_backup::{
    CopyKey, SqliteSnapshot,
    database_log::{BucketLayout, CopyObjects, Database, HeadClaim, Recovery, Repository},
};

use super::{AppRecovery, auxiliary::Kind, leftovers};
use crate::file_store::{S3Settings, Vars, parse_flag};
use crate::temporary::TemporaryDirectory;

pub const INSTALLATION_ID: &str = "installation";
const MARKER: &str = ".s3-storage-enrollment";
pub(crate) const CONVERSION: &str = ".s3-storage-conversion";
const SECRET: &str = "KONAE_STORAGE_SECRET";
const BOOTSTRAP: &str = "KONAE_STORAGE_BOOTSTRAP";
const S3_PREFIX: &str = "KONAE_STORAGE_S3";

/// One durable database of the installation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Store<'a> {
    Installation,
    App(&'a str),
    Auxiliary(&'a str, Kind),
}

impl<'a> Store<'a> {
    /// Every database that belongs to one app.
    pub fn of_app(app: &'a str) -> [Self; 4] {
        let [first, second, third] = super::auxiliary::KINDS.map(|kind| Self::Auxiliary(app, kind));
        [Self::App(app), first, second, third]
    }

    /// The name that the open database registry and saved copies use.
    pub fn identity(self) -> Result<String> {
        match self {
            Self::Installation => Ok(INSTALLATION_ID.to_owned()),
            Self::App(app) => Ok(app.to_owned()),
            Self::Auxiliary(app, kind) => super::auxiliary::identity(app, kind),
        }
    }

    /// The folder of this database in a bucket of layout 2.
    fn folder(self) -> Result<String> {
        let (app, name) = match self {
            Self::Installation => return Ok(INSTALLATION_ID.to_owned()),
            Self::App(app) => (app, "data"),
            Self::Auxiliary(app, kind) => (app, kind.name()),
        };
        ensure!(crate::runtime::valid_app_id(app), "Invalid app ID for installation storage.");
        Ok(format!("apps/{app}/{name}"))
    }

    pub fn named(app: &'a str, identity: &str) -> Result<Self> {
        for store in Self::of_app(app) {
            if store.identity()? == identity {
                return Ok(store);
            }
        }
        bail!("{identity} is not a database of app {app}.")
    }
}

#[derive(Clone)]
pub struct StorageConfig {
    pub bootstrap: bool,
    pub s3: S3Settings,
    pub key: Arc<CopyKey>,
    /// Set only while a copy reads confirmed history.
    pub copy_objects: Option<Arc<CopyObjects>>,
}

pub fn valid_app_identity(id: &str) -> bool {
    let auxiliary_id = id.strip_prefix("aux-").and_then(|tail| tail.rsplit_once('-')).is_some_and(|(digest, kind)| {
        digest.len() == 64
            && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            && super::auxiliary::KINDS.iter().any(|store| store.name() == kind)
    });
    crate::runtime::valid_app_id(id) && id != INSTALLATION_ID && !auxiliary_id
}

impl StorageConfig {
    pub fn from_env() -> Result<Option<Self>> {
        if crate::copies::disk::enabled()? {
            return Ok(None);
        }
        let Some(mut config) = Self::connection()? else {
            return Ok(None);
        };
        let root = std::path::PathBuf::from(crate::env("KONAE_DATA_DIR", "/data"));
        if let Some(layout) = enrolled_layout(&root)? {
            config.s3.layout = layout;
        }
        Ok(Some(config))
    }

    /// The configuration for opening the installation. An empty volume has no
    /// enrollment, so the bucket says which layout its data uses.
    pub(crate) async fn settled(root: &Path) -> Result<Option<Self>> {
        let Some(mut config) = Self::from_env()? else { return Ok(None) };
        if enrolled_layout(root)?.is_some() {
            ensure!(
                !config.moved().await?,
                "This installation moved to one folder per app in its bucket, and this volume still has the earlier layout. Start Konae on the converted volume or on an empty one."
            );
            return Ok(Some(config));
        }
        for layout in [BucketLayout::V2, BucketLayout::V1] {
            let mut candidate = config.clone();
            candidate.s3.layout = layout;
            if candidate.repository(Store::Installation)?.has_head().await? {
                ensure!(
                    !config.bootstrap,
                    "The bucket already holds an installation. Unset KONAE_STORAGE_BOOTSTRAP to recover it."
                );
                config = candidate;
                break;
            }
        }
        Ok(Some(config))
    }

    pub(crate) async fn require_enforced_conditions(&self) -> Result<()> {
        self.repository(Store::Installation)?.require_enforced_conditions().await
    }

    /// Whether the bucket of a layout 1 volume already has the installation in layout 2.
    pub(crate) async fn moved(&self) -> Result<bool> {
        if self.s3.layout == BucketLayout::V2 {
            return Ok(false);
        }
        let mut converted = self.clone();
        converted.s3.layout = BucketLayout::V2;
        converted.repository(Store::Installation)?.has_head().await
    }

    pub(crate) fn connection() -> Result<Option<Self>> {
        Self::parse(&|name| std::env::var(name).ok())
    }

    fn parse(get: Vars<'_>) -> Result<Option<Self>> {
        if ![SECRET, BOOTSTRAP].iter().any(|name| get(name).is_some()) && !S3Settings::configured(get, S3_PREFIX) {
            return Ok(None);
        }
        ensure!(
            !super::config::has_legacy_settings(get),
            "KONAE_STORAGE settings cannot be combined with KONAE_DURABILITY settings. Convert the legacy app explicitly before enabling installation storage."
        );
        let secret = get(SECRET)
            .filter(|value| !value.trim().is_empty())
            .context("KONAE_STORAGE_SECRET is required for installation storage.")?;
        ensure!(secret.len() >= 32, "KONAE_STORAGE_SECRET must be at least 32 bytes.");
        Ok(Some(Self {
            bootstrap: parse_flag(get, BOOTSTRAP, false)?,
            s3: S3Settings {
                layout: BucketLayout::V2,
                ..S3Settings::durability(get, S3_PREFIX, "installation storage")?
            },
            key: Arc::new(CopyKey::derive(&secret)),
            copy_objects: None,
        }))
    }

    pub(crate) fn app_config(&self, app_id: String) -> Result<super::config::Config> {
        ensure!(valid_app_identity(&app_id), "Invalid app ID for installation storage.");
        Ok(super::config::Config { app_id, bootstrap: self.bootstrap, s3: self.s3.clone(), key: self.key.clone() })
    }

    pub fn repository(&self, store: Store<'_>) -> Result<Repository> {
        let repository = match self.s3.layout {
            BucketLayout::V1 => open_repository(&self.s3, &self.key, &store.identity()?)?,
            BucketLayout::V2 => Repository::in_folder(
                crate::file_store::s3_client(&self.s3),
                self.s3.bucket.clone(),
                &store.folder()?,
                self.key.clone(),
                lease_duration()?,
            )?,
        };
        Ok(match &self.copy_objects {
            Some(objects) => repository.with_copy_objects(objects.clone()),
            None => repository,
        })
    }

    /// Whether copies are restore points beside the data of each app.
    pub(crate) fn has_points(&self) -> bool {
        self.s3.layout == BucketLayout::V2
    }

    /// Whether an app without an enrollment can find heads of its own. A restore to
    /// before its first publication leaves them behind. A bootstrap has no such past,
    /// so heads in its bucket belong to someone else.
    pub(crate) fn may_start_again(&self) -> bool {
        self.has_points() && !self.bootstrap
    }

    /// Where the saved sources of an app live.
    pub(crate) fn sources(&self, app: &str) -> Result<Repository> {
        self.repository(match self.s3.layout {
            BucketLayout::V1 => Store::Installation,
            BucketLayout::V2 => Store::App(app),
        })
    }

    pub(crate) fn app_repository(&self, root: &Path, store: Store<'_>) -> Result<Repository> {
        let node = crate::optional_file(fs::read_to_string(root.join(crate::file_store::KERNEL_LOCK_FILE)))?
            .filter(|value| !value.is_empty())
            .map(|value| uuid::Uuid::parse_str(&value))
            .transpose()
            .context("Durable storage volume has an invalid node identity.")?;
        let window = app_read_window(&|name| std::env::var(name).ok())?;
        self.repository(store)?.for_app_volume(node, window)
    }
}

fn app_read_window(get: Vars<'_>) -> Result<Duration> {
    let seconds = match get("KONAE_STORAGE_REVALIDATE_SECONDS") {
        Some(value) => {
            value.trim().parse().context("KONAE_STORAGE_REVALIDATE_SECONDS must be an integer number of seconds.")?
        }
        None => 5,
    };
    ensure!((1..=300).contains(&seconds), "KONAE_STORAGE_REVALIDATE_SECONDS must be between 1 and 300.");
    Ok(Duration::from_secs(seconds))
}

fn lease_duration() -> Result<Duration> {
    let Some(raw) = std::env::var("KONAE_STORAGE_LEASE_SECONDS").ok().filter(|value| !value.trim().is_empty()) else {
        return Ok(Duration::from_secs(15));
    };
    let seconds: u64 =
        raw.trim().parse().context("KONAE_STORAGE_LEASE_SECONDS must be an integer number of seconds.")?;
    ensure!((15..=300).contains(&seconds), "KONAE_STORAGE_LEASE_SECONDS must be between 15 and 300.");
    Ok(Duration::from_secs(seconds))
}

pub(super) fn open_repository(s3: &S3Settings, key: &Arc<CopyKey>, identity: &str) -> Result<Repository> {
    Repository::new(crate::file_store::s3_client(s3), s3.bucket.clone(), identity, key.clone(), lease_duration()?)
}

pub fn validate_admission(root: &Path, config: Option<&StorageConfig>) -> Result<()> {
    crate::copies::disk::admit(root)?;
    if let Some(config) = config {
        ensure!(
            super::config::enrolled_app(root)?.is_none() || conversion_completed(root, config)?,
            "This directory has legacy app durability enrollment. Convert it explicitly before enabling installation storage."
        );
        if root.join(MARKER).exists() {
            let expected = enrollment(config);
            let mut actual: serde_json::Value = serde_json::from_slice(&fs::read(root.join(MARKER))?)?;
            let pending = actual
                .as_object_mut()
                .context("Invalid storage enrollment.")?
                .remove("pending")
                .map(|value| value.as_bool().context("Invalid enrollment phase."))
                .transpose()?
                .unwrap_or(false);
            ensure!(actual == expected, "Installation storage configuration does not match its enrollment.");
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
    let version = match config.s3.layout {
        BucketLayout::V1 => 1,
        BucketLayout::V2 => 2,
    };
    serde_json::json!({"version": version, "bucket": config.s3.bucket, "endpoint": config.s3.endpoint, "identity": INSTALLATION_ID})
}

pub(crate) fn enrolled_layout(root: &Path) -> Result<Option<BucketLayout>> {
    let Some(marker) = crate::optional_file(fs::read(root.join(MARKER)))? else {
        return Ok(None);
    };
    let marker: serde_json::Value = serde_json::from_slice(&marker).context("Invalid storage enrollment.")?;
    match marker["version"].as_u64() {
        Some(1) => Ok(Some(BucketLayout::V1)),
        Some(2) => Ok(Some(BucketLayout::V2)),
        _ => bail!("This volume was enrolled by a newer Konae. Start it with that version."),
    }
}

fn conversion_document(config: &StorageConfig, app: &str, completed: bool) -> serde_json::Value {
    serde_json::json!({"repository": enrollment(config), "key": config.key.fingerprint(), "app": app, "completed": completed})
}

fn conversion_completed(root: &Path, config: &StorageConfig) -> Result<bool> {
    let path = root.join(CONVERSION);
    if !path.try_exists()? {
        return Ok(false);
    }
    let app = super::config::enrolled_app(root)?.context("Legacy enrollment is missing.")?;
    let mut actual: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    actual.as_object_mut().context("Invalid storage conversion marker.")?.remove("attempt");
    Ok(actual == conversion_document(config, &app, true))
}

pub(crate) async fn begin_conversion(root: &Path, config: &StorageConfig, app: &str) -> Result<bool> {
    ensure!(
        super::config::enrolled_app(root)?.as_deref() == Some(app),
        "The data directory must be enrolled in the named legacy app."
    );
    let path = root.join(CONVERSION);
    let mut pending = conversion_document(config, app, false);
    if path.try_exists()? {
        let mut actual: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        actual.as_object_mut().context("Invalid storage conversion marker.")?.remove("attempt");
        ensure!(
            actual == pending || actual == conversion_document(config, app, true),
            "Conversion must use the original app, endpoint, bucket and secret."
        );
        return Ok(actual["completed"].as_bool() == Some(true));
    }
    ensure!(
        !config.repository(Store::Installation)?.has_head().await?,
        "The bucket already holds an unrelated installation database."
    );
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

pub(crate) async fn finish_conversion(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app: &str,
) -> Result<()> {
    let mut installation = config.clone();
    installation.bootstrap = !installation.repository(Store::Installation)?.has_head().await?;
    start_configured_installation(root, stores, &installation, HeadClaim::WhenFree).await?;
    let db = crate::installation::database::open(root)?;
    let observed: String =
        db.query_row("SELECT binding FROM installation_storage_conversion WHERE id=1", [], |row| row.get(0))?;
    db.verify_read()?;
    ensure!(observed == conversion_binding(root)?, "The remote installation belongs to a different conversion.");
    drop(db);
    ensure!(list_apps(root)?.iter().any(|id| id == app), "The converted installation has no enrolled legacy app.");
    let mut completed = conversion_document(config, app, true);
    completed["attempt"] = serde_json::json!(conversion_binding(root)?);
    write_marker(root, CONVERSION, &completed)
}

/// Seeds the installation head from the local database, after everything the
/// database names is already in the bucket.
pub(crate) async fn commit_installation(root: &Path, stores: &AppRecovery, config: &StorageConfig) -> Result<()> {
    ensure!(config.bootstrap, "Only a bootstrap creates the installation head.");
    start_configured_installation(root, stores, config, HeadClaim::Startup).await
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
    crate::temporary::commit_synced_file(file, &temporary, &root.join(name))?;
    Ok(())
}

pub async fn start_installation(root: &Path, stores: &AppRecovery, claim: HeadClaim) -> Result<()> {
    open_installation(root, stores, claim).await
}

async fn open_installation(root: &Path, stores: &AppRecovery, claim: HeadClaim) -> Result<()> {
    let config = StorageConfig::settled(root).await?;
    validate_admission(root, config.as_ref())?;
    let Some(config) = config else {
        return Ok(());
    };
    start_configured_installation(root, stores, &config, claim).await
}

async fn start_configured_installation(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    claim: HeadClaim,
) -> Result<()> {
    fs::create_dir_all(root)?;
    let mut repository = config.repository(Store::Installation)?;
    if claim == HeadClaim::Startup {
        repository = repository.for_installation(app_read_window(&|name| std::env::var(name).ok())?)?;
    }
    let temporary = TemporaryDirectory::create(root, leftovers::INSTALLATION_STAGING)?;
    let staging = &temporary.0;
    let destination = root.join("konae.sqlite");
    let restored = staging.join("restored.sqlite");
    let mut recovery = if config.bootstrap {
        seed_with_pending_enrollment(root, config, &repository, staging, &destination, &restored).await?
    } else {
        stores.recover_database(&repository, INSTALLATION_ID, &restored, claim).await?
    };
    recovery.verify_lease().await?;
    let generation = recovery.resumed_generation();
    enroll(root, config)?;
    let unchanged = generation.is_some() && same_image(&destination, &restored);
    if unchanged {
        if let Err(failure) = stores.retain_installation_base(&destination, &restored) {
            eprintln!("Could not retain the last clean installation image: {failure:#}");
            quarantine_database(staging, leftovers::INSTALLATION_QUARANTINE, &destination)?;
        }
    } else {
        quarantine_database(root, leftovers::INSTALLATION_QUARANTINE, &destination)?;
    }
    fs::File::open(root)?.sync_all()?;
    recovery.relocate_database(&destination)?;
    let database = Database::open_recovered(recovery).await?;
    stores.install_database(INSTALLATION_ID.into(), destination, repository, database)?;
    stores.verify_available(INSTALLATION_ID).await?;
    stores.resume_installation(generation)
}

async fn seed_with_pending_enrollment(
    root: &Path,
    config: &StorageConfig,
    repository: &Repository,
    staging: &Path,
    destination: &Path,
    restored: &Path,
) -> Result<Recovery> {
    ensure!(destination.is_file(), "Migrate or initialize konae.sqlite before storage bootstrap.");
    let seed = staging.join("seed.sqlite");
    SqliteSnapshot::pin(destination)?.materialize(&seed, || Ok(()))?;
    write_enrollment(root, config, true)?;
    repository.seed_database_recovery(&seed, restored).await
        .context("Bootstrap did not finish. Retry bootstrap only if no head was created; otherwise unset KONAE_STORAGE_BOOTSTRAP and recover.")
}

pub(crate) fn same_image(destination: &Path, restored: &Path) -> bool {
    destination.symlink_metadata().is_ok_and(|entry| entry.is_file())
        && !konae_backup::sqlite_files::sidecars(destination).any(|sidecar| sidecar.exists())
        && matches!(
            (konae_backup::checksum_file(destination), konae_backup::checksum_file(restored)),
            (Ok(local), Ok(verified)) if local == verified
        )
}

pub(crate) fn quarantine_database(root: &Path, folder: &str, database: &Path) -> Result<()> {
    let quarantine = root.join(folder).join(uuid::Uuid::new_v4().to_string());
    ensure!(database.file_name().is_some(), "Auxiliary path has no filename.");
    for previous in konae_backup::sqlite_files::paths(database) {
        if previous.try_exists()? {
            fs::create_dir_all(&quarantine)?;
            let name = previous.file_name().context("Auxiliary path has no filename.")?;
            fs::rename(&previous, quarantine.join(name))?;
        }
    }
    Ok(())
}

pub fn begin_app_enrollment(root: &Path, app_id: &str) -> Result<()> {
    ensure!(valid_app_identity(app_id), "Invalid storage app ID.");
    let connection = super::open_read_write(&root.join("konae.sqlite"))?;
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_storage_pending_apps (app_id TEXT PRIMARY KEY NOT NULL)",
    )?;
    connection.execute("INSERT OR IGNORE INTO installation_storage_pending_apps(app_id) VALUES (?1)", [app_id])?;
    connection.verify_read()
}

/// Forgets an enrollment that never wrote a head, so the app can enroll again.
pub(crate) fn cancel_app_enrollment(root: &Path, app_id: &str) -> Result<()> {
    let connection = super::open_read_write(&root.join("konae.sqlite"))?;
    connection.execute("DELETE FROM installation_storage_pending_apps WHERE app_id=?1", [app_id])?;
    connection.verify_read()
}

pub fn pending_app_enrollments(root: &Path) -> Result<Vec<String>> {
    let connection = super::open_read_only(&crate::installation::database::path(root))?;
    let apps = list_catalog(&connection, AppCatalog::Pending)?;
    connection.verified_read(apps)
}

pub fn register_app(root: &Path, app_id: &str) -> Result<()> {
    ensure!(valid_app_identity(app_id), "Invalid storage app ID.");
    let mut connection = super::open_read_write(&root.join("konae.sqlite"))?;
    let transaction = connection.transaction()?;
    transaction.execute_batch("CREATE TABLE IF NOT EXISTS installation_storage_apps (app_id TEXT PRIMARY KEY NOT NULL); CREATE TABLE IF NOT EXISTS installation_storage_pending_apps (app_id TEXT PRIMARY KEY NOT NULL);")?;
    transaction.execute("INSERT OR IGNORE INTO installation_storage_apps(app_id) VALUES (?1)", [app_id])?;
    transaction.execute("DELETE FROM installation_storage_pending_apps WHERE app_id=?1", [app_id])?;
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

/// One indexed lookup per enrollment table, from the same installation snapshot.
/// A pending entry takes precedence during a resumed enrollment.
pub(crate) fn app_enrollment(root: &Path, id: &str) -> Result<Option<bool>> {
    ensure!(valid_app_identity(id), "Invalid storage app ID.");
    let mut connection = super::open_read_only(&crate::installation::database::path(root))?;
    let snapshot = connection.transaction()?;
    let mut status = None;
    for (catalog, pending) in [(AppCatalog::Pending, true), (AppCatalog::Confirmed, false)] {
        let table = catalog.table();
        if crate::exact_table_exists(&snapshot, table)?
            && snapshot.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE app_id=?1)"), [id], |row| {
                row.get::<_, bool>(0)
            })?
        {
            status = Some(pending);
            break;
        }
    }
    snapshot.commit()?;
    connection.verified_read(status)
}

/// The durable catalog is authoritative even when the working directory is empty.
/// An unfinished transition cannot be represented by a complete historical point.
pub(crate) fn confirmed_apps_for_copy(root: &Path) -> Result<Vec<String>> {
    let mut connection = super::open_read_only(&crate::installation::database::path(root))?;
    let snapshot = connection.transaction()?;
    let apps = confirmed_apps_on(&snapshot)?;
    snapshot.commit()?;
    connection.verified_read(apps)
}

pub(crate) fn confirmed_apps_on(snapshot: &rusqlite::Connection) -> Result<Vec<String>> {
    if let Some(app) = list_catalog(snapshot, AppCatalog::Pending)?.first() {
        bail!("App {app} has unfinished enrollment. Resume it before copying.");
    }
    let apps = list_catalog(snapshot, AppCatalog::Confirmed)?;
    if !apps.is_empty() && crate::exact_table_exists(snapshot, "installation_app_catalog")? {
        let mut pending = Vec::new();
        for column in ["deleted_at_ms", "pending_cut"] {
            if crate::table_has_column(snapshot, "installation_app_catalog", column)? {
                pending.push(format!("c.{column} IS NOT NULL"));
            }
        }
        if !pending.is_empty() {
            let query = format!(
                "SELECT c.app_id FROM installation_app_catalog c
                 JOIN installation_storage_apps s ON s.app_id=c.app_id WHERE {} LIMIT 1",
                pending.join(" OR ")
            );
            if let Some(app) = crate::query_rows(snapshot, &query, [], |row| row.get::<_, String>(0))?.first() {
                bail!("App {app} has a pending publication or deletion. Finish it before copying.");
            }
        }
    }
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
    crate::app_data::clear_existing_app_rows(db, &[AppCatalog::Confirmed.table(), AppCatalog::Pending.table()], app)
}

fn list_catalog(connection: &rusqlite::Connection, catalog: AppCatalog) -> Result<Vec<String>> {
    let table = catalog.table();
    let exists: bool =
        connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1)", [table], |row| row.get(0))?;
    if !exists {
        return Ok(Vec::new());
    }
    let sql = format!("SELECT app_id FROM {table} ORDER BY app_id");
    let apps = crate::query_rows(connection, &sql, [], |row| row.get::<_, String>(0))?;
    for id in &apps {
        ensure!(valid_app_identity(id), "Invalid app ID in installation storage catalog.");
    }
    Ok(apps)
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
        assert!(StorageConfig::parse(&|n| (n == "KONAE_FILES_S3_BUCKET").then(|| "legacy".into()))?.is_none());
        assert!(StorageConfig::parse(&settings)?.is_some());
        assert!(
            StorageConfig::parse(&|n| if n == "KONAE_DURABILITY_APP_ID" {
                Some("app_test".into())
            } else {
                settings(n)
            })
            .is_err()
        );
        assert!(StorageConfig::parse(&|n| if n == "KONAE_STORAGE_SECRET" { None } else { settings(n) }).is_err());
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
    fn enrollment_records_the_layout_of_the_bucket() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-layout-")?;
        assert_eq!(enrolled_layout(&root.0)?, None);
        let mut config = StorageConfig::parse(&settings)?.unwrap();
        assert_eq!(config.s3.layout, BucketLayout::V2, "a new installation keeps one folder per app");
        for layout in [BucketLayout::V1, BucketLayout::V2] {
            config.s3.layout = layout;
            enroll(&root.0, &config)?;
            assert_eq!(enrolled_layout(&root.0)?, Some(layout));
        }
        write_marker(&root.0, MARKER, &serde_json::json!({"version": 3}))?;
        assert!(enrolled_layout(&root.0).unwrap_err().to_string().contains("newer Konae"));
        Ok(())
    }
    #[test]
    fn copy_inventory_uses_enrollment_and_refuses_incomplete_transitions() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-copy-catalog-")?;
        let db = rusqlite::Connection::open(crate::installation::database::path(&root.0))?;
        assert_eq!(app_enrollment(&root.0, "one")?, None);
        begin_app_enrollment(&root.0, "one")?;
        assert_eq!(app_enrollment(&root.0, "one")?, Some(true));
        assert!(confirmed_apps_for_copy(&root.0).unwrap_err().to_string().contains("one"));
        register_app(&root.0, "one")?;
        assert_eq!(app_enrollment(&root.0, "one")?, Some(false));
        assert_eq!(confirmed_apps_for_copy(&root.0)?, ["one"]);
        db.execute_batch(
            "CREATE TABLE installation_app_catalog(app_id TEXT PRIMARY KEY, deleted_at_ms INTEGER, pending_cut TEXT);
                          INSERT INTO installation_app_catalog VALUES ('one',NULL,'pending'),('deleted',1,NULL);",
        )?;
        assert!(confirmed_apps_for_copy(&root.0).is_err());
        db.execute_batch("UPDATE installation_app_catalog SET pending_cut=NULL, deleted_at_ms=3 WHERE app_id='one'")?;
        assert!(confirmed_apps_for_copy(&root.0).is_err());
        delete_app(&db, "one")?;
        assert!(confirmed_apps_for_copy(&root.0)?.is_empty());
        Ok(())
    }

    #[test]
    fn catalog_snapshot_keeps_an_app_visible_while_its_enrollment_is_confirmed() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-storage-catalog-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = TemporaryDirectory(root.clone());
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
    #[ignore = "requires isolated loopback S3 from tests/smoke/with-rustfs.py"]
    async fn installation_recovers_confirmed_rows_and_keeps_stores_independent() -> Result<()> {
        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(endpoint.starts_with("http://127.0.0.1:"), "Test requires loopback S3.");
        let mut config = StorageConfig {
            bootstrap: true,
            s3: S3Settings {
                endpoint,
                region: "us-east-1".into(),
                path_style: true,
                layout: konae_backup::database_log::BucketLayout::V2,
                bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
                access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
            },
            key: Arc::new(CopyKey::derive("isolated installation storage test secret")),
            copy_objects: None,
        };
        let root = std::env::temp_dir().join(format!("konae-recover-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = TemporaryDirectory(root.clone());
        let original = root.join("original");
        fs::create_dir(&original)?;
        let path = original.join("konae.sqlite");
        rusqlite::Connection::open(&path)?.execute_batch("CREATE TABLE fixture(value TEXT);")?;
        let stores = AppRecovery::default();
        start_configured_installation(&original, &stores, &config, HeadClaim::WhenFree).await?;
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
                let count: i64 = connection.query_row("SELECT count(*) FROM fixture", [], |row| row.get(0))?;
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
        let repository = config.repository(Store::App("app_test"))?;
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
        {
            let mut connection = super::super::open_read_write(&path)?;
            connection.attach_protected(&app_path, "app")?;
            connection.execute("INSERT INTO main.fixture VALUES ('both-main')", [])?;
            connection.execute("INSERT INTO app.fixture VALUES ('both-attached')", [])?;
            connection.verify_read()?;
        }
        begin_app_enrollment(&original, "app_test")?;
        assert_eq!(pending_app_enrollments(&original)?, vec!["app_test"]);
        assert_eq!(list_apps(&original)?, vec!["app_test"]);
        register_app(&original, "app_test")?;
        assert!(pending_app_enrollments(&original)?.is_empty());
        assert_eq!(list_apps(&original)?, vec!["app_test"]);
        let source_repository = config.repository(Store::Installation)?;
        let reference = source_repository.put_source_object(b"source fixture").await?;
        assert_eq!(source_repository.read_source_object(&reference).await?, b"source fixture");
        config.bootstrap = false;
        let second = root.join("second");
        assert!(
            start_configured_installation(&second, &AppRecovery::default(), &config, HeadClaim::WhenFree)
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
        start_configured_installation(&empty, &recovered, &config, HeadClaim::WhenFree).await?;
        let connection = super::super::open_read_only(&empty.join("konae.sqlite"))?;
        let rows: i64 = connection.query_row("SELECT count(*) FROM fixture", [], |row| row.get(0))?;
        assert_eq!(rows, 4);
        let value: String =
            connection.query_row("SELECT value FROM fixture WHERE value = 'both-main'", [], |row| row.get(0))?;
        assert_eq!(value, "both-main");
        connection.verify_read()?;
        drop(connection);
        let restored_app = empty.join("app-restored.sqlite");
        let _app = Database::recover(config.repository(Store::App("app_test"))?, restored_app.clone()).await?;
        let connection =
            rusqlite::Connection::open_with_flags(&restored_app, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let value: String =
            connection.query_row("SELECT value FROM fixture WHERE value = 'both-attached'", [], |row| row.get(0))?;
        assert_eq!(value, "both-attached");
        drop(recovered);
        Ok(())
    }
}
