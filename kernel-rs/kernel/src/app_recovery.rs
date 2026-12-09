pub mod auxiliary;
pub(crate) mod config;
pub mod repository;
pub mod storage;
pub use storage::{StorageConfig, start_installation};

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail, ensure};
use konae_backup::database_log::{Database, ExternalCommitGuard};
use rusqlite::{Connection, OpenFlags, config::DbConfig, ffi};
use tokio::sync::OwnedRwLockReadGuard;

#[derive(Clone, Default)]
pub struct AppRecovery {
    protected: Arc<Mutex<HashMap<String, Arc<ProtectedApp>>>>,
    blocked: Arc<Mutex<HashSet<String>>>,
    auxiliaries: Arc<Mutex<HashMap<String, Vec<String>>>>,
}

struct ProtectedApp {
    id: String,
    repository: konae_backup::database_log::Repository,
    database: Database,
    runtime: tokio::runtime::Handle,
    unavailable: AtomicBool,
    store_group: Mutex<Option<Vec<Weak<ProtectedApp>>>>,
    reader_generation: uuid::Uuid,
}

static PROTECTED_DATABASES: OnceLock<Mutex<HashMap<PathBuf, Weak<ProtectedApp>>>> = OnceLock::new();

fn protected_databases() -> &'static Mutex<HashMap<PathBuf, Weak<ProtectedApp>>> {
    PROTECTED_DATABASES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) struct ConnectionGuard {
    external: Option<ExternalCommitGuard>,
    app: Arc<ProtectedApp>,
    wal_hook: Option<Box<WalHookContext>>,
    attached: Vec<ConnectionGuard>,
}

struct WalHookContext {
    databases: HashMap<String, Arc<ProtectedApp>>,
}

unsafe extern "C" fn confirm_wal_commit(
    context: *mut std::ffi::c_void,
    _database: *mut ffi::sqlite3,
    name: *const std::ffi::c_char,
    frames: std::ffi::c_int,
) -> std::ffi::c_int {
    if frames <= 0 {
        return ffi::SQLITE_OK;
    }
    let context = unsafe { &*context.cast::<WalHookContext>() };
    let name = unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy();
    let Some(app) = context.databases.get(name.as_ref()) else {
        return ffi::SQLITE_OK;
    };
    let database = app.database.clone();
    let runtime = app.runtime.clone();
    let frame_count = frames as u32;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        blocking_runtime(runtime, async move {
            database.confirm_external_commit(frame_count, None).await
        })
    }));
    match result {
        Ok(Ok(_)) => ffi::SQLITE_OK,
        Ok(Err(error)) => {
            app.unavailable.store(true, Ordering::Release);
            eprintln!(
                "Could not confirm SQLite commit for app {}: {error:#}",
                app.id
            );
            ffi::SQLITE_ERROR
        }
        Err(_) => {
            app.unavailable.store(true, Ordering::Release);
            eprintln!("SQLite commit confirmation panicked for app {}.", app.id);
            ffi::SQLITE_ERROR
        }
    }
}

impl ConnectionGuard {
    pub(crate) fn uninstall_wal_hook(&self, connection: &Connection) {
        if self.wal_hook.is_some() {
            unsafe {
                ffi::sqlite3_wal_hook(connection.handle(), None, std::ptr::null_mut());
            }
        }
    }

    pub(crate) fn finish(mut self) {
        for attached in self.attached.drain(..) {
            attached.finish();
        }
        let verified = blocking_runtime(self.app.runtime.clone(), {
            let database = self.app.database.clone();
            async move { database.verify_reader().await }
        });
        if verified.is_ok() && self.app.is_ready() {
            if let Some(external) = self.external.take() {
                external.finish();
            }
        } else {
            self.app.unavailable.store(true, Ordering::Release);
        }
    }
}

pub struct ProtectedConnection {
    connection: Option<Connection>,
    guard: Option<ConnectionGuard>,
    read_fence: Option<Arc<ProtectedApp>>,
    _local_read: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
    protected_reader: Option<Arc<ProtectedApp>>,
}

impl ProtectedConnection {
    pub(crate) fn has_recovery_guard(&self) -> bool {
        self.guard.is_some() || self._local_read.is_some() || self.read_fence.is_some()
    }

