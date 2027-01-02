pub mod auxiliary;
pub(crate) mod build;
mod cache;
pub(crate) mod config;
pub(crate) mod leftovers;
pub mod repository;
pub mod storage;
pub use storage::{StorageConfig, Store, start_installation};

use std::{
    collections::HashMap,
    future::Future,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail, ensure};
use konae_backup::database_log::{Database, ExternalCommitGuard};
use rusqlite::{Connection, OpenFlags, config::DbConfig, ffi};
use tokio::sync::OwnedRwLockReadGuard;

#[derive(Clone, Default)]
pub struct AppRecovery {
    registry: Arc<Mutex<RecoveryRegistry>>,
    cache: Arc<OnceLock<Arc<cache::DiskCache>>>,
}

#[derive(Default)]
struct RecoveryRegistry {
    protected: HashMap<String, Arc<ProtectedApp>>,
    offline: HashMap<String, Offline>,
    auxiliaries: HashMap<String, Vec<(auxiliary::Kind, String)>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Offline {
    Dormant,
    Evicted,
    Unavailable,
    ReopenFailed,
}

struct ProtectedApp {
    id: String,
    path: PathBuf,
    repository: konae_backup::database_log::Repository,
    database: Database,
    runtime: tokio::runtime::Handle,
    unavailable: AtomicBool,
    store_group: Mutex<Option<Vec<Weak<ProtectedApp>>>>,
    reader_generation: uuid::Uuid,
}

impl Drop for ProtectedApp {
    fn drop(&mut self) {
        crate::actions::search::release_generation(self.reader_generation);
    }
}

static PROTECTED_DATABASES: OnceLock<Mutex<HashMap<PathBuf, Weak<ProtectedApp>>>> = OnceLock::new();

fn protected_databases() -> MutexGuard<'static, HashMap<PathBuf, Weak<ProtectedApp>>> {
    PROTECTED_DATABASES.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) struct ConnectionGuard {
    external: ExternalCommitGuard,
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
        blocking_runtime(runtime, async move { database.confirm_external_commit(frame_count, None).await })
    }));
    if !matches!(result, Ok(Ok(_))) {
        // SQLite skips the remaining hooks, so any member can hold an unconfirmed commit.
        for member in context.databases.values() {
            if !member.database.begin_restore() {
                member.unavailable.store(true, Ordering::Release);
            }
        }
    }
    match result {
        Ok(Ok(_)) => ffi::SQLITE_OK,
        Ok(Err(error)) => {
            eprintln!("Could not confirm SQLite commit for app {}: {error:#}", app.id);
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
    fn install_wal_hook(&mut self, connection: &Connection, name: &str, app: Arc<ProtectedApp>) {
        let context = self.wal_hook.get_or_insert_with(|| Box::new(WalHookContext { databases: HashMap::new() }));
        context.databases.insert(name.into(), app);
        unsafe {
            ffi::sqlite3_wal_hook(
                connection.handle(),
                Some(confirm_wal_commit),
                (&mut **context as *mut WalHookContext).cast(),
            );
        }
    }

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
        let _ = self.app.verify_connection();
        // The WAL hook confirms each commit. A failed freshness check on close
        // leaves the cached image expired, so the next access must check S3.
        if !self.app.unavailable.load(Ordering::Acquire)
            && (self.app.database.is_ready_for_read() || self.app.database.needs_restore())
        {
            self.external.finish();
        } else {
            self.app.unavailable.store(true, Ordering::Release);
        }
    }
}

struct ProtectedRead {
    _local: tokio::sync::OwnedRwLockReadGuard<()>,
    fence: Option<(Arc<ProtectedApp>, ReadVerification)>,
}

pub struct ProtectedConnection {
    connection: Option<Connection>,
    guard: Option<ConnectionGuard>,
    reader: Option<ProtectedRead>,
}

impl ProtectedConnection {
    pub(crate) fn has_recovery_guard(&self) -> bool {
        self.guard.is_some() || self.reader.is_some()
    }

    pub fn open_in_memory() -> rusqlite::Result<Self> {
        Connection::open_in_memory().map(Self::unprotected)
    }

    fn unprotected(connection: Connection) -> Self {
        Self { connection: Some(connection), guard: None, reader: None }
    }

    fn connection_read_fence(&self) -> Option<&Arc<ProtectedApp>> {
        self.reader.as_ref().and_then(|reader| match &reader.fence {
            Some((app, ReadVerification::Connection)) => Some(app),
            _ => None,
        })
    }

    pub(crate) fn unguarded(connection: Connection) -> Self {
        Self::unprotected(connection)
    }

