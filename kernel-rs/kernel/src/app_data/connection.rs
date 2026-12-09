
use rusqlite::Connection;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::{LazyLock, Mutex};

pub(crate) fn database_entry_present(path: &Path) -> anyhow::Result<bool> {
    use anyhow::Context;
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("Could not inspect database {}.", path.display())),
    }
}

pub(crate) fn read_optional(path: &Path) -> anyhow::Result<Option<crate::app_recovery::ProtectedConnection>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let connection = crate::app_recovery::open_read_only(path)?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(Some(connection))
}

const MAX_KEPT: usize = 64;
const MAX_KEPT_PER_DATABASE: usize = 8;
const STATEMENT_CACHE: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Profile {
    App,
    FunctionRead,
    FunctionWrite,
}

struct Kept {
    connection: Connection,
    file: FileId,
    kernel_effects: Arc<std::sync::atomic::AtomicBool>,
    profile: Profile,
}

#[derive(Default)]
struct Pool {
    by_path: HashMap<PathBuf, Vec<Kept>>,
    order: VecDeque<PathBuf>,
    total: usize,
}

static POOL: LazyLock<Mutex<Pool>> = LazyLock::new(Mutex::default);

fn pool() -> std::sync::MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(not(unix))]
type FileId = ();

#[cfg(unix)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|metadata| (metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn file_id(_path: &Path) -> Option<FileId> {
    None
}

pub struct AppConnection {
    connection: Option<Connection>,
    path: PathBuf,
    file: Option<FileId>,
    kernel_effects: Arc<std::sync::atomic::AtomicBool>,
    durability: Option<crate::app_recovery::ConnectionGuard>,
}

impl AppConnection {
    pub(crate) fn kernel_effect_token(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.kernel_effects.clone()
    }
}

pub(crate) fn with_kernel_effect_access<T>(token: &Arc<std::sync::atomic::AtomicBool>, work: impl FnOnce() -> T) -> T {
    token.store(true, std::sync::atomic::Ordering::SeqCst);
    struct Reset(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Reset {
        fn drop(&mut self) { self.0.store(false, std::sync::atomic::Ordering::SeqCst); }
    }
    let _reset = Reset(token.clone());
    work()
}

impl std::ops::Deref for AppConnection {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.connection.as_ref().expect("held until drop")
    }
}

impl std::ops::DerefMut for AppConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        self.connection.as_mut().expect("held until drop")
    }
}

impl Drop for AppConnection {
    fn drop(&mut self) {
        if let Some(durability) = self.durability.take() {
            let can_finish = self.connection.as_ref().is_some_and(Connection::is_autocommit);
            if let Some(connection) = self.connection.as_ref() {
                durability.uninstall_wal_hook(connection);
            }
            drop(self.connection.take());
            if can_finish {
                durability.finish();
            }
            return;
        }
        let (Some(connection), Some(file)) = (self.connection.take(), self.file) else { return };
        if !connection.is_autocommit() {
            return;
        }
        give_back(
            &self.path,
            Kept {
                connection,
                file,
                kernel_effects: self.kernel_effects.clone(),
                profile: Profile::App,
            },
        );
    }
}

pub fn open(path: &Path) -> anyhow::Result<AppConnection> {
    let (connection, kernel_effects, durability, file) = if crate::app_recovery::protects_path(path) {
        let protected = crate::app_recovery::open_read_write(path)?;
        let (connection, durability) = protected.into_parts();
        let token = configure_connection(&connection)?;
        (connection, token, durability, None)
    } else {
        let before = file_id(path);
        match before.and_then(|file| take(path, file, Profile::App)) {
            Some(kept) => (kept.connection, kept.kernel_effects, None, Some(kept.file)),
            None => {
                let connection = Connection::open(path)?;
                let token = configure_connection(&connection)?;
                let file = before.filter(|expected| file_id(path) == Some(*expected));
                (connection, token, None, file)
            }
        }
    };
    crate::app_data::arm_deadline(&connection)?;
    unsafe { rusqlite::ffi::sqlite3_set_last_insert_rowid(connection.handle(), 0) };
    Ok(AppConnection {
        connection: Some(connection),
        path: path.to_owned(),
        file,
        kernel_effects,
        durability,
    })
}

fn configure_connection(connection: &Connection) -> anyhow::Result<Arc<std::sync::atomic::AtomicBool>> {
    let token = Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::app_data::restrict_app_database(connection, token.clone())?;
    connection.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
    Ok(token)
}

pub(crate) fn identity_reader(path: &Path) -> rusqlite::Result<crate::app_recovery::ProtectedConnection> {
    crate::installation::database::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
}

struct IdleIdentityReader {
    path: PathBuf,
    file: FileId,
    db: crate::app_recovery::ProtectedConnection,
}

static IDENTITY_READERS: Mutex<VecDeque<IdleIdentityReader>> = Mutex::new(VecDeque::new());

pub(crate) fn read_current_identity<T>(
    path: &Path,
    read: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let Some(file) = file_id(path).filter(|_| !crate::app_recovery::protects_path(path)) else {
        let db = identity_reader(path)?;
        return read(&db);
    };
    let kept = {
        let mut readers = IDENTITY_READERS.lock().unwrap_or_else(|error| error.into_inner());
        readers.iter().rposition(|entry| entry.path == path && entry.file == file)
            .and_then(|index| readers.remove(index))
    };
    let db = match kept {
        Some(kept) => kept.db,
        None => identity_reader(path)?,
    };
    let result = read(&db);
    if result.is_ok() && db.is_autocommit() && !db.has_recovery_guard() && file_id(path) == Some(file) {
        let evicted = {
            let mut readers = IDENTITY_READERS.lock().unwrap_or_else(|error| error.into_inner());
            readers.push_back(IdleIdentityReader { path: path.to_owned(), file, db });
            (readers.len() > MAX_KEPT).then(|| readers.pop_front()).flatten()
        };
        drop(evicted);
    }
    result
}

