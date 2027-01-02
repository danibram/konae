//! A restore point is a small object that keeps an earlier head. The sweep removes
//! the objects of one database folder that neither the current head nor a kept
//! point can reach. For an app's business database it also removes the uploads that
//! no app cut names. It only works on layout 2, where names say what they hold.

use super::*;
use futures_util::{FutureExt, StreamExt, future::BoxFuture};
use std::{
    collections::BTreeSet,
    sync::{LazyLock, Mutex},
};
use tokio::sync::{RwLock, RwLockReadGuard};

const POINTS: &str = "points/";
const MANAGED: [&str; 8] =
    ["segments/", "snapshots/", "app-cuts/", APP_DATA, "sources/", UPLOADS, POINTS, conditions::PROBES];
const DELETE_BATCH: usize = 256;

/// A source is named after its content and an upload keeps its ID, so a save, an import
/// or a restore can name one again just as the sweep removes it. They share this lock
/// and the sweep takes it alone.
static REWRITES: LazyLock<RwLock<()>> = LazyLock::new(RwLock::default);
static REWRITTEN: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Mutex::default);

pub async fn spare_from_sweep(object: String) {
    let _between_batches = REWRITES.read().await;
    mark_rewritten(object);
}

fn mark_rewritten(object: String) {
    REWRITTEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(object, now_ms().unwrap_or(u64::MAX));
}

struct Stored {
    key: String,
    bytes: u64,
    modified_ms: u64,
}

/// What must survive a sweep of one database folder.
pub struct Roots {
    read_at_ms: u64,
    chains: Vec<WalChain>,
    keys: HashSet<String>,
    /// Uploads that a kept app cut lists. Its bytes can be elsewhere, so a missing
    /// one is no fault here.
    uploads: HashSet<String>,
    cuts: Vec<serde_json::Value>,
}

struct WalChain {
    snapshot: u64,
    sequence: u64,
    external: Option<SegmentRef>,
    count: u32,
}

impl Roots {
    pub fn none() -> Result<Self> {
        Ok(Self {
            read_at_ms: now_ms()?,
            chains: Vec::new(),
            keys: HashSet::new(),
            uploads: HashSet::new(),
            cuts: Vec::new(),
        })
    }

    /// The metadata of every app cut that a root names.
    pub fn cut_metadata(&self) -> &[serde_json::Value] {
        &self.cuts
    }

    pub fn keep_source(&mut self, sha256: &str) {
        self.keys.insert(format!("sources/{sha256}"));
    }

    pub fn keep_point(&mut self, name: &str) {
        self.keys.insert(format!("{POINTS}{name}"));
    }

    /// Whether a root could replay a segment ending at this sequence.
    fn replays(&self, last: u64) -> bool {
        self.chains.iter().any(|chain| chain.snapshot < last && last <= chain.sequence)
    }
}

/// Fails once another Kernel may have taken the installation over.
pub type StillOwner<'a> = &'a (dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync);

#[derive(Debug, Default)]
pub struct Swept {
    /// Keys that nothing reaches. The next sweep removes the ones still unreachable.
    pub condemned: BTreeSet<String>,
    pub removed: usize,
    pub removed_bytes: u64,
    pub kept: usize,
    pub kept_bytes: u64,
}

impl ConfirmedHead {
    /// Names the history this head selects, whoever holds the lease.
    pub fn contents(&self) -> Result<String> {
        let head = &self.head;
        let selected = (&self.scope, head.sequence, &head.snapshot, &head.tail, &head.app_cut);
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&selected)?)))
    }
}

impl Repository {
    /// Writes a restore point. Points never change, so repeating one succeeds.
    pub async fn put_point(&self, name: &str, bytes: Vec<u8>) -> Result<()> {
        self.ensure_layout_2()?;
        let key = point_key(name)?;
        if let Err(failure) = self.prepare_conditional_put(&key, bytes.clone(), None)?.send().boxed().await {
            ensure!(
                self.read_point(name).await?.as_ref() == Some(&bytes),
                "Could not write restore point {name}: {failure}"
            );
        }
        Ok(())
    }