    pub fn open_in_memory() -> rusqlite::Result<Self> {
        Ok(Self {
            connection: Some(Connection::open_in_memory()?),
            guard: None,
            read_fence: None,
            _local_read: None,
            protected_reader: None,
        })
    }

    pub(crate) fn unguarded(connection: Connection) -> Self {
        Self {
            connection: Some(connection),
            guard: None,
            read_fence: None,
            _local_read: None,
            protected_reader: None,
        }
    }

    pub(crate) fn into_unguarded(mut self) -> Option<Connection> {
        if self.guard.is_some() || self.read_fence.is_some() || self.protected_reader.is_some() {
            return None;
        }
        self.connection.take()
    }

    pub fn attach_protected(&mut self, path: &Path, name: &str) -> Result<()> {
        ensure!(
            name != "main"
                && name != "temp"
                && !name.is_empty()
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
            "Invalid attached database name."
        );
        ensure!(
            self.is_autocommit(),
            "Attach a protected database before beginning a transaction."
        );
        let app = protected_databases()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&normalized_path(path)?)
            .and_then(Weak::upgrade);
        let attached = if let Some(app) = app {
            ensure!(
                path.is_file(),
                "Protected attached database is missing; recover its S3 head before opening it."
            );
            if let Some(guard) = self.guard.as_ref() {
                ensure!(
                    !Arc::ptr_eq(&guard.app, &app)
                        && !guard.attached.iter().any(|g| Arc::ptr_eq(&g.app, &app)),
                    "Reuse the existing SQLite schema instead of attaching the same protected database twice."
                );
            }
            ensure!(
                app.is_ready(),
                "Attached database has no valid S3 writer lease."
            );
            let database = app.database.clone();
            let external = blocking_runtime(app.runtime.clone(), async move {
                database.begin_external_commit().await
            })?;
            Some(ConnectionGuard {
                external: Some(external),
                app,
                wal_hook: None,
                attached: Vec::new(),
            })
        } else {
            None
        };
        if let Err(failure) = self.execute(
            &format!("ATTACH DATABASE ?1 AS \"{name}\""),
            [path.to_string_lossy()],
        ) {
            if let Some(guard) = attached {
                guard.finish();
            }
            return Err(failure.into());
        }
        if let Some(attached) = attached {
            self.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
            let app = attached.app.clone();
            let guard = if self.guard.is_some() {
                let guard = self.guard.as_mut().expect("existing guard");
                guard.attached.push(attached);
                guard
            } else {
                self.guard.insert(attached)
            };
            let mut context = Box::new(WalHookContext {
                databases: guard
                    .wal_hook
                    .as_ref()
                    .map(|hook| hook.databases.clone())
                    .unwrap_or_default(),
            });
            context.databases.insert(name.into(), app);
            let connection = self.connection.as_ref().expect("connection is open");
            unsafe {
                ffi::sqlite3_wal_hook(
                    connection.handle(),
                    Some(confirm_wal_commit),
                    (&mut *context as *mut WalHookContext).cast(),
                );
            }
            guard.wal_hook = Some(context);
        }
        Ok(())
    }

    pub fn verify_read(&self) -> Result<()> {
        let mut apps = Vec::new();
        if let Some(guard) = self.guard.as_ref() {
            apps.push(&guard.app);
            apps.extend(guard.attached.iter().map(|guard| &guard.app));
        } else if let Some(app) = self.read_fence.as_ref() {
            apps.push(app);
        }
        for app in apps {
            ensure!(
                app.is_ready(),
                "Database {} has no valid S3 writer lease.",
                app.id
            );
            let database = app.database.clone();
            if let Err(failure) = blocking_runtime(app.runtime.clone(), async move {
                database.verify_reader().await
            }) {
                app.unavailable.store(true, Ordering::Release);
                return Err(failure);
            }
        }
        Ok(())
    }

    pub(crate) fn read_revision(&self) -> Result<Option<(uuid::Uuid, konae_backup::database_log::ReadRevision)>> {
        let Some(app) = &self.protected_reader else { return Ok(None); };
        ensure!(
            app.is_ready(),
            "Database {} has no valid S3 writer lease.",
            app.id
        );
        let database = app.database.clone();
        let revision = blocking_runtime(app.runtime.clone(), async move { database.read_revision().await })?;
        Ok(Some((app.reader_generation, revision)))
    }

    pub(crate) fn into_parts(mut self) -> (Connection, Option<ConnectionGuard>) {
        let connection = self.connection.take().expect("connection is open");
        let guard = self.guard.take();
        (connection, guard)
    }
}