    pub(crate) fn into_unguarded(mut self) -> Option<Connection> {
        if self.has_recovery_guard() {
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
        ensure!(self.is_autocommit(), "Attach a protected database before beginning a transaction.");
        let app = registered_database(path)?;
        let attached = if let Some(app) = app {
            ensure!(path.is_file(), "Protected attached database is missing; recover its S3 head before opening it.");
            if let Some(guard) = self.guard.as_ref() {
                ensure!(
                    !Arc::ptr_eq(&guard.app, &app) && !guard.attached.iter().any(|g| Arc::ptr_eq(&g.app, &app)),
                    "Reuse the existing SQLite schema instead of attaching the same protected database twice."
                );
            }
            ensure!(app.is_ready(), "Attached database has no valid S3 writer lease.");
            Some(app.hold_writer()?)
        } else {
            None
        };
        if let Err(failure) = self.execute(&format!("ATTACH DATABASE ?1 AS \"{name}\""), [path.to_string_lossy()]) {
            if let Some(guard) = attached {
                guard.finish();
            }
            return Err(failure.into());
        }
        if let Some(attached) = attached {
            self.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
            let app = attached.app.clone();
            let guard = if let Some(guard) = self.guard.as_mut() {
                guard.attached.push(attached);
                guard
            } else {
                self.guard.insert(attached)
            };
            let connection = self.connection.as_ref().expect("connection is open");
            guard.install_wal_hook(connection, name, app);
        }
        Ok(())
    }

    pub(crate) fn verified_read<T>(&self, result: T) -> Result<T> {
        self.verify_read()?;
        Ok(result)
    }

    pub fn verify_read(&self) -> Result<()> {
        let mut apps = Vec::new();
        if let Some(guard) = self.guard.as_ref() {
            apps.push(&guard.app);
            apps.extend(guard.attached.iter().map(|guard| &guard.app));
        } else if let Some(app) = self.connection_read_fence() {
            apps.push(app);
        }
        for app in apps {
            ensure!(app.is_ready(), "Database {} has no valid S3 writer lease.", app.id);
            if let Err(failure) = app.verify_connection() {
                if app.database.is_stopped() {
                    app.unavailable.store(true, Ordering::Release);
                }
                return Err(failure);
            }
        }
        Ok(())
    }

    pub(crate) fn read_revision(&self) -> Result<Option<(uuid::Uuid, konae_backup::database_log::ReadRevision)>> {
        let Some((app, _)) = self.reader.as_ref().and_then(|reader| reader.fence.as_ref()) else {
            return Ok(None);
        };
        ensure!(app.is_ready(), "Database {} has no valid S3 writer lease.", app.id);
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
        let can_finish = self.connection.as_ref().is_some_and(Connection::is_autocommit);
        drop(self.connection.take());
        if can_finish {
            if let Some(guard) = self.guard.take() {
                guard.finish();
            } else if let Some(app) = self.connection_read_fence() {
                let result = app.verify_connection();
                if result.is_err() && app.database.is_stopped() {
                    app.unavailable.store(true, Ordering::Release);
                }
            }
        }
        drop(self.guard.take());
    }
}

#[derive(Clone, Copy)]
pub(crate) enum RequiredStores {
    All,
    DataAndIdentity,
}

#[derive(Clone, Copy)]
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
            if app.database.is_stopped() {
                app.unavailable.store(true, Ordering::Release);
            }
            return Err(failure).with_context(|| format!("Could not verify the copied database {}.", app.id));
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
    fn verify_connection(&self) -> Result<()> {
        let database = self.database.clone();
        blocking_runtime(self.runtime.clone(), async move { database.verify_reader().await })
    }

    fn hold_writer(self: &Arc<Self>) -> Result<ConnectionGuard> {
        let database = self.database.clone();
        let external = blocking_runtime(self.runtime.clone(), async move { database.begin_external_commit().await })?;
        Ok(ConnectionGuard { external, app: self.clone(), wal_hook: None, attached: Vec::new() })
    }

    fn is_ready(&self) -> bool {
        !self.unavailable.load(Ordering::Acquire) && self.database.is_ready_for_read()
    }

    async fn prepare_next_cut(
        &self,
        root: &Path,
        files: &dyn crate::file_store::FileStore,
        change: repository::BlobChange<'_>,
    ) -> Result<konae_backup::database_log::PreparedAppCut> {
        let previous = self.confirmed_cut().await?;
        repository::prepare_with_blob_change(&self.repository, root, &self.id, files, Some(previous), change).await
    }

    async fn confirmed_cut(&self) -> Result<konae_backup::database_log::AppCutReuse> {
        let reference = self.database.app_cut_ref().await?.context("Protected app has no confirmed cut.")?;
        self.repository.app_cut_reuse(&reference).await
    }

