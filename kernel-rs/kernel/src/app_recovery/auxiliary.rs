use super::{AppRecovery, ProtectedConnection, StorageConfig};
use anyhow::{Context, Result, ensure};
use konae_backup::{SqliteSnapshot, database_log::Database};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Identity,
    Usage,
    Secrets,
}

pub(super) const KINDS: [Kind; 3] = [Kind::Identity, Kind::Usage, Kind::Secrets];

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Usage => "usage",
            Self::Secrets => "secrets",
        }
    }
}

pub fn identity(app_id: &str, kind: Kind) -> Result<String> {
    ensure!(
        crate::runtime::valid_app_id(app_id),
        "Invalid app ID for auxiliary storage."
    );
    Ok(format!(
        "aux-{}-{}",
        crate::digest(app_id.as_bytes()),
        kind.name()
    ))
}

pub fn path(root: &Path, app_id: &str, kind: Kind) -> Result<PathBuf> {
    ensure!(
        crate::runtime::valid_app_id(app_id),
        "Invalid app ID for auxiliary storage."
    );
    Ok(match kind {
        Kind::Identity => crate::layout::identity(root, app_id),
        Kind::Usage => crate::layout::usage(root, app_id),
        Kind::Secrets => crate::layout::secrets(root, app_id),
    })
}

pub fn acquire_write(root: &Path, app_id: &str, kind: Kind) -> Result<ProtectedConnection> {
    open_auxiliary(root, app_id, kind, OpenFlags::SQLITE_OPEN_READ_WRITE)
}

pub fn open_auxiliary(
    root: &Path,
    app_id: &str,
    kind: Kind,
    flags: OpenFlags,
) -> Result<ProtectedConnection> {
    let path = path(root, app_id, kind)?;
    ensure!(
        super::protects_path(&path),
        "Auxiliary database must be enrolled before it can be opened through its durable fence."
    );
    super::open_database(&path, flags)
}

fn install_catalog(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_storage_auxiliary (
        app_id TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('identity','usage','secrets')),
        state TEXT NOT NULL CHECK(state IN ('pending','confirmed')), PRIMARY KEY(app_id,kind))",
    )?;
    Ok(())
}

pub(crate) fn delete_app(db: &Connection, app: &str) -> Result<()> {
    if crate::table_exists(db, "installation_storage_auxiliary")? {
        db.execute("DELETE FROM installation_storage_auxiliary WHERE app_id=?1", [app])?;
    }
    Ok(())
}

fn catalog_state(root: &Path, app_id: &str, kind: Kind) -> Result<Option<String>> {
    let connection = crate::installation::database::open(root)?;
    install_catalog(&connection)?;
    let state = connection
        .query_row(
            "SELECT state FROM installation_storage_auxiliary WHERE app_id=?1 AND kind=?2",
            params![app_id, kind.name()],
            |row| row.get(0),
        )
        .optional()?;
    connection.verify_read()?;
    Ok(state)
}

fn record(root: &Path, app_id: &str, kind: Kind, state: &str) -> Result<()> {
    let connection = crate::installation::database::open(root)?;
    install_catalog(&connection)?;
    connection.execute(
        "INSERT INTO installation_storage_auxiliary(app_id,kind,state) VALUES(?1,?2,?3)
        ON CONFLICT(app_id,kind) DO UPDATE SET state=excluded.state",
        params![app_id, kind.name(), state],
    )?;
    connection.verify_read()
}

pub fn has_enrollment(root: &Path, app_id: &str) -> Result<bool> {
    identity(app_id, Kind::Identity)?;
    let connection = crate::installation::database::open(root)?;
    install_catalog(&connection)?;
    let has_enrollment = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM installation_storage_auxiliary WHERE app_id=?1)",
        [app_id],
        |row| row.get(0),
    )?;
    connection.verify_read()?;
    Ok(has_enrollment)
}

fn begin_enrollment(root: &Path, app_id: &str) -> Result<()> {
    let mut connection = crate::installation::database::open(root)?;
    let transaction = connection.transaction()?;
    install_catalog(&transaction)?;
    for kind in KINDS {
        transaction.execute("INSERT OR IGNORE INTO installation_storage_auxiliary(app_id,kind,state) VALUES(?1,?2,'pending')",
            params![app_id, kind.name()])?;
    }
    transaction.commit()?;
    connection.verify_read()
}

