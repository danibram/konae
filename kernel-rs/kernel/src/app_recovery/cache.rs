//! Only closed databases from installation storage enter this directory.
//! A checkout moves an entry out of the LRU before any asynchronous recovery.
use super::AppRecovery;
use crate::temporary::{TemporaryDirectory, private_dir_builder};
use anyhow::{Context, Result, ensure};
use konae_backup::database_log::{ClosedImage, HeadClaim, Recovery, Repository};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::SystemTime,
};

pub(super) struct DiskCache {
    root: PathBuf,
    limit: u64,
    reserve: u64,
    previous: OnceLock<[u8; 16]>,
    fresh: [u8; 16],
    index: Mutex<Index>,
}

#[derive(Default)]
struct Index {
    sizes: HashMap<String, (SystemTime, u64)>,
    order: BTreeSet<(SystemTime, String)>,
    bytes: u64,
}

impl Index {
    fn insert(&mut self, key: String, time: SystemTime, bytes: u64) {
        self.remove(&key);
        self.bytes += bytes;
        self.order.insert((time, key.clone()));
        self.sizes.insert(key, (time, bytes));
    }

    fn remove(&mut self, key: &str) {
        if let Some((time, bytes)) = self.sizes.remove(key) {
            self.bytes -= bytes;
            self.order.remove(&(time, key.to_owned()));
        }
    }
}

fn inspect(path: &Path) -> Result<(SystemTime, u64)> {
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "Invalid SQLite cache directory."
    );
    let receipt = path.join("receipt").symlink_metadata()?;
    let image = path.join("image.sqlite").symlink_metadata()?;
    ensure!(
        image.is_file() && receipt.is_file() && fs::read_dir(path)?.count() == 2,
        "Unexpected SQLite cache contents."
    );
    Ok((receipt.modified()?, receipt.len() + image.len()))
}

impl DiskCache {
    #[cfg(test)]
    fn open(data: &Path, limit: u64) -> Result<Self> {
        Self::with_reserve(data, limit, 0)
    }

    fn with_reserve(data: &Path, limit: u64, reserve: u64) -> Result<Self> {
        let root = data.join(".s3-sqlite-cache-v1");
        private_dir_builder().recursive(true).create(&root)?;
        ensure!(
            root.symlink_metadata()?.is_dir(),
            "Invalid SQLite cache root."
        );
        let mut index = Index::default();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let Some(key) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let path = entry.path();
            let published = key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit());
            if published && let Ok((time, bytes)) = inspect(&path) {
                index.insert(key, time, bytes);
                continue;
            }
            let pending = key
                .strip_prefix("pending-")
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok());
            let interrupted = published
                && entry.file_type()?.is_dir()
                && path
                    .join("receipt")
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if (pending || interrupted) && entry.file_type()?.is_dir() {
                // An interrupted move has no readers after the volume lock
                // is reacquired. Only remove the two files we created.
                for name in ["receipt", "image.sqlite"] {
                    let file = path.join(name);
                    if file.symlink_metadata().is_ok_and(|m| m.is_file()) {
                        fs::remove_file(file)?;
                    }
                }
                let _ = fs::remove_dir(path);
            }
        }
        let cache = Self {
            root,
            limit,
            reserve,
            previous: OnceLock::new(),
            fresh: *uuid::Uuid::new_v4().as_bytes(),
            index: Mutex::new(index),
        };
        cache.trim(&mut cache.index.lock().unwrap())?;
        Ok(cache)
    }

    fn check_root(&self) -> Result<()> {
        ensure!(
            self.root.symlink_metadata()?.is_dir(),
            "Invalid SQLite cache root."
        );
        Ok(())
    }

    fn discard(&self, index: &mut Index, key: &str) -> Result<()> {
        if index.sizes.contains_key(key) {
            self.check_root()?;
            let path = self.root.join(key);
            if path.try_exists()? {
                inspect(&path)?;
                let pending = self.root.join(format!("pending-{}", uuid::Uuid::new_v4()));
                fs::rename(path, &pending)?;
                let path = pending;
                fs::remove_file(path.join("receipt"))?;
                fs::remove_file(path.join("image.sqlite"))?;
                fs::remove_dir(path)?;
            }
            index.remove(key);
        }
        Ok(())
    }

    fn trim(&self, index: &mut Index) -> Result<()> {
        while !index.order.is_empty() && (index.bytes > self.limit
            || self.reserve > 0 && crate::package::free_bytes(&self.root)? < self.reserve) {
            let (_, key) = index
                .order
                .first()
                .context("SQLite cache index is empty.")?
                .clone();
            self.discard(index, &key)?;
        }
        Ok(())
    }

    fn take(&self, id: &str, target: &Path) -> Result<bool> {
        let key = crate::digest(id.as_bytes());
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        if !index.sizes.contains_key(&key) {
            return Ok(false);
        }
        self.check_root()?;
        let source = self.root.join(&key);
        index.remove(&key);
        inspect(&source)?;
        fs::rename(source, target)?;
        Ok(true)
    }

    pub(super) fn put(&self, id: &str, image: ClosedImage) -> Result<()> {
        self.check_root()?;
        let staging = TemporaryDirectory::create(&self.root, "pending-")?;
        let generation = self.previous.get().copied().unwrap_or(self.fresh);
        image.stage_for_restart(&staging.0, generation)?;
        self.publish(id, &staging.0)
    }

    fn publish(&self, id: &str, staged: &Path) -> Result<()> {
        let key = crate::digest(id.as_bytes());
        self.check_root()?;
        let (time, bytes) = inspect(staged)?;
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        self.discard(&mut index, &key)?;
        // An oversized image cannot fit even in an empty cache. It must
        // not displace other useful databases.
        if bytes > self.limit {
            return Ok(());
        }
        fs::rename(staged, self.root.join(&key))?;
        index.insert(key, time, bytes);
        self.trim(&mut index)
    }

    pub(super) fn forget_app(&self, app: &str) -> Result<()> {
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        self.discard(&mut index, &crate::digest(app.as_bytes()))?;
        for kind in super::auxiliary::KINDS {
            let id = super::auxiliary::identity(app, kind)?;
            self.discard(&mut index, &crate::digest(id.as_bytes()))?;
        }
        Ok(())
    }
}