    async fn verify_after_write_error<T>(&self, result: Result<T>) -> Result<T> {
        if result.is_err()
            && !self.database.needs_restore()
            && self.database.verify_reader().await.is_err()
            && !self.database.is_ready_for_read()
        {
            self.unavailable.store(true, Ordering::Release);
        }
        result
    }
}

impl RecoveryRegistry {
    fn protects(&self, app_id: &str) -> bool {
        self.offline.contains_key(app_id) || self.protected.contains_key(app_id)
    }

    fn ensure_available(&self, app_id: &str) -> Result<()> {
        self.ensure_required(app_id, RequiredStores::All)
    }

    fn required<'a>(&'a self, app_id: &str, scope: RequiredStores) -> impl Iterator<Item = &'a String> {
        self.auxiliaries.get(app_id).into_iter().flatten().filter_map(move |(kind, id)| match (scope, kind) {
            (RequiredStores::All, _) | (_, auxiliary::Kind::Identity) => Some(id),
            (RequiredStores::DataAndIdentity, auxiliary::Kind::Usage | auxiliary::Kind::Secrets) => None,
        })
    }

    fn ensure_required(&self, app_id: &str, scope: RequiredStores) -> Result<()> {
        ensure!(
            !self.offline.contains_key(app_id),
            "App {app_id} has no confirmed available S3 database. Complete or recover its enrollment before serving it."
        );
        let auxiliaries = self.auxiliaries.get(app_id).map(Vec::as_slice).unwrap_or_default();
        if let Some(app) = self.protected.get(app_id) {
            ensure!(app.is_ready(), "App {app_id} has no available S3 writer lease.");
        } else {
            ensure!(auxiliaries.is_empty(), "App {app_id} has no registered main database.");
        }
        for identity in self.required(app_id, scope) {
            ensure!(
                self.protected.get(identity).is_some_and(|store| store.is_ready()),
                "App {app_id} auxiliary database {identity} is not available."
            );
        }
        Ok(())
    }
}

impl AppRecovery {
    fn registry(&self) -> MutexGuard<'_, RecoveryRegistry> {
        self.registry.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn protects(&self, app_id: &str) -> bool {
        self.registry().protects(app_id)
    }

    pub fn ensure_available(&self, app_id: &str) -> Result<()> {
        self.registry().ensure_available(app_id)
    }

    pub fn allow_store_change(&self, app_id: &str, operation: &str) -> Result<()> {
        let registry = self.registry();
        if !registry.protects(app_id) {
            return Ok(());
        }
        registry.ensure_available(app_id)?;
        let complete = registry.auxiliaries.get(app_id).is_some_and(|ids| ids.len() == auxiliary::KINDS.len());
        cut_change_result(app_id, !complete, operation)
    }

    fn link_auxiliary_group(&self, app_id: &str) -> Result<()> {
        let registry = self.registry();
        registry.ensure_available(app_id)?;
        let auxiliary = registry.auxiliaries.get(app_id).context("Auxiliary group is missing.")?;
        let members = std::iter::once(app_id)
            .chain(auxiliary.iter().map(|(_, id)| id.as_str()))
            .map(|id| registry.protected.get(id).cloned().context("Auxiliary group is incomplete."))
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
        let registry = self.registry();
        registry.ensure_available(app_id)?;
        Ok(registry.protected.get(app_id).cloned())
    }

    pub(crate) async fn recovered_build(
        &self,
        app_id: &str,
        reference: &konae_backup::database_log::AppCutRef,
    ) -> Result<Option<String>> {
        let app = self.cut_writer(app_id)?.context("Missing app writer during catalog recovery.")?;
        let cut = app.repository.app_cut_reuse(reference).await?;
        ensure!(cut.metadata()["appId"] == app_id, "Recovered cut belongs to another app.");
        crate::installation::app_catalog::published_build_in(cut.metadata())
    }

