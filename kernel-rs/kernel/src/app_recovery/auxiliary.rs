use super::{AppRecovery, ProtectedConnection, StorageConfig, Store};
use crate::temporary::TemporaryDirectory;
use anyhow::{Context, Result, ensure};
use konae_backup::{
    SqliteSnapshot,
    database_log::{Database, HeadClaim},
};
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

pub(crate) const KINDS: [Kind; 3] = [Kind::Identity, Kind::Usage, Kind::Secrets];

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
    ensure!(crate::runtime::valid_app_id(app_id), "Invalid app ID for auxiliary storage.");
    Ok(format!("aux-{}-{}", crate::digest(app_id.as_bytes()), kind.name()))
}

pub fn path(root: &Path, app_id: &str, kind: Kind) -> Result<PathBuf> {
    ensure!(crate::runtime::valid_app_id(app_id), "Invalid app ID for auxiliary storage.");
    Ok(match kind {
        Kind::Identity => crate::layout::identity(root, app_id),
        Kind::Usage => crate::layout::usage(root, app_id),
        Kind::Secrets => crate::layout::secrets(root, app_id),
    })
}

pub fn acquire_write(root: &Path, app_id: &str, kind: Kind) -> Result<ProtectedConnection> {
    open_auxiliary(root, app_id, kind, OpenFlags::SQLITE_OPEN_READ_WRITE)
}

pub fn open_auxiliary(root: &Path, app_id: &str, kind: Kind, flags: OpenFlags) -> Result<ProtectedConnection> {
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
    crate::app_data::clear_existing_app_rows(db, &["installation_storage_auxiliary"], app)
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
    connection.verified_read(state)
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
    connection.verified_read(has_enrollment)
}

pub(crate) fn all_confirmed(root: &Path, app_id: &str) -> Result<bool> {
    let connection = crate::installation::database::open(root)?;
    if !crate::table_exists(&connection, "installation_storage_auxiliary")? {
        return connection.verified_read(false);
    }
    let count: usize = connection.query_row(
        "SELECT count(*) FROM installation_storage_auxiliary WHERE app_id=?1 AND state='confirmed'",
        [app_id],
        |row| row.get(0),
    )?;
    connection.verified_read(count == KINDS.len())
}

fn begin_enrollment(root: &Path, app_id: &str) -> Result<()> {
    let mut connection = crate::installation::database::open(root)?;
    let transaction = connection.transaction()?;
    install_catalog(&transaction)?;
    for kind in KINDS {
        transaction.execute(
            "INSERT OR IGNORE INTO installation_storage_auxiliary(app_id,kind,state) VALUES(?1,?2,'pending')",
            params![app_id, kind.name()],
        )?;
    }
    transaction.commit()?;
    connection.verify_read()
}

fn group(stores: &AppRecovery, app_id: &str) -> Result<()> {
    let identities = KINDS.into_iter().map(|kind| Ok((kind, identity(app_id, kind)?))).collect::<Result<Vec<_>>>()?;
    stores.registry().auxiliaries.insert(app_id.into(), identities);
    Ok(())
}

pub async fn enroll_app(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
    claim: HeadClaim,
) -> Result<()> {
    start_app(root, stores, config, app_id, Start::Enroll, claim).await
}

pub async fn recover_app(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
    claim: HeadClaim,
) -> Result<()> {
    open_app(root, stores, config, app_id, claim, false).await
}

pub(crate) async fn open_app(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
    claim: HeadClaim,
    ordinary_reopen: bool,
) -> Result<()> {
    let start = if ordinary_reopen { Start::Reopen } else { Start::Recover };
    start_app(root, stores, config, app_id, start, claim).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    Enroll,
    Recover,
    Reopen,
}

