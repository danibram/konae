use crate::{app_data::lock_release_switch, layout, write_atomic, AppLock, AppState};
use anyhow::Result;
use serde::{de::DeserializeOwned, Serialize};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

pub(super) struct Store<I> {
    filename: &'static str,
    indexes: OnceLock<Mutex<HashMap<PathBuf, I>>>,
    load: fn(&Path) -> I,
}

impl<I> Store<I> {
    pub(super) const fn new(filename: &'static str, load: fn(&Path) -> I) -> Self {
        Self { filename, indexes: OnceLock::new(), load }
    }

    pub(super) fn with_index<T>(&self, state: &AppState, f: impl FnOnce(&mut I) -> T) -> T {
        let root = &state.data_root;
        let mut indexes = self.indexes.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        f(indexes.entry(root.clone()).or_insert_with(|| (self.load)(root)))
    }

    fn path(&self, root: &Path, id: &str) -> PathBuf {
        layout::private(root, id).join(self.filename)
    }

    pub(super) fn read<T: DeserializeOwned>(&self, root: &Path, id: &str) -> Option<T> {
        serde_json::from_slice(&std::fs::read(self.path(root, id)).ok()?).ok()
    }

    pub(super) fn installed<'a, T: DeserializeOwned>(&'a self, root: &'a Path) -> impl Iterator<Item = (String, T)> + 'a {
        std::fs::read_dir(layout::apps(root)).into_iter().flatten().filter_map(move |entry| {
            let id = entry.ok()?.file_name().into_string().ok()?;
            let record = self.read(root, &id)?;
            Some((id, record))
        })
    }

    pub(super) async fn write<T: Serialize>(&self, root: &Path, id: &str, record: Option<&T>) -> Result<()> {
        let path = self.path(root, id);
        match record {
            Some(record) => write_atomic(&path, &serde_json::to_vec_pretty(record)?).await?,
            None => match tokio::fs::remove_file(&path).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            },
        }
        Ok(())
    }
}

pub(super) async fn with_recovery<T, U>(
    state: &AppState,
    id: &str,
    name: &str,
    read: impl FnOnce() -> Option<T>,
    change: impl Future<Output = Result<U>>,
    restore: impl AsyncFnOnce(Option<T>) -> Result<()>,
) -> Result<U> {
    if name.ends_with("_read") || !state.app_recovery.protects(id) {
        return change.await;
    }
    let _publication = AppLock::Publication.acquire(state, id, true).await;
    let _switch = lock_release_switch(state, id).await;
    state.app_recovery.ensure_available(id)?;
    let previous = read();
    let result = async {
        let answer = change.await?;
        state.app_recovery.publish_app_cut(&state.data_root, id, state.files.store.as_ref()).await?;
        Ok(answer)
    }.await;
    if result.is_err() {
        state.app_recovery.mark_unavailable(id);
        restore(previous).await?;
    }
    result
}