fn group(stores: &AppRecovery, app_id: &str) -> Result<()> {
    let identities = KINDS
        .into_iter()
        .map(|kind| identity(app_id, kind))
        .collect::<Result<Vec<_>>>()?;
    stores
        .auxiliaries
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(app_id.into(), identities);
    Ok(())
}

pub async fn enroll_app(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
) -> Result<()> {
    start_app(root, stores, config, app_id, Start::Enroll, false).await
}

pub async fn enroll_app_at_startup(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
) -> Result<()> {
    start_app(root, stores, config, app_id, Start::Enroll, true).await
}

pub async fn recover_app(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
) -> Result<()> {
    start_app(root, stores, config, app_id, Start::Recover, false).await
}

pub async fn recover_app_at_startup(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
) -> Result<()> {
    start_app(root, stores, config, app_id, Start::Recover, true).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    Enroll,
    Recover,
}

async fn start_app(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
    start: Start,
    at_startup: bool,
) -> Result<()> {
    group(stores, app_id)?;
    let result = async {
        ensure!(
            stores.database(app_id).is_some(),
            "App {app_id} has no registered main database."
        );
        if start == Start::Enroll {
            for kind in KINDS {
                if catalog_state(root, app_id, kind)?.is_none() {
                    ensure!(
                        !config
                            .repository(&identity(app_id, kind)?)?
                            .has_head()
                            .await?,
                        "Auxiliary S3 head exists without an installation catalog entry."
                    );
                }
            }
            begin_enrollment(root, app_id)?;
        }
        for kind in KINDS {
            start_one(root, stores, config, app_id, kind, start, at_startup).await?;
        }
        if !crate::import::has_pending(root, app_id)? {
            super::repository::verify_file_owners_against_identity(root, app_id)?;
        }
        stores.verify_available(app_id).await?;
        stores.link_auxiliary_group(app_id)
    }
    .await;
    if result.is_err() {
        stores.mark_unavailable(app_id);
    }
    result
}

async fn start_one(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
    kind: Kind,
    start: Start,
    at_startup: bool,
) -> Result<()> {
    let id = identity(app_id, kind)?;
    let destination = path(root, app_id, kind)?;
    ensure!(
        !super::protects_path(&destination),
        "Auxiliary database is already registered; do not replay an app cut over an active store."
    );
    let state = catalog_state(root, app_id, kind)?;
    ensure!(
        start == Start::Enroll || state.is_some(),
        "App {app_id} has no auxiliary enrollment for {}. Enroll it explicitly before serving it.",
        kind.name()
    );
    let repository = config.repository(&id)?;
    let exists = repository.has_head().await?;
    ensure!(
        state.as_deref() != Some("confirmed") || exists,
        "Confirmed auxiliary database {} has no S3 head. Refusing to seed from an older app cut.",
        kind.name()
    );
    ensure!(
        state.is_some() || !exists,
        "Auxiliary S3 head exists without an installation catalog entry."
    );
    if state.is_none() {
        record(root, app_id, kind, "pending")?;
    }
    let staging = root.join(format!(".s3-auxiliary-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&staging)?;
    let _cleanup = Staging(staging.clone());
    let restored = staging.join("restored.sqlite");
    let mut recovery = if exists {
        if at_startup {
            repository.begin_recovery_at_startup(&restored).await?
        } else {
            repository.begin_recovery(&restored).await?
        }
    } else {
        if !destination.is_file() {
            ensure!(
                start == Start::Enroll,
                "Pending auxiliary database has no head or local seed. Recovery cannot invent its data."
            );
            fs::create_dir_all(
                destination
                    .parent()
                    .context("Auxiliary path has no parent.")?,
            )?;
            match kind {
                Kind::Identity => {
                    crate::auth::AuthService::open(destination.clone())?;
                }
                _ => {
                    Connection::open(&destination)?.execute_batch("VACUUM;")?;
                }
            }
        }
        let seed = staging.join("seed.sqlite");
        SqliteSnapshot::pin(&destination)?.materialize(&seed, || Ok(()))?;
        repository.seed_database_recovery(&seed, &restored).await?
    };
    recovery.verify_lease().await?;
    let quarantine = root
        .join(".s3-auxiliary-quarantine")
        .join(uuid::Uuid::new_v4().to_string());
    fs::create_dir_all(&quarantine)?;
    let filename = destination
        .file_name()
        .context("Auxiliary path has no filename.")?
        .to_string_lossy();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let previous = destination.with_file_name(format!("{filename}{suffix}"));
        if previous.try_exists()? {
            fs::rename(previous, quarantine.join(format!("{filename}{suffix}")))?;
        }
    }
    recovery.relocate_database(&destination)?;
    let database = Database::open_recovered(recovery).await?;
    stores.install_database(id, destination, repository, database)?;
    if start == Start::Recover {
        invalidate_recovered_credentials(root, app_id, kind)?;
    }
    record(root, app_id, kind, "confirmed")?;
    Ok(())
}

fn invalidate_recovered_credentials(root: &Path, app_id: &str, kind: Kind) -> Result<()> {
    if kind == Kind::Usage {
        return Ok(());
    }
    let mut connection = acquire_write(root, app_id, kind)?;
    let transaction = connection.transaction()?;
    let tables: &[&str] = if kind == Kind::Identity {
        &["app_sessions", "account_challenges", "entry_links"]
    } else {
        &["__konae_ftps_credentials"]
    };
    for table in tables {
        let exists: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
            [table],
            |row| row.get(0),
        )?;
        if !exists {
            continue;
        }
        if kind == Kind::Identity {
            transaction.execute(&format!("DELETE FROM \"{table}\""), [])?;
        } else {
            transaction.execute_batch("DELETE FROM __konae_ftps_credentials WHERE kind='member'; UPDATE __konae_ftps_credentials SET reserved_upload_id=NULL,reserved_at=NULL WHERE reserved_at IS NOT NULL;")?;
        }
    }
    transaction.commit()?;
    connection.verify_read()
}

