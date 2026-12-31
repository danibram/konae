use crate::{AppLock, AppState, app_data::lock_release_switch, layout, write_optional};
use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

pub(super) struct Store<R, I> {
    filename: &'static str,
    indexes: OnceLock<Mutex<HashMap<PathBuf, I>>>,
    load: fn(&Path) -> I,
    update: fn(&mut I, &str, Option<R>, Option<&R>),
}

impl<R: Serialize + DeserializeOwned, I> Store<R, I> {
    pub(super) const fn new(
        filename: &'static str,
        load: fn(&Path) -> I,
        update: fn(&mut I, &str, Option<R>, Option<&R>),
    ) -> Self {
        Self { filename, indexes: OnceLock::new(), load, update }
    }

    pub(super) fn with_index<T>(&self, state: &AppState, f: impl FnOnce(&mut I) -> T) -> T {
        let root = &state.data_root;
        let mut indexes = self.indexes.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        f(indexes.entry(root.clone()).or_insert_with(|| (self.load)(root)))
    }

    pub(super) fn loaded_index<T>(&self, state: &AppState, f: impl FnOnce(&I) -> T) -> Option<T> {
        self.indexes.get()?.try_lock().ok()?.get(&state.data_root).map(f)
    }

    fn path(&self, root: &Path, id: &str) -> PathBuf {
        layout::private(root, id).join(self.filename)
    }

    pub(super) fn read(&self, root: &Path, id: &str) -> Option<R> {
        serde_json::from_slice(&std::fs::read(self.path(root, id)).ok()?).ok()
    }

    pub(super) fn installed<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = (String, R)> + 'a {
        std::fs::read_dir(layout::apps(root)).into_iter().flatten().filter_map(move |entry| {
            let id = entry.ok()?.file_name().into_string().ok()?;
            let record = self.read(root, &id)?;
            Some((id, record))
        })
    }

    pub(super) async fn write(&self, state: &AppState, id: &str, record: Option<&R>) -> Result<()> {
        let previous = self.read(&state.data_root, id);
        let path = self.path(&state.data_root, id);
        let bytes = record.map(serde_json::to_vec_pretty).transpose()?;
        write_optional(&path, bytes.as_deref()).await?;
        self.with_index(state, |index| (self.update)(index, id, previous, record));
        Ok(())
    }

    pub(super) async fn with_recovery<T>(
        &self,
        state: &AppState,
        id: &str,
        name: &str,
        change: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        if name.ends_with("_read") || !state.app_recovery.protects(id) {
            return change.await;
        }
        let _publication = AppLock::Publication.acquire(state, id, true).await;
        let _switch = lock_release_switch(state, id).await;
        state.app_recovery.ensure_available(id)?;
        let previous = self.read(&state.data_root, id);
        let result = async {
            let answer = change.await?;
            state.app_recovery.publish_app_cut(state, id).await?;
            Ok(answer)
        }
        .await;
        let Err(failure) = result else { return result };
        if let Err(restore) = self.write(state, id, previous.as_ref()).await {
            state.app_recovery.reopen_from_history(id);
            return Err(failure.context(format!("Restoring the previous address failed: {restore:#}")));
        }
        Err(failure)
    }

    pub(super) fn reload(&self, state: &AppState) {
        if let Some(indexes) = self.indexes.get() {
            indexes.lock().unwrap_or_else(|e| e.into_inner()).remove(&state.data_root);
        }
    }
}