impl Deref for ProtectedConnection {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.connection.as_ref().expect("connection is open")
    }
}

impl DerefMut for ProtectedConnection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.connection.as_mut().expect("connection is open")
    }
}

impl Drop for ProtectedConnection {
    fn drop(&mut self) {
        if let (Some(connection), Some(guard)) = (self.connection.as_ref(), self.guard.as_ref()) {
            guard.uninstall_wal_hook(connection);
        }
        let can_finish = self
            .connection
            .as_ref()
            .is_some_and(Connection::is_autocommit);
        drop(self.connection.take());
        if can_finish {
            if let Some(guard) = self.guard.take() {
                guard.finish();
            } else if let Some(app) = self.read_fence.as_ref() {
                let result = blocking_runtime(app.runtime.clone(), {
                    let database = app.database.clone();
                    async move { database.verify_reader().await }
                });
                if result.is_err() {
                    app.unavailable.store(true, Ordering::Release);
                }
            }
        }
        drop(self.guard.take());
    }
}

enum ReadVerification {
    Connection,
    Response,
}

pub(crate) struct CopyReadFence(Arc<ProtectedApp>);

impl CopyReadFence {
    pub(crate) async fn verify(self) -> Result<()> {
        let app = self.0;
        ensure!(app.is_ready(), "Database {} has no valid S3 writer lease.", app.id);
        if let Err(failure) = app.database.verify_reader().await {
            app.unavailable.store(true, Ordering::Release);
            return Err(failure)
                .with_context(|| format!("Could not verify the copied database {}.", app.id));
        }
        Ok(())
    }
}

impl ReadVerification {
    async fn check(&self, database: &Database) -> Result<()> {
        match self {
            Self::Connection => database.verify_reader().await,
            Self::Response => database.verify_read_response().await,
        }
    }
}

impl ProtectedApp {
    fn is_ready(&self) -> bool {
        !self.unavailable.load(Ordering::Acquire) && self.database.is_ready_for_read()
    }

    async fn prepare_next_cut(
        &self,
        root: &Path,
        files: &dyn crate::file_store::FileStore,
        change: repository::BlobChange<'_>,
    ) -> Result<konae_backup::database_log::PreparedAppCut> {
        let reference = self
            .database
            .app_cut_ref()
            .await?
            .context("Protected app has no confirmed cut.")?;
        let previous = self.repository.app_cut_reuse(&reference).await?;
        repository::prepare_with_blob_change(
            &self.repository, root, &self.id, files, Some(previous), change,
        ).await
    }

    async fn verify_after_write_error<T>(&self, result: Result<T>) -> Result<T> {
        if result.is_err() && self.database.verify_reader().await.is_err() {
            self.unavailable.store(true, Ordering::Release);
        }
        result
    }
}

impl AppRecovery {
    pub fn protects(&self, app_id: &str) -> bool {
        if self
            .blocked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(app_id)
        {
            return true;
        }
        self.protected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(app_id)
    }

    pub fn ensure_available(&self, app_id: &str) -> Result<()> {
        ensure!(
            !self
                .blocked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(app_id),
            "App {app_id} has no confirmed available S3 database. Complete or recover its enrollment before serving it."
        );
        let auxiliaries = self
            .auxiliaries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(app_id)
            .cloned()
            .unwrap_or_default();
        let protected = self
            .protected
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(app) = protected.get(app_id) {
            ensure!(
                app.is_ready(),
                "App {app_id} has no available S3 writer lease."
            );
        } else {
            ensure!(
                auxiliaries.is_empty(),
                "App {app_id} has no registered main database."
            );
        }
        for identity in auxiliaries {
            ensure!(
                protected
                    .get(&identity)
                    .is_some_and(|store| store.is_ready()),
                "App {app_id} auxiliary database {identity} is not available."
            );
        }
        Ok(())
    }

    pub fn allow_store_change(&self, app_id: &str, operation: &str) -> Result<()> {
        if !self.protects(app_id) {
            return Ok(());
        }
        self.ensure_available(app_id)?;
        let complete = self
            .auxiliaries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(app_id)
            .is_some_and(|ids| ids.len() == auxiliary::KINDS.len());
        cut_change_result(app_id, !complete, operation)
    }

