use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

pub use crate::app_recovery::ProtectedConnection;

pub const FILE: &str = "konae.sqlite";
pub const LEGACY: &[&str] = &[
    "owners.sqlite", "mcp.sqlite", "mail.sqlite", "transfers.sqlite", "mcp-app-oauth.sqlite",
];
const TEMP: &str = ".konae-migration.sqlite";
const MARKER: &str = ".konae-migration.json";

pub fn path(root: &Path) -> PathBuf { root.join(FILE) }

pub fn open(root: &Path) -> rusqlite::Result<ProtectedConnection> {
    open_path(path(root))
}

pub fn open_path(path: impl AsRef<Path>) -> rusqlite::Result<ProtectedConnection> {
    open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)
}

pub fn open_with_flags(path: impl AsRef<Path>, flags: OpenFlags) -> rusqlite::Result<ProtectedConnection> {
    let connection = crate::app_recovery::open_database(path.as_ref(), flags)
        .map_err(|error| rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR), Some(format!("{error:#}"))))?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(connection)
}

pub async fn read<T: Send + 'static>(
    state: &crate::AppState,
    work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
) -> Result<T> {
    let path = path(&state.data_root);
    if let Some(database) = state.app_recovery.database_for_path(&path)? {
        let _local_read = database.begin_local_read().await;
        return database.read(work).await;
    }

    tokio::task::spawn_blocking(move || {
        let connection = open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let result = work(&connection)?;
        connection.verify_read()?;
        Ok(result)
    }).await?
}

pub async fn transaction<T: Send + 'static>(
    state: &crate::AppState,
    work: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
) -> Result<T> {
    let path = path(&state.data_root);
    if let Some(database) = state.app_recovery.database_for_path(&path)? {
        return database.write(work).await;
    }

    tokio::task::spawn_blocking(move || {
        let mut connection = open_path(path)?;
        let transaction = local_write_transaction(&mut connection)?;
        let result = work(&transaction)?;
        transaction.commit()?;
        Ok(result)
    }).await?
}

fn local_write_transaction(connection: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    connection.transaction_with_behavior(TransactionBehavior::Immediate)
}

fn quoted(name: &str) -> String { format!("\"{}\"", name.replace('"', "\"\"")) }