    pub(crate) async fn confirmed_cut(&self, app_id: &str) -> Result<Option<konae_backup::database_log::AppCutReuse>> {
        match self.cut_writer(app_id)? {
            Some(app) => Ok(Some(app.confirmed_cut().await?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn confirmed_blob_digest(&self, app_id: &str, id: &str, size: u64) -> Result<Option<String>> {
        let Some(cut) = self.confirmed_cut(app_id).await? else { return Ok(None) };
        let path = format!("apps/{app_id}/data/files/{id}.blob");
        let file = cut.file(&path).context("The confirmed app has no such file.")?;
        ensure!(file.size == size, "Stored file differs from its confirmed size.");
        Ok(Some(file.sha256.clone()))
    }

    pub async fn publish_app_cut(&self, state: &crate::AppState, app_id: &str) -> Result<()> {
        self.publish_files(state, app_id, None).await
    }

    pub(crate) async fn publish_files(
        &self,
        state: &crate::AppState,
        app_id: &str,
        staged: Option<(&str, &Path)>,
    ) -> Result<()> {
        self.change_publication(state, app_id, None, staged).await
    }

    pub async fn replace_app_cut(&self, state: &crate::AppState, app_id: &str, image: &Path) -> Result<()> {
        self.change_publication(state, app_id, Some(image), None).await
    }

    async fn change_publication(
        &self,
        state: &crate::AppState,
        app_id: &str,
        image: Option<&Path>,
        staged: Option<(&str, &Path)>,
    ) -> Result<()> {
        use crate::installation::app_catalog;

        let Some(app) = self.cut_writer(app_id)? else {
            ensure!(image.is_none(), "App has no S3 recovery writer.");
            return Ok(());
        };
        ensure!(app.is_ready(), "App {app_id} has no valid S3 writer lease.");
        let result = async {
            let staged = staged.map_or(repository::Staged::None, |(id, path)| repository::Staged::File(id, path));
            let cut = app
                .prepare_next_cut(
                    &state.data_root,
                    state.files.store.as_ref(),
                    repository::BlobChange { staged, ..Default::default() },
                )
                .await?;
            let catalogued = app_catalog::enabled(state);
            if catalogued {
                app_catalog::prepare(state, app_id, &cut).await?;
            }
            let confirmed = match image {
                Some(image) => {
                    app.database.replace_with_app_cut(image.to_owned(), cut).await?;
                    app.database.app_cut_ref().await?.context("Replacement confirmed without an app cut.")?
                }
                None => app.database.publish_app_cut(cut).await?,
            };
            if catalogued {
                app_catalog::confirm(state, app_id, confirmed).await?;
            }
            Ok(())
        }
        .await;
        if result.is_err() {
            app.unavailable.store(true, Ordering::Release);
        }
        result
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

    pub(crate) fn ensure_data_and_identity(&self, app_id: &str) -> Result<()> {
        self.registry().ensure_required(app_id, RequiredStores::DataAndIdentity)
    }

    pub(crate) async fn admit_request(&self, app_id: &str, scope: RequiredStores) -> Result<()> {
        let pending = {
            let registry = self.registry();
            std::iter::once(app_id)
                .chain(registry.required(app_id, scope).map(String::as_str))
                .filter_map(|id| registry.protected.get(id))
                .filter(|app| app.database.needs_restore() && !app.unavailable.load(Ordering::Acquire))
                .map(|app| app.database.clone())
                .collect::<Vec<_>>()
        };
        for database in pending {
            database.restore_confirmed().await?;
        }
        self.registry().ensure_required(app_id, scope)
    }

    pub async fn verify_available(&self, app_id: &str) -> Result<()> {
        self.verify(app_id, RequiredStores::All, ReadVerification::Connection).await
    }

    pub(crate) async fn verify_request(&self, app_id: &str, scope: RequiredStores) -> Result<()> {
        self.admit_request(app_id, scope).await?;
        self.verify(app_id, scope, ReadVerification::Connection).await
    }

    pub(crate) fn check_heads_early(&self, app_id: &str, scope: RequiredStores) {
        let registry = self.registry();
        for id in std::iter::once(app_id).chain(registry.required(app_id, scope).map(String::as_str)) {
            if let Some(app) = registry.protected.get(id) {
                app.database.check_head_early();
            }
        }
    }

    pub(crate) async fn verify_read_response(&self, app_id: &str) -> Result<()> {
        self.verify(app_id, RequiredStores::All, ReadVerification::Response).await
    }

    pub(crate) async fn verify_runtime_response(&self, app_id: &str) -> Result<()> {
        self.verify(app_id, RequiredStores::DataAndIdentity, ReadVerification::Response).await
    }

    async fn verify(&self, app_id: &str, scope: RequiredStores, verification: ReadVerification) -> Result<()> {
        let identities = {
            let registry = self.registry();
            registry.ensure_required(app_id, scope)?;
            let auxiliary = registry.required(app_id, scope).map(String::as_str);
            std::iter::once(app_id).chain(auxiliary).map(str::to_owned).collect::<Vec<_>>()
        };
        // Each database has its own freshness window. Wait for every check, even
        // on failure, so each stopped writer is fenced before returning.
        let results = futures_util::future::join_all(identities.into_iter().map(|identity| async move {
            if let Some(database) = self.database(&identity) {
                verification
                    .check(&database)
                    .await
                    .with_context(|| format!("App {app_id} cannot verify database {identity}."))?;
            }
            Ok::<_, anyhow::Error>(())
        }))
        .await;
        for result in results {
            result?;
        }
        self.registry().ensure_required(app_id, scope)
    }

    pub fn ensure_copy_safe(&self, app_id: &str) -> Result<()> {
        self.ensure_available(app_id).with_context(|| format!("Cannot copy local SQLite data for app {app_id}."))
    }

    /// Only the authenticated remote history can be read while SQLite is closed.
    pub(crate) fn ensure_history_copy_safe(&self, app_id: &str) -> Result<()> {
        let registry = self.registry();
        if matches!(registry.offline.get(app_id), Some(Offline::Dormant | Offline::Evicted)) {
            return Ok(());
        }
        ensure!(registry.protected.contains_key(app_id), "App {app_id} is not registered for history capture.");
        registry.ensure_available(app_id)
    }

    pub(crate) fn dormant(&self, app: &str) -> bool {
        matches!(self.registry().offline.get(app), Some(Offline::Dormant | Offline::Evicted))
    }

    pub(crate) fn mark_dormant(&self, app_id: &str) {
        let mut registry = self.registry();
        if !registry.protected.contains_key(app_id) {
            registry.offline.entry(app_id.to_owned()).or_insert(Offline::Dormant);
        }
    }

    #[cfg(test)]
    pub(crate) fn clear_dormant_for_test(&self, app_id: &str) {
        self.registry().offline.remove(app_id);
    }

    pub(crate) fn restored_dormant(&self, app: &str) -> Result<()> {
        let mut registry = self.registry();
        ensure!(
            !registry.protected.contains_key(app) && !registry.auxiliaries.contains_key(app),
            "Restored app still has resident database handles."
        );
        registry.offline.insert(app.to_owned(), Offline::Dormant);
        Ok(())
    }

    pub(crate) fn ordinary_reopen(&self, app_id: &str) -> bool {
        matches!(self.registry().offline.get(app_id), Some(Offline::Evicted | Offline::ReopenFailed))
    }

    pub(crate) fn install(
        &self,
        root: &Path,
        app_id: String,
        repository: konae_backup::database_log::Repository,
        database: Database,
    ) -> Result<()> {
        if repository.has_points() {
            crate::copies::points::mark_opened(root, &app_id)?;
        }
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
        let mut stores = self.registry();
        ensure!(!stores.protected.contains_key(&identity), "Database {identity} already has an S3 recovery writer.");
        let database_path = normalized_path(&database_path)?;
        let app = Arc::new(ProtectedApp {
            path: database_path.clone(),
            id: identity.clone(),
            repository,
            database,
            runtime: tokio::runtime::Handle::try_current().context("App durability startup needs a Tokio runtime.")?,
            unavailable: AtomicBool::new(false),
            store_group: Mutex::new(None),
            reader_generation: uuid::Uuid::new_v4(),
        });
        let mut registry = protected_databases();
        ensure!(
            registry.get(&database_path).and_then(Weak::upgrade).is_none(),
            "An app database already has an S3 recovery writer."
        );
        registry.insert(database_path, Arc::downgrade(&app));
        stores.offline.remove(&identity);
        stores.protected.insert(identity, app);
        Ok(())
    }

    pub(crate) fn database(&self, app_id: &str) -> Option<Database> {
        self.registry().protected.get(app_id).map(|app| app.database.clone())
    }

    pub(crate) fn database_for_path(&self, path: &Path) -> Result<Option<Database>> {
        let Some(app) = registered_database(path)? else {
            return Ok(None);
        };
        self.ensure_available(&app.id)?;
        ensure!(app.is_ready(), "Database {} has no valid S3 writer lease.", app.id);
        Ok(Some(app.database.clone()))
    }

    /// Stops serving the app until it reopens from its confirmed S3 history.
    pub(crate) fn reopen_from_history(&self, app_id: &str) {
        if let Some(app) = self.registry().protected.get(app_id) {
            app.unavailable.store(true, Ordering::Release);
        }
    }

    /// Keeps the app closed until a restart or an explicit recovery.
    pub fn mark_unavailable(&self, app_id: &str) {
        let mut registry = self.registry();
        registry.offline.insert(app_id.to_owned(), Offline::Unavailable);
        if let Some(app) = registry.protected.get(app_id) {
            app.unavailable.store(true, Ordering::Release);
        }
    }

    pub(crate) fn resident_apps(&self) -> Vec<String> {
        self.registry().protected.keys().filter(|id| storage::valid_app_identity(id)).cloned().collect()
    }

    /// Apps that stopped after a storage failure while this Kernel still owns every database.
    pub(crate) async fn failed_apps(&self) -> Vec<String> {
        let failed = |app: &Arc<ProtectedApp>| app.unavailable.load(Ordering::Acquire) || app.database.is_stopped();
        let apps = {
            let registry = self.registry();
            registry
                .protected
                .keys()
                .filter(|id| storage::valid_app_identity(id) && !registry.offline.contains_key(*id))
                .map(|id| {
                    (
                        id.clone(),
                        std::iter::once(id)
                            .chain(registry.required(id, RequiredStores::All))
                            .filter_map(|id| registry.protected.get(id).cloned())
                            .collect::<Vec<_>>(),
                    )
                })
                .filter(|(_, databases)| databases.iter().any(failed))
                .collect::<Vec<_>>()
        };
        futures_util::future::join_all(apps.into_iter().map(|(id, databases)| async move {
            let owned = futures_util::future::join_all(
                databases.iter().filter(|app| failed(app)).map(|app| app.database.owns_head()),
            )
            .await;
            owned.into_iter().all(|owned| owned.unwrap_or(false)).then_some(id)
        }))
        .await
        .into_iter()
        .flatten()
        .collect()
    }

    pub async fn uninstall_app(&self, app_id: &str) -> Result<()> {
        self.close_app(app_id, Offline::Unavailable).await?;
        if let Some(cache) = self.cache.get() {
            cache.forget_app(app_id)?;
        }
        Ok(())
    }

    pub(crate) async fn evict_app(&self, app_id: &str) -> Result<()> {
        self.close_app(app_id, Offline::Evicted).await
    }

    pub(crate) async fn abort_open(&self, app_id: &str, ordinary_reopen: bool) -> Result<()> {
        self.close_app(app_id, if ordinary_reopen { Offline::ReopenFailed } else { Offline::Unavailable }).await
    }

    async fn close_app(&self, app_id: &str, next: Offline) -> Result<()> {
        crate::functions::forget_release(app_id);
        let databases = {
            let mut registry = self.registry();
            if next == Offline::Evicted {
                registry.ensure_available(app_id)?;
                ensure!(registry.protected.contains_key(app_id), "App {app_id} has no open database to evict.");
            }
            let mut identities = vec![app_id.to_owned()];
            identities.extend(registry.auxiliaries.remove(app_id).unwrap_or_default().into_iter().map(|(_, id)| id));
            let databases =
                identities.iter().filter_map(|identity| registry.protected.remove(identity)).collect::<Vec<_>>();
            let closing = if next == Offline::Unavailable { next } else { Offline::ReopenFailed };
            registry.offline.insert(app_id.to_owned(), closing);
            let mut paths = protected_databases();
            for app in &databases {
                if paths.get(&app.path).is_some_and(|entry| entry.ptr_eq(&Arc::downgrade(app))) {
                    paths.remove(&app.path);
                }
            }
            databases
        };
        let cache =
            self.cache.get().filter(|_| next == Offline::Evicted && databases.len() == 1 + auxiliary::KINDS.len());
        let closed = futures_util::future::join_all(databases.into_iter().map(|app| async move {
            if cache.is_some() {
                let image = app.database.clone().close_for_cache().await?;
                Ok(image.map(|image| (app.id.clone(), image)))
            } else {
                app.database.clone().close().await?;
                Ok(None)
            }
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
        if let Some(cache) = cache.cloned() {
            tokio::task::spawn_blocking(move || {
                for (id, image) in closed.into_iter().flatten() {
                    if let Err(error) = cache.put(&id, image) {
                        eprintln!("Could not cache closed database {id}: {error:#}");
                    }
                }
            })
            .await?;
        }
        self.registry().offline.insert(app_id.to_owned(), next);
        Ok(())
    }
}

fn cut_change_result(app_id: &str, protected: bool, operation: &str) -> Result<()> {
    ensure!(
        !protected,
        "App {app_id} cannot {operation} until the Kernel can publish the matching app cut atomically. No app data was changed."
    );
    Ok(())
}

pub fn open_database(path: &Path, flags: OpenFlags) -> Result<ProtectedConnection> {
    open_database_with_fence(path, flags, ReadVerification::Connection, None)
}

pub(crate) fn open_read_for_response(path: &Path) -> Result<ProtectedConnection> {
    open_database_with_fence(path, OpenFlags::SQLITE_OPEN_READ_ONLY, ReadVerification::Response, None)
}

fn registered_database(path: &Path) -> Result<Option<Arc<ProtectedApp>>> {
    registered_at(protected_databases, path)
}

fn copy_read_guard(path: &Path) -> Result<Option<(CopyReadFence, OwnedRwLockReadGuard<()>)>> {
    registered_database(path)?
        .map(|app| {
            let guard = app
                .database
                .try_local_read()
                .with_context(|| format!("Database {} still has a durable write in progress.", app.id))?;
            ensure!(app.is_ready(), "Database {} has no valid S3 writer lease.", app.id);
            Ok((CopyReadFence(app), guard))
        })
        .transpose()
}

pub(crate) fn open_read_for_copy(path: &Path) -> Result<ProtectedConnection> {
    let reader = copy_read_guard(path)?.map(|(_, guard)| ProtectedRead { _local: guard, fence: None });
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(std::time::Duration::ZERO)?;
    Ok(ProtectedConnection { connection: Some(connection), guard: None, reader })
}

pub(crate) fn pin_for_copy(path: &Path) -> Result<(konae_backup::SqliteSnapshot, Option<CopyReadFence>)> {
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
    Ok(parent.canonicalize()?.join(path.file_name().context("Database path has no filename.")?))
}

pub(crate) struct IdleIdentity {
    generation: Option<uuid::Uuid>,
    connection: Connection,
}

pub(crate) fn read_identity<T>(
    path: &Path,
    idle: Option<IdleIdentity>,
    read: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<(T, Option<IdleIdentity>)> {
    let unavailable = |_| {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(ffi::SQLITE_IOERR),
            Some("Identity store unavailable.".into()),
        )
    };
    let mut db = open_database_with_fence(path, OpenFlags::SQLITE_OPEN_READ_ONLY, ReadVerification::Connection, idle)
        .map_err(unavailable)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let value = read(&db)?;
    db.verify_read().map_err(unavailable)?;
    // Only the read-only SQLite handle survives. Each checkout acquires a
    // fresh local guard and verifies the remote head under the current lease.
    let idle = db.is_autocommit().then(|| IdleIdentity {
        generation: db.connection_read_fence().map(|app| app.reader_generation),
        connection: db.connection.take().expect("identity reader is open"),
    });
    Ok((value, idle))
}

fn open_database_with_fence(
    path: &Path,
    flags: OpenFlags,
    verification: ReadVerification,
    idle: Option<IdleIdentity>,
) -> Result<ProtectedConnection> {
    if path == Path::new(":memory:") {
        return Ok(ProtectedConnection::unprotected(Connection::open_with_flags(path, flags)?));
    }
    let app = registered_database(path)?;
    let flags = if app.is_some() { flags & !OpenFlags::SQLITE_OPEN_CREATE } else { flags };
    let (mut guard, reader) = if let Some(app) = app {
        ensure!(app.is_ready(), "App {} has no valid S3 writer lease.", app.id);
        if flags.contains(OpenFlags::SQLITE_OPEN_READ_WRITE) {
            let writer =
                app.hold_writer().with_context(|| format!("Could not hold the durable writer for app {}.", app.id))?;
            (Some(writer), None)
        } else {
            let database = app.database.clone();
            let local = match database.try_local_read() {
                Some(guard) => guard,
                None => blocking_runtime(app.runtime.clone(), async move { Ok(database.begin_local_read().await) })?,
            };
            ensure!(app.is_ready(), "App {} has no valid S3 writer lease.", app.id);
            if matches!(verification, ReadVerification::Connection) {
                app.verify_connection()
                    .with_context(|| format!("Could not verify the durable reader for app {}.", app.id))?;
            }
            (None, Some(ProtectedRead { _local: local, fence: Some((app, verification)) }))
        }
    } else {
        (None, None)
    };
    let generation = reader.as_ref().and_then(|r| r.fence.as_ref()).map(|(app, _)| app.reader_generation);
    let opened = || -> Result<Connection> {
        let connection = match idle {
            Some(idle) if idle.generation == generation && flags == OpenFlags::SQLITE_OPEN_READ_ONLY => idle.connection,
            _ => Connection::open_with_flags(path, flags)?,
        };
        if crate::copies::disk::selected() && flags.contains(OpenFlags::SQLITE_OPEN_READ_WRITE) {
            connection.pragma_update(None, "synchronous", "FULL")?;
        }
        if guard.is_some() {
            connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        }
        Ok(connection)
    }();
    let connection = match opened {
        Ok(connection) => connection,
        Err(error) => {
            if let Some(writer) = guard {
                writer.finish();
            }
            return Err(error);
        }
    };
    if let Some(guard) = guard.as_mut() {
        guard.install_wal_hook(&connection, "main", guard.app.clone());
    }
    Ok(ProtectedConnection { connection: Some(connection), guard, reader })
}

fn blocking_runtime<T: Send + 'static>(
    runtime: tokio::runtime::Handle,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let run = move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(work)))
            .map_err(|_| anyhow::anyhow!("Durable database request panicked."))?
    };
    match tokio::runtime::Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(run),
        Ok(_) => bail!("Synchronous durable SQLite access requires a multithread Tokio runtime or a blocking thread."),
        Err(_) => run(),
    }
}

pub(crate) fn open_read_write(path: &Path) -> Result<ProtectedConnection> {
    let create = if protects_path(path) { OpenFlags::empty() } else { OpenFlags::SQLITE_OPEN_CREATE };
    open_database(path, OpenFlags::SQLITE_OPEN_READ_WRITE | create)
}

pub(crate) fn open_read_only(path: &Path) -> Result<ProtectedConnection> {
    open_database(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

fn registered_at<T: 'static>(
    databases: impl Fn() -> MutexGuard<'static, HashMap<PathBuf, Weak<T>>>,
    path: &Path,
) -> Result<Option<Arc<T>>> {
    {
        let databases = databases();
        if databases.is_empty() {
            return Ok(None);
        }
        if let Some(app) = databases.get(path).and_then(Weak::upgrade) {
            return Ok(Some(app));
        }
    }
    let canonical = normalized_path(path)?;
    Ok(databases().get(&canonical).and_then(Weak::upgrade))
}

pub(crate) fn database_generation(path: &Path) -> Option<uuid::Uuid> {
    registered_database(path).ok()?.map(|app| app.reader_generation)
}

pub(crate) fn protects_path(path: &Path) -> bool {
    registered_database(path).is_ok_and(|app| app.is_some())
}

pub fn allow_path_store_change(path: &Path, operation: &str) -> Result<()> {
    let Some(app) = registered_database(path)? else {
        return Ok(());
    };
    ensure!(app.is_ready(), "Database {} has no available S3 writer.", app.id);
    if app.id == storage::INSTALLATION_ID {
        return Ok(());
    }
    let members = app.store_group.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(members) = members else {
        return cut_change_result(&app.id, true, operation);
    };
    ensure!(
        members.len() == 4 && members.iter().all(|member| member.upgrade().is_some_and(|store| store.is_ready())),
        "App databases are not all available for {operation}."
    );
    Ok(())
}

pub(crate) fn validate_admission(root: &std::path::Path, config: Option<&config::Config>) -> Result<()> {
    let enrolled = config::enrolled_app(root)?;
    match (enrolled.as_deref(), config) {
        (Some(_), None) => bail!(
            "This installation has an S3-enrolled app. Set its durability configuration before opening the local app."
        ),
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
        connection.execute_batch("CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('memory');")?;
        assert_eq!(connection.query_row("SELECT value FROM fixture", [], |row| row.get::<_, String>(0))?, "memory");
        assert!(!super::protects_path(path));
        let other = super::ProtectedConnection::open_in_memory()?;
        assert_eq!(
            other
                .query_row("SELECT count(*) FROM sqlite_schema WHERE name='fixture'", [], |row| row.get::<_, i64>(0))?,
            0
        );
        Ok(())
    }

    #[test]
    fn a_registered_database_is_found_by_its_path_or_an_alias_until_it_closes() -> anyhow::Result<()> {
        use std::{
            collections::HashMap,
            path::PathBuf,
            sync::{Arc, LazyLock, Mutex, MutexGuard, Weak},
        };
        static DATABASES: LazyLock<Mutex<HashMap<PathBuf, Weak<&str>>>> = LazyLock::new(Default::default);
        fn databases() -> MutexGuard<'static, HashMap<PathBuf, Weak<&'static str>>> {
            DATABASES.lock().unwrap()
        }

        let root = std::env::temp_dir().join(format!("konae-registered-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("data"))?;
        let real = root.canonicalize()?.join("data/usage.sqlite");
        assert!(super::registered_at(databases, &real)?.is_none());

        let app = Arc::new("open");
        databases().insert(real.clone(), Arc::downgrade(&app));
        assert_eq!(super::registered_at(databases, &real)?.as_deref(), Some(&"open"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("data"), root.join("alias"))?;
            assert_eq!(super::registered_at(databases, &root.join("alias/usage.sqlite"))?.as_deref(), Some(&"open"));
        }
        assert!(super::registered_at(databases, &root.join("data/other.sqlite"))?.is_none());
        assert!(super::registered_at(databases, &root.join("missing/usage.sqlite")).is_err());

        drop(app);
        assert!(super::registered_at(databases, &real)?.is_none());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn dormant_registration_only_admits_authenticated_history() {
        let stores = super::AppRecovery::default();
        let id = "app_dormant";
        assert!(stores.ensure_history_copy_safe(id).is_err());
        stores.mark_dormant(id);
        assert!(stores.protects(id));
        assert!(stores.ensure_history_copy_safe(id).is_ok());
        assert!(stores.ensure_copy_safe(id).is_err());
        assert!(stores.allow_store_change(id, "write").is_err());
        assert!(!stores.ordinary_reopen(id));
        stores.mark_unavailable(id);
        stores.mark_dormant(id);
        assert!(stores.ensure_history_copy_safe(id).is_err());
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