    fn link_auxiliary_group(&self, app_id: &str) -> Result<()> {
        self.ensure_available(app_id)?;
        let mut ids = vec![app_id.to_owned()];
        ids.extend(
            self.auxiliaries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(app_id)
                .cloned()
                .context("Auxiliary group is missing.")?,
        );
        let protected = self.protected.lock().unwrap_or_else(|e| e.into_inner());
        let members = ids
            .iter()
            .map(|id| {
                protected
                    .get(id)
                    .cloned()
                    .context("Auxiliary group is incomplete.")
            })
            .collect::<Result<Vec<_>>>()?;
        let weak = members.iter().map(Arc::downgrade).collect::<Vec<_>>();
        for member in members {
            *member.store_group.lock().unwrap_or_else(|e| e.into_inner()) = Some(weak.clone());
        }
        Ok(())
    }

    pub fn reject_cut_change(&self, app_id: &str, operation: &str) -> Result<()> {
        cut_change_result(app_id, self.protects(app_id), operation)
    }

    fn cut_writer(&self, app_id: &str) -> Result<Option<Arc<ProtectedApp>>> {
        self.ensure_available(app_id)?;
        Ok(self.protected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(app_id)
            .cloned())
    }

    pub async fn publish_app_cut(
        &self,
        root: &Path,
        app_id: &str,
        files: &dyn crate::file_store::FileStore,
    ) -> Result<()> {
        let Some(app) = self.cut_writer(app_id)? else { return Ok(()) };
        ensure!(app.is_ready(), "App {app_id} has no valid S3 writer lease.");
        let prepared = app.prepare_next_cut(root, files, repository::BlobChange::default()).await;
        let cut = match prepared {
            Ok(cut) => cut,
            Err(failure) => {
                app.unavailable.store(true, Ordering::Release);
                return Err(failure).with_context(|| {
                    format!("App {app_id} could not prepare its updated app cut.")
                });
            }
        };
        if let Err(failure) = app.database.publish_app_cut(cut).await {
            app.unavailable.store(true, Ordering::Release);
            return Err(failure)
                .with_context(|| format!("App {app_id} could not publish its updated app cut."));
        }
        Ok(())
    }

    pub async fn replace_app_cut(
        &self,
        root: &Path,
        app_id: &str,
        files: &dyn crate::file_store::FileStore,
        image: &Path,
    ) -> Result<()> {
        let app = self.cut_writer(app_id)?.context("App has no S3 recovery writer.")?;
        let cut = app.prepare_next_cut(root, files, repository::BlobChange::default()).await?;
        let result = app.database.replace_with_app_cut(image.to_owned(), cut).await;
        app.verify_after_write_error(result).await
    }