/// The caller holds the installation lock before any module opens its store.
/// Interrupted copies restart from the unchanged originals.
pub fn migrate(root: &Path) -> Result<()> {
    std::fs::create_dir_all(root)?;
    let sources: Vec<_> = LEGACY.iter().filter(|name| root.join(name).exists()).copied().collect();
    if path(root).exists() {
        if !sources.is_empty() {
            let existing = Connection::open_with_flags(path(root), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            existing.busy_timeout(std::time::Duration::from_secs(5))?;
            ensure!(crate::table_exists(&existing, "__konae_installation_migration")?
                && existing.query_row("SELECT count(*) FROM __konae_installation_migration WHERE version=1", [], |row| row.get::<_, i64>(0))? == 1,
                "konae.sqlite already exists beside legacy databases without a completed migration record. Preserve both and resolve the destination before starting.");
        }
        return Ok(());
    }
    if sources.is_empty() { return Ok(()); }
    let marker = root.join(MARKER);
    std::fs::write(&marker, serde_json::to_vec(&sources)?)?;
    std::fs::File::open(&marker)?.sync_all()?;
    let temporary = root.join(TEMP);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let file = root.join(format!("{TEMP}{suffix}"));
        match std::fs::remove_file(file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    let mut target = Connection::open(&temporary)?;
    target.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA foreign_keys=OFF;")?;
    let transaction = target.transaction()?;
    for source in sources {
        copy_source(&transaction, &root.join(source)).with_context(|| format!("Cannot consolidate {source}. The original databases are unchanged."))?;
    }
    let integrity: String = transaction.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    ensure!(integrity == "ok", "Consolidated installation failed integrity_check: {integrity}");
    ensure!(!transaction.prepare("PRAGMA foreign_key_check")?.query([])?.next()?.is_some(),
        "Consolidated installation has foreign key violations.");
    transaction.execute_batch("CREATE TABLE __konae_installation_migration(version INTEGER PRIMARY KEY); INSERT INTO __konae_installation_migration VALUES(1)")?;
    transaction.commit()?;
    target.close().map_err(|(_, error)| error)?;
    std::fs::File::open(&temporary)?.sync_all()?;
    std::fs::rename(&temporary, path(root))?;
    std::fs::File::open(root)?.sync_all()?;
    std::fs::remove_file(marker)?;
    Ok(())
}

fn copy_source(target: &Connection, path: &Path) -> Result<()> {
    let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.busy_timeout(std::time::Duration::from_secs(5))?;
    source.execute_batch("BEGIN")?;
    let integrity: String = source.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    ensure!(integrity == "ok", "Source failed integrity_check: {integrity}");
    let version: i64 = source.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    ensure!(version == 0, "Unsupported legacy schema version {version}.");
    let objects = source.prepare("SELECT type, name, sql FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' AND sql IS NOT NULL ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 ELSE 2 END, name")?
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (kind, name, sql) in objects {
        let collision: bool = target.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1)", [&name], |row| row.get(0))?;
        ensure!(!collision, "Schema object {name} collides with another installation store.");
        target.execute_batch(&sql)?;
        if kind != "table" { continue; }
        let table = quoted(&name);
        let columns = source.prepare(&format!("PRAGMA table_xinfo({table})"))?
            .query_map([], |row| Ok((row.get::<_, String>(1)?, row.get::<_, i64>(6)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?.into_iter()
            .filter(|(_, hidden)| *hidden == 0).map(|(name, _)| quoted(&name)).collect::<Vec<_>>();
        ensure!(!columns.is_empty(), "Table {name} has no stored columns.");
        let list = columns.join(",");
        let mut read = source.prepare(&format!("SELECT {list} FROM {table}"))?;
        let mut rows = read.query([])?;
        let placeholders = vec!["?"; columns.len()].join(",");
        let mut insert = target.prepare(&format!("INSERT INTO {table} ({list}) VALUES ({placeholders})"))?;
        let mut count = 0i64;
        while let Some(row) = rows.next()? {
            let values = (0..columns.len()).map(|index| row.get::<_, rusqlite::types::Value>(index)).collect::<rusqlite::Result<Vec<_>>>()?;
            insert.execute(rusqlite::params_from_iter(values))?;
            count += 1;
        }
        let copied: i64 = target.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0))?;
        ensure!(copied == count, "Table {name} row count differs after migration.");
        let comparison = format!("SELECT {list} FROM {table} ORDER BY {list}");
        let mut original_query = source.prepare(&comparison)?;
        let mut copied_query = target.prepare(&comparison)?;
        let mut original_rows = original_query.query([])?;
        let mut copied_rows = copied_query.query([])?;
        while let Some(original) = original_rows.next()? {
            let copied = copied_rows.next()?.context("Copied table lost a row.")?;
            for index in 0..columns.len() {
                ensure!(original.get::<_, rusqlite::types::Value>(index)? == copied.get::<_, rusqlite::types::Value>(index)?,
                    "Table {name} has different values after migration.");
            }
        }
    }
    if crate::table_exists(&source, "sqlite_sequence")? {
        let sequences = source.prepare("SELECT name,seq FROM sqlite_sequence")?
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (name, sequence) in sequences {
            if target.execute("UPDATE sqlite_sequence SET seq=?2 WHERE name=?1", rusqlite::params![name, sequence])? == 0 {
                target.execute("INSERT INTO sqlite_sequence(name,seq) VALUES(?1,?2)", rusqlite::params![name, sequence])?;
            }
        }
    }
    source.execute_batch("ROLLBACK")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_retains_sources_and_restarts_after_a_collision() {
        let root = std::env::temp_dir().join(format!("konae-consolidate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let owners = Connection::open(root.join("owners.sqlite")).unwrap();
        owners.execute_batch("CREATE TABLE people(id TEXT PRIMARY KEY); INSERT INTO people VALUES('owner'); CREATE INDEX people_id ON people(id)").unwrap();
        let mcp = Connection::open(root.join("mcp.sqlite")).unwrap();
        mcp.execute_batch("CREATE TABLE people(id TEXT)").unwrap();
        assert!(migrate(&root).unwrap_err().to_string().contains("Cannot consolidate"));
        assert!(!path(&root).exists());
        mcp.execute_batch("PRAGMA foreign_keys=OFF; DROP TABLE people; CREATE TABLE projects(id TEXT PRIMARY KEY, owner TEXT REFERENCES people(id)); INSERT INTO projects VALUES('app', 'owner')").unwrap();
        migrate(&root).unwrap();
        let db = open(&root).unwrap();
        assert_eq!(db.query_row("SELECT owner FROM projects", [], |row| row.get::<_, String>(0)).unwrap(), "owner");
        assert_eq!(owners.query_row("SELECT count(*) FROM people", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
        migrate(&root).unwrap();
        drop((db, owners, mcp));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn local_write_transactions_acquire_the_writer_lock_before_running_work() {
        let path = std::env::temp_dir().join(format!("konae-immediate-{}.sqlite", uuid::Uuid::new_v4()));
        let mut first = Connection::open(&path).unwrap();
        let mut second = Connection::open(&path).unwrap();
        first.busy_timeout(std::time::Duration::from_millis(20)).unwrap();
        second.busy_timeout(std::time::Duration::from_millis(20)).unwrap();
        first.execute_batch("CREATE TABLE value (n INTEGER)").unwrap();
        let transaction = local_write_transaction(&mut first).unwrap();
        assert!(local_write_transaction(&mut second).is_err());
        drop(transaction);
        local_write_transaction(&mut second).unwrap().rollback().unwrap();
        drop((first, second));
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3 from tests/smoke/with-minio.py"]
    async fn installation_database_routes_by_path_and_waits_for_the_writer() -> Result<()> {
        use crate::app_recovery::storage::INSTALLATION_ID;
        use crate::file_store::{S3Settings, s3_client};
        use konae_backup::database_log::{Database, Repository};
        use std::{sync::Arc, time::Duration};

        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(url::Url::parse(&endpoint)?.host_str() == Some("127.0.0.1"), "Test requires loopback S3.");
        let settings = S3Settings {
            endpoint,
            region: "us-east-1".into(),
            bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
            access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
            secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
            path_style: true,
        };
        let key = Arc::new(konae_backup::CopyKey::derive("installation database test fixture"));
        let protect = async |state: &crate::AppState, destination: PathBuf| -> Result<Database> {
            let seed = state.data_root.join("seed.sqlite");
            Connection::open(&seed)?.execute_batch("CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('protected');")?;
            std::fs::create_dir_all(destination.parent().context("Database path needs a parent.")?)?;
            let repository = Repository::new(
                s3_client(&settings), settings.bucket.clone(),
                &format!("test-installation-{}", uuid::Uuid::new_v4().simple()),
                key.clone(), Duration::from_secs(15),
            )?;
            let database = Database::create(repository.clone(), seed, destination.clone()).await?;
            state.app_recovery.install_database(INSTALLATION_ID.into(), destination, repository, database.clone())?;
            Ok(database)
        };

        let legacy = crate::accounts::tests::fixture(crate::auth::Verification::Local, false);
        let app = protect(&legacy.state, crate::layout::database(&legacy.root, INSTALLATION_ID)).await?;
        transaction(&legacy.state, |tx| {
            tx.execute_batch("CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('installation');")?;
            Ok(())
        }).await?;
        let value = |db: &Connection| -> Result<String> {
            Ok(db.query_row("SELECT value FROM fixture", [], |row| row.get(0))?)
        };
        assert_eq!(read(&legacy.state, value).await?, "installation");
        assert_eq!(app.read(value).await?, "protected");

        let installed = crate::accounts::tests::fixture(crate::auth::Verification::Local, false);
        let database = protect(&installed.state, path(&installed.root)).await?;
        let writer = database.begin_external_commit().await?;
        let owner_read = read(&installed.state, value);
        tokio::pin!(owner_read);
        assert!(tokio::time::timeout(Duration::from_millis(100), &mut owner_read).await.is_err());
        writer.finish();
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), owner_read).await??, "protected");
        Ok(())
    }
}

/// Owns the recovery writer for one offline installation operation.
pub struct OfflineStore {
    _lock: std::fs::File,
    _recovery: crate::app_recovery::AppRecovery,
}

pub async fn offline(root: &Path) -> Result<OfflineStore> {
    let lock = crate::file_store::hold_kernel_lock(root)?;
    let config = crate::app_recovery::StorageConfig::from_env()?;
    crate::app_recovery::storage::validate_admission(root, config.as_ref())?;
    if config.as_ref().is_none_or(|config| config.bootstrap) {
        migrate(root)?;
        drop(open(root)?);
        super::source_objects::bootstrap_all(root).await?;
        if let Some(config) = config.as_ref() { super::configuration::bootstrap(root, config).await?; }
    }
    let recovery = crate::app_recovery::AppRecovery::default();
    crate::app_recovery::start_installation(root, &recovery).await?;
    if let Some(config) = config.as_ref() {
        if crate::installation::historical_restore::resume(root, &recovery, config).await? {
            anyhow::bail!("Historical restore completed. Repeat the command with the recovered installation.");
        }
    }
    if let Some(config) = config.as_ref() { super::configuration::restore(root, config).await?; }
    Ok(OfflineStore { _lock: lock, _recovery: recovery })
}

/// Transfer payloads and in-flight grants cannot outlive recovery of their metadata.
pub fn retire_recovered_work(root: &Path, installation: &super::Installation) -> Result<()> {
    let mut db = open(root)?;
    let tx = db.transaction()?;
    for table in ["transfers", "app_oauth_codes", "app_oauth_tokens"] {
        if crate::table_exists(&tx, table)? { tx.execute(&format!("DELETE FROM {table}"), [])?; }
    }
    (installation.retire_work)(&tx)?;
    if crate::table_exists(&tx, "jobs")? {
        tx.execute("UPDATE jobs SET state='failed', error_kind='delivery-uncertain', link_nonce=NULL, link_sealed=NULL,
            leased_until=NULL WHERE state='pending' AND leased_until IS NOT NULL", [])?;
    }
    tx.commit()?;
    Ok(())
}
