use std::{path::{Path, PathBuf}, sync::Arc};

use crate::{AppState, NamedLockGuard, named_lock};

#[derive(Clone)]
pub struct ActionLock {
    _held: Arc<HeldLocks>,
}

struct HeldLocks {
    path: PathBuf,
    _write: Option<NamedLockGuard>,
    _database: NamedLockGuard,
}

impl ActionLock {
    pub(super) fn path(&self) -> &Path {
        &self._held.path
    }
}

pub async fn action_lock(state: &AppState, id: &str, kind: &str) -> ActionLock {
    let database = named_lock(state, id, state.app_recovery.protects(id)).await;
    let write = if kind == "query" { None } else { Some(named_lock(state, &format!("write:{id}"), true).await) };
    ActionLock {
        _held: Arc::new(HeldLocks {
            path: crate::database_path(state, id),
            _write: write,
            _database: database,
        }),
    }
}