    /// The metadata of the app cut that a captured head names.
    pub async fn confirmed_cut_metadata(&self, captured: &ConfirmedHead) -> Result<serde_json::Value> {
        ensure!(captured.scope == self.scope, "Confirmed head belongs to another encryption scope.");
        let cut = captured.head.app_cut.as_ref().context("Confirmed head has no app cut.")?;
        Ok(serde_json::from_slice::<AppCutPackage>(&self.read_app_cut(cut).await?)?.metadata)
    }

    pub async fn read_point(&self, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.get(&point_key(name)?, MANIFEST_BYTES).await?.map(|(_, bytes)| bytes))
    }

    /// Point names from oldest to newest.
    pub async fn points(&self) -> Result<Vec<String>> {
        Ok(self
            .stored(POINTS)
            .await?
            .into_iter()
            .filter_map(|object| Some(object.key.strip_prefix(POINTS)?.to_owned()))
            .filter(|name| point_key(name).is_ok())
            .collect())
    }

    /// Reads the current head and everything that it and the given heads need.
    pub async fn roots(&self, earlier: &[ConfirmedHead]) -> Result<Roots> {
        self.ensure_layout_2()?;
        let read_at_ms = now_ms()?;
        let mut heads = vec![self.versioned_head().await?.head];
        for captured in earlier {
            ensure!(captured.scope == self.scope, "A restore point names another database.");
            heads.push(captured.head.clone());
        }
        let mut keys = HashSet::from(["head".to_owned()]);
        let snapshots = heads
            .iter()
            .map(|head| &head.snapshot.manifest)
            .map(|object| (&object.key, &object.sha256))
            .collect::<BTreeMap<_, _>>();
        for (key, sha256) in snapshots {
            let snapshot: SnapshotManifest =
                serde_json::from_slice(&self.get_verified(key, sha256, MANIFEST_BYTES).await?)?;
            keys.extend(snapshot.blocks.into_iter().map(|block| block.key));
            keys.insert(key.clone());
        }
        let (mut cuts, mut uploads) = (Vec::new(), HashSet::new());
        let references = heads
            .iter()
            .filter_map(|head| head.app_cut.as_ref())
            .map(|cut| (&cut.key, cut))
            .collect::<BTreeMap<_, _>>();
        for (key, reference) in references {
            let package: AppCutPackage = serde_json::from_slice(&self.read_app_cut(reference).await?)?;
            keys.extend(package.object_keys());
            uploads.extend(package.files.iter().filter_map(|file| Some(format!("{UPLOADS}{}", file.upload()?))));
            keys.insert(key.clone());
            cuts.push(package.metadata);
        }
        let mut chains = Vec::with_capacity(heads.len());
        for head in heads {
            let (external, count) = if let Some(inline) = &head.inline {
                let tail = head.tail.as_ref().context("Missing inline WAL tail.")?;
                let (metadata, _, _) = self.open_inline(&head, inline, tail).await?;
                if let Some(prefix) = &inline.prefix {
                    keys.insert(prefix.key.clone());
                }
                (metadata.prev, head.segments - 1)
            } else {
                (head.tail, head.segments)
            };
            if let Some(tail) = &external {
                keys.insert(tail.object.key.clone());
            }
            chains.push(WalChain { snapshot: head.snapshot.at, sequence: head.sequence, external, count });
        }
        Ok(Roots { read_at_ms, chains, keys, uploads, cuts })
    }

    /// Removes a head whose history only restore points need. They name that history
    /// themselves, so they still restore it.
    pub async fn retire_head(&self) -> Result<()> {
        self.ensure_layout_2()?;
        if !self.has_head().await? {
            return Ok(());
        }
        self.claim().await?;
        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(self.object_name("head"))
            .send()
            .boxed()
            .await
            .with_context(|| format!("Could not retire the head of {}.", self.scope))?;
        Ok(())
    }

    /// Keeps a package that a row names, such as a backup the owner made.
    pub async fn keep_package(&self, roots: &mut Roots, prepared: &PreparedAppCut) -> Result<()> {
        ensure!(prepared.scope == self.scope, "A stored package belongs to another database.");
        let bytes = self.get_verified(&prepared.object.key, &prepared.object.sha256, APP_CUT_BYTES).await?;
        let package: AppCutPackage = serde_json::from_slice(&bytes)?;
        roots.keys.extend(package.object_keys());
        roots.keys.insert(prepared.object.key.clone());
        Ok(())
    }

    /// Removes the objects that the previous sweep condemned and that are still
    /// unreachable, and condemns the ones that became so. An object younger than
    /// `quiet` may belong to a write in progress, so it stays.
    ///
    /// Read `roots` first. Then the listing holds every object they name, and a
    /// missing one stops the sweep before it removes anything.
    pub async fn sweep(
        &self,
        roots: &Roots,
        condemned: &BTreeSet<String>,
        quiet: Duration,
        still_owner: StillOwner<'_>,
    ) -> Result<Swept> {
        let mut stored = self.stored("").await?;
        stored.extend(self.stored_uploads().await?);
        let names = stored.iter().map(|object| object.key.as_str()).collect::<HashSet<_>>();
        if let Some(missing) = roots.keys.iter().find(|key| !names.contains(key.as_str())) {
            bail!("{} needs {missing} and the bucket does not hold it. The sweep removed nothing.", self.scope);
        }
        let segments = stored.iter().filter_map(|object| segment_end(&object.key)).collect::<Vec<_>>();
        for chain in &roots.chains {
            let through = chain.external.as_ref().map_or(chain.snapshot, |tail| tail.last);
            let needed = chain.count;
            let found = segments.iter().filter(|last| chain.snapshot < **last && **last <= through).count();
            ensure!(
                found >= needed as usize,
                "{} needs {needed} log segments up to commit {through} and the bucket holds {found}. The sweep removed nothing.",
                self.scope
            );
        }
        let oldest_write = roots.read_at_ms.saturating_sub(u64::try_from(quiet.as_millis())?);
        let mut swept = Swept::default();
        let (mut rewritable, mut others) = (Vec::new(), Vec::new());
        for object in &stored {
            let live = roots.keys.contains(&object.key)
                || roots.uploads.contains(&object.key)
                || !MANAGED.iter().any(|group| object.key.starts_with(group))
                || object.modified_ms > oldest_write
                || object.key.starts_with("segments/")
                    && segment_end(&object.key).is_none_or(|last| roots.replays(last));
            if !live && condemned.contains(&object.key) {
                let rewrite = ["sources/", UPLOADS].iter().any(|group| object.key.starts_with(group));
                if rewrite {
                    rewritable.push(object)
                } else {
                    others.push(object)
                }
                continue;
            }
            swept.kept += 1;
            swept.kept_bytes += object.bytes;
            if !live {
                swept.condemned.insert(object.key.clone());
            }
        }
        if !others.is_empty() || !rewritable.is_empty() {
            self.verify_sweep_chains(roots, &names).await?;
        }
        // A point goes before the objects it names, so no point outlives them.
        others.sort_by_key(|object| !object.key.starts_with(POINTS));
        for batch in others.chunks(DELETE_BATCH) {
            still_owner().await?;
            self.remove(batch.iter().copied(), &mut swept).await?;
        }
        for batch in rewritable.chunks(DELETE_BATCH) {
            let _alone = REWRITES.write().await;
            still_owner().await?;
            let written = {
                let mut written = REWRITTEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                written.retain(|_, at| *at > oldest_write);
                written.clone()
            };
            let unused = batch.iter().copied().filter(|object| !written.contains_key(&self.object_name(&object.key)));
            self.remove(unused, &mut swept).await?;
        }
        Ok(swept)
    }

    // A copy may have materialized an earlier, shorter tail in the same range.
    // Before deleting anything, check the exact links once per shared history.
    async fn verify_sweep_chains(&self, roots: &Roots, names: &HashSet<&str>) -> Result<()> {
        let mut verified = HashMap::<&str, (SegmentRef, u64, u32)>::new();
        'heads: for chain in &roots.chains {
            let mut next = chain.external.clone();
            let mut last = next.as_ref().map_or(chain.snapshot, |tail| tail.last);
            let mut remaining = chain.count;
            while let Some(reference) = next {
                let key = reference.object.key.as_str();
                let Some(&listed) = names.get(key) else {
                    bail!("{} needs {key} and the bucket does not hold it. The sweep removed nothing.", self.scope);
                };
                ensure!(
                    remaining > 0
                        && remaining as usize <= MAX_CHAIN
                        && reference.first > chain.snapshot
                        && reference.first <= last
                        && reference.last == last
                        && segment_end(key) == Some(last),
                    "Invalid WAL sequence at {key}. The sweep removed nothing."
                );
                if let Some((prior, base, count)) = verified.get(key) {
                    ensure!(
                        prior == &reference && *base == chain.snapshot && *count == remaining,
                        "Conflicting WAL references at {key}. The sweep removed nothing."
                    );
                    continue 'heads;
                }
                next = self
                    .get_segment(&reference)
                    .await
                    .with_context(|| format!("Cannot verify {key}. The sweep removed nothing."))?
                    .0
                    .prev;
                last = reference.first - 1;
                verified.insert(listed, (reference, chain.snapshot, remaining));
                remaining -= 1;
            }
            ensure!(remaining == 0 && last == chain.snapshot, "Incomplete WAL chain. The sweep removed nothing.");
        }
        Ok(())
    }

    async fn remove(&self, objects: impl Iterator<Item = &Stored>, swept: &mut Swept) -> Result<()> {
        let names = objects.map(|object| (self.object_name(&object.key), object.bytes)).collect::<Vec<_>>();
        let mut removals = futures_util::stream::iter(names)
            .map(|(name, bytes)| async move {
                self.client
                    .delete_object()
                    .bucket(&self.bucket)
                    .key(&name)
                    .send()
                    .boxed()
                    .await
                    .with_context(|| format!("Could not remove {name}."))?;
                Ok::<_, anyhow::Error>(bytes)
            })
            .buffer_unordered(SEGMENT_READS);
        while let Some(bytes) = removals.next().await {
            swept.removed_bytes += bytes?;
            swept.removed += 1;
        }
        Ok(())
    }

    pub async fn spare_upload(&self, file: &str) {
        spare_from_sweep(self.object_name(&format!("{UPLOADS}{file}"))).await;
    }

    /// Holds the sweep back while a save writes a source whose key can exist already.
    pub(super) async fn rewrite(&self, key: &str) -> RwLockReadGuard<'static, ()> {
        let guard = REWRITES.read().await;
        if self.has_points() {
            mark_rewritten(self.object_name(key));
        }
        guard
    }

    pub fn has_points(&self) -> bool {
        self.layout == BucketLayout::V2
    }

    pub(super) fn ensure_layout_2(&self) -> Result<()> {
        ensure!(self.has_points(), "Restore points need storage layout 2.");
        Ok(())
    }

    fn object_name(&self, key: &str) -> String {
        match (key.strip_prefix(UPLOADS), self.uploads_folder()) {
            (Some(file), Some(folder)) => format!("{folder}{file}"),
            _ => format!("{}/{key}", self.scope),
        }
    }

    async fn stored(&self, group: &str) -> Result<Vec<Stored>> {
        self.ensure_layout_2()?;
        self.list(&self.object_name(group), &self.object_name(""), "").await
    }

    /// Uploads under their own ID. A file with a name that the operator chose has a
    /// folder in its key, and only its owner's deletion removes it.
    async fn stored_uploads(&self) -> Result<Vec<Stored>> {
        let Some(folder) = self.uploads_folder() else { return Ok(Vec::new()) };
        let mut stored = self.list(&folder, &folder, UPLOADS).await?;
        stored.retain(|object| {
            object.key.len() == UPLOADS.len() + 36
                && object.key[UPLOADS.len()..].bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        });
        Ok(stored)
    }

    async fn list(&self, prefix: &str, folder: &str, group: &str) -> Result<Vec<Stored>> {
        crate::s3::list_s3_objects(&self.client, &self.bucket, prefix)
            .await?
            .into_iter()
            .map(|object| {
                let key = object
                    .key()
                    .and_then(|key| key.strip_prefix(folder))
                    .context("The bucket listed an unexpected key.")?;
                Ok(Stored {
                    key: format!("{group}{key}"),
                    bytes: object.size().unwrap_or_default().try_into()?,
                    modified_ms: object
                        .last_modified()
                        .context("The bucket listed an object without a date.")?
                        .to_millis()?
                        .try_into()?,
                })
            })
            .collect()
    }
}

/// The last commit in a segment, read from its name.
fn segment_end(key: &str) -> Option<u64> {
    key.strip_prefix("segments/")?.get(..20)?.parse().ok()
}

fn point_key(name: &str) -> Result<String> {
    ensure!(crate::parse_copy_id(name).is_some(), "Invalid restore point {name}.");
    Ok(format!("{POINTS}{name}"))
}