    pub(crate) async fn commit_blob_change<T: Send + 'static>(
        &self,
        root: &Path,
        app_id: &str,
        files: &dyn crate::file_store::FileStore,
        change: repository::BlobChange<'_>,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let app = self.cut_writer(app_id)?.context("App has no S3 recovery writer.")?;
        let cut = app.prepare_next_cut(root, files, change).await?;
        let result = app.database.write_with_app_cut(cut, work).await;
        app.verify_after_write_error(result).await
    }

    pub async fn verify_available(&self, app_id: &str) -> Result<()> {
        self.verify(app_id, ReadVerification::Connection).await
    }

    pub(crate) async fn verify_read_response(&self, app_id: &str) -> Result<()> {
        self.verify(app_id, ReadVerification::Response).await
    }

    async fn verify(&self, app_id: &str, verification: ReadVerification) -> Result<()> {
        self.ensure_available(app_id)?;
        let mut identities = vec![app_id.to_owned()];
        identities.extend(
            self.auxiliaries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(app_id)
                .cloned()
                .unwrap_or_default(),
        );
        for identity in identities {
            let Some(database) = self.database(&identity) else {
                continue;
            };
            if let Err(failure) = verification.check(&database).await {
                self.mark_unavailable(&identity);
                return Err(failure)
                    .with_context(|| format!("App {app_id} cannot verify database {identity}."));
            }
        }
        self.ensure_available(app_id)
    }

    pub fn ensure_copy_safe(&self, app_id: &str) -> Result<()> {
        self.ensure_available(app_id)
            .with_context(|| format!("Cannot copy local SQLite data for app {app_id}."))
    }

    pub(crate) fn install(
        &self,
        root: &Path,
        app_id: String,
        repository: konae_backup::database_log::Repository,
        database: Database,
    ) -> Result<()> {
        let path = crate::layout::database(root, &app_id);
        self.install_database(app_id, path, repository, database)
    }

    pub fn install_database(
        &self,
        identity: String,
        database_path: PathBuf,
        repository: konae_backup::database_log::Repository,
        database: Database,
    ) -> Result<()> {
        let mut protected = self
            .protected
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        ensure!(
            !protected.contains_key(&identity),
            "Database {identity} already has an S3 recovery writer."
        );
        let app = Arc::new(ProtectedApp {
            id: identity.clone(),
            repository,
            database,
            runtime: tokio::runtime::Handle::try_current()
                .context("App durability startup needs a Tokio runtime.")?,
            unavailable: AtomicBool::new(false),
            store_group: Mutex::new(None),
            reader_generation: uuid::Uuid::new_v4(),
        });
        let database_path = normalized_path(&database_path)?;
        let mut registry = protected_databases()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        registry.retain(|_, entry| entry.strong_count() > 0);
        ensure!(
            !registry.contains_key(&database_path),
            "An app database already has an S3 recovery writer."
        );
        registry.insert(database_path, Arc::downgrade(&app));
        self.blocked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&identity);
        protected.insert(identity, app);
        Ok(())
    }

    pub(crate) fn database(&self, app_id: &str) -> Option<Database> {
        self.protected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(app_id)
            .map(|app| app.database.clone())
    }

    pub(crate) fn database_for_path(&self, path: &Path) -> Result<Option<Database>> {
        let path = normalized_path(path)?;
        let app = protected_databases()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&path)
            .and_then(Weak::upgrade);
        let Some(app) = app else {
            return Ok(None);
        };
        self.ensure_available(&app.id)?;
        ensure!(
            app.is_ready(),
            "Database {} has no valid S3 writer lease.",
            app.id
        );
        Ok(Some(app.database.clone()))
    }

    pub fn mark_unavailable(&self, app_id: &str) {
        self.blocked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(app_id.to_owned());
        if let Some(app) = self
            .protected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(app_id)
        {
            app.unavailable.store(true, Ordering::Release);
        }
    }
}

