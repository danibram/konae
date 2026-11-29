pub(crate) mod config;
pub mod repository;

use std::{
    collections::HashMap,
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

#[derive(Clone, Default)]
pub struct AppRecovery {
    protected: Arc<Mutex<Option<Arc<ProtectedApp>>>>,
}

struct ProtectedApp {
    id: String,
    repository: konae_backup::database_log::Repository,
    database: Database,
    runtime: tokio::runtime::Handle,
    unavailable: AtomicBool,
}

static PROTECTED_DATABASES: OnceLock<Mutex<HashMap<PathBuf, Weak<ProtectedApp>>>> = OnceLock::new();

fn protected_databases() -> &'static Mutex<HashMap<PathBuf, Weak<ProtectedApp>>> {
    PROTECTED_DATABASES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) struct ConnectionGuard {
    external: Option<ExternalCommitGuard>,
    app: Arc<ProtectedApp>,
    wal_hook: Option<Box<WalHookContext>>,
}

struct WalHookContext {
    database: Database,
    runtime: tokio::runtime::Handle,
    app: Arc<ProtectedApp>,
}

unsafe extern "C" fn confirm_wal_commit(
    context: *mut std::ffi::c_void,
    _database: *mut ffi::sqlite3,
    _name: *const std::ffi::c_char,
    frames: std::ffi::c_int,
) -> std::ffi::c_int {
    if frames <= 0 {
        return ffi::SQLITE_OK;
    }
    let context = unsafe { &*context.cast::<WalHookContext>() };
    let database = context.database.clone();
    let runtime = context.runtime.clone();
    let frame_count = frames as u32;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        blocking_runtime(runtime, async move {
            database.confirm_external_commit(frame_count, None).await
        })
    }));
    match result {
        Ok(Ok(_)) => ffi::SQLITE_OK,
        Ok(Err(error)) => {
            context.app.unavailable.store(true, Ordering::Release);
            eprintln!("Could not confirm SQLite commit for app {}: {error:#}", context.app.id);
            ffi::SQLITE_ERROR
        }
        Err(_) => {
            context.app.unavailable.store(true, Ordering::Release);
            eprintln!("SQLite commit confirmation panicked for app {}.", context.app.id);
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

pub(crate) struct ProtectedConnection {
    connection: Option<Connection>,
    guard: Option<ConnectionGuard>,
    read_fence: Option<Arc<ProtectedApp>>,
    _local_read: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
}

impl ProtectedConnection {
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
        let can_finish = self.connection.as_ref().is_some_and(Connection::is_autocommit);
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

impl ProtectedApp {
    fn is_ready(&self) -> bool {
        !self.unavailable.load(Ordering::Acquire) && self.database.is_ready_for_read()
    }
}

impl AppRecovery {
    pub fn protects(&self, app_id: &str) -> bool {
        self.protected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(|app| app.id == app_id)
    }

    pub fn ensure_available(&self, app_id: &str) -> Result<()> {
        let protected = self.protected.lock().unwrap_or_else(|error| error.into_inner());
        let Some(app) = protected.as_ref().filter(|app| app.id == app_id) else {
            return Ok(());
        };
        ensure!(
            app.is_ready(),
            "App {app_id} cannot serve because its S3 writer is unavailable or its lease may have expired. Recover the published S3 head before reopening it."
        );
        Ok(())
    }

    pub fn reject_cut_change(&self, app_id: &str, operation: &str) -> Result<()> {
        cut_change_result(app_id, self.protects(app_id), operation)
    }

    /// The caller holds the app's exclusive database lock through this CAS.
    pub(crate) async fn publish_app_cut(
        &self,
        root: &Path,
        app_id: &str,
        files: &dyn crate::file_store::FileStore,
    ) -> Result<()> {
        let app = self
            .protected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .filter(|app| app.id == app_id)
            .cloned();
        let Some(app) = app else { return Ok(()) };
        ensure!(app.is_ready(), "App {app_id} has no valid S3 writer lease.");
        let prepared = async {
            let reference = app.database.app_cut_ref().await?
                .context("Protected app has no confirmed cut.")?;
            let previous = app.repository.app_cut_reuse(&reference).await?;
            repository::prepare(&app.repository, root, app_id, files, Some(previous)).await
        }.await;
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
            return Err(failure).with_context(|| {
                format!("App {app_id} could not publish its updated app cut.")
            });
        }
        Ok(())
    }

    /// The caller holds the app's database lock from preparation through publication.
    pub(crate) async fn commit_blob_change<T: Send + 'static>(
        &self,
        root: &Path,
        app_id: &str,
        files: &dyn crate::file_store::FileStore,
        change: repository::BlobChange<'_>,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.ensure_available(app_id)?;
        let app = self
            .protected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .filter(|app| app.id == app_id)
            .cloned()
            .context("App has no S3 recovery writer.")?;
        let reference = app.database.app_cut_ref().await?.context("Protected app has no confirmed cut.")?;
        let previous = app.repository.app_cut_reuse(&reference).await?;
        let cut = repository::prepare_with_blob_change(
            &app.repository, root, app_id, files, Some(previous), change,
        ).await?;
        let result = app.database.write_with_app_cut(cut, work).await;
        if result.is_err() && app.database.verify_reader().await.is_err() {
            app.unavailable.store(true, Ordering::Release);
        }
        result
    }

    pub async fn verify_available(&self, app_id: &str) -> Result<()> {
        self.verify(app_id, false).await
    }

    pub(crate) async fn verify_read_response(&self, app_id: &str) -> Result<()> {
        self.verify(app_id, true).await
    }

    async fn verify(&self, app_id: &str, read_response: bool) -> Result<()> {
        self.ensure_available(app_id)?;
        let Some(database) = self.database(app_id) else {
            return Ok(());
        };
        let verified = if read_response {
            database.verify_read_response().await
        } else {
            database.verify_reader().await
        };
        if let Err(failure) = verified {
            self.mark_unavailable(app_id);
            return Err(failure).with_context(|| {
                format!("App {app_id} cannot prove its current S3 durability lease.")
            });
        }
        self.ensure_available(app_id)
    }

    pub fn ensure_copy_safe(&self, app_id: &str) -> Result<()> {
        self.ensure_available(app_id).with_context(|| {
            format!("Cannot copy local SQLite data for app {app_id}.")
        })
    }

    pub(crate) fn install(
        &self,
        root: &Path,
        app_id: String,
        repository: konae_backup::database_log::Repository,
        database: Database,
    ) -> Result<()> {
        let mut protected = self.protected.lock().unwrap_or_else(|error| error.into_inner());
        ensure!(protected.is_none(), "Only one app can use S3 durability on this Kernel.");
        let app = Arc::new(ProtectedApp {
            id: app_id,
            repository,
            database,
            runtime: tokio::runtime::Handle::try_current()
                .context("App durability startup needs a Tokio runtime.")?,
            unavailable: AtomicBool::new(false),
        });
        let database_path = crate::layout::database(root, &app.id);
        let mut registry = protected_databases().lock().unwrap_or_else(|error| error.into_inner());
        registry.retain(|_, entry| entry.strong_count() > 0);
        ensure!(
            !registry.contains_key(&database_path),
            "An app database already has an S3 recovery writer."
        );
        registry.insert(database_path, Arc::downgrade(&app));
        *protected = Some(app);
        Ok(())
    }

    pub(crate) fn database(&self, app_id: &str) -> Option<Database> {
        self.protected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .filter(|app| app.id == app_id)
            .map(|app| app.database.clone())
    }

    pub(crate) fn mark_unavailable(&self, app_id: &str) {
        if let Some(app) = self
            .protected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .filter(|app| app.id == app_id)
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
    fn cut_changes_are_allowed_for_local_apps_and_refused_for_protected_apps() {
        assert!(cut_change_result("local-app", false, "publish the app").is_ok());
        let refusal = cut_change_result("s3-app", true, "publish the app").unwrap_err();
        assert_eq!(
            refusal.to_string(),
            "App s3-app cannot publish the app until the Kernel can publish the matching app cut atomically. No app data was changed."
        );
    }
}

pub(crate) fn open_database(path: &Path, flags: OpenFlags) -> Result<ProtectedConnection> {
    open_database_with_fence(path, flags, false)
}

/// The HTTP caller verifies the response after it has built the body.
pub(crate) fn open_read_for_response(path: &Path) -> Result<ProtectedConnection> {
    open_database_with_fence(path, OpenFlags::SQLITE_OPEN_READ_ONLY, true)
}

fn open_database_with_fence(path: &Path, flags: OpenFlags, verify_response: bool) -> Result<ProtectedConnection> {
    let app = protected_databases()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(path)
        .and_then(Weak::upgrade);
    let mut local_read = None;
    let read_fence = if verify_response { None } else { app.clone() };
    let mut guard = if let Some(app) = app.as_ref() {
        ensure!(app.is_ready(), "App {} has no valid S3 writer lease.", app.id);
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
            })
        } else {
            let database = app.database.clone();
            local_read = Some(match database.try_local_read() {
                Some(guard) => guard,
                None => blocking_runtime(app.runtime.clone(), async move {
                    Ok(database.begin_local_read().await)
                })?,
            });
            ensure!(app.is_ready(), "App {} has no valid S3 writer lease.", app.id);
            if !verify_response {
                blocking_runtime(app.runtime.clone(), {
                    let database = app.database.clone();
                    async move { database.verify_reader().await }
                })
                .with_context(|| format!("Could not verify the durable reader for app {}.", app.id))?;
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
    if let (Some(app), Some(guard)) = (
        app.filter(|_| flags.contains(OpenFlags::SQLITE_OPEN_READ_WRITE)),
        guard.as_mut(),
    ) {
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        let mut context = Box::new(WalHookContext {
            database: app.database.clone(),
            runtime: app.runtime.clone(),
            app,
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
    })
}

fn blocking_runtime<T: Send + 'static>(
    runtime: tokio::runtime::Handle,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    std::thread::Builder::new()
        .name("konae-s3-database-request".into())
        .spawn(move || runtime.block_on(work))?
        .join()
        .map_err(|_| anyhow::anyhow!("Durable database request thread failed."))?
}

pub(crate) fn open_read_write(path: &Path) -> Result<ProtectedConnection> {
    let create = if protects_path(path) {
        OpenFlags::empty()
    } else {
        OpenFlags::SQLITE_OPEN_CREATE
    };
    open_database(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | create,
    )
}

pub(crate) fn open_read_only(path: &Path) -> Result<ProtectedConnection> {
    open_database(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

pub(crate) fn protects_path(path: &Path) -> bool {
    protected_databases()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(path)
        .is_some_and(|app| app.strong_count() > 0)
}

pub(crate) fn reject_path_cut_change(path: &Path, operation: &str) -> Result<()> {
    let protected = protected_databases()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(path)
        .and_then(Weak::upgrade);
    if let Some(app) = protected {
        bail!(
            "App {} cannot {operation} until the Kernel can publish the matching app cut atomically. No app data was changed.",
            app.id
        );
    }
    Ok(())
}

pub(crate) fn validate_admission(root: &std::path::Path, config: Option<&config::Config>) -> Result<()> {
    let enrolled = config::enrolled_app(root)?;
    match (enrolled.as_deref(), config) {
        (Some(_), None) => bail!("This installation has an S3-enrolled app. Set its durability configuration before opening the local app."),
        (Some(existing), Some(config)) if existing != config.app_id => {
            bail!("This installation is enrolled for app {existing}, not {}.", config.app_id)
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
    let enrolled = config::enrolled_app(root)?;
    let configured = config::Config::from_env()?.is_some();
    ensure!(
        enrolled.is_none() && !configured,
        "Offline command {command} cannot use an S3-enrolled app. Run it through a Kernel with the matching durability settings."
    );
    Ok(())
}
