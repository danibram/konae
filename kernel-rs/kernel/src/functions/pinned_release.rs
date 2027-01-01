use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::{AppState, Deployment};

use super::Published;

const STAMP_SETTLE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FileStamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime_ns: i128,
    ctime_ns: i128,
}

struct PinnedRelease {
    deployment: Weak<Deployment>,
    version: String,
    published: Published,
    digest: Arc<str>,
    stamp: Option<FileStamp>,
    bundles: Option<Arc<BTreeMap<String, String>>>,
}

impl PinnedRelease {
    fn is_for(&mut self, deployment: &Arc<Deployment>, published: &Published) -> bool {
        if std::ptr::eq(self.deployment.as_ptr(), Arc::as_ptr(deployment)) {
            return true;
        }
        let same = self.version == deployment.artifact_version && self.published == *published;
        if same {
            self.deployment = Arc::downgrade(deployment);
        }
        same
    }
}

static PINNED: OnceLock<Mutex<HashMap<String, PinnedRelease>>> = OnceLock::new();

fn pinned() -> std::sync::MutexGuard<'static, HashMap<String, PinnedRelease>> {
    PINNED.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn forget(app: &str) {
    pinned().remove(app);
}

fn digest_of(published: &Published) -> String {
    format!("{:x}", Sha256::digest(serde_json::to_vec(published).expect("published metadata serializes")))
}

pub(super) fn release_digest(deployment: &Arc<Deployment>) -> Arc<str> {
    let published = deployment.server.as_ref().unwrap();
    {
        let mut map = pinned();
        if let Some(entry) = map.get_mut(&deployment.id)
            && entry.is_for(deployment, published)
        {
            return entry.digest.clone();
        }
    }
    let digest: Arc<str> = digest_of(published).into();
    let mut map = pinned();
    if let Some(entry) = map.get_mut(&deployment.id)
        && entry.is_for(deployment, published)
    {
        return entry.digest.clone();
    }
    map.insert(
        deployment.id.clone(),
        PinnedRelease {
            deployment: Arc::downgrade(deployment),
            version: deployment.artifact_version.clone(),
            published: published.clone(),
            digest: digest.clone(),
            stamp: None,
            bundles: None,
        },
    );
    digest
}

pub(super) fn pinned_bundle(
    state: &AppState,
    deployment: &Arc<Deployment>,
    name: &str,
) -> anyhow::Result<Arc<BTreeMap<String, String>>> {
    let published = deployment.server.as_ref().ok_or_else(|| anyhow::anyhow!("Missing published metadata"))?;
    anyhow::ensure!(published.hashes.contains_key(name), "Missing published bundle hash");
    let manifest = crate::layout::server(&state.data_root, &deployment.id).join("manifest.json");
    let before = stamp(&manifest)?;
    if let Some(bundles) = cached_bundles(deployment, published, before) {
        anyhow::ensure!(bundles.contains_key(name), "Missing function bundle");
        return Ok(bundles);
    }

    let started = SystemTime::now();
    let digest = entry_digest(deployment, published);
    let disk: Published = serde_json::from_slice(&std::fs::read(&manifest)?)?;
    let disk_digest = digest_of(&disk);
    if disk_digest != digest.as_ref() {
        return Err(anyhow::anyhow!("Published server artifact changed"));
    }
    let bundles = match cached_bundles_for_release(deployment, published) {
        Some(bundles) => bundles,
        None => {
            let server = crate::layout::server(&state.data_root, &deployment.id);
            let (artifact, checked) = super::read_artifact_with_metadata(&server, Some(published))?
                .ok_or_else(|| anyhow::anyhow!("Missing server artifact"))?;
            anyhow::ensure!(&checked == published, "Published server artifact changed");
            Arc::new(artifact.bundles)
        }
    };
    anyhow::ensure!(bundles.contains_key(name), "Missing function bundle");
    let after = stamp(&manifest)?;
    let stored = match (before, after) {
        (Some(before), Some(after)) if before == after && settled(before, started) && settled(after, started) => {
            Some(after)
        }
        _ => None,
    };
    pinned().insert(
        deployment.id.clone(),
        PinnedRelease {
            deployment: Arc::downgrade(deployment),
            version: deployment.artifact_version.clone(),
            published: published.clone(),
            digest,
            stamp: stored,
            bundles: Some(bundles.clone()),
        },
    );
    Ok(bundles)
}

fn cached_bundles(
    deployment: &Arc<Deployment>,
    published: &Published,
    before: Option<FileStamp>,
) -> Option<Arc<BTreeMap<String, String>>> {
    let mut map = pinned();
    let entry = map.get_mut(&deployment.id)?;
    if entry.is_for(deployment, published) && entry.stamp.is_some() && entry.stamp == before {
        entry.bundles.clone()
    } else {
        None
    }
}

fn cached_bundles_for_release(
    deployment: &Arc<Deployment>,
    published: &Published,
) -> Option<Arc<BTreeMap<String, String>>> {
    let mut map = pinned();
    let entry = map.get_mut(&deployment.id)?;
    if entry.is_for(deployment, published) { entry.bundles.clone() } else { None }
}

fn entry_digest(deployment: &Arc<Deployment>, published: &Published) -> Arc<str> {
    let mut map = pinned();
    if let Some(entry) = map.get_mut(&deployment.id)
        && entry.is_for(deployment, published)
    {
        return entry.digest.clone();
    }
    digest_of(published).into()
}

#[cfg(unix)]
impl FileStamp {
    pub(super) fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            len: metadata.len(),
            mtime_ns: unix_ns(metadata.mtime(), metadata.mtime_nsec()),
            ctime_ns: unix_ns(metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

pub(super) fn settled(stamp: FileStamp, started: SystemTime) -> bool {
    let Some(limit) = started.checked_sub(STAMP_SETTLE) else {
        return false;
    };
    let limit_ns = system_time_ns(limit);
    stamp.mtime_ns <= limit_ns && stamp.ctime_ns <= limit_ns
}

fn system_time_ns(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    }
}

fn stamp(path: &Path) -> anyhow::Result<Option<FileStamp>> {
    #[cfg(unix)]
    {
        Ok(Some(FileStamp::of(&std::fs::symlink_metadata(path)?)))
    }
    #[cfg(not(unix))]
    {
        std::fs::symlink_metadata(path)?;
        Ok(None)
    }
}

#[cfg(unix)]
fn unix_ns(seconds: i64, nanos: i64) -> i128 {
    seconds as i128 * 1_000_000_000 + nanos as i128
}