fn cut_change_result(app_id: &str, protected: bool, operation: &str) -> Result<()> {
    ensure!(
        !protected,
        "App {app_id} cannot {operation} until the Kernel can publish the matching app cut atomically. No app data was changed."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::cut_change_result;

    #[test]
    fn memory_databases_bypass_path_registration_and_remain_isolated() -> anyhow::Result<()> {
        let path = std::path::Path::new(":memory:");
        let connection = super::open_database(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        connection.execute_batch(
            "CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('memory');",
        )?;
        assert_eq!(
            connection.query_row("SELECT value FROM fixture", [], |row| row
                .get::<_, String>(0))?,
            "memory"
        );
        assert!(!super::protects_path(path));
        let other = super::ProtectedConnection::open_in_memory()?;
        assert_eq!(
            other.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name='fixture'",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            0
        );
        Ok(())
    }

    #[test]
    fn pending_database_without_a_head_cannot_serve() {
        let stores = super::AppRecovery::default();
        stores.mark_unavailable("app_pending");
        assert!(stores.protects("app_pending"));
        assert!(stores.ensure_available("app_pending").is_err());
        assert!(stores.ensure_available("app_other").is_ok());
    }

    #[test]
    fn cut_changes_are_allowed_for_local_apps_and_refused_for_protected_apps() {
        assert!(cut_change_result("local-app", false, "publish the app").is_ok());
        let refusal = cut_change_result("s3-app", true, "publish the app").unwrap_err();
        assert_eq!(
            refusal.to_string(),
            "App s3-app cannot publish the app until the Kernel can publish the matching app cut atomically. No app data was changed."
        );
    }
}

pub fn open_database(path: &Path, flags: OpenFlags) -> Result<ProtectedConnection> {
    open_database_with_fence(path, flags, ReadVerification::Connection)
}

pub(crate) fn open_read_for_response(path: &Path) -> Result<ProtectedConnection> {
    open_database_with_fence(path, OpenFlags::SQLITE_OPEN_READ_ONLY, ReadVerification::Response)
}

fn registered_database(path: &Path) -> Result<Option<Arc<ProtectedApp>>> {
    let path = normalized_path(path)?;
    Ok(protected_databases()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&path)
        .and_then(Weak::upgrade))
}

fn copy_read_guard(path: &Path) -> Result<Option<(CopyReadFence, OwnedRwLockReadGuard<()>)>> {
    registered_database(path)?
        .map(|app| {
            let guard = app.database.try_local_read().with_context(|| {
                format!("Database {} still has a durable write in progress.", app.id)
            })?;
            ensure!(
                app.is_ready(),
                "Database {} has no valid S3 writer lease.",
                app.id
            );
            Ok((CopyReadFence(app), guard))
        })
        .transpose()
}

pub(crate) fn open_read_for_copy(path: &Path) -> Result<ProtectedConnection> {
    let local_read = copy_read_guard(path)?.map(|(_, guard)| guard);
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(std::time::Duration::ZERO)?;
    Ok(ProtectedConnection {
        connection: Some(connection),
        guard: None,
        read_fence: None,
        _local_read: local_read,
        protected_reader: None,
    })
}

pub(crate) fn pin_for_copy(
    path: &Path,
) -> Result<(konae_backup::SqliteSnapshot, Option<CopyReadFence>)> {
    let read = copy_read_guard(path)?;
    let image = konae_backup::SqliteSnapshot::pin(path)?;
    let fence = read.map(|(fence, _)| fence);
    Ok((image, fence))
}

fn normalized_path(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(path.canonicalize()?);
    }
    let parent = path.parent().context("Database path has no parent.")?;
    Ok(parent
        .canonicalize()?
        .join(path.file_name().context("Database path has no filename.")?))
}

fn open_database_with_fence(
    path: &Path,
    flags: OpenFlags,
    verification: ReadVerification,
) -> Result<ProtectedConnection> {
    if path == Path::new(":memory:") {
        return Ok(ProtectedConnection {
            connection: Some(Connection::open_with_flags(path, flags)?),
            guard: None,
            read_fence: None,
            _local_read: None,
            protected_reader: None,
        });
    }
    let app = registered_database(path)?;
    let flags = if app.is_some() {
        flags & !OpenFlags::SQLITE_OPEN_CREATE
    } else {
        flags
    };
    let mut local_read = None;
    let read_fence = match verification {
        ReadVerification::Connection => app.clone(),
        ReadVerification::Response => None,
    };
    let mut guard = if let Some(app) = app.as_ref() {
        ensure!(
            app.is_ready(),
            "App {} has no valid S3 writer lease.",
            app.id
        );
        if flags.contains(OpenFlags::SQLITE_OPEN_READ_WRITE) {
            let database = app.database.clone();
            let external = blocking_runtime(app.runtime.clone(), async move {
                database.begin_external_commit().await
            })
            .with_context(|| format!("Could not hold the durable writer for app {}.", app.id))?;
            Some(ConnectionGuard {
                external: Some(external),
                app: app.clone(),
                wal_hook: None,
                attached: Vec::new(),
            })
        } else {
            let database = app.database.clone();
            local_read = Some(match database.try_local_read() {
                Some(guard) => guard,
                None => blocking_runtime(app.runtime.clone(), async move {
                    Ok(database.begin_local_read().await)
                })?,
            });
            ensure!(
                app.is_ready(),
                "App {} has no valid S3 writer lease.",
                app.id
            );
            if matches!(verification, ReadVerification::Connection) {
                blocking_runtime(app.runtime.clone(), {
                    let database = app.database.clone();
                    async move { database.verify_reader().await }
                })
                .with_context(|| {
                    format!("Could not verify the durable reader for app {}.", app.id)
                })?;
            }
            None
        }
    } else {
        None
    };
    let connection = match Connection::open_with_flags(path, flags) {
        Ok(connection) => connection,
        Err(failure) => {
            drop(guard);
            return Err(failure.into());
        }
    };
    let protected_reader = local_read.as_ref().and(app.as_ref()).cloned();
    if let (Some(app), Some(guard)) = (
        app.filter(|_| flags.contains(OpenFlags::SQLITE_OPEN_READ_WRITE)),
        guard.as_mut(),
    ) {
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        let mut context = Box::new(WalHookContext {
            databases: HashMap::from([("main".into(), app)]),
        });
        unsafe {
            ffi::sqlite3_wal_hook(
                connection.handle(),
                Some(confirm_wal_commit),
                (&mut *context as *mut WalHookContext).cast(),
            );
        }
        guard.wal_hook = Some(context);
    }
    Ok(ProtectedConnection {
        connection: Some(connection),
        guard,
        read_fence,
        _local_read: local_read,
        protected_reader,
    })
}