impl AppRecovery {
    pub(crate) fn configure_cache(&self, data: &Path, bytes: &str) -> Result<()> {
        let limit = bytes
            .trim()
            .parse::<u64>()
            .context("KONAE_STORAGE_CACHE_BYTES must be a non-negative integer.")?;
        let reserve = std::env::var("KONAE_STORAGE_RESERVE_BYTES")
            .unwrap_or_else(|_| "0".into()).trim().parse::<u64>()
            .context("KONAE_STORAGE_RESERVE_BYTES must be a non-negative integer.")?;
        let cache = DiskCache::with_reserve(data, limit, reserve)?;
        ensure!(
            self.cache.set(Arc::new(cache)).is_ok(),
            "SQLite cache already initialized."
        );
        Ok(())
    }

    pub(super) fn resume_installation(&self, generation: Option<[u8; 16]>) -> Result<()> {
        if let (Some(cache), Some(generation)) = (self.cache.get(), generation) {
            ensure!(
                cache.previous.set(generation).is_ok(),
                "Already resumed an installation."
            );
        }
        Ok(())
    }

    pub(crate) fn resumed_installation(&self) -> bool {
        self.cache
            .get()
            .is_some_and(|cache| cache.previous.get().is_some())
    }

    pub(crate) fn resumed_database(&self, recovery: &Recovery) -> bool {
        // A crash rotates the generation even for apps that stay asleep until a later restart.
        self.cache
            .get()
            .and_then(|cache| cache.previous.get())
            .is_some_and(|previous| Some(*previous) == recovery.resumed_generation())
    }

    // A replacement process has already claimed a new epoch. The previous
    // clean image can still anchor WAL replay, but cannot preserve sessions.
    pub(super) fn retain_installation_base(&self, image: &Path, restored: &Path) -> Result<()> {
        let directory = restored.with_extension("cache");
        let cache = self.cache.get().context("Missing installation cache.")?;
        fs::rename(image, directory.join("image.sqlite"))?;
        cache.publish(super::storage::INSTALLATION_ID, &directory)
    }

    pub(crate) async fn close_installation(&self) -> Result<()> {
        let id = super::storage::INSTALLATION_ID;
        let (Some(cache), Some(database)) = (self.cache.get().cloned(), self.database(id)) else {
            return Ok(());
        };
        self.ensure_available(id)?;
        if let Some(image) = database.close_for_cache().await?
            && cache.limit > 0
        {
            tokio::task::spawn_blocking(move || cache.put(id, image)).await??;
        }
        Ok(())
    }

    pub(crate) async fn recover_database(
        &self,
        repository: &Repository,
        id: &str,
        destination: &Path,
        claim: HeadClaim,
    ) -> Result<Recovery> {
        let startup = id == super::storage::INSTALLATION_ID && claim == HeadClaim::Startup;
        if (startup || claim == HeadClaim::ReadOnly)
            && let Some(cache) = self.cache.get()
        {
            let directory = destination.with_extension("cache");
            match cache.take(id, &directory) {
                Ok(true) if startup => {
                    return repository
                        .begin_cached_startup(destination, &directory)
                        .await;
                }
                Ok(true) => {
                    return repository
                        .begin_cached_recovery(destination, &directory)
                        .await;
                }
                Ok(false) => {}
                Err(error) => eprintln!("Skipping SQLite cache for {id}: {error:#}"),
            }
        }
        repository.begin_recovery(destination, claim).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn publish(cache: &DiskCache, id: &str, at: u64, size: usize) -> Result<()> {
        let stage = TemporaryDirectory::create(&cache.root, "pending-")?;
        fs::write(stage.0.join("image.sqlite"), vec![1; size])?;
        let receipt = fs::File::create(stage.0.join("receipt"))?;
        receipt.set_len(1)?;
        receipt.set_modified(UNIX_EPOCH + Duration::from_secs(at))?;
        cache.publish(id, &stage.0)
    }

    #[cfg(unix)]
    #[test]
    fn pressure_discards_only_closed_images() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-cache-")?;
        let cache = DiskCache::open(&root.0, 100)?;
        publish(&cache, "one", 1, 4)?;
        let live = root.0.join("active.sqlite");
        fs::write(&live, b"active")?;
        drop(cache);
        let cache = DiskCache::with_reserve(&root.0, 100, u64::MAX)?;
        assert_eq!(cache.index.lock().unwrap().bytes, 0);
        publish(&cache, "two", 2, 4)?;
        assert_eq!(cache.index.lock().unwrap().bytes, 0);
        assert_eq!(fs::read(live)?, b"active");
        Ok(())
    }

