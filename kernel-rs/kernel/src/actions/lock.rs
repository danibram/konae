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
    let query = kind == "query";
    let protected = state.app_recovery.protects(id);
    let database = if protected && !query {
        crate::app_data::write_lock(state, id).await
    } else {
        named_lock(state, id, protected).await
    };
    let write = if query { None } else { Some(named_lock(state, &format!("write:{id}"), true).await) };
    ActionLock {
        _held: Arc::new(HeldLocks {
            path: crate::database_path(state, id),
            _write: write,
            _database: database,
        }),
    }
}