pub(crate) struct FunctionPoolSlot {
    path: PathBuf,
    file: FileId,
    profile: Profile,
}

impl FunctionPoolSlot {
    pub(crate) fn eligible(path: &Path, read_only: bool) -> Option<Self> {
        if crate::app_recovery::protects_path(path) {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            file: file_id(path)?,
            profile: if read_only {
                Profile::FunctionRead
            } else {
                Profile::FunctionWrite
            },
        })
    }

    pub(crate) fn take(&self) -> Option<(Connection, Arc<std::sync::atomic::AtomicBool>)> {
        let kept = take(&self.path, self.file, self.profile)?;
        Some((kept.connection, kept.kernel_effects))
    }

    pub(crate) fn give_back(
        self,
        connection: Connection,
        receipts: Arc<std::sync::atomic::AtomicBool>,
    ) {
        if file_id(&self.path) == Some(self.file) {
            give_back(
                &self.path,
                Kept {
                    connection,
                    file: self.file,
                    kernel_effects: receipts,
                    profile: self.profile,
                },
            );
        }
    }
}

fn take(path: &Path, file: FileId, profile: Profile) -> Option<Kept> {
    let mut pool = pool();
    let pool = &mut *pool;
    let kept = pool.by_path.get_mut(path)?;
    if kept.iter().any(|kept| kept.file != file) {
        pool.total -= kept.len();
        pool.by_path.remove(path);
        pool.order.retain(|other| other != path);
        return None;
    }
    let index = kept.iter().rposition(|entry| entry.profile == profile)?;
    let connection = kept.remove(index);
    pool.total -= 1;
    Some(connection)
}

fn give_back(path: &Path, connection: Kept) {
    let mut evicted = Vec::new();
    {
        let mut pool = pool();
        let pool = &mut *pool;
        let kept = pool.by_path.entry(path.to_owned()).or_default();
        if kept.len() >= MAX_KEPT_PER_DATABASE {
            evicted.push(connection);
        } else {
            kept.push(connection);
            pool.total += 1;
        }
        pool.order.retain(|other| other != path);
        pool.order.push_back(path.to_owned());
        while pool.total > MAX_KEPT {
            let Some(oldest) = pool.order.pop_front() else { break };
            if let Some(dropped) = pool.by_path.remove(&oldest) {
                pool.total -= dropped.len();
                evicted.extend(dropped);
            }
        }
    }
    drop(evicted);
}

pub fn forget(path: &Path) {
    let dropped = {
        let mut pool = pool();
        pool.order.retain(|other| other != path);
        let dropped = pool.by_path.remove(path);
        pool.total -= dropped.as_ref().map_or(0, Vec::len);
        dropped
    };
    drop(dropped);
    let expired = {
        let mut readers = IDENTITY_READERS.lock().unwrap_or_else(|error| error.into_inner());
        let mut expired = Vec::new();
        let mut index = 0;
        while index < readers.len() {
            if readers[index].path == path {
                expired.extend(readers.remove(index));
            } else {
                index += 1;
            }
        }
        expired
    };
    drop(expired);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!("konae-app-db-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        directory.join("database.sqlite")
    }

    fn count(path: &Path) -> i64 {
        open(path).unwrap().query_row("SELECT count(*) FROM t", [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn a_kept_connection_is_lent_again() {
        let path = scratch("lent");
        crate::initialize_database(&path).unwrap();
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
        assert_eq!(count(&path), 0);
        assert_eq!(pool().by_path.get(&path).map(Vec::len), Some(1));
        assert_eq!(count(&path), 0);
        assert_eq!(pool().by_path.get(&path).map(Vec::len), Some(1), "the same connection came back");
        forget(&path);
        assert!(!pool().by_path.contains_key(&path));
    }

    #[test]
    fn a_file_renamed_over_the_path_is_read_and_not_the_old_one() {
        let path = scratch("renamed");
        crate::initialize_database(&path).unwrap();
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
        assert_eq!(count(&path), 0);
        let replacement = path.with_extension("next.sqlite");
        Connection::open(&replacement).unwrap().execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1), (2)").unwrap();
        crate::replace_database_file(&replacement, &path).unwrap();
        assert_eq!(count(&path), 2, "the kept connection to the old file is not lent");
    }

    #[test]
    fn a_borrower_does_not_see_the_last_insert_of_an_earlier_one() {
        let path = scratch("rowid");
        crate::initialize_database(&path).unwrap();
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
        open(&path).unwrap().execute("INSERT INTO t VALUES (1)", []).unwrap();
        let connection = open(&path).unwrap();
        connection.execute("UPDATE t SET x = 2", []).unwrap();
        assert_eq!(connection.last_insert_rowid(), 0);
        drop(connection);
        forget(&path);
    }

    #[test]
    fn a_closed_wal_database_opens_read_only() {
        let path = scratch("read-only");
        crate::initialize_database(&path).unwrap();
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1)").unwrap();
        assert_eq!(count(&path), 1);
        forget(&path);
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        assert!(!Path::new(&wal).exists(), "the last close removes the log");
        let reader = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(reader.query_row("SELECT count(*) FROM t", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn a_kept_connection_starts_a_new_deadline() {
        let path = scratch("deadline");
        crate::initialize_database(&path).unwrap();
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
        assert_eq!(count(&path), 0);
        std::thread::sleep(std::time::Duration::from_millis(2100));
        assert_eq!(count(&path), 0, "a deadline set by the first borrow does not interrupt the second");
        forget(&path);
    }
}