fn blocking_runtime<T: Send + 'static>(
    runtime: tokio::runtime::Handle,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let run = move || {
        std::thread::Builder::new()
            .name("konae-s3-database-request".into())
            .spawn(move || runtime.block_on(work))?
            .join()
            .map_err(|_| anyhow::anyhow!("Durable database request thread failed."))?
    };
    match tokio::runtime::Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(run),
        Ok(_) => bail!(
            "Synchronous durable SQLite access requires a multithread Tokio runtime or a blocking thread."
        ),
        Err(_) => run(),
    }
}

pub(crate) fn open_read_write(path: &Path) -> Result<ProtectedConnection> {
    let create = if protects_path(path) {
        OpenFlags::empty()
    } else {
        OpenFlags::SQLITE_OPEN_CREATE
    };
    open_database(path, OpenFlags::SQLITE_OPEN_READ_WRITE | create)
}

pub(crate) fn open_read_only(path: &Path) -> Result<ProtectedConnection> {
    open_database(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

pub(crate) fn protects_path(path: &Path) -> bool {
    protected_databases()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&normalized_path(path).unwrap_or_else(|_| path.to_path_buf()))
        .is_some_and(|app| app.strong_count() > 0)
}

pub fn allow_path_store_change(path: &Path, operation: &str) -> Result<()> {
    let normalized = normalized_path(path)?;
    let app = protected_databases()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&normalized)
        .and_then(Weak::upgrade);
    let Some(app) = app else {
        return Ok(());
    };
    ensure!(
        app.is_ready(),
        "Database {} has no available S3 writer.",
        app.id
    );
    if app.id == storage::INSTALLATION_ID {
        return Ok(());
    }
    let members = app
        .store_group
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(members) = members else {
        return cut_change_result(&app.id, true, operation);
    };
    ensure!(
        members.len() == 4
            && members
                .iter()
                .all(|member| member.upgrade().is_some_and(|store| store.is_ready())),
        "App databases are not all available for {operation}."
    );
    Ok(())
}

pub(crate) fn validate_admission(
    root: &std::path::Path,
    config: Option<&config::Config>,
) -> Result<()> {
    let enrolled = config::enrolled_app(root)?;
    match (enrolled.as_deref(), config) {
        (Some(_), None) => bail!(
            "This installation has an S3-enrolled app. Set its durability configuration before opening the local app."
        ),
        (Some(existing), Some(config)) if existing != config.app_id => {
            bail!(
                "This installation is enrolled for app {existing}, not {}.",
                config.app_id
            )
        }
        (Some(_), Some(config)) if config.bootstrap => {
            bail!("KONAE_DURABILITY_BOOTSTRAP=1 cannot reuse an enrolled installation.")
        }
        _ => Ok(()),
    }
}

pub(crate) fn enroll(root: &std::path::Path, app_id: &str) -> Result<()> {
    config::enroll(root, app_id)
}

pub(crate) fn configuration() -> Result<Option<config::Config>> {
    config::Config::from_env()
}

pub(crate) fn reject_offline_command(root: &std::path::Path, command: &str) -> Result<()> {
    if let Some(config) = StorageConfig::from_env()? {
        return storage::validate_admission(root, Some(&config));
    }
    let durability = config::Config::from_env()?;
    if command == "rebuild" {
        return validate_admission(root, durability.as_ref());
    }
    let enrolled = config::enrolled_app(root)?;
    ensure!(
        enrolled.is_none() && durability.is_none(),
        "Offline command {command} cannot use an S3-enrolled app. Run it through a Kernel with the matching durability settings."
    );
    Ok(())
}
