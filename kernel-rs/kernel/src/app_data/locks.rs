use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

use crate::{AppState, app_db};

pub fn database_path(state: &AppState, id: &str) -> PathBuf {
    crate::layout::database(&state.data_root, id)
}

pub type LockMap = Arc<std::sync::Mutex<HashMap<String, Arc<RwLock<()>>>>>;

#[allow(dead_code)]
pub enum Held {
    Shared(OwnedRwLockReadGuard<()>),
    Alone(OwnedRwLockWriteGuard<()>),
}

pub struct NamedLockGuard {
    pub guard: Option<Held>,
    pub entry: Option<Arc<RwLock<()>>>,
    pub name: String,
    pub locks: LockMap,
}

impl Drop for NamedLockGuard {
    fn drop(&mut self) {
        let mut locks = self.locks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        drop(self.guard.take());
        let entry = self.entry.take();
        if entry.is_some_and(|entry| Arc::strong_count(&entry) == 2) {
            locks.remove(&self.name);
        }
    }
}

pub async fn named_lock(state: &AppState, name: &str, alone: bool) -> NamedLockGuard {
    let entry = {
        let mut locks = state.db_locks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.entry(name.to_owned()).or_insert_with(|| Arc::new(RwLock::new(()))).clone()
    };
    let mut held = NamedLockGuard {
        guard: None,
        entry: Some(entry.clone()),
        name: name.to_owned(),
        locks: state.db_locks.clone(),
    };
    held.guard =
        Some(if alone { Held::Alone(entry.write_owned().await) } else { Held::Shared(entry.read_owned().await) });
    held
}

fn waiting_write(app: &str) -> String {
    format!("waiting-write:{app}")
}

pub(crate) async fn write_lock(state: &AppState, app: &str) -> NamedLockGuard {
    let _waiting = named_lock(state, &waiting_write(app), false).await;
    named_lock(state, app, true).await
}

pub(crate) fn write_waits(state: &AppState, app: &str) -> bool {
    let locks = state.db_locks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.contains_key(&waiting_write(app))
}

pub async fn database_lock(state: &AppState, id: &str) -> NamedLockGuard {
    let held = write_lock(state, id).await;
    if crate::runtime::valid_app_id(id) {
        app_db::forget(&database_path(state, id));
    }
    held
}

#[derive(Clone, Copy)]
pub enum AppLock {
    Project,
    Publication,
    Serving,
    Identity,
    ReleaseValidation,
}

impl AppLock {
    pub async fn acquire(self, state: &AppState, app: &str, alone: bool) -> NamedLockGuard {
        let scope = match self {
            Self::Project => "project",
            Self::Publication => "publish",
            Self::Serving => "serve",
            Self::Identity => "identity",
            Self::ReleaseValidation => "release",
        };
        named_lock(state, &format!("{scope}:{app}"), alone).await
    }

    pub async fn lock_project_publication(
        state: &AppState,
        project: &str,
        app: &str,
        alone: bool,
    ) -> ProjectPublication {
        let project = Self::Project.acquire(state, project, true).await;
        let publication = Self::Publication.acquire(state, app, alone).await;
        ProjectPublication { _publication: publication, _project: project }
    }
}

pub struct ProjectPublication {
    _publication: NamedLockGuard,
    _project: NamedLockGuard,
}

pub(crate) struct ReleaseSwitch {
    database: NamedLockGuard,
    serving: NamedLockGuard,
}

impl ReleaseSwitch {
    pub(crate) fn release_database(self) -> NamedLockGuard {
        drop(self.database);
        self.serving
    }
}

pub(crate) async fn lock_release_switch(state: &AppState, id: &str) -> ReleaseSwitch {
    let serving = AppLock::Serving.acquire(state, id, true).await;
    let database = database_lock(state, id).await;
    ReleaseSwitch { database, serving }
}

pub(super) async fn lock_admin_database(
    state: &AppState,
    id: &str,
    project_id: &str,
) -> (NamedLockGuard, ProjectPublication) {
    let publication = AppLock::lock_project_publication(state, project_id, id, false).await;
    (database_lock(state, id).await, publication)
}