async fn start_app(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    app_id: &str,
    start: Start,
    claim: HeadClaim,
) -> Result<()> {
    group(stores, app_id)?;
    let result = async {
        ensure!(stores.database(app_id).is_some(), "App {app_id} has no registered main database.");
        if start == Start::Enroll {
            for kind in KINDS {
                if catalog_state(root, app_id, kind)?.is_none() {
                    let repository = config.app_repository(root, Store::Auxiliary(app_id, kind))?;
                    if config.may_start_again() {
                        repository.retire_head().await?;
                    } else {
                        ensure!(
                            !repository.has_head().await?,
                            "Auxiliary S3 head exists without an installation catalog entry."
                        );
                    }
                }
            }
            begin_enrollment(root, app_id)?;
        }
        if start == Start::Enroll {
            for kind in KINDS {
                start_one(root, stores, config, app_id, kind, start, claim).await?;
            }
        } else {
            // Finish every open before the caller can tear down a failed group.
            let opens = KINDS.map(|kind| start_one(root, stores, config, app_id, kind, start, claim));
            for result in futures_util::future::join_all(opens).await {
                result?;
            }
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
    claim: HeadClaim,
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
    let repository = config.app_repository(root, Store::Auxiliary(app_id, kind))?;
    // A confirmed store must recover from a current head. Only pending
    // enrollment may test for absence and fall through to local seeding.
    let confirmed = state.as_deref() == Some("confirmed");
    let exists = confirmed || repository.has_head().await?;
    ensure!(state.is_some() || !exists, "Auxiliary S3 head exists without an installation catalog entry.");
    if state.is_none() {
        record(root, app_id, kind, "pending")?;
    }
    let temporary = TemporaryDirectory::create(root, super::leftovers::AUXILIARY_STAGING)?;
    let staging = &temporary.0;
    let restored = staging.join("restored.sqlite");
    let mut recovery = if exists {
        let claim = if start == Start::Recover && claim == HeadClaim::Startup { HeadClaim::ReadOnly } else { claim };
        stores
            .recover_database(&repository, &id, &restored, claim)
            .await
            .with_context(|| format!("Cannot recover auxiliary database {} from its S3 head.", kind.name()))?
    } else {
        if !destination.is_file() {
            ensure!(
                start == Start::Enroll,
                "Pending auxiliary database has no head or local seed. Recovery cannot invent its data."
            );
            fs::create_dir_all(destination.parent().context("Auxiliary path has no parent.")?)?;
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
    // Database::open_recovered verifies the head after relocation.
    let keep_sessions = stores.resumed_database(&recovery);
    // During an ordinary wake the verified remote head supersedes the
    // closed working image. Only crash recovery keeps a persistent quarantine.
    let previous = if start == Start::Reopen { staging.as_path() } else { root };
    super::storage::quarantine_database(previous, super::leftovers::AUXILIARY_QUARANTINE, &destination)?;
    recovery.relocate_database(&destination)?;
    let database = Database::open_recovered(recovery).await?;
    stores.install_database(id, destination, repository, database)?;
    if start == Start::Recover {
        invalidate_recovered_credentials(root, app_id, kind, keep_sessions)?;
    }
    if state.as_deref() != Some("confirmed") {
        record(root, app_id, kind, "confirmed")?;
    }
    Ok(())
}

fn invalidate_recovered_credentials(root: &Path, app_id: &str, kind: Kind, keep_sessions: bool) -> Result<()> {
    let tables: &[&str] = match kind {
        Kind::Usage => return Ok(()),
        Kind::Identity if keep_sessions => &["account_challenges", "entry_links"],
        Kind::Identity => &crate::app_accounts::SESSION_AND_LINK_TABLES,
        Kind::Secrets => &["__konae_ftps_credentials"],
    };
    let needs_write = {
        let reader = open_auxiliary(root, app_id, kind, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut needs_write = false;
        for table in tables {
            if !crate::exact_table_exists(&reader, table)? {
                continue;
            }
            let sql = if kind == Kind::Identity {
                format!(r#"SELECT EXISTS(SELECT 1 FROM "{table}")"#)
            } else {
                "SELECT EXISTS(SELECT 1 FROM __konae_ftps_credentials
                    WHERE kind='member' OR reserved_at IS NOT NULL)"
                    .to_owned()
            };
            if reader.query_row(&sql, [], |row| row.get::<_, bool>(0))? {
                needs_write = true;
                break;
            }
        }
        reader.verified_read(needs_write)?
    };
    if !needs_write {
        return Ok(());
    }

    let mut connection = acquire_write(root, app_id, kind)?;
    let transaction = connection.transaction()?;
    for table in tables {
        if !crate::exact_table_exists(&transaction, table)? {
            continue;
        }
        if kind == Kind::Identity {
            transaction.execute(&format!(r#"DELETE FROM "{table}""#), [])?;
        } else {
            transaction.execute_batch(
                "DELETE FROM __konae_ftps_credentials WHERE kind='member';
                 UPDATE __konae_ftps_credentials SET reserved_upload_id=NULL,reserved_at=NULL
                 WHERE reserved_at IS NOT NULL;",
            )?;
        }
    }
    transaction.commit()?;
    connection.verify_read()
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

    fn loopback_config() -> Result<StorageConfig> {
        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(endpoint.starts_with("http://127.0.0.1:"), "Test requires loopback S3.");
        let config = StorageConfig {
            bootstrap: true,
            s3: crate::file_store::S3Settings {
                endpoint,
                region: "us-east-1".into(),
                path_style: true,
                layout: konae_backup::database_log::BucketLayout::V2,
                bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
                access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
            },
            key: Arc::new(konae_backup::CopyKey::derive("auxiliary fixture encryption secret")),
            copy_objects: None,
        };
        Ok(config)
    }

    #[derive(Debug)]
    struct Interrupt(Arc<std::sync::atomic::AtomicBool>, &'static str);

    impl aws_sdk_s3::config::Intercept for Interrupt {
        fn name(&self) -> &'static str {
            "interrupt a protected database request"
        }

        fn read_before_transmit(
            &self,
            ctx: &aws_sdk_s3::config::interceptors::BeforeTransmitInterceptorContextRef<'_>,
            _: &aws_sdk_s3::config::RuntimeComponents,
            _: &mut aws_sdk_s3::config::ConfigBag,
        ) -> std::result::Result<(), aws_sdk_s3::error::BoxError> {
            if ctx.request().method() == self.1 && self.0.load(std::sync::atomic::Ordering::Acquire) {
                return Err("interrupted S3 request".into());
            }
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3"]
    async fn identity_rechecks_after_interrupted_close_verification() -> Result<()> {
        for kind in KINDS.map(Some).into_iter().chain([None]) {
            for scenario in [Scenario::ExpiredRead, Scenario::UnconfirmedWrite, Scenario::Abandoned] {
                interrupt_database(kind, scenario).await.with_context(|| format!("{kind:?} during {scenario:?}"))?;
            }
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3"]
    async fn an_unconfirmed_attached_commit_returns_each_database_to_its_confirmed_history() -> Result<()> {
        interrupt_database(Some(Kind::Identity), Scenario::Attached).await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3"]
    async fn a_failed_app_reopens_only_while_this_kernel_owns_it() -> Result<()> {
        reopen_after_another_claim(true).await?;
        reopen_after_another_claim(false).await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3"]
    async fn an_abandoned_commit_reopens_as_an_ordinary_open() -> Result<()> {
        let config = loopback_config()?;
        let root = std::env::temp_dir().join(format!("konae-abandoned-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = TemporaryDirectory(root.clone());
        let app = format!("app_{}", uuid::Uuid::new_v4().simple());
        let path = crate::layout::database(&root, &app);
        fs::create_dir_all(path.parent().unwrap())?;
        let seed = root.join("seed.sqlite");
        Connection::open(&seed)?.execute_batch("CREATE TABLE fixture(id INTEGER PRIMARY KEY)")?;
        let repository = config.app_repository(&root, Store::App(&app))?;
        let database = Database::create(repository.clone(), seed, path.clone()).await?;
        let stores = AppRecovery::default();
        stores.install_database(app.clone(), path, repository, database.clone())?;
        drop(database.begin_external_commit().await?);
        assert!(stores.verify_available(&app).await.is_err());
        assert_eq!(stores.failed_apps().await, [app.as_str()]);
        let _ = stores.abort_open(&app, true).await;
        assert!(stores.ordinary_reopen(&app));
        Ok(())
    }

    async fn reopen_after_another_claim(same_volume: bool) -> Result<()> {
        let config = loopback_config()?;
        let root = std::env::temp_dir().join(format!("konae-owner-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = TemporaryDirectory(root.clone());
        let app = format!("app_{}", uuid::Uuid::new_v4().simple());
        let path = crate::layout::database(&root, &app);
        fs::create_dir_all(path.parent().unwrap())?;
        let seed = root.join("seed.sqlite");
        Connection::open(&seed)?.execute_batch("CREATE TABLE fixture(id INTEGER PRIMARY KEY)")?;
        let repository = konae_backup::database_log::Repository::new(
            crate::file_store::s3_client(&config.s3),
            config.s3.bucket.clone(),
            &app,
            config.key.clone(),
            Duration::from_secs(30),
        )?;
        let repository = if same_volume {
            repository.for_app_volume(Some(uuid::Uuid::new_v4()), Duration::from_secs(1))?
        } else {
            repository
        };
        let database = Database::create(repository.clone(), seed, path.clone()).await?;
        let stores = AppRecovery::default();
        stores.install_database(app.clone(), path, repository.clone(), database)?;
        assert!(stores.failed_apps().await.is_empty());
        if !same_volume {
            stores.registry().protected[&app].unavailable.store(true, std::sync::atomic::Ordering::Release);
            assert_eq!(stores.failed_apps().await, [app.as_str()]);
        }
        repository.claim_at_startup().await?;
        let writer = stores.database(&app).unwrap();
        assert!(writer.write(|tx| Ok(tx.execute("INSERT INTO fixture VALUES (1)", [])?)).await.is_err());
        tokio::time::timeout(Duration::from_secs(10), async {
            while !writer.is_stopped() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        assert!(stores.verify_available(&app).await.is_err());
        assert_eq!(stores.failed_apps().await.contains(&app), same_volume);
        if same_volume {
            let _ = stores.abort_open(&app, true).await;
            assert!(stores.ordinary_reopen(&app));
        }
        Ok(())
    }

    #[derive(Clone, Copy, Debug)]
    enum Scenario {
        ExpiredRead,
        UnconfirmedWrite,
        Attached,
        Abandoned,
    }

    async fn interrupt_database(kind: Option<Kind>, scenario: Scenario) -> Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let config = loopback_config()?;
        let root = std::env::temp_dir().join(format!("konae-identity-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = TemporaryDirectory(root.clone());
        let app = format!("app_{}", uuid::Uuid::new_v4().simple());
        let (id, destination) = match kind {
            Some(kind) => (identity(&app, kind)?, path(&root, &app, kind)?),
            None => (app.clone(), crate::layout::database(&root, &app)),
        };
        fs::create_dir_all(destination.parent().unwrap())?;
        let seed = root.join("seed.sqlite");
        Connection::open(&seed)?.execute_batch("CREATE TABLE fixture(id INTEGER PRIMARY KEY)")?;
        let block = Arc::new(AtomicBool::new(false));
        let client = crate::file_store::s3_client(&config.s3);
        let client = aws_sdk_s3::Client::from_conf(
            client
                .config()
                .to_builder()
                .interceptor(Interrupt(
                    block.clone(),
                    match scenario {
                        Scenario::UnconfirmedWrite | Scenario::Attached => "PUT",
                        _ => "GET",
                    },
                ))
                .build(),
        );
        let repository = konae_backup::database_log::Repository::new(
            client,
            config.s3.bucket.clone(),
            &id,
            config.key.clone(),
            Duration::from_secs(30),
        )?
        .for_app_volume(None, Duration::from_secs(1))?;
        let db = Database::create(repository.clone(), seed, destination.clone()).await?;
        let stores = AppRecovery::default();
        let sibling = format!("{app}_sibling");
        for name in std::iter::once(&sibling).chain(kind.map(|_| &app)) {
            let path = crate::layout::database(&root, name);
            let repo = config.app_repository(&root, Store::App(name))?;
            let database = Database::create(repo.clone(), root.join("seed.sqlite"), path.clone()).await?;
            stores.install_database(name.clone(), path, repo, database)?;
        }
        stores.install_database(id.clone(), destination.clone(), repository, db)?;
        if let Some(kind) = kind {
            stores.registry().auxiliaries.insert(app.clone(), vec![(kind, id)]);
        }
        let read = || crate::app_recovery::open_database(&destination, OpenFlags::SQLITE_OPEN_READ_ONLY);
        if matches!(scenario, Scenario::Attached) {
            let main = crate::layout::database(&root, &app);
            let mut writer = crate::app_recovery::open_read_write(&main)?;
            writer.attach_protected(&destination, "other")?;
            block.store(true, Ordering::Release);
            assert!(
                writer
                    .execute_batch(
                        "BEGIN; INSERT INTO main.fixture VALUES(1); INSERT INTO other.fixture VALUES(2); COMMIT;"
                    )
                    .is_err()
            );
            drop(writer);
            block.store(false, Ordering::Release);
            assert!(crate::app_recovery::open_read_only(&main).is_err());
            assert!(read().is_err());
            stores.verify_available(&sibling).await?;
            stores.admit_request(&app, crate::app_recovery::RequiredStores::All).await?;
            for (database, rows) in [(&main, 1), (&destination, 0)] {
                let reader = crate::app_recovery::open_read_only(database)?;
                let count: i64 = reader.query_row("SELECT count(*) FROM fixture", [], |row| row.get(0))?;
                assert_eq!(reader.verified_read(count)?, rows, "{}", database.display());
            }
            return Ok(());
        }
        let writer = crate::app_recovery::open_read_write(&destination)?;
        if !matches!(scenario, Scenario::ExpiredRead) {
            match scenario {
                Scenario::UnconfirmedWrite => {
                    block.store(true, Ordering::Release);
                    assert!(writer.execute("INSERT INTO fixture VALUES (1)", []).is_err());
                }
                Scenario::Abandoned => writer.execute_batch("BEGIN; INSERT INTO fixture VALUES (1)")?,
                Scenario::ExpiredRead | Scenario::Attached => unreachable!(),
            }
            drop(writer);
            block.store(false, Ordering::Release);
            assert!(read().is_err());
            stores.verify_available(&sibling).await?;
            if matches!(scenario, Scenario::UnconfirmedWrite) {
                stores.admit_request(&app, crate::app_recovery::RequiredStores::All).await?;
                let reader = read()?;
                let count: i64 = reader.query_row("SELECT count(*) FROM fixture", [], |row| row.get(0))?;
                assert_eq!(reader.verified_read(count)?, 0);
            } else {
                assert!(stores.admit_request(&app, crate::app_recovery::RequiredStores::All).await.is_err());
            }
            return Ok(());
        }
        writer.execute("INSERT INTO fixture VALUES (1)", [])?;
        block.store(true, Ordering::Release);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(writer.verify_read().is_err());
        drop(writer);
        let neighbor = crate::app_recovery::open_read_write(&crate::layout::database(&root, &sibling))?;
        neighbor.execute("INSERT INTO fixture VALUES (2)", [])?;
        drop(neighbor);
        stores.verify_available(&sibling).await?;
        assert!(read().is_err());
        block.store(false, Ordering::Release);
        stores.ensure_available(&app)?;
        let reader = read()?;
        let row: i64 = reader.query_row("SELECT id FROM fixture LIMIT 1", [], |row| row.get(0))?;
        assert_eq!(reader.verified_read(row)?, 1);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3"]
    async fn auxiliary_heads_override_old_cut_images_and_confirm_recovery_invalidations() -> Result<()> {
        let config = loopback_config()?;
        let root = std::env::temp_dir().join(format!("konae-aux-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = TemporaryDirectory(root.clone());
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
        fs::write(crate::layout::files(&original, app_id).join("index.json"), b"[]")?;
        let seed = root.join("main-seed.sqlite");
        Connection::open(&seed)?.execute_batch("CREATE TABLE fixture(value TEXT);")?;
        let main_path = crate::layout::database(&original, app_id);
        let repository = config.app_repository(&original, Store::App(app_id))?;
        let database = Database::create(repository.clone(), seed, main_path.clone()).await?;
        let stores = AppRecovery::default();
        stores.configure_cache(&original, "16777216")?;
        assert_eq!(
            enroll_app(&original, &stores, &config, app_id, HeadClaim::WhenFree).await.unwrap_err().to_string(),
            format!("App {app_id} has no registered main database."),
        );
        assert!(!has_enrollment(&original, app_id)?);
        assert!(!all_confirmed(&original, app_id)?);
        stores.install_database(app_id.into(), main_path.clone(), repository, database)?;
        assert!(stores.allow_store_change(app_id, "write account").is_err());
        enroll_app(&original, &stores, &config, app_id, HeadClaim::WhenFree).await?;
        assert!(all_confirmed(&original, app_id)?);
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
            connection.execute_batch(
                "CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('confirmed-auxiliary');",
            )?;
            super::super::allow_path_store_change(&path(&original, app_id, kind)?, "write auxiliary")?;
        }
        let mut state = crate::AppState::for_test(&original);
        state.app_recovery = stores.clone();
        let handle = state.app_lifecycle.acquire(app_id, || async { Ok(false) }, || async { Ok(()) }).await?;
        let mut writers = vec![stores.database(app_id).unwrap()];
        for kind in KINDS {
            writers.push(stores.database(&identity(app_id, kind)?).unwrap());
        }
        state.close_idle_writers(std::time::Duration::ZERO).await;
        assert!(writers.iter().all(|db| !db.is_stopped()));
        drop(handle);
        state.close_idle_writers(std::time::Duration::ZERO).await;
        assert!(writers.iter().all(Database::is_stopped));
        assert!(stores.resident_apps().is_empty());
        assert!(stores.ordinary_reopen(app_id));
        let repository = config.app_repository(&original, Store::App(app_id))?;
        let reopened_main = root.join("reopened-main.sqlite");
        assert!(!main_path.exists());
        for kind in KINDS {
            assert!(!path(&original, app_id, kind)?.exists());
        }
        let mut recovery = stores.recover_database(&repository, app_id, &reopened_main, HeadClaim::ReadOnly).await?;
        super::super::storage::quarantine_database(&original, ".test-quarantine", &main_path)?;
        recovery.relocate_database(&main_path)?;
        let database = Database::open_recovered(recovery).await?;
        stores.install_database(app_id.into(), main_path, repository, database)?;
        open_app(&original, &stores, &config, app_id, HeadClaim::ReadOnly, true).await?;
        {
            let connection = open_auxiliary(&original, app_id, Kind::Identity, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let session_count =
                connection.query_row("SELECT count(*) FROM app_sessions", [], |row| row.get::<_, i64>(0))?;
            assert_eq!(connection.verified_read(session_count)?, 1);
        }
        let replacement = root.join("usage-replacement.sqlite");
        Connection::open(&replacement)?
            .execute_batch("CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('historical-usage');")?;
        stores.database(&identity(app_id, Kind::Usage)?).unwrap().replace_image(replacement).await?;
        let package_root = root.join("package");
        fs::create_dir(&package_root)?;
        fs::write(package_root.join("fixture.txt"), b"saved package")?;
        let packages = config.repository(Store::App("auxiliary-history-fixture"))?;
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
        assert!(packages.materialize_prepared(&tampered, &root.join("tampered-package")).await.is_err());
        let prepared = serde_json::from_slice(&encoded)?;
        packages.materialize_prepared(&prepared, &root.join("materialized-package")).await?;
        assert_eq!(fs::read(root.join("materialized-package/fixture.txt"))?, b"saved package");
        assert!(!packages.has_head().await?);
        fs::copy(crate::installation::database::path(&original), crate::installation::database::path(&recovered))?;
        fs::write(
            crate::layout::files(&recovered, app_id).join("index.json"),
            br#"[{"ownerId":"confirmed-account"}]"#,
        )?;
        drop(stores);
        tokio::time::sleep(Duration::from_secs(16)).await;
        fs::remove_dir_all(&original)?;
        for kind in KINDS {
            fs::copy(old_cut.join(format!("{}.sqlite", kind.name())), path(&recovered, app_id, kind)?)?;
        }
        let stores = AppRecovery::default();
        let repository = config.repository(Store::App(app_id))?;
        let main_path = crate::layout::database(&recovered, app_id);
        let database = Database::recover(repository.clone(), main_path.clone()).await?;
        stores.install_database(app_id.into(), main_path, repository, database)?;
        recover_app(&recovered, &stores, &config, app_id, HeadClaim::Startup).await?;
        {
            let connection = open_auxiliary(&recovered, app_id, Kind::Identity, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            assert_eq!(
                connection.query_row("SELECT count(*) FROM app_users WHERE id='confirmed-account'", [], |r| r
                    .get::<_, i64>(0))?,
                1
            );
            assert_eq!(connection.query_row("SELECT count(*) FROM app_sessions", [], |r| r.get::<_, i64>(0))?, 0);
            connection.verify_read()?;
        }
        let connection = open_auxiliary(&recovered, app_id, Kind::Usage, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(
            connection.query_row("SELECT value FROM fixture", [], |r| r.get::<_, String>(0))?,
            "historical-usage"
        );
        drop(connection);
        stores.mark_unavailable(&identity(app_id, Kind::Secrets)?);
        assert!(stores.ensure_available(app_id).is_err());
        assert!(stores.allow_store_change(app_id, "write account").is_err());
        assert!(
            super::super::allow_path_store_change(&path(&recovered, app_id, Kind::Identity)?, "write account").is_err()
        );
        Ok(())
    }
}