    #[test]
    fn only_idle_images_count_and_recent_reopens_survive_pressure_and_restart() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-cache-")?;
        let cache = DiskCache::open(&root.0, 10)?;
        publish(&cache, "one", 1, 4)?;
        publish(&cache, "two", 2, 4)?;
        let working = root.0.join("working");
        assert!(cache.take("one", &working)?);
        assert!(!cache.take("one", &working)?);
        publish(&cache, "one", 3, 4)?;
        publish(&cache, "too-large", 4, 10)?;
        assert_eq!(cache.index.lock().unwrap().bytes, 10);
        publish(&cache, "three", 5, 4)?;
        assert!(!cache.take("two", &root.0.join("old"))?);
        assert_eq!(cache.index.lock().unwrap().bytes, 10);
        drop(cache);
        let cache = DiskCache::open(&root.0, 5)?;
        assert!(!cache.take("one", &root.0.join("old"))?);
        assert!(cache.take("three", &root.0.join("new"))?);
        assert_eq!(fs::read(working.join("image.sqlite"))?, vec![1; 4]);
        Ok(())
    }

    #[test]
    fn deletion_clears_all_four_images_and_zero_keeps_no_closed_image() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-cache-")?;
        let cache = DiskCache::open(&root.0, 50)?;
        publish(&cache, "example", 1, 4)?;
        for kind in super::super::auxiliary::KINDS {
            publish(
                &cache,
                &super::super::auxiliary::identity("example", kind)?,
                2,
                4,
            )?;
        }
        publish(&cache, "other", 3, 4)?;
        cache.forget_app("example")?;
        assert_eq!(cache.index.lock().unwrap().bytes, 5);
        drop(cache);
        let cache = DiskCache::open(&root.0, 0)?;
        publish(&cache, "next", 4, 1)?;
        assert_eq!(fs::read_dir(&cache.root)?.count(), 0);
        assert!(
            AppRecovery::default()
                .configure_cache(&root.0, "-1")
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn restart_removes_only_known_files_of_interrupted_cache_writes() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-cache-")?;
        let cache = DiskCache::open(&root.0, 100)?;
        let pending = cache.root.join(format!("pending-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&pending)?;
        fs::write(pending.join("receipt"), b"partial")?;
        fs::write(pending.join("image.sqlite"), b"partial")?;
        fs::write(pending.join("unrelated"), b"keep")?;
        drop(cache);
        let reopened = DiskCache::open(&root.0, 0)?;
        assert_eq!(reopened.index.lock().unwrap().bytes, 0);
        assert_eq!(fs::read_dir(&pending)?.count(), 1);
        assert_eq!(fs::read(pending.join("unrelated"))?, b"keep");
        Ok(())
    }

    #[test]
    fn interrupted_eviction_releases_space_and_allows_republishing() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-cache-")?;
        let cache = DiskCache::open(&root.0, 100)?;
        publish(&cache, "one", 1, 4)?;
        let entry = cache.root.join(crate::digest(b"one"));
        fs::remove_file(entry.join("receipt"))?;
        drop(cache);
        let empty = DiskCache::open(&root.0, 0)?;
        assert!(!entry.exists());
        drop(empty);
        let reopened = DiskCache::open(&root.0, 100)?;
        publish(&reopened, "one", 2, 4)?;
        assert!(reopened.take("one", &root.0.join("working"))?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn never_follow_cache_links_or_remove_unrecognized_files() -> Result<()> {
        use std::os::unix::fs::symlink;
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-cache-")?;
        let outside = root.0.join("live");
        fs::create_dir(&outside)?;
        fs::write(outside.join("image.sqlite"), b"keep")?;
        fs::write(outside.join("receipt"), b"keep")?;
        let cache = DiskCache::open(&root.0, 10)?;
        symlink(&outside, cache.root.join(crate::digest(b"link")))?;
        fs::write(cache.root.join("unknown"), b"keep")?;
        drop(cache);
        let cache = DiskCache::open(&root.0, 0)?;
        assert_eq!(fs::read(outside.join("image.sqlite"))?, b"keep");
        assert_eq!(fs::read(cache.root.join("unknown"))?, b"keep");
        assert!(!cache.take("link", &root.0.join("opened"))?);
        Ok(())
    }
}