struct Staging(PathBuf);
impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, time::Duration};

    #[test]
    fn identities_are_distinct_and_paths_cannot_escape_an_app() -> Result<()> {
        let identity_id = identity("app_aux", Kind::Identity)?;
        assert_ne!(identity_id, identity("app_aux", Kind::Usage)?);
        assert_ne!(identity_id, identity("app_other", Kind::Identity)?);
        assert!(identity_id.len() <= 128);
        assert!(path(Path::new("/tmp/fixture"), "../escape", Kind::Secrets).is_err());
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3"]
    async fn auxiliary_heads_override_old_cut_images_and_confirm_recovery_invalidations()
    -> Result<()> {
        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(
            endpoint.starts_with("http://127.0.0.1:"),
            "Test requires loopback S3."
        );
        let config = StorageConfig {
            bootstrap: true,
            s3: crate::file_store::S3Settings {
                endpoint,
                region: "us-east-1".into(),
                path_style: true,
                bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
                access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
            },
            key: Arc::new(konae_backup::CopyKey::derive(
                "auxiliary fixture encryption secret",
            )),
        };
        let root = std::env::temp_dir().join(format!("konae-aux-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = Staging(root.clone());
        let original = root.join("original");
        let recovered = root.join("recovered");
        let old_cut = root.join("old-cut");
        fs::create_dir_all(&original)?;
        fs::create_dir_all(&recovered)?;
        fs::create_dir_all(&old_cut)?;
        let app_id = "app_auxiliary_fixture";
        let settings = crate::Settings::new(
            app_id,
            "Auxiliary fixture",
            "auxiliary",
            &serde_json::json!({"version":1,"visibility":"private"}),
        );
        settings.write(&original).await?;
        settings.write(&recovered).await?;
        fs::create_dir_all(crate::layout::files(&original, app_id))?;
        fs::create_dir_all(crate::layout::files(&recovered, app_id))?;
        fs::write(
            crate::layout::files(&original, app_id).join("index.json"),
            b"[]",
        )?;
        let seed = root.join("main-seed.sqlite");
        Connection::open(&seed)?.execute_batch("CREATE TABLE fixture(value TEXT);")?;
        let main_path = crate::layout::database(&original, app_id);
        let repository = config.repository(app_id)?;
        let database = Database::create(repository.clone(), seed, main_path.clone()).await?;
        let stores = AppRecovery::default();
        assert_eq!(
            enroll_app(&original, &stores, &config, app_id).await.unwrap_err().to_string(),
            format!("App {app_id} has no registered main database."),
        );
        assert!(!has_enrollment(&original, app_id)?);
        stores.install_database(app_id.into(), main_path, repository, database)?;
        assert!(stores.allow_store_change(app_id, "write account").is_err());
        enroll_app(&original, &stores, &config, app_id).await?;
        stores.allow_store_change(app_id, "write account")?;
        for kind in KINDS {
            let fence = open_auxiliary(&original, app_id, kind, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            SqliteSnapshot::pin(&path(&original, app_id, kind)?)?
                .materialize(&old_cut.join(format!("{}.sqlite", kind.name())), || Ok(()))?;
            fence.verify_read()?;
        }
        {
            let connection = acquire_write(&original, app_id, Kind::Identity)?;
            connection.execute_batch("INSERT INTO app_users(id,email,password_hash,created_at) VALUES('confirmed-account','fixture@example.test','fixture',0);
                INSERT INTO app_sessions(token_hash,user_id,expires_at) VALUES('old-session','confirmed-account',9999999999);")?;
        }
        for kind in [Kind::Usage, Kind::Secrets] {
            let connection = acquire_write(&original, app_id, kind)?;
            connection.execute_batch("CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('confirmed-auxiliary');")?;
            super::super::allow_path_store_change(
                &path(&original, app_id, kind)?,
                "write auxiliary",
            )?;
        }
        let replacement = root.join("usage-replacement.sqlite");
        Connection::open(&replacement)?.execute_batch(
            "CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('historical-usage');",
        )?;
        stores
            .database(&identity(app_id, Kind::Usage)?)
            .unwrap()
            .replace_image(replacement)
            .await?;
        let package_root = root.join("package");
        fs::create_dir(&package_root)?;
        fs::write(package_root.join("fixture.txt"), b"saved package")?;
        let packages = config.repository("auxiliary-history-fixture")?;
        let permissions = "a".repeat(64);
        let prepared = packages
            .prepare_app_cut(
                &package_root,
                serde_json::json!({"publishedRevision":1,"permissionsSha256":permissions}),
                1,
                &permissions,
            )
            .await?;
        let encoded = serde_json::to_vec(&prepared)?;
        let mut tampered: serde_json::Value = serde_json::from_slice(&encoded)?;
        tampered["published_revision"] = serde_json::json!(99);
        let tampered = serde_json::from_value(tampered)?;
        assert!(
            packages
                .materialize_prepared(&tampered, &root.join("tampered-package"))
                .await
                .is_err()
        );
        let prepared = serde_json::from_slice(&encoded)?;
        packages
            .materialize_prepared(&prepared, &root.join("materialized-package"))
            .await?;
        assert_eq!(
            fs::read(root.join("materialized-package/fixture.txt"))?,
            b"saved package"
        );
        assert!(!packages.has_head().await?);
        fs::copy(
            crate::installation::database::path(&original),
            crate::installation::database::path(&recovered),
        )?;
        fs::write(
            crate::layout::files(&recovered, app_id).join("index.json"),
            br#"[{"ownerId":"confirmed-account"}]"#,
        )?;
        drop(stores);
        tokio::time::sleep(Duration::from_secs(16)).await;
        fs::remove_dir_all(&original)?;
        for kind in KINDS {
            fs::copy(
                old_cut.join(format!("{}.sqlite", kind.name())),
                path(&recovered, app_id, kind)?,
            )?;
        }
        let stores = AppRecovery::default();
        let repository = config.repository(app_id)?;
        let main_path = crate::layout::database(&recovered, app_id);
        let database = Database::recover(repository.clone(), main_path.clone()).await?;
        stores.install_database(app_id.into(), main_path, repository, database)?;
        recover_app(&recovered, &stores, &config, app_id).await?;
        {
            let connection = open_auxiliary(
                &recovered,
                app_id,
                Kind::Identity,
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            assert_eq!(
                connection.query_row(
                    "SELECT count(*) FROM app_users WHERE id='confirmed-account'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                1
            );
            assert_eq!(
                connection.query_row("SELECT count(*) FROM app_sessions", [], |r| r
                    .get::<_, i64>(0))?,
                0
            );
            connection.verify_read()?;
        }
        let connection = open_auxiliary(
            &recovered,
            app_id,
            Kind::Usage,
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        assert_eq!(
            connection.query_row("SELECT value FROM fixture", [], |r| r.get::<_, String>(0))?,
            "historical-usage"
        );
        drop(connection);
        stores.mark_unavailable(&identity(app_id, Kind::Secrets)?);
        assert!(stores.ensure_available(app_id).is_err());
        assert!(stores.allow_store_change(app_id, "write account").is_err());
        assert!(
            super::super::allow_path_store_change(
                &path(&recovered, app_id, Kind::Identity)?,
                "write account"
            )
            .is_err()
        );
        Ok(())
    }
}
