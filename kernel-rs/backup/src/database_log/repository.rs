mod cache;
mod conditions;
mod head_trace;
mod inline;
mod sweep;
use inline::{EmbeddedHead, INLINE_FORMAT, InlineWal, PlannedHead};
use head_trace::HeadTrace;
pub use cache::ClosedImage;
pub use sweep::{Roots, StillOwner, Swept, spare_from_sweep};
use crate::hex_lower;
use super::CopyObjects;
use super::wal::{MAX_SEGMENT_BYTES, Segment};
use crate::CopyKey;
use anyhow::{Context, Result, bail, ensure};
use aws_sdk_s3::Client;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{FutureExt, StreamExt, TryStreamExt, future::{join_all, try_join_all}, stream::{self, FuturesUnordered}};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const FORMAT: u32 = 1;
/// Every durable database of layout 1 lives under this prefix.
pub const V1_SCOPE: &str = "sqlite-wal/v1/";
const SNAPSHOT_READS: usize = 8;
const SEGMENT_READS: usize = 16;
const BLOCK_CHECKS: usize = 32;
const MAX_READ_AHEAD_BYTES: u64 = 128 * 1024 * 1024;
const HEAD_BYTES: usize = 40 * 1024;
const MANIFEST_BYTES: usize = 8 * 1024 * 1024;
const SEGMENT_METADATA_BYTES: usize = 4096;
const SEGMENT_OBJECT_BYTES: usize = 4 + SEGMENT_METADATA_BYTES + MAX_SEGMENT_BYTES;
const MAX_CHAIN: usize = 4096;
/// Nonce and tag, and in layout 2 the codec byte.
const ENVELOPE_BYTES: usize = 29;
const SOURCE_OBJECT_BYTES: usize = 64 * 1024 * 1024;
const APP_CUT_BYTES: usize = 8 * 1024 * 1024;
const APP_BLOCK_BYTES: usize = 4 * 1024 * 1024;
const OBJECT_WRITES: usize = 8;
const APP_DATA: &str = "app-data/";
/// Beside the database's folder, where the app serves its uploads.
const UPLOADS: &str = "files/";
const CODEC_RAW: u8 = 0;
const CODEC_ZSTD: u8 = 1;
const ZSTD_LEVEL: i32 = 3;

/// How the objects of an installation are named and encoded in its bucket.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum BucketLayout {
    /// One folder per database under `sqlite-wal/v1/`, sealed as written.
    #[default]
    V1,
    /// One folder per app, compressed before sealing.
    V2,
}

impl BucketLayout {
    fn block_bytes(self) -> usize {
        match self {
            Self::V1 => 4 * 1024 * 1024,
            Self::V2 => 1024 * 1024,
        }
    }

    fn app_data_key(self, sha256: &str) -> String {
        match self {
            Self::V1 => format!("app-data/{sha256}"),
            // A block that is being removed must never come back under its old key.
            Self::V2 => format!("app-data/{sha256}-{}", id()),
        }
    }

    fn of_scope(scope: &str) -> Self {
        if scope.starts_with(V1_SCOPE) { Self::V1 } else { Self::V2 }
    }
}

fn names_app_block(key: &str, sha256: &str) -> bool {
    hex_lower(sha256, 64)
        && match UploadBlock::parse(key) {
            Some(block) => block.sha256 == sha256,
            None => key.strip_prefix(APP_DATA).and_then(|name| name.strip_prefix(sha256))
                .is_some_and(|suffix| suffix.is_empty() || suffix.strip_prefix('-').is_some_and(|id| hex_lower(id, 32))),
        }
}

/// A block of an upload that the app serves from its own object. The app cut names
/// the bytes there, so the bucket holds them once. The key carries their digest
/// because the object is not sealed.
struct UploadBlock<'a> {
    file: &'a str,
    offset: u64,
    sha256: &'a str,
}

impl<'a> UploadBlock<'a> {
    fn parse(key: &'a str) -> Option<Self> {
        let (file, place) = key.strip_prefix(UPLOADS)?.split_once('@')?;
        let (offset, sha256) = place.split_once('-')?;
        let valid = !file.is_empty() && file.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
        (valid && hex_lower(sha256, 64)).then_some(Self { file, offset: offset.parse().ok()?, sha256 })
    }

    fn key(&self) -> String {
        format!("{UPLOADS}{}@{}-{}", self.file, self.offset, self.sha256)
    }

    fn holds(&self, bytes: &[u8]) -> bool {
        hex::encode(Sha256::digest(bytes)) == self.sha256
    }
}

fn confirmed_object_limit(key: &str) -> Result<usize> {
    if key.starts_with("snapshots/") {
        Ok(MANIFEST_BYTES)
    } else if key.starts_with("segments/") {
        Ok(SEGMENT_OBJECT_BYTES)
    } else if key.starts_with("app-cuts/") {
        Ok(APP_CUT_BYTES)
    } else if key.starts_with(APP_DATA) || UploadBlock::parse(key).is_some() {
        Ok(APP_BLOCK_BYTES)
    } else {
        bail!("Confirmed object has an unsupported key.")
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct Object {
    key: String,
    sha256: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct Snapshot {
    at: u64,
    created_ms: u64,
    manifest: Object,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct SegmentRef {
    first: u64,
    last: u64,
    object: Object,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCutRef {
    pub key: String,
    pub sha256: String,
    pub sequence: u64,
    pub published_revision: u64,
    pub permissions_sha256: String,
}

/// An authenticated head captured once for later, read-only inventory.
/// Fields are private so callers cannot substitute untrusted references. A
/// restore point keeps it inside a sealed object.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ConfirmedHead {
    scope: String,
    head: Head,
}

impl ConfirmedHead {
    pub fn same_generation_and_contents(&self, other: &Self) -> bool {
        let (a, b) = (&self.head, &other.head);
        self.scope == other.scope && a.epoch == b.epoch && a.owner == b.owner
            && a.sequence == b.sequence && a.snapshot == b.snapshot
            && a.tail == b.tail && a.app_cut == b.app_cut
    }
}

/// An immutable encrypted object selected by one authenticated durable head.
/// `encryption_scope` and `key` are the AES-GCM associated-data context; a
/// consumer must retain both when it copies or verifies the opaque object.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedObject {
    pub encryption_scope: String,
    pub key: String,
    pub sha256: String,
    pub size: u64,
    pub ciphertext_sha256: String,
    pub ciphertext_size: u64,
    pub etag: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedSnapshot {
    pub at: u64,
    pub created_ms: u64,
    pub bytes: u64,
    pub descriptor: ConfirmedObject,
    pub blocks: Vec<ConfirmedObject>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedWalSegment {
    pub first: u64,
    pub last: u64,
    pub object: ConfirmedObject,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedAppCutFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub blocks: Vec<ConfirmedObject>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedAppCut {
    pub reference: AppCutRef,
    pub manifest: ConfirmedObject,
    pub files: Vec<ConfirmedAppCutFile>,
}

/// A validated, immutable view of the history named by one authenticated
/// durable head. Lease fields are deliberately absent, so a renewal does not
/// change the content fingerprint.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedHistory {
    pub sequence: u64,
    pub wal_bytes: u64,
    pub snapshot: ConfirmedSnapshot,
    pub wal_segments: Vec<ConfirmedWalSegment>,
    pub app_cut: Option<ConfirmedAppCut>,
    fingerprint: String,
}

impl ConfirmedHistory {
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns every immutable object in this history, in deterministic order.
    pub fn objects(&self) -> Vec<&ConfirmedObject> {
        let mut objects = vec![&self.snapshot.descriptor];
        objects.extend(&self.snapshot.blocks);
        objects.extend(self.wal_segments.iter().map(|segment| &segment.object));
        if let Some(cut) = &self.app_cut {
            objects.push(&cut.manifest);
            for file in &cut.files {
                objects.extend(&file.blocks);
            }
        }
        objects
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FingerprintObject<'a> {
    encryption_scope: &'a str,
    key: &'a str,
    sha256: &'a str,
    size: u64,
    ciphertext_sha256: &'a str,
    ciphertext_size: u64,
}

impl<'a> From<&'a ConfirmedObject> for FingerprintObject<'a> {
    fn from(object: &'a ConfirmedObject) -> Self {
        Self {
            encryption_scope: &object.encryption_scope,
            key: &object.key,
            sha256: &object.sha256,
            size: object.size,
            ciphertext_sha256: &object.ciphertext_sha256,
            ciphertext_size: object.ciphertext_size,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FingerprintSnapshot<'a> {
    at: u64,
    created_ms: u64,
    bytes: u64,
    descriptor: FingerprintObject<'a>,
    blocks: Vec<FingerprintObject<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FingerprintWalSegment<'a> {
    first: u64,
    last: u64,
    object: FingerprintObject<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FingerprintAppCutFile<'a> {
    path: &'a str,
    size: u64,
    sha256: &'a str,
    blocks: Vec<FingerprintObject<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FingerprintAppCut<'a> {
    reference: &'a AppCutRef,
    manifest: FingerprintObject<'a>,
    files: Vec<FingerprintAppCutFile<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryFingerprint<'a> {
    encryption_scope: &'a str,
    sequence: u64,
    wal_bytes: u64,
    snapshot: FingerprintSnapshot<'a>,
    wal_segments: Vec<FingerprintWalSegment<'a>>,
    app_cut: Option<FingerprintAppCut<'a>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PreparedAppCut {
    #[serde(skip)]
    metadata: serde_json::Value,
    scope: String,
    object: Object,
    published_revision: u64,
    permissions_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCutPackage {
    pub version: u32,
    pub metadata: serde_json::Value,
    pub files: Vec<AppCutFile>,
}

pub enum AppCutSource<'a> {
    Blocks,
    Omit,
    Candidate(&'a [u8]),
}

impl AppCutPackage {
    /// The objects that hold the package's bytes.
    fn object_keys(&self) -> impl Iterator<Item = String> {
        self.files.iter().flat_map(|file| &file.blocks).map(|block| match UploadBlock::parse(&block.key) {
            Some(upload) => format!("{UPLOADS}{}", upload.file),
            None => block.key.clone(),
        })
    }

    fn validate_inventory(&self, max_bytes: u64) -> Result<()> {
        let mut paths = HashSet::new();
        let mut package_bytes = 0u64;
        for file in &self.files {
            ensure!(
                crate::safe_relative_path(&file.path)
                    && !file.path.contains('\0')
                    && paths.insert(file.path.as_str())
                    && hex_lower(&file.sha256, 64),
                "App-cut manifest has an invalid or duplicate path.");
            ensure!(
                file.size.div_ceil(APP_BLOCK_BYTES as u64) == file.blocks.len() as u64,
                "App-cut file {} has the wrong block count.",
                file.path);
            let mut block_bytes = 0u64;
            for (index, block) in file.blocks.iter().enumerate() {
                ensure!(
                    names_app_block(&block.key, &block.sha256)
                        && block.size > 0
                        && block.size as usize <= APP_BLOCK_BYTES
                        && (index + 1 == file.blocks.len()
                            || block.size as usize == APP_BLOCK_BYTES),
                    "App-cut file {} has an invalid block reference.",
                    file.path);
                block_bytes = block_bytes
                    .checked_add(u64::from(block.size)).context("App-cut file size overflow.")?;
            }
            ensure!(block_bytes == file.size, "App-cut block sizes differ from the size of {}.", file.path);
            package_bytes = package_bytes.checked_add(file.size).context("App-cut size overflow.")?;
            ensure!(package_bytes <= max_bytes, "App-cut package exceeds the {max_bytes}-byte staging limit.");
        }
        for file in &self.files {
            for (slash, _) in file.path.match_indices('/') {
                ensure!(!paths.contains(&file.path[..slash]), "App-cut path is both a file and a directory.");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCutFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub blocks: Vec<AppCutBlock>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCutBlock {
    pub key: String,
    pub size: u32,
    pub sha256: String,
}

impl AppCutFile {
    /// Describes an upload that stays where the app serves it.
    pub async fn in_place(path: String, file: &str, mut bytes: impl tokio::io::AsyncRead + Unpin) -> Result<Self> {
        use tokio::io::AsyncReadExt;
        let (mut content_hash, mut size, mut blocks) = (Sha256::new(), 0u64, Vec::new());
        loop {
            let mut block = Vec::new();
            (&mut bytes).take(APP_BLOCK_BYTES as u64).read_to_end(&mut block).await?;
            if block.is_empty() {
                break;
            }
            content_hash.update(&block);
            let sha256 = hex::encode(Sha256::digest(&block));
            let key = UploadBlock { file, offset: size, sha256: &sha256 }.key();
            ensure!(names_app_block(&key, &sha256), "Upload {file} has an invalid ID.");
            blocks.push(AppCutBlock { key, size: block.len() as u32, sha256 });
            size += block.len() as u64;
        }
        Ok(Self { path, size, sha256: hex::encode(content_hash.finalize()), blocks })
    }

    pub fn is_in_place(&self) -> bool {
        self.blocks.iter().all(|block| UploadBlock::parse(&block.key).is_some())
    }

    /// The upload that this path holds, wherever its bytes are.
    fn upload(&self) -> Option<&str> {
        self.path.split_once("/data/files/")?.1.strip_suffix(".blob")
    }
}

pub struct AppCutReuse {
    scope: String,
    files: BTreeMap<String, AppCutFile>,
    blocks: HashMap<String, String>,
    metadata: serde_json::Value,
}

impl AppCutReuse {
    pub fn file(&self, path: &str) -> Option<&AppCutFile> {
        self.files.get(path)
    }

    pub fn metadata(&self) -> &serde_json::Value {
        &self.metadata
    }
}

impl AppCutRef {
    fn valid_object_reference(&self) -> bool {
        self.key.starts_with("app-cuts/")
            && hex_lower(&self.sha256, 64)
            && hex_lower(&self.permissions_sha256, 64)
    }

    fn matches_metadata(&self, metadata: &serde_json::Value) -> bool {
        matches_cut_metadata(metadata, self.published_revision, &self.permissions_sha256)
    }
}

fn matches_cut_metadata(metadata: &serde_json::Value, revision: u64, permissions_sha256: &str) -> bool {
    metadata["publishedRevision"].as_u64() == Some(revision)
        && metadata["permissionsSha256"].as_str() == Some(permissions_sha256)
}

impl PreparedAppCut {
    pub fn metadata(&self) -> &serde_json::Value {
        &self.metadata
    }

    pub fn sha256(&self) -> &str {
        &self.object.sha256
    }

    fn reference(&self, sequence: u64) -> AppCutRef {
        AppCutRef {
            key: self.object.key.clone(),
            sha256: self.object.sha256.clone(),
            sequence,
            published_revision: self.published_revision,
            permissions_sha256: self.permissions_sha256.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct Head {
    format: u32,
    revision: String,
    owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    node: Option<String>,
    epoch: u64,
    until_ms: u64,
    sequence: u64,
    wal_bytes: u64,
    segments: u32,
    snapshot: Snapshot,
    tail: Option<SegmentRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inline: Option<InlineWal>,
    #[serde(default)]
    app_cut: Option<AppCutRef>,
}

impl Head {
    fn next_epoch(&self) -> Result<u64> {
        self.epoch.checked_add(1).context("Durable database epoch exhausted.")
    }

    fn sequence_after(&self, segment: &Segment) -> Result<u64> {
        self.sequence.checked_add(u64::from(segment.commit_count())).context("Durable sequence exhausted.")
    }
}

#[derive(Deserialize, Serialize)]
struct SnapshotManifest {
    bytes: u64,
    blocks: Vec<Object>,
}

#[derive(Deserialize, Serialize)]
struct SegmentMetadata {
    first: u64,
    last: u64,
    prev: Option<SegmentRef>,
}

struct VersionedHead {
    head: Head,
    etag: String,
}

#[derive(Debug)]
pub(super) struct LeaseHeld;

impl std::fmt::Display for LeaseHeld {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Durable database already has a writer.")
    }
}
impl std::error::Error for LeaseHeld {}

#[derive(Debug)]
pub(super) struct LeaseReplaced;

impl std::fmt::Display for LeaseReplaced {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Durable database writer lease was replaced.")
    }
}
impl std::error::Error for LeaseReplaced {}

#[derive(Debug)]
struct HeadTimeout(&'static str);

impl std::fmt::Display for HeadTimeout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}
impl std::error::Error for HeadTimeout {}

#[derive(Clone)]
struct PendingHead {
    proposed: Arc<Head>,
    deadline: tokio::time::Instant,
}

enum LeaseState {
    ReadOnly,
    HistoricalReadOnly,
    Held {
        deadline: tokio::time::Instant,
        pending: Option<PendingHead>,
    },
    Expired {
        pending: Option<PendingHead>,
    },
    Fenced,
    Publishing {
        proposed: Arc<Head>,
        seal: Option<PendingHead>,
    },
    Faulted,
}

pub struct Lease {
    scope: String,
    version: VersionedHead,
    state: LeaseState,
    recovered: bool,
}

impl Lease {
    pub(super) fn is_read_only(&self) -> bool {
        matches!(self.state, LeaseState::ReadOnly | LeaseState::HistoricalReadOnly)
    }

    pub fn sequence(&self) -> u64 {
        self.version.head.sequence
    }

    pub(super) fn is_live(&self) -> bool {
        matches!(self.state, LeaseState::Held { deadline, .. } if tokio::time::Instant::now() < deadline)
    }

    pub(super) fn is_fenced(&self) -> bool {
        matches!(self.state, LeaseState::Fenced)
    }

    pub(super) fn is_reclaimable(&self) -> bool {
        matches!(self.state, LeaseState::Held { .. } | LeaseState::Expired { .. })
    }

    pub(super) fn can_restore(&self) -> bool {
        self.is_reclaimable() || matches!(self.state, LeaseState::Publishing { .. })
    }

    pub(super) fn remaining(&self) -> Duration {
        self.deadline()
            .map_or(Duration::ZERO, |deadline| deadline.saturating_duration_since(tokio::time::Instant::now()))
    }

    pub(super) fn read_revision(&self) -> super::ReadRevision {
        let head = &self.version.head;
        super::ReadRevision {
            sequence: head.sequence,
            snapshot_sha256: head.snapshot.manifest.sha256.clone(),
            tail_sha256: head.tail.as_ref().map(|tail| tail.object.sha256.clone()),
        }
    }

    pub fn bytes_since_snapshot(&self) -> u64 {
        self.version.head.wal_bytes
    }

    pub fn segments_since_snapshot(&self) -> u32 {
        self.version.head.segments
    }

    pub fn epoch(&self) -> u64 {
        self.version.head.epoch
    }

    pub(super) fn recovered(&self) -> bool {
        self.recovered
    }

    pub(super) fn deadline(&self) -> Option<tokio::time::Instant> {
        match self.state {
            LeaseState::Held { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    pub fn app_cut_ref(&self) -> Option<&AppCutRef> {
        self.version.head.app_cut.as_ref()
    }

    fn pending(&self) -> Option<PendingHead> {
        match &self.state {
            LeaseState::Held { pending, .. } | LeaseState::Expired { pending } => pending.clone(),
            LeaseState::ReadOnly | LeaseState::HistoricalReadOnly | LeaseState::Fenced | LeaseState::Publishing { .. } | LeaseState::Faulted => None,
        }
    }

    fn set_pending(&mut self, next: Option<PendingHead>) {
        match &mut self.state {
            LeaseState::Held { pending, .. } | LeaseState::Expired { pending } => *pending = next,
            LeaseState::ReadOnly | LeaseState::HistoricalReadOnly | LeaseState::Fenced | LeaseState::Publishing { .. } | LeaseState::Faulted => {}
        }
    }

    fn confirm_renewal(&mut self, version: VersionedHead, deadline: tokio::time::Instant) -> Result<()> {
        self.hold(version, deadline);
        if tokio::time::Instant::now() >= deadline {
            self.expire();
            bail!("Durable database lease expired during publication.");
        }
        Ok(())
    }

    fn hold(&mut self, version: VersionedHead, deadline: tokio::time::Instant) {
        self.version = version;
        self.state = LeaseState::Held {
            deadline,
            pending: None,
        };
    }

    pub(super) fn expire(&mut self) {
        if let LeaseState::Held { pending, .. } = &mut self.state {
            self.state = LeaseState::Expired {
                pending: pending.take(),
            };
        }
    }

    fn fence(&mut self) {
        self.state = LeaseState::Fenced;
    }

    pub(super) fn fault(&mut self) {
        self.state = LeaseState::Faulted;
    }
}

pub struct Recovery {
    repository: Repository,
    lease: Lease,
    destination: PathBuf,
    readiness: CutReadiness,
    resumed_generation: Option<[u8; 16]>,
}

enum CutReadiness {
    Standalone,
    NeedsMaterialization(Vec<u8>),
    NeedsValidation(Vec<u8>),
    Ready(Vec<u8>),
}

impl Recovery {
    /// The authenticated receipt matched the complete head before any startup claim.
    pub fn resumed_generation(&self) -> Option<[u8; 16]> {
        self.resumed_generation
    }

    pub(super) fn heartbeat_interval(&self) -> Duration {
        self.repository.heartbeat_interval()
    }

    pub fn app_cut_ref(&self) -> Option<&AppCutRef> {
        self.lease.app_cut_ref()
    }

    pub fn app_cut_manifest(&self) -> Option<&[u8]> {
        match &self.readiness {
            CutReadiness::Standalone => None,
            CutReadiness::NeedsMaterialization(manifest)
            | CutReadiness::NeedsValidation(manifest)
            | CutReadiness::Ready(manifest) => Some(manifest),
        }
    }

    pub fn destination(&self) -> &Path {
        &self.destination
    }

    pub async fn verify_lease(&mut self) -> Result<()> {
        self.repository.verify_lease(&mut self.lease).await
    }

    pub fn relocate_database(&mut self, destination: &Path) -> Result<()> {
        if destination == self.destination {
            return Ok(());
        }
        let current = self.destination.try_exists()?;
        let target = destination.try_exists()?;
        ensure!(current ^ target, "Recovery database must exist at exactly one of its staging or final paths.");
        if current {
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(&self.destination, destination)?;
        }
        validate_image(destination)?;
        if let Some(parent) = destination.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        self.destination = destination.to_owned();
        Ok(())
    }

    fn checked_manifest(&self) -> Result<AppCutPackage> {
        let CutReadiness::NeedsMaterialization(manifest) = &self.readiness else {
            bail!("This recovery does not need app-cut materialization.");
        };
        let reference = self.lease.app_cut_ref().context("Durable database head has no app cut.")?;
        let package: AppCutPackage = serde_json::from_slice(manifest)
            .context("App-cut manifest has an unsupported shape.")?;
        ensure!(package.version == 1, "App-cut manifest version is not supported.");
        ensure!(package.metadata.is_object(), "App-cut metadata must be a JSON object.");
        ensure!(reference.matches_metadata(&package.metadata), "App-cut metadata differs from its head reference.");
        Ok(package)
    }

    /// The current head authenticates the folder inventory independently of the SQLite cache.
    /// The caller validates its actual contents before the final head check.
    pub fn reuse_app_cut(
        &mut self, validate: impl FnOnce(&AppCutPackage, &Path) -> bool,
    ) -> Result<Option<AppCutPackage>> {
        let package = self.checked_manifest()?;
        package.validate_inventory(u64::MAX)?;
        if !validate(&package, &self.destination) { return Ok(None); }
        self.cut_materialized()?;
        Ok(Some(package))
    }

    fn cut_materialized(&mut self) -> Result<()> {
        let CutReadiness::NeedsMaterialization(manifest) = &mut self.readiness else {
            bail!("This recovery does not need app-cut materialization.");
        };
        self.readiness = CutReadiness::NeedsValidation(std::mem::take(manifest));
        Ok(())
    }

    pub async fn materialize_app_cut(&mut self, destination: &Path) -> Result<AppCutPackage> {
        self.materialize_app_cut_where(destination, |_| true).await
    }

    /// Check the entire manifest. The caller validates externally stored files
    /// against that manifest before marking the cut ready.
    pub async fn materialize_app_cut_where(
        &mut self, destination: &Path, include: impl Fn(&str) -> bool + Sync,
    ) -> Result<AppCutPackage> {
        self.materialize_app_cut_using(destination, |path| {
            if include(path) { AppCutSource::Blocks } else { AppCutSource::Omit }
        }).await
    }

    /// Candidate bytes replace block reads only when the authenticated file digest matches.
    pub async fn materialize_app_cut_using<'a>(
        &mut self, destination: &Path, source: impl Fn(&str) -> AppCutSource<'a> + Sync,
    ) -> Result<AppCutPackage> {
        let package = self.checked_manifest()?;
        let package = self.repository.materialize_package(
            package, destination, Some(&mut self.lease), u64::MAX, &source,
        ).await?;
        self.cut_materialized()?;
        Ok(package)
    }

    pub async fn mark_app_cut_ready(&mut self) -> Result<()> {
        let CutReadiness::NeedsValidation(manifest) = &mut self.readiness else {
            bail!("The app cut must be materialized before it can open.");
        };
        self.repository.verify_lease(&mut self.lease).await?;
        self.readiness = CutReadiness::Ready(std::mem::take(manifest));
        Ok(())
    }

    pub async fn renew(&mut self) -> Result<()> {
        self.repository.keep_recovery_current(&mut self.lease).await
    }

    pub(super) fn into_parts(self) -> Result<(Repository, Lease, PathBuf)> {
        ensure!(
            matches!(self.readiness, CutReadiness::Standalone | CutReadiness::Ready(_)),
            "The recovered app cut must be validated before it can open.");
        Ok((self.repository, self.lease, self.destination))
    }
}

/// How a process claims an existing durable head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadClaim {
    /// Take the head now, even when the previous lease is still valid.
    Startup,
    /// Refuse while the previous lease has not expired.
    WhenFree,
    /// Recover and validate a confirmed image without writing its S3 head.
    ReadOnly,
}

#[derive(Clone)]
pub struct Repository {
    client: Client,
    bucket: String,
    scope: String,
    layout: BucketLayout,
    key: Arc<CopyKey>,
    duration: Duration,
    node: Option<String>,
    app_read_window: Option<Duration>,
    installation_read_window: Option<Duration>,
    copy_objects: Option<Arc<CopyObjects>>,
    saved: Option<Arc<HashMap<String, SavedEnvelope>>>,
    starts_again: bool,
}

struct SavedEnvelope {
    etag: String,
    path: PathBuf,
}

struct SealedPut {
    request: aws_sdk_s3::operation::put_object::builders::PutObjectFluentBuilder,
    plaintext_sha256: String,
}

impl Repository {
    pub fn new(
        client: Client,
        bucket: String,
        database_id: &str,
        key: Arc<CopyKey>,
        duration: Duration,
    ) -> Result<Self> {
        ensure!(
            !database_id.is_empty()
                && database_id.len() <= 128
                && database_id
.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')), "Invalid durable database ID.");
        Self::open(client, bucket, format!("{V1_SCOPE}{database_id}"), BucketLayout::V1, key, duration)
    }

    /// Opens a store of layout 2 in its own folder of the bucket.
    pub fn in_folder(
        client: Client,
        bucket: String,
        folder: &str,
        key: Arc<CopyKey>,
        duration: Duration,
    ) -> Result<Self> {
        ensure!(
            crate::safe_relative_path(folder) && !folder.starts_with(V1_SCOPE),
            "Invalid durable database folder.");
        Self::open(client, bucket, folder.to_owned(), BucketLayout::V2, key, duration)
    }

    fn open(
        client: Client, bucket: String, scope: String, layout: BucketLayout, key: Arc<CopyKey>, duration: Duration,
    ) -> Result<Self> {
        ensure!(!bucket.is_empty(), "A durable database needs an S3 bucket.");
        ensure!(
            (Duration::from_millis(250)..=Duration::from_secs(300)).contains(&duration),
            "Durable database lease must be between 250 ms and five minutes.");
        Ok(Self {
            client,
            bucket,
            scope,
            layout,
            key,
            duration,
            node: None,
            app_read_window: None,
            installation_read_window: None,
            copy_objects: None,
            saved: None,
            starts_again: false,
        })
    }

    /// Lets `create` take the place of a head whose history only restore points need.
    /// They name that history themselves, so they still restore it.
    pub fn starting_again(mut self) -> Result<Self> {
        self.ensure_layout_2()?;
        self.starts_again = true;
        Ok(self)
    }

    /// Reads immutable objects from the previous copy before asking S3.
    pub fn with_copy_objects(mut self, objects: Arc<CopyObjects>) -> Self {
        self.copy_objects = Some(objects);
        self
    }

    /// Reads a history that a copy saved, from the envelopes of that copy. The
    /// bucket is neither read nor written.
    pub fn for_saved_history(
        mut self, history: &ConfirmedHistory, mut envelopes: HashMap<String, PathBuf>,
    ) -> Result<Self> {
        let mut saved = HashMap::new();
        for object in history.objects() {
            ensure!(
                object.encryption_scope == history.snapshot.descriptor.encryption_scope,
                "Saved history mixes encryption scopes.");
            if let Some(path) = envelopes.remove(&object.key) {
                saved.insert(object.key.clone(), SavedEnvelope { etag: object.etag.clone(), path });
            }
        }
        self.scope = history.snapshot.descriptor.encryption_scope.clone();
        self.layout = BucketLayout::of_scope(&self.scope);
        self.saved = Some(Arc::new(saved));
        Ok(self)
    }

    /// The caller holds the exclusive lock of the volume that owns this identity.
    pub fn for_app_volume(mut self, node: Option<Uuid>, read_window: Duration) -> Result<Self> {
        ensure!(
            (Duration::from_secs(1)..=Duration::from_secs(300)).contains(&read_window),
            "KONAE_STORAGE_REVALIDATE_SECONDS must be between 1 and 300."
        );
        self.node = node.map(|id| id.to_string());
        self.app_read_window = Some(read_window);
        Ok(self)
    }

    pub fn for_installation(mut self, window: Duration) -> Result<Self> {
        ensure!(self.installation_store(), "Expected the installation database.");
        let limit = self.duration.saturating_sub(super::writer::READ_MARGIN);
        ensure!(!window.is_zero() && !limit.is_zero(), "Invalid installation read window.");
        self.installation_read_window = Some(window.min(limit));
        Ok(self)
    }

    pub(super) fn read_window(&self) -> Option<Duration> {
        self.app_read_window.or(self.installation_read_window)
    }

    pub(super) fn lease_duration(&self) -> Duration {
        self.duration
    }

    pub(super) fn heartbeat_interval(&self) -> Duration {
        (self.duration / 6).min(Duration::from_secs(5))
    }

    pub async fn create(&self, image: &Path) -> Result<Lease> {
        self.create_inner(image, None).await
    }

    pub async fn create_with_app_cut(
        &self,
        image: &Path,
        app_cut: PreparedAppCut,
    ) -> Result<Lease> {
        self.create_inner(image, Some(app_cut)).await
    }

    /// Stores a database that nobody opens here, so it gives up the lease at once.
    pub async fn store(&self, image: &Path, app_cut: Option<PreparedAppCut>) -> Result<()> {
        let mut lease = self.create_inner(image, app_cut).await?;
        self.release_lease(&mut lease, None).await
    }

    pub(super) async fn create_inner(&self, image: &Path, app_cut: Option<PreparedAppCut>) -> Result<Lease> {
        self.ensure_prepared_app_cut(app_cut.as_ref()).await?;
        let earlier = self.read_head().await?;
        ensure!(earlier.is_none() || self.starts_again, "Durable database is already initialized.");
        let now = now_ms()?;
        if earlier.as_ref().is_some_and(|earlier| earlier.head.until_ms > now) {
            return Err(LeaseHeld.into());
        }
        let epoch = earlier.as_ref().map_or(Ok(1), |earlier| earlier.head.next_epoch())?;
        let snapshot = self.put_snapshot(image, 0, None).await?;
        self.claim_head(
            Head {
                format: FORMAT,
                revision: id(),
                owner: id(),
                node: self.node.clone(),
                epoch,
                until_ms: 0,
                sequence: 0,
                wal_bytes: 0,
                segments: 0,
                snapshot,
                tail: None,
                inline: None,
                app_cut: app_cut.map(|cut| cut.reference(0)),
            },
            earlier.as_ref().map(|earlier| earlier.etag.as_str()),
        )
        .await
    }

    pub async fn prepare_app_cut(
        &self,
        staging: &Path,
        metadata: serde_json::Value,
        published_revision: u64,
        permissions_sha256: &str,
    ) -> Result<PreparedAppCut> {
        self.prepare_app_cut_reusing(
            staging,
            metadata,
            published_revision,
            permissions_sha256,
            None,
            Vec::new(),
        )
        .await
    }

    pub async fn prepare_operation_payload(
        &self,
        staging: &Path,
        purpose: &str,
        mut metadata: serde_json::Map<String, serde_json::Value>,
    ) -> Result<PreparedAppCut> {
        let binding = hex::encode(Sha256::digest(purpose.as_bytes()));
        metadata.insert("publishedRevision".into(), 1.into());
        metadata.insert("permissionsSha256".into(), binding.clone().into());
        self.prepare_app_cut(staging, serde_json::Value::Object(metadata), 1, &binding).await
    }

    pub async fn app_cut_reuse(&self, reference: &AppCutRef) -> Result<AppCutReuse> {
        let bytes = self.read_app_cut(reference).await?;
        let package: AppCutPackage =
            serde_json::from_slice(&bytes).context("App-cut manifest has an unsupported shape.")?;
        ensure!(
            package.version == 1 && reference.matches_metadata(&package.metadata),
            "App-cut manifest differs from its head reference.");
        let mut files = BTreeMap::new();
        let mut blocks = HashMap::new();
        for file in package.files {
            for block in &file.blocks {
                ensure!(names_app_block(&block.key, &block.sha256),
                    "App-cut file {} has an invalid block reference.", file.path);
                if block.key.starts_with(APP_DATA) {
                    blocks.insert(block.sha256.clone(), block.key.clone());
                }
            }
            ensure!(files.insert(file.path.clone(), file).is_none(), "Duplicate app-cut path.");
        }
        Ok(AppCutReuse {
            scope: self.scope.clone(),
            files,
            blocks,
            metadata: package.metadata,
        })
    }

    pub async fn prepare_app_cut_reusing(
        &self,
        staging: &Path,
        metadata: serde_json::Value,
        published_revision: u64,
        permissions_sha256: &str,
        reuse: Option<(&AppCutReuse, Vec<String>)>,
        uploads: Vec<AppCutFile>,
    ) -> Result<PreparedAppCut> {
        ensure!(metadata.is_object(), "App-cut metadata must be a JSON object.");
        ensure!(hex_lower(permissions_sha256, 64), "App-cut permissions need a lowercase SHA-256.");
        ensure!(
            matches_cut_metadata(&metadata, published_revision, permissions_sha256),
            "App-cut metadata differs from its head reference.");
        let mut files = BTreeMap::new();
        let mut stored = reuse.as_ref().map(|(previous, _)| previous.blocks.clone()).unwrap_or_default();
        if let Some((previous, paths)) = &reuse {
            ensure!(previous.scope == self.scope, "App cut belongs to another durable database.");
            for path in paths {
                let file = previous.file(path).context("Reused path is missing from its app cut.")?;
                files.insert(path.clone(), file.clone());
            }
        }
        for file in uploads {
            ensure!(self.uploads_folder().is_some() && file.is_in_place(), "App-cut upload {} is not in place.", file.path);
            ensure!(files.insert(file.path.clone(), file).is_none(), "Duplicate app-cut path.");
        }
        let mut writes = FuturesUnordered::new();
        for (relative, path) in app_files(staging)? {
            ensure!(
                relative != "data/database.sqlite"
                    && crate::sqlite_files::sidecar_base(&relative).is_none(),
                "The app cut stores business SQLite through the durable WAL head.");
            let mut input = std::fs::File::open(path)?;
            let mut content_hash = Sha256::new();
            let mut size = 0u64;
            let mut blocks = Vec::new();
            while let Some(bytes) = read_block(&mut input, APP_BLOCK_BYTES)? {
                size = size.checked_add(bytes.len() as u64).context("App-cut file size overflow.")?;
                content_hash.update(&bytes);
                let block_size = bytes.len() as u32;
                let sha256 = hex::encode(Sha256::digest(&bytes));
                let key = match stored.get(&sha256) {
                    Some(key) => key.clone(),
                    None => {
                        let key = self.layout.app_data_key(&sha256);
                        if writes.len() == OBJECT_WRITES {
                            writes.try_next().await?;
                        }
                        writes.push(self.put_app_data(key.clone(), bytes));
                        stored.insert(sha256.clone(), key.clone());
                        key
                    }
                };
                blocks.push(AppCutBlock {
                    key,
                    size: block_size,
                    sha256,
                });
            }
            let file = AppCutFile {
                path: relative.clone(),
                size,
                sha256: hex::encode(content_hash.finalize()),
                blocks,
            };
            ensure!(files.insert(relative, file).is_none(), "Duplicate app-cut path.");
        }
        writes.try_collect::<()>().await?;
        let package = AppCutPackage {
            version: 1,
            metadata,
            files: files.into_values().collect(),
        };
        let manifest = serde_json::to_vec(&package)?;
        ensure!(
            !manifest.is_empty() && manifest.len() <= APP_CUT_BYTES,
            "App-cut manifest exceeds {} MiB.",
            APP_CUT_BYTES / (1024 * 1024));
        let object = self.put_object("app-cuts", manifest).await?;
        Ok(PreparedAppCut {
            metadata: package.metadata,
            scope: self.scope.clone(),
            object,
            published_revision,
            permissions_sha256: permissions_sha256.to_owned(),
        })
    }

    pub async fn materialize_prepared(
        &self,
        prepared: &PreparedAppCut,
        destination: &Path,
    ) -> Result<AppCutPackage> {
        self.materialize_prepared_with_limit(prepared, destination, u64::MAX)
            .await
    }

    pub async fn materialize_prepared_with_limit(
        &self,
        prepared: &PreparedAppCut,
        destination: &Path,
        max_bytes: u64,
    ) -> Result<AppCutPackage> {
        let package = self.checked_package(prepared).await?;
        self.materialize_package(package, destination, None, max_bytes, &|_| AppCutSource::Blocks).await
    }

    async fn materialize_package<'a>(
        &self,
        package: AppCutPackage,
        destination: &Path,
        mut lease: Option<&mut Lease>,
        max_bytes: u64,
        source: &(dyn Fn(&str) -> AppCutSource<'a> + Sync),
    ) -> Result<AppCutPackage> {
        ensure!(!destination.try_exists()?, "App-cut materialization needs an empty staging path.");
        package.validate_inventory(max_bytes)?;
        std::fs::create_dir_all(destination)?;
        let mut cleanup = RemoveDirectory(destination.to_owned(), false);
        let mut previous = None::<(&AppCutBlock, Vec<u8>)>;
        for file in &package.files {
            let candidate = match source(&file.path) {
                AppCutSource::Omit => continue,
                AppCutSource::Candidate(bytes) if bytes.len() as u64 == file.size
                    && hex::encode(Sha256::digest(bytes)) == file.sha256 => Some(bytes),
                _ => None,
            };
            let target = destination.join(&file.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(&target)?;
            if let Some(bytes) = candidate {
                output.write_all(bytes)?;
                output.sync_all()?;
                continue;
            }
            let mut file_hash = Sha256::new();
            let mut file_size = 0u64;
            for block in &file.blocks {
                if let Some(lease) = lease.as_deref_mut() {
                    self.renew_during_recovery_if_due(lease).await?;
                }
                let bytes = match previous.take().filter(|(last, _)| {
                    last.key == block.key && last.sha256 == block.sha256
                }) {
                    Some((_, bytes)) => bytes,
                    None => self.get_verified(&block.key, &block.sha256, APP_BLOCK_BYTES).await?,
                };
                ensure!(bytes.len() == block.size as usize, "App-cut block size differs for {}.", file.path);
                file_size = file_size.checked_add(bytes.len() as u64).context("App-cut file size overflow.")?;
                file_hash.update(&bytes);
                output.write_all(&bytes)?;
                previous = block.key.starts_with(APP_DATA).then_some((block, bytes));
            }
            ensure!(
                file_size == file.size && hex::encode(file_hash.finalize()) == file.sha256,
                "App-cut file {} failed its size or SHA-256 check.",
                file.path);
            output.sync_all()?;
        }
        std::fs::File::open(destination)?.sync_all()?;
        cleanup.1 = true;
        Ok(package)
    }

    pub async fn publish_app_cut(
        &self,
        lease: &mut Lease,
        prepared: PreparedAppCut,
    ) -> Result<AppCutRef> {
        self.checked_package(&prepared).await?;
        self.require_recovered(lease)?;
        let mut proposed = lease.version.head.clone();
        let reference = prepared.reference(proposed.sequence);
        proposed.app_cut = Some(reference.clone());
        self.advance(lease, proposed).await?;
        Ok(reference)
    }

    pub async fn claim(&self) -> Result<Lease> {
        let version = self.versioned_head().await?;
        let mut proposed = version.head;
        if proposed.until_ms > now_ms()? {
            return Err(LeaseHeld.into());
        }
        self.bump_ownership(&mut proposed)?;
        self.claim_head(proposed, Some(&version.etag)).await
    }

    /// A node-scoped head can replace a live lease only from the same locked volume.
    pub async fn claim_at_startup(&self) -> Result<Lease> {
        self.claim_startup_version(self.versioned_head().await?).await
    }

    async fn claim_startup_version(&self, version: VersionedHead) -> Result<Lease> {
        let mut proposed = version.head;
        let previous_until = proposed.until_ms;
        let now = now_ms()?;
        let still_valid = previous_until > now;
        if still_valid
            && (self.app_read_window.is_some() || proposed.node.is_some())
            && (self.node.is_none() || proposed.node != self.node)
        {
            return Err(LeaseHeld.into());
        }
        self.bump_ownership(&mut proposed)?;
        let lease = self.claim_head(proposed, Some(&version.etag)).await?;
        if still_valid {
            let left = (previous_until - now) as f64 / 1000.0;
            eprintln!(
                "Took over {} from a lease still valid for {left:.1} s (until {previous_until} ms). If another Kernel is running against this bucket, stop it.",
                self.store_label());
        }
        Ok(lease)
    }

    fn bump_ownership(&self, head: &mut Head) -> Result<()> {
        head.owner = id();
        head.node.clone_from(&self.node);
        head.epoch = head.next_epoch()?;
        Ok(())
    }

    pub(super) async fn claim_recovered_image(&self, lease: &mut Lease) -> Result<()> {
        ensure!(
            lease.scope == self.scope && lease.is_read_only() && lease.recovered,
            "An unclaimed durable database must recover before opening a writer."
        );
        let observed = self.verify_image(lease).await?;
        let mut proposed = observed.head;
        if proposed.until_ms > now_ms()?
            && (self.node.is_none() || self.node != proposed.node)
        {
            return Err(LeaseHeld.into());
        }
        self.bump_ownership(&mut proposed)?;
        *lease = self.claim_head(proposed, Some(&observed.etag)).await?;
        lease.recovered = true;
        Ok(())
    }

    pub(super) fn store_label(&self) -> &str {
        self.scope
            .strip_prefix(V1_SCOPE)
            .unwrap_or(self.scope.as_str())
    }

    pub(super) fn installation_store(&self) -> bool {
        self.app_read_window.is_none() && self.store_label() == "installation"
    }

    pub(super) async fn release_lease(
        &self, lease: &mut Lease, candidate: Option<&mut ClosedImage>,
    ) -> Result<()> {
        ensure!(
            (self.app_read_window.is_some() || self.installation_store())
                && lease.scope == self.scope
                && lease.is_reclaimable()
                && lease.pending().is_none(),
            "Cannot release an unconfirmed durable database writer lease."
        );
        let mut proposed = lease.version.head.clone();
        proposed.revision = id();
        proposed.until_ms = 0;
        lease.fault();
        match self.put_head(&proposed, Some(&lease.version.etag)).await {
            Ok(_) => Ok(()),
            Err(failure) => match self.read_head().await {
                Ok(Some(observed)) if observed.head == proposed => Ok(()),
                Ok(_) => Err(failure).context("Durable database lease release was not confirmed."),
                Err(readback) => Err(readback).context(format!(
                    "Could not verify durable database lease release after the update failed: {failure:#}"
                )),
            },
        }?;
        if let Some(image) = candidate {
            image.head = proposed;
        }
        Ok(())
    }

    pub async fn renew(&self, lease: &mut Lease) -> Result<()> {
        self.require_writer(lease)?;
        if self.reconcile_pending_renewal(lease).await? {
            return Ok(());
        }
        self.publish_lease(lease, lease.version.head.clone()).await
    }

    pub async fn reclaim_if_unchanged(&self, lease: &mut Lease) -> Result<u64> {
        ensure!(lease.scope == self.scope && lease.is_reclaimable(), LeaseReplaced);
        if let Some(pending) = lease.pending() {
            let observed = self.read_lease_head(lease).await?;
            let version = self.resolve_pending(lease, observed, &pending).await?;
            if tokio::time::Instant::now() < pending.deadline {
                lease.hold(version, pending.deadline);
                return Ok(lease.epoch());
            }
            lease.version = version;
            lease.set_pending(None);
            lease.expire();
        }
        let mut proposed = lease.version.head.clone();
        proposed.epoch = proposed.next_epoch()?;
        self.publish_lease(lease, proposed).await?;
        Ok(lease.epoch())
    }

    async fn publish_lease(&self, lease: &mut Lease, mut proposed: Head) -> Result<()> {
        let deadline = tokio::time::Instant::now() + self.duration;
        self.update_revision(&mut proposed)?;
        let pending = PendingHead { proposed: Arc::new(proposed), deadline };
        lease.set_pending(Some(pending.clone()));
        let version = match self.put_head(&pending.proposed, Some(&lease.version.etag)).await {
            Ok(version) => version,
            Err(error) if error.is::<HeadTimeout>() => return Err(error),
            Err(error) => {
                let observed = self.read_lease_head(lease).await?;
                if observed.head != *pending.proposed {
                    return Err(error);
                }
                observed
            }
        };
        lease.confirm_renewal(version, deadline)
    }

    pub async fn verify_lease(&self, lease: &mut Lease) -> Result<()> {
        if lease.is_read_only() {
            ensure!(lease.scope == self.scope, "Durable database scope differs.");
            lease.version = self.verify_image(lease).await?;
            return Ok(());
        }
        self.require_writer(lease)?;
        if !self.reconcile_pending_renewal(lease).await? {
            self.read_lease_head(lease).await?;
        }
        self.require_writer(lease)
    }

    pub(super) async fn is_owner(&self, lease: &Lease) -> Result<bool> {
        let Some(VersionedHead { head, .. }) = self.read_head().await? else { return Ok(false) };
        Ok(head.owner == lease.version.head.owner || (self.node.is_some() && head.node == self.node))
    }

    pub(super) async fn revalidate_image(&self, lease: &mut Lease) -> Result<()> {
        if self.installation_store() {
            self.read_lease_head(lease).await?;
        } else {
            self.verify_image(lease).await?;
        }
        Ok(())
    }

    async fn verify_image(&self, lease: &mut Lease) -> Result<VersionedHead> {
        let observed = self.versioned_head().await?;
        let current = &lease.version.head;
        if observed.head.sequence != current.sequence
            || observed.head.snapshot != current.snapshot
            || observed.head.tail != current.tail
            || observed.head.app_cut != current.app_cut
        {
            lease.fence();
            bail!("Confirmed durable database image changed.");
        }
        Ok(observed)
    }

    /// Reads and authenticates the manifest of a prepared cut.
    pub async fn checked_package(&self, prepared: &PreparedAppCut) -> Result<AppCutPackage> {
        ensure!(prepared.scope == self.scope, "Prepared app cut belongs to another durable database.");
        let reference = prepared.reference(0);
        let bytes = self.read_app_cut(&reference).await?;
        let package: AppCutPackage = serde_json::from_slice(&bytes)?;
        ensure!(
            package.version == 1 && reference.matches_metadata(&package.metadata),
            "Prepared app-cut metadata differs from its authenticated manifest.");
        Ok(package)
    }

    pub async fn append(&self, lease: &mut Lease, segment: &Segment) -> Result<u64> {
        if !self.commit_can_claim(lease) {
            return self.append_under_lease(lease, segment, None).await;
        }
        let head = lease.version.head.clone();
        let last = head.sequence_after(segment)?;
        let plan = self.plan_tail(head, segment, last);
        let planned = if lease.is_live() { self.renew_during(lease, plan).await? } else { plan.await? };
        match planned {
            PlannedHead::Embedded(head) => self.claim_with(lease, head).await?,
            PlannedHead::Uploads(_) => {
                if !lease.is_live() {
                    self.reclaim_if_unchanged(lease).await?;
                }
                let mut head = self.renew_during(lease, self.upload(planned)).await?;
                head.epoch = lease.epoch();
                self.advance(lease, head).await?;
            }
        }
        Ok(last)
    }

    /// A renewal changes only the revision and expiry, and `advance` sets both again.
    fn renew_during<T>(
        &self,
        lease: &mut Lease,
        transfer: impl Future<Output = Result<T>>,
    ) -> impl Future<Output = Result<T>> {
        let mut transfer = Box::pin(transfer);
        async move {
            loop {
                let due = lease.remaining().saturating_sub(self.duration / 2);
                tokio::select! {
                    biased;
                    result = &mut transfer => return result,
                    _ = tokio::time::sleep(due) => self.renew_if_due(lease).await?,
                }
            }
        }
    }

    pub async fn append_with_app_cut(
        &self,
        lease: &mut Lease,
        segment: &Segment,
        app_cut: PreparedAppCut,
    ) -> Result<u64> {
        self.checked_package(&app_cut).await?;
        self.append_under_lease(lease, segment, Some(app_cut)).await
    }

    async fn append_under_lease(
        &self,
        lease: &mut Lease,
        segment: &Segment,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<u64> {
        self.require_recovered(lease)?;
        let mut head = lease.version.head.clone();
        let last = head.sequence_after(segment)?;
        if let Some(cut) = app_cut {
            head.app_cut = Some(cut.reference(last));
        }
        let head = self.renew_during(lease, async {
            self.upload(self.plan_tail(head, segment, last).await?).await
        }).await?;
        self.advance(lease, head).await?;
        Ok(last)
    }

    pub(super) fn commit_can_claim(&self, lease: &Lease) -> bool {
        self.app_read_window.is_some()
            && lease.scope == self.scope
            && lease.recovered
            && lease.version.head.app_cut.is_some()
            && lease.is_reclaimable()
            && lease.pending().is_none()
    }

    async fn claim_with(&self, lease: &mut Lease, head: EmbeddedHead) -> Result<()> {
        ensure!(self.commit_can_claim(lease), LeaseReplaced);
        let mut head = head.into_head();
        if !lease.is_live() {
            head.epoch = head.next_epoch()?;
        }
        self.publish_head(lease, head).await
    }

    pub async fn checkpoint(&self, lease: &mut Lease, image: &Path) -> Result<()> {
        self.checkpoint_with_app_cut(lease, image, None).await
    }

    pub async fn checkpoint_with_app_cut(
        &self,
        lease: &mut Lease,
        image: &Path,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<()> {
        self.ensure_prepared_app_cut(app_cut.as_ref()).await?;
        self.require_recovered(lease)?;
        let snapshot = self.put_snapshot(image, lease.sequence(), Some(lease)).await?;
        let mut proposed = lease.version.head.clone();
        proposed.snapshot = snapshot;
        proposed.tail = None;
        proposed.inline = None;
        proposed.format = FORMAT;
        proposed.segments = 0;
        proposed.wal_bytes = 0;
        if let Some(cut) = app_cut {
            proposed.app_cut = Some(cut.reference(proposed.sequence));
        }
        self.advance(lease, proposed).await
    }

    pub async fn replace_with_app_cut(
        &self,
        lease: &mut Lease,
        image: &Path,
        app_cut: PreparedAppCut,
    ) -> Result<()> {
        self.checkpoint_with_app_cut(lease, image, Some(app_cut))
            .await
    }

    pub async fn begin_recovery(&self, destination: &Path, claim: HeadClaim) -> Result<Recovery> {
        let lease = match claim {
            HeadClaim::Startup => self.claim_at_startup().await?,
            HeadClaim::WhenFree => self.claim().await?,
            HeadClaim::ReadOnly => Lease {
                scope: self.scope.clone(),
                version: self.versioned_head().await?,
                state: LeaseState::ReadOnly,
                recovered: false,
            },
        };
        self.recover_lease(lease, destination).await
    }

    /// A process that stopped leaves its lease to run out. This waits for that long,
    /// and refuses when a live writer keeps renewing it.
    pub async fn begin_recovery_after_lease(&self, destination: &Path) -> Result<Recovery> {
        let stop = tokio::time::Instant::now() + self.duration + Duration::from_secs(1);
        loop {
            match self.begin_recovery(destination, HeadClaim::WhenFree).await {
                Err(failure) if failure.is::<LeaseHeld>() && tokio::time::Instant::now() < stop =>
                    tokio::time::sleep(Duration::from_secs(1)).await,
                result => return result,
            }
        }
    }

    /// Captures and validates the immutable objects selected by one
    /// authenticated head. This is a read-only reference snapshot: it does
    /// not claim or renew a lease and does not materialize SQLite locally.
    /// A live inline tail has no immutable object until a copy stores it.
    /// To create a copy, call materialize_for_copy on the captured head first.
    pub async fn confirmed_history(&self) -> Result<ConfirmedHistory> {
        let head = self.capture_confirmed_head().await?;
        self.inventory_confirmed_head(&head).await
    }

    /// Reconstructs a SQLite image from a verified historical reference after
    /// its authenticated object envelopes have been restored to this store.
    /// It never changes the current S3 head or claims its writer lease.
    pub async fn recover_confirmed_history(
        &self,
        history: &ConfirmedHistory,
        destination: &Path,
    ) -> Result<()> {
        let head = self.head_from_confirmed_history(history)?;
        let verified = self.inventory_head(head.clone()).await?;
        ensure!(
            verified.fingerprint == history.fingerprint,
            "Confirmed history fingerprint differs from its verified objects."
        );
        let mut lease = Lease {
            scope: self.scope.clone(),
            version: VersionedHead { head, etag: String::new() },
            state: LeaseState::HistoricalReadOnly,
            recovered: false,
        };
        self.recover(&mut lease, destination).await
    }

    /// Materializes the app files selected by a confirmed history into a new
    /// directory after rechecking the complete authenticated history graph.
    pub async fn materialize_confirmed_app_cut(
        &self,
        history: &ConfirmedHistory,
        destination: &Path,
    ) -> Result<()> {
        let head = self.head_from_confirmed_history(history)?;
        let verified = self.inventory_head(head).await?;
        ensure!(
            verified.fingerprint == history.fingerprint,
            "Confirmed history fingerprint differs from its verified objects."
        );
        let cut = history.app_cut.as_ref().context("Confirmed history has no app cut.")?;
        let bytes = self.read_confirmed_object(&cut.manifest).await?;
        let package: AppCutPackage = serde_json::from_slice(&bytes)
            .context("Confirmed app-cut manifest has an unsupported shape.")?;
        ensure!(
            package.version == 1 && cut.reference.matches_metadata(&package.metadata),
            "Confirmed app-cut manifest differs from its authenticated reference."
        );
        ensure!(!destination.try_exists()?, "App-cut materialization needs an empty staging path.");
        let parent = destination.parent().context("App-cut destination needs a parent directory.")?;
        std::fs::create_dir_all(parent)?;
        let temporary = parent.join(format!(".app-cut-{}", id()));
        let mut cleanup = RemoveDirectory(temporary.clone(), false);
        self.materialize_package(package, &temporary, None, u64::MAX, &|_| AppCutSource::Blocks).await?;
        std::fs::rename(&temporary, destination)?;
        cleanup.1 = true;
        Ok(())
    }

    fn head_from_confirmed_history(&self, history: &ConfirmedHistory) -> Result<Head> {
        let segment_count: u32 = history.wal_segments.len().try_into()
            .context("Confirmed WAL chain is too long.")?;
        ensure!(history.wal_segments.len() <= MAX_CHAIN, "Confirmed WAL chain exceeds the recovery limit.");
        Ok(Head {
            format: FORMAT,
            revision: id(),
            owner: "confirmed-history-read-only".to_owned(),
            node: self.node.clone(),
            epoch: 1,
            until_ms: 0,
            sequence: history.sequence,
            wal_bytes: history.wal_bytes,
            segments: segment_count,
            snapshot: Snapshot {
                at: history.snapshot.at,
                created_ms: history.snapshot.created_ms,
                manifest: Object {
                    key: history.snapshot.descriptor.key.clone(),
                    sha256: history.snapshot.descriptor.sha256.clone(),
                },
            },
            inline: None,
            tail: history.wal_segments.last().map(|segment| SegmentRef {
                first: segment.first,
                last: segment.last,
                object: Object {
                    key: segment.object.key.clone(),
                    sha256: segment.object.sha256.clone(),
                },
            }),
            app_cut: history.app_cut.as_ref().map(|cut| cut.reference.clone()),
        })
    }

    /// Reads and authenticates exactly one durable head without traversing
    /// its objects. Capture this while holding a short app barrier, then
    /// validate and copy the immutable history after releasing the barrier.
    pub async fn capture_confirmed_head(&self) -> Result<ConfirmedHead> {
        let head = self.versioned_head().await?.head;
        Ok(ConfirmedHead { scope: self.scope.clone(), head })
    }

    /// Validates and inventories the immutable graph selected by a captured
    /// head. It does not reread the head or acquire a writer lease.
    pub async fn inventory_confirmed_head(&self, captured: &ConfirmedHead) -> Result<ConfirmedHistory> {
        ensure!(captured.scope == self.scope, "Confirmed head belongs to another encryption scope.");
        self.inventory_head(captured.head.clone()).await
    }

    /// Reads one object from a captured history with its original AEAD context
    /// and verifies its plaintext digest and size.
    pub async fn read_confirmed_object(&self, object: &ConfirmedObject) -> Result<Vec<u8>> {
        ensure!(
            object.encryption_scope == self.scope,
            "Confirmed object belongs to another encryption scope."
        );
        ensure!(
            hex_lower(&object.sha256, 64),
            "Confirmed object has an invalid SHA-256."
        );
        let limit = confirmed_object_limit(&object.key)?;
        let (etag, bytes, ciphertext) = self
            .get_envelope(&object.key, limit)
            .await?
            .context("Durable database object is missing.")?;
        ensure!(etag == object.etag, "Confirmed object ETag changed.");
        ensure!(
            bytes.len() as u64 == object.size,
            "Confirmed object size differs."
        );
        ensure!(
            ciphertext.len() as u64 == object.ciphertext_size
                && hex::encode(Sha256::digest(&ciphertext)) == object.ciphertext_sha256,
            "Confirmed object ciphertext differs."
        );
        ensure!(
            hex::encode(Sha256::digest(&bytes)) == object.sha256,
            "Confirmed object plaintext digest differs."
        );
        Ok(bytes)
    }

    /// Returns the authenticated envelope for a captured object. A copy
    /// publisher can retain this ciphertext without materializing SQLite.
    pub async fn read_confirmed_ciphertext(&self, object: &ConfirmedObject) -> Result<Vec<u8>> {
        ensure!(object.encryption_scope == self.scope, "Confirmed object belongs to another encryption scope.");
        let limit = confirmed_object_limit(&object.key)?;
        let (etag, plaintext, ciphertext) = self
            .get_envelope(&object.key, limit)
            .await?
            .context("Durable database object is missing.")?;
        ensure!(etag == object.etag, "Confirmed object ETag changed.");
        ensure!(
            plaintext.len() as u64 == object.size
                && hex::encode(Sha256::digest(&plaintext)) == object.sha256,
            "Confirmed object plaintext differs."
        );
        ensure!(
            ciphertext.len() as u64 == object.ciphertext_size
                && hex::encode(Sha256::digest(&ciphertext)) == object.ciphertext_sha256,
            "Confirmed object ciphertext differs."
        );
        Ok(ciphertext)
    }

    /// Writes the authenticated envelope for a captured object to `path`.
    pub async fn write_confirmed_ciphertext(&self, object: &ConfirmedObject, path: &Path) -> Result<()> {
        let ciphertext = self.read_confirmed_ciphertext(object).await?;
        let linked = self.copy_objects.as_ref()
            .is_some_and(|objects| objects.link(&objects.name(&self.bucket, &self.scope, &object.key), path).is_ok());
        if !linked {
            std::fs::write(path, ciphertext)?;
        }
        Ok(())
    }

    async fn inventory_object(
        &self,
        key: &str,
        expected_sha256: &str,
        limit: usize,
    ) -> Result<(ConfirmedObject, Vec<u8>)> {
        let (etag, plaintext, ciphertext) = self
            .get_envelope(key, limit)
            .await?
            .with_context(|| format!("Durable database object {key} is missing."))?;
        ensure!(
            hex::encode(Sha256::digest(&plaintext)) == expected_sha256,
            "Durable database object checksum differs."
        );
        Ok((
            ConfirmedObject {
                encryption_scope: self.scope.clone(),
                key: key.to_owned(),
                sha256: expected_sha256.to_owned(),
                size: plaintext.len() as u64,
                ciphertext_sha256: hex::encode(Sha256::digest(&ciphertext)),
                ciphertext_size: ciphertext.len() as u64,
                etag,
            },
            plaintext,
        ))
    }

    async fn inventory_head(&self, head: Head) -> Result<ConfirmedHistory> {
        let (descriptor_object, descriptor_bytes) = self
            .inventory_object(
                &head.snapshot.manifest.key,
                &head.snapshot.manifest.sha256,
                MANIFEST_BYTES,
            )
            .await?;
        let descriptor: SnapshotManifest = serde_json::from_slice(&descriptor_bytes)
            .context("Durable snapshot descriptor has an unsupported shape.")?;
        ensure!(
            descriptor.bytes >= 512,
            "Durable snapshot descriptor has an invalid size."
        );
        let block_bytes = self.layout.block_bytes();
        ensure!(
            descriptor.blocks.len() as u64 == descriptor.bytes.div_ceil(block_bytes as u64),
            "Durable snapshot descriptor has the wrong number of blocks."
        );
        let mut snapshot_bytes = 0u64;
        let mut snapshot_blocks = Vec::with_capacity(descriptor.blocks.len());
        for (index, block) in descriptor.blocks.iter().enumerate() {
            ensure!(
                block.key.starts_with("snapshots/") && hex_lower(&block.sha256, 64),
                "Durable snapshot descriptor has an invalid block reference."
            );
            let (object, bytes) = self
                .inventory_object(&block.key, &block.sha256, block_bytes)
                .await?;
            let remaining = descriptor.bytes.saturating_sub(snapshot_bytes);
            let expected = remaining.min(block_bytes as u64) as usize;
            ensure!(
                !bytes.is_empty() && bytes.len() == expected,
                "Durable snapshot block {index} has an invalid size."
            );
            snapshot_bytes = snapshot_bytes
                .checked_add(bytes.len() as u64)
                .context("Durable snapshot size overflow.")?;
            snapshot_blocks.push(object);
        }
        ensure!(
            snapshot_bytes == descriptor.bytes,
            "Durable snapshot is incomplete."
        );
        let snapshot = ConfirmedSnapshot {
            at: head.snapshot.at,
            created_ms: head.snapshot.created_ms,
            bytes: descriptor.bytes,
            descriptor: descriptor_object,
            blocks: snapshot_blocks,
        };

        let mut expected = head.sequence;
        let mut next = head.tail.clone();
        let mut segments = Vec::with_capacity(head.segments as usize);
        let mut wal_bytes = 0u64;
        while let Some(reference) = next {
            ensure!(
                segments.len() < MAX_CHAIN,
                "Durable WAL chain exceeds the inventory limit."
            );
            ensure!(
                reference.object.key.starts_with("segments/")
                    && hex_lower(&reference.object.sha256, 64)
                    && reference.last == expected
                    && reference.first > head.snapshot.at
                    && reference.first <= reference.last,
                "Durable WAL chain has an invalid sequence or object reference."
            );
            let (object, payload) = self
                .inventory_object(
                    &reference.object.key,
                    &reference.object.sha256,
                    SEGMENT_OBJECT_BYTES,
                )
                .await?;
            let metadata_size = u32::from_be_bytes(
                payload
                    .get(..4)
                    .context("WAL segment envelope is incomplete.")?
                    .try_into()?,
            ) as usize;
            ensure!(
                metadata_size <= SEGMENT_METADATA_BYTES && metadata_size + 4 <= payload.len(),
                "WAL segment metadata is incomplete."
            );
            let metadata: SegmentMetadata = serde_json::from_slice(&payload[4..4 + metadata_size])?;
            ensure!(
                metadata.first == reference.first && metadata.last == reference.last,
                "WAL segment sequence differs from its authenticated reference."
            );
            let segment_bytes = &payload[4 + metadata_size..];
            let segment = Segment::decode(segment_bytes)?;
            ensure!(
                reference.last - reference.first + 1 == u64::from(segment.commit_count()),
                "WAL segment has the wrong commit count."
            );
            wal_bytes = wal_bytes
                .checked_add(segment_bytes.len() as u64)
                .context("Durable WAL length overflow.")?;
            segments.push(ConfirmedWalSegment {
                first: reference.first,
                last: reference.last,
                object,
            });
            expected = reference.first - 1;
            next = metadata.prev;
        }
        ensure!(
            segments.len() == head.segments as usize,
            "Durable WAL chain has the wrong number of segments."
        );
        ensure!(
            expected == head.snapshot.at,
            "Durable WAL chain does not reach its snapshot."
        );
        ensure!(
            wal_bytes == head.wal_bytes,
            "Durable WAL byte count differs from its head."
        );
        segments.reverse();

        let app_cut = match head.app_cut {
            Some(reference) => Some(self.inventory_app_cut(reference).await?),
            None => None,
        };
        let fingerprint = hex::encode(Sha256::digest(serde_json::to_vec(&HistoryFingerprint {
            encryption_scope: &self.scope,
            sequence: head.sequence,
            wal_bytes: head.wal_bytes,
            snapshot: FingerprintSnapshot {
                at: snapshot.at,
                created_ms: snapshot.created_ms,
                bytes: snapshot.bytes,
                descriptor: (&snapshot.descriptor).into(),
                blocks: snapshot.blocks.iter().map(Into::into).collect(),
            },
            wal_segments: segments.iter().map(|segment| FingerprintWalSegment {
                first: segment.first,
                last: segment.last,
                object: (&segment.object).into(),
            }).collect(),
            app_cut: app_cut.as_ref().map(|cut| FingerprintAppCut {
                reference: &cut.reference,
                manifest: (&cut.manifest).into(),
                files: cut.files.iter().map(|file| FingerprintAppCutFile {
                    path: &file.path,
                    size: file.size,
                    sha256: &file.sha256,
                    blocks: file.blocks.iter().map(Into::into).collect(),
                }).collect(),
            }),
        })?));
        Ok(ConfirmedHistory {
            sequence: head.sequence,
            wal_bytes: head.wal_bytes,
            snapshot,
            wal_segments: segments,
            app_cut,
            fingerprint,
        })
    }

    async fn inventory_app_cut(&self, reference: AppCutRef) -> Result<ConfirmedAppCut> {
        ensure!(
            reference.valid_object_reference(),
            "Invalid app-cut reference."
        );
        let (manifest_object, manifest_bytes) = self
            .inventory_object(&reference.key, &reference.sha256, APP_CUT_BYTES)
            .await?;
        let package: AppCutPackage = serde_json::from_slice(&manifest_bytes)
            .context("App-cut manifest has an unsupported shape.")?;
        ensure!(
            package.version == 1 && reference.matches_metadata(&package.metadata),
            "App-cut manifest differs from its authenticated head reference."
        );
        let mut paths = HashSet::new();
        let mut files = Vec::with_capacity(package.files.len());
        let mut previous = None::<(ConfirmedObject, Vec<u8>)>;
        for file in package.files {
            ensure!(
                crate::safe_relative_path(&file.path)
                    && !file.path.contains('\0')
                    && hex_lower(&file.sha256, 64)
                    && paths.insert(file.path.clone())
                    && file.size.div_ceil(APP_BLOCK_BYTES as u64) == file.blocks.len() as u64,
                "App-cut manifest has an invalid or duplicate file path."
            );
            let mut file_hash = Sha256::new();
            let mut file_size = 0u64;
            let mut blocks = Vec::with_capacity(file.blocks.len());
            for (index, block) in file.blocks.iter().enumerate() {
                ensure!(
                    names_app_block(&block.key, &block.sha256)
                        && block.size > 0
                        && block.size as usize <= APP_BLOCK_BYTES
                        && (index + 1 == file.blocks.len()
                            || block.size as usize == APP_BLOCK_BYTES),
                    "App-cut file {} has an invalid block reference.",
                    file.path
                );
                let (object, bytes) = match previous.take().filter(|(last, _)| {
                    last.key == block.key && last.sha256 == block.sha256
                }) {
                    Some(verified) => verified,
                    None => self.inventory_object(&block.key, &block.sha256, APP_BLOCK_BYTES).await?,
                };
                ensure!(
                    bytes.len() == block.size as usize,
                    "App-cut block size differs for {}.",
                    file.path
                );
                file_size = file_size
                    .checked_add(bytes.len() as u64)
                    .context("App-cut file size overflow.")?;
                file_hash.update(&bytes);
                if block.key.starts_with(APP_DATA) {
                    previous = Some((object.clone(), bytes));
                }
                blocks.push(object);
            }
            ensure!(
                file_size == file.size && hex::encode(file_hash.finalize()) == file.sha256,
                "App-cut file {} failed its size or SHA-256 check.",
                file.path
            );
            files.push(ConfirmedAppCutFile {
                path: file.path,
                size: file.size,
                sha256: file.sha256,
                blocks,
            });
        }
        for file in &files {
            for (slash, _) in file.path.match_indices('/') {
                ensure!(
                    !paths.contains(&file.path[..slash]),
                    "App-cut path is both a file and a directory."
                );
            }
        }
        Ok(ConfirmedAppCut {
            reference: reference.clone(),
            manifest: manifest_object,
            files,
        })
    }

    pub async fn has_head(&self) -> Result<bool> {
        Ok(self.head_version().await?.is_some())
    }

    /// Changes with every write of the head.
    pub async fn head_version(&self) -> Result<Option<String>> {
        Ok(self.read_head().await?.map(|current| current.etag))
    }

    pub async fn seed_database_recovery(
        &self,
        image: &Path,
        destination: &Path,
    ) -> Result<Recovery> {
        let lease = self.create(image).await?;
        self.recover_lease(lease, destination).await
    }

    pub async fn seed_recovery(
        &self,
        image: &Path,
        app_cut: PreparedAppCut,
        destination: &Path,
    ) -> Result<Recovery> {
        let lease = self.create_with_app_cut(image, app_cut).await?;
        self.recover_lease(lease, destination).await
    }

    async fn recover_lease(&self, mut lease: Lease, destination: &Path) -> Result<Recovery> {
        self.recover(&mut lease, destination).await?;
        self.recovered_image(lease, destination).await
    }

    async fn recovered_image(&self, lease: Lease, destination: &Path) -> Result<Recovery> {
        let readiness = match lease.app_cut_ref() {
            Some(reference) => CutReadiness::NeedsMaterialization(self.read_app_cut(reference).await?),
            None => CutReadiness::Standalone,
        };
        Ok(Recovery {
            repository: self.clone(),
            lease,
            destination: destination.to_owned(),
            readiness,
            resumed_generation: None,
        })
    }

    pub async fn read_app_cut(&self, reference: &AppCutRef) -> Result<Vec<u8>> {
        ensure!(reference.valid_object_reference(), "Invalid app-cut reference.");
        let bytes = self.get_verified(&reference.key, &reference.sha256, APP_CUT_BYTES).await?;
        serde_json::from_slice::<serde_json::Value>(&bytes).context("App-cut manifest is not valid JSON.")?;
        Ok(bytes)
    }

    pub async fn put_source_objects(&self, objects: impl IntoIterator<Item = Vec<u8>>) -> Result<()> {
        stream::iter(objects)
            .map(|bytes| async move { self.put_source_object(&bytes).await })
            .buffer_unordered(OBJECT_WRITES)
            .try_for_each(|_| async { Ok(()) })
            .await
    }

    pub async fn put_source_object(&self, bytes: &[u8]) -> Result<String> {
        ensure!(bytes.len() <= SOURCE_OBJECT_BYTES, "Source object exceeds 64 MiB.");
        let sha256 = hex::encode(Sha256::digest(bytes));
        let key = format!("sources/{sha256}");
        let _writing = self.rewrite(&key).await;
        let result = self.prepare_conditional_put(&key, bytes.to_vec(), None)?.send().boxed().await;
        let observed = self.read_source_object(&sha256).await;
        match observed {
            Ok(observed) if observed == bytes => Ok(sha256),
            Ok(_) => bail!("Source object bytes differ."),
            Err(failure) => {
                if let Err(upload) = result {
                    return Err(failure).context(format!("Source upload could not be confirmed: {upload}"));
                }
                Err(failure)
            }
        }
    }

    pub async fn has_source_object(&self, reference: &str) -> Result<bool> {
        ensure!(hex_lower(reference, 64), "Invalid source object reference.");
        self.stores(&format!("sources/{reference}")).await
    }

    /// Whether this repository can read a package that a row names.
    pub fn holds_package(&self, prepared: &PreparedAppCut) -> bool {
        prepared.scope == self.scope
    }

    pub async fn read_source_object(&self, reference: &str) -> Result<Vec<u8>> {
        ensure!(hex_lower(reference, 64), "Invalid source object reference.");
        self.get_verified(&format!("sources/{reference}"), reference, SOURCE_OBJECT_BYTES).await
    }

    /// Where the app's uploads are. Only the business database of an app has them.
    fn uploads_folder(&self) -> Option<String> {
        let app = self.scope.strip_suffix("/data").filter(|_| self.layout == BucketLayout::V2)?;
        Some(format!("{app}/{UPLOADS}"))
    }

    async fn put_app_data(&self, key: String, bytes: Vec<u8>) -> Result<()> {
        self.put_confirmed(&key, bytes).await.context("Could not write immutable app-cut block.")?;
        Ok(())
    }

    async fn keep_recovery_current(&self, lease: &mut Lease) -> Result<()> {
        if matches!(lease.state, LeaseState::HistoricalReadOnly) {
            Ok(())
        } else if lease.is_read_only() {
            self.verify_lease(lease).await
        } else {
            self.renew(lease).await
        }
    }

    async fn renew_during_recovery_if_due(&self, lease: &mut Lease) -> Result<()> {
        if !lease.is_read_only() {
            self.renew_if_due(lease).await?;
        }
        Ok(())
    }

    pub async fn recover(&self, lease: &mut Lease, destination: &Path) -> Result<()> {
        if lease.is_read_only() {
            ensure!(lease.scope == self.scope, "Durable database scope differs.");
        } else {
            self.require_writer(lease)?;
        }
        ensure!(!destination.try_exists()?, "Durable recovery needs an empty destination file.");
        for sidecar in crate::sqlite_files::sidecars(destination) {
            ensure!(!sidecar.try_exists()?, "Durable recovery needs an empty SQLite destination.");
        }
        let head = lease.version.head.clone();
        let directory = destination.parent().context("Durable database needs a parent directory.")?;
        std::fs::create_dir_all(directory)?;
        let temporary = Temporary(directory.join(format!(".sqlite-recover-{}", id())));
        let mut image = std::fs::OpenOptions::new().write(true).read(true).create_new(true).open(&temporary.0)?;
        let descriptor = self
.get_verified(&head.snapshot.manifest.key, &head.snapshot.manifest.sha256, MANIFEST_BYTES).await?;
        let descriptor: SnapshotManifest = serde_json::from_slice(&descriptor)?;
        let mut bytes = 0u64;
        for blocks in descriptor.blocks.chunks(SNAPSHOT_READS) {
            self.renew_during_recovery_if_due(lease).await?;
            let mut reads = tokio::task::JoinSet::new();
            for (position, block) in blocks.iter().cloned().enumerate() {
                let repository = self.clone();
                reads.spawn(async move {
                    let plain = repository.get_verified(&block.key, &block.sha256, repository.layout.block_bytes()).await?;
                    Ok::<_, anyhow::Error>((position, plain)) });
            }
            let mut received = Vec::with_capacity(blocks.len());
            while let Some(result) = reads.join_next().await {
                received.push(result??);
            }
            received.sort_unstable_by_key(|(position, _)| *position);
            for (_, plain) in received {
                bytes = bytes.checked_add(plain.len() as u64).context("Snapshot length overflow.")?;
                ensure!(bytes <= descriptor.bytes, "Durable snapshot is longer than its descriptor.");
                image.write_all(&plain)?;
            }
        }
        ensure!(bytes == descriptor.bytes, "Durable snapshot is incomplete.");

        self.apply_history(lease, directory, &mut image, None).await?;
        image.sync_all()?;
        drop(image);
        validate_image(&temporary.0)?;
        self.keep_recovery_current(lease).await?;
        std::fs::hard_link(&temporary.0, destination)?;
        std::fs::File::open(directory)?.sync_all()?;
        lease.recovered = true;
        Ok(())
    }

    // A cached prefix must end at the exact immutable object, not just
    // a matching sequence number. Check ancestry before changing the image.
    // An extended inline tail must match each cached commit and the previous object.
    async fn apply_history(
        &self, lease: &mut Lease, directory: &Path, image: &mut std::fs::File, base: Option<&Head>,
    ) -> Result<()> {
        let head = lease.version.head.clone();
        let start = base.map_or(head.snapshot.at, |old| old.sequence);
        let mut count = head.segments.checked_sub(base.map_or(0, |old| old.segments))
            .context("Cached history is newer than the remote head.")?;
        let mut chain = Vec::new();
        let mut expected = head.sequence;
        let mut next = head.tail.clone();
        let mut ahead = self.read_segments_ahead(lease, start, &head, count).await?;
        while next.as_ref() != base.and_then(|old| old.tail.as_ref()) {
            let reference = next.context("Cached WAL history diverged.")?;
            ensure!(chain.len() < MAX_CHAIN, "Durable WAL chain exceeds the recovery limit.");
            ensure!(
                reference.last == expected
                    && reference.first > head.snapshot.at
                    && reference.last > start
                    && reference.first <= reference.last,
                "Durable WAL chain has an invalid sequence.");
            self.renew_during_recovery_if_due(lease).await?;
            let (metadata, mut segment) = if let Some(inline) = &head.inline
                && head.tail.as_ref() == Some(&reference)
            {
                let (metadata, segment, _) = self.open_inline(&head, inline, &reference).await?;
                (metadata, segment)
            } else {
                match ahead.remove(&reference.object.key) {
                    Some(payload) if hex::encode(Sha256::digest(&payload)) == reference.object.sha256 =>
                        open_segment(&reference, &payload)?,
                    _ => self.get_segment(&reference).await?,
                }
            };
            let overlaps_cache = reference.first <= start;
            if overlaps_cache {
                let cached = base.context("Missing cached WAL prefix.")?;
                cached.remove_inline_prefix(&metadata, &mut segment)?;
                count += 1;
            }
            let path = Temporary(directory.join(format!(".sqlite-segment-{}", id())));
            std::fs::write(&path.0, segment.encode())?;
            chain.push(path);
            if overlaps_cache {
                expected = start;
                break;
            }
            expected = reference.first - 1;
            next = metadata.prev;
        }
        ensure!(chain.len() as u32 == count, "Durable WAL chain has the wrong number of segments.");
        ensure!(expected == start, "Durable WAL chain does not reach its base.");
        for segment in chain.into_iter().rev() {
            self.renew_during_recovery_if_due(lease).await?;
            Segment::decode(&std::fs::read(&segment.0)?)?.apply(image)?;
        }
        Ok(())
    }

    async fn get_segment(&self, reference: &SegmentRef) -> Result<(SegmentMetadata, Segment)> {
        let payload = self.get_verified(&reference.object.key, &reference.object.sha256, SEGMENT_OBJECT_BYTES).await?;
        open_segment(reference, &payload)
    }

    /// Each segment names the one before it, so walking the chain costs one round
    /// trip per segment. The names of layout 2 sort by sequence, which lets a
    /// cold open list them and read them together. The chain still decides what
    /// is applied. A segment missing here is read when the chain names it.
    async fn read_segments_ahead(
        &self, lease: &mut Lease, start: u64, head: &Head, count: u32,
    ) -> Result<HashMap<String, Vec<u8>>> {
        let mut segments = HashMap::new();
        if self.layout == BucketLayout::V1 || self.saved.is_some() || count < 3 || head.wal_bytes > MAX_READ_AHEAD_BYTES {
            return Ok(segments);
        }
        let prefix = format!("{}/", self.scope);
        let listed = self.client.list_objects_v2().bucket(&self.bucket)
            .prefix(format!("{prefix}segments/"))
            .start_after(format!("{prefix}segments/{:020}", start.saturating_add(1)))
            .send().boxed().await;
        let Ok(page) = listed else { return Ok(segments) };
        let end = match (&head.inline, &head.tail) {
            (Some(_), Some(tail)) => tail.first,
            _ => head.sequence.saturating_add(1),
        };
        let last = format!("segments/{end:020}");
        let mut bytes = 0;
        let keys = page.contents().iter()
            .filter_map(|object| Some((object.key()?.strip_prefix(&prefix)?.to_owned(), object.size()? as u64)))
            .take_while(|(key, size)| {
                bytes += size;
                *key < last && bytes <= MAX_READ_AHEAD_BYTES
            })
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        for batch in keys.chunks(SEGMENT_READS) {
            self.renew_during_recovery_if_due(lease).await?;
            let read = batch.iter().map(|key| async move {
                let (_, payload) = self.get(key, SEGMENT_OBJECT_BYTES).await.ok()??;
                Some((key.clone(), payload))
            });
            segments.extend(join_all(read).await.into_iter().flatten());
        }
        Ok(segments)
    }

    /// The blocks a new snapshot may name again. Only the snapshot of the current
    /// head qualifies, so every reused object still belongs to confirmed history.
    async fn confirmed_blocks(&self, lease: &Lease) -> Vec<Object> {
        let current = &lease.version.head.snapshot.manifest;
        let descriptor = self.get_verified(&current.key, &current.sha256, MANIFEST_BYTES).await
            .and_then(|bytes| Ok(serde_json::from_slice::<SnapshotManifest>(&bytes)?));
        match descriptor {
            Ok(descriptor) => descriptor.blocks,
            Err(failure) => {
                eprintln!("{} will upload a complete snapshot because the current one is unreadable: {failure:#}", self.store_label());
                Vec::new()
            }
        }
    }

    async fn put_snapshot(
        &self,
        path: &Path,
        at: u64,
        mut lease: Option<&mut Lease>,
    ) -> Result<Snapshot> {
        let wal = crate::sqlite_files::with_suffix(path, "-wal");
        if let Ok(metadata) = std::fs::metadata(wal) {
            ensure!(metadata.len() == 0, "Durable snapshots must be closed SQLite images.");
        }
        ensure!(std::fs::metadata(path)?.len() >= 512, "Durable snapshot is not a SQLite image.");
        validate_image(path)?;
        let confirmed = match lease.as_deref() {
            Some(lease) => self.confirmed_blocks(lease).await,
            None => Vec::new(),
        };
        let mut present = HashSet::new();
        for batch in confirmed.chunks(BLOCK_CHECKS) {
            if let Some(lease) = lease.as_deref_mut() {
                self.renew_if_due(lease).await?;
            }
            let checked = batch.iter().map(|object| async move {
                Ok::<_, anyhow::Error>(self.stores(&object.key).await?.then_some(&object.key))
            });
            present.extend(try_join_all(checked).await?.into_iter().flatten());
        }
        let mut image = std::fs::File::open(path)?;
        let mut bytes = 0;
        let mut blocks: Vec<Object> = Vec::new();
        while let Some(block) = read_block(&mut image, self.layout.block_bytes())? {
            if let Some(lease) = lease.as_deref_mut() {
                self.renew_if_due(lease).await?;
            }
            bytes += block.len() as u64;
            let sha256 = hex::encode(Sha256::digest(&block));
            let unchanged = confirmed.get(blocks.len()).filter(|object| object.sha256 == sha256);
            blocks.push(match unchanged {
                Some(object) if present.contains(&object.key) => object.clone(),
                _ => self.put_object("snapshots", block).await?,
            });
        }
        let descriptor = serde_json::to_vec(&SnapshotManifest { bytes, blocks })?;
        ensure!(descriptor.len() <= MANIFEST_BYTES, "Durable snapshot descriptor exceeds its limit.");
        Ok(Snapshot {
            at,
            created_ms: now_ms()?,
            manifest: self.put_object("snapshots", descriptor).await?,
        })
    }

    async fn stores(&self, key: &str) -> Result<bool> {
        let request = self.client.head_object().bucket(&self.bucket).key(format!("{}/{key}", self.scope));
        match request.send().boxed().await {
            Ok(_) => Ok(true),
            Err(failure) if crate::s3_status(&failure) == Some(404) => Ok(false),
            Err(failure) => Err(failure).context("Could not check a durable database object."),
        }
    }

    async fn versioned_head(&self) -> Result<VersionedHead> {
        self.read_head()
            .await?
            .context("Durable database head is missing.")
    }

    async fn ensure_prepared_app_cut(&self, app_cut: Option<&PreparedAppCut>) -> Result<()> {
        if let Some(cut) = app_cut {
            self.checked_package(cut).await?;
        }
        Ok(())
    }

    async fn claim_head(&self, mut proposed: Head, etag: Option<&str>) -> Result<Lease> {
        let start = tokio::time::Instant::now();
        self.update_revision(&mut proposed)?;
        let (version, deadline) = self.confirm_lease_head(&proposed, etag, start, "acquisition").await?;
        Ok(Lease {
            scope: self.scope.clone(),
            version,
            state: LeaseState::Held {
                deadline,
                pending: None,
            },
            recovered: false,
        })
    }

    async fn read_lease_head(&self, lease: &mut Lease) -> Result<VersionedHead> {
        let Some(observed) = self.read_head().await? else {
            lease.fence();
            bail!("Durable database head is missing.");
        };
        if (observed.etag == lease.version.etag && observed.head == lease.version.head)
            || lease.pending().is_some_and(|p| observed.head == *p.proposed)
        {
            return Ok(observed);
        }
        lease.fence();
        Err(LeaseReplaced.into())
    }

    async fn resolve_pending(
        &self, lease: &Lease, observed: VersionedHead, pending: &PendingHead,
    ) -> Result<VersionedHead> {
        if observed.head == *pending.proposed {
            return Ok(observed);
        }
        // A timed-out PUT can still win after a GET returns the old head.
        // Retry the same revision and deadline against the original ETag.
        self.put_head(&pending.proposed, Some(&lease.version.etag)).await
    }

    async fn reconcile_pending_renewal(&self, lease: &mut Lease) -> Result<bool> {
        let Some(pending) = lease.pending() else {
            return Ok(false);
        };
        let observed = self.read_lease_head(lease).await?;
        let version = self.resolve_pending(lease, observed, &pending).await?;
        lease.confirm_renewal(version, pending.deadline)?;
        Ok(true)
    }

    async fn advance(&self, lease: &mut Lease, proposed: Head) -> Result<()> {
        self.require_writer(lease)?;
        self.reconcile_pending_renewal(lease).await?;
        self.publish_head(lease, proposed).await
    }

    async fn publish_head(&self, lease: &mut Lease, mut proposed: Head) -> Result<()> {
        let start = tokio::time::Instant::now();
        self.update_revision(&mut proposed)?;
        let etag = lease.version.etag.clone();
        lease.state = LeaseState::Publishing { proposed: Arc::new(proposed.clone()), seal: None };
        let (version, deadline) = self.confirm_lease_head(&proposed, Some(&etag), start, "publication").await?;
        lease.hold(version, deadline);
        Ok(())
    }

    pub(super) async fn resolve_publication(&self, lease: &mut Lease) -> Result<()> {
        ensure!(lease.scope == self.scope && lease.can_restore(), LeaseReplaced);
        if let LeaseState::Publishing { proposed, seal } = &mut lease.state {
            let Some(observed) = self.read_head().await? else {
                lease.fence();
                bail!("Durable database head is missing.");
            };
            if observed.head == **proposed || seal.as_ref().is_some_and(|s| observed.head == *s.proposed) {
                lease.hold(observed, tokio::time::Instant::now());
            } else if observed.etag == lease.version.etag && observed.head == lease.version.head {
                // Both the original PUT and this conditional replacement can lose their
                // replies. Keep both revisions until one wins against the old ETag.
                if seal.is_none() {
                    let mut head = Head { epoch: proposed.epoch, ..observed.head };
                    let deadline = tokio::time::Instant::now() + self.duration;
                    self.update_revision(&mut head)?;
                    *seal = Some(PendingHead { proposed: Arc::new(head), deadline });
                }
                let pending = seal.as_ref().expect("prepared replacement");
                let version = self.put_head(&pending.proposed, Some(&observed.etag)).await?;
                let deadline = pending.deadline;
                lease.hold(version, deadline);
                if lease.is_live() {
                    return Ok(());
                }
            } else {
                lease.fence();
                return Err(LeaseReplaced.into());
            }
        }
        self.reclaim_if_unchanged(lease).await?;
        Ok(())
    }

    pub(super) async fn renew_if_due(&self, lease: &mut Lease) -> Result<()> {
        if lease.remaining() <= self.duration / 2 {
            self.renew(lease).await?;
        }
        Ok(())
    }

    pub(super) fn require_writer(&self, lease: &Lease) -> Result<()> {
        ensure!(
            lease.scope == self.scope && lease.is_live(),
            "Durable database writer lease expired or was lost."
        );
        Ok(())
    }

    fn require_recovered(&self, lease: &Lease) -> Result<()> {
        self.require_writer(lease)?;
        ensure!(lease.recovered, "Durable database must recover before it can publish.");
        Ok(())
    }

    fn update_revision(&self, head: &mut Head) -> Result<()> {
        head.revision = id();
        head.until_ms = now_ms()?
.checked_add(self.duration.as_millis() as u64).context("Lease deadline overflow.")?;
        Ok(())
    }

    pub(super) fn head_call_timeout(&self) -> Duration {
        (self.duration / 5).clamp(Duration::from_secs(2), Duration::from_secs(4))
    }

    async fn read_head(&self) -> Result<Option<VersionedHead>> {
        let trace = HeadTrace::new();
        let read = self.fetch_envelope("head", HEAD_BYTES, Some(trace.clone()));
        let Some((etag, bytes, _)) =
            trace.observe("GET", self.head_call_timeout(), read)
                .await
                .map_err(|_| HeadTimeout("Timed out reading durable database head."))??
        else {
            return Ok(None);
        };
        let head: Head = serde_json::from_slice(&bytes)?;
        ensure!(
            ((head.format == FORMAT && head.inline.is_none())
                || (head.format == INLINE_FORMAT && head.inline.is_some() && head.app_cut.is_some()))
                && head.epoch > 0
                && head.snapshot.at <= head.sequence
                && head.segments as usize <= MAX_CHAIN
                && (head.segments == 0) == head.tail.is_none()
                && (head.snapshot.at == head.sequence) == head.tail.is_none()
                && head.app_cut.as_ref().is_none_or(|cut| {
                    cut.sequence <= head.sequence && cut.valid_object_reference()
                }),
            "Invalid durable database head.");
        head.validate_inline()?;
        Ok(Some(VersionedHead { head, etag }))
    }

    async fn put_head(&self, proposed: &Head, etag: Option<&str>) -> Result<VersionedHead> {
        let request = self.prepare_conditional_put("head", serde_json::to_vec(proposed)?, etag)?;
        let trace = HeadTrace::new();
        let write = request.customize().interceptor(trace.clone()).send().boxed();
        let response = trace.observe("PUT", self.head_call_timeout(), write)
            .await
            .map_err(|_| HeadTimeout("Timed out updating durable database head."))?
            .context("Could not update durable database head.")?;
        let etag = response
            .e_tag()
            .context("Durable database head update returned no ETag.")?
            .to_owned();
        Ok(VersionedHead {
            head: proposed.clone(),
            etag,
        })
    }

    async fn confirm_lease_head(
        &self, proposed: &Head, etag: Option<&str>, start: tokio::time::Instant, phase: &str,
    ) -> Result<(VersionedHead, tokio::time::Instant)> {
        let version = match self.put_head(proposed, etag).await {
            Ok(version) => version,
            Err(_) => self
                .read_head()
                .await?
                .filter(|observed| observed.head == *proposed)
                .context("Durable database head was not published by this writer.")?,
        };
        let deadline = start + self.duration;
        ensure!(tokio::time::Instant::now() < deadline, "Durable database lease expired during {phase}.");
        Ok((version, deadline))
    }

    fn prepare_conditional_put(
        &self, key: &str, bytes: Vec<u8>, etag: Option<&str>,
    ) -> Result<aws_sdk_s3::operation::put_object::builders::PutObjectFluentBuilder> {
        Ok(self.seal_conditional_put(key, bytes, etag)?.request)
    }

    fn seal_conditional_put(&self, key: &str, bytes: Vec<u8>, etag: Option<&str>) -> Result<SealedPut> {
        let plaintext_sha256 = hex::encode(Sha256::digest(&bytes));
        let encrypted = self.key.seal(&self.scope, key, self.encode(bytes)?)?;
        let ciphertext_sha256 = hex::encode(Sha256::digest(&encrypted));
        let checksum = STANDARD.encode(hex::decode(&ciphertext_sha256)?);
        let request = self.client.put_object().bucket(&self.bucket)
            .key(format!("{}/{key}", self.scope))
            .metadata("konae-plaintext-sha256", &plaintext_sha256)
            .metadata("konae-ciphertext-sha256", ciphertext_sha256)
            .checksum_sha256(checksum)
            .body(encrypted.into());
        Ok(SealedPut { request: crate::put_if_current(request, etag), plaintext_sha256 })
    }

    async fn put_object(&self, group: &str, bytes: Vec<u8>) -> Result<Object> {
        self.put_named(format!("{group}/{}", id()), bytes).await
    }

    async fn put_named(&self, key: String, bytes: Vec<u8>) -> Result<Object> {
        let sha256 = self.put_confirmed(&key, bytes).await?;
        Ok(Object { key, sha256 })
    }

    async fn put_confirmed(&self, key: &str, bytes: Vec<u8>) -> Result<String> {
        let size = bytes.len();
        let SealedPut { request, plaintext_sha256 } = self.seal_conditional_put(key, bytes, None)?;
        let Err(upload) = request.send().boxed().await else {
            return Ok(plaintext_sha256);
        };
        let upload = anyhow::Error::from(upload);
        // The local copy cache cannot confirm that S3 still has the reserved key.
        let (_, stored, _) = self.fetch_envelope(key, size, None).await
            .with_context(|| format!("Could not confirm {key} after its upload failed: {upload:#}"))?
            .with_context(|| format!("Could not write immutable durable database object {key}: {upload:#}"))?;
        ensure!(hex::encode(Sha256::digest(&stored)) == plaintext_sha256,
            "Stored immutable object {key} has other contents.");
        Ok(plaintext_sha256)
    }

    async fn get_verified(&self, key: &str, sha256: &str, limit: usize) -> Result<Vec<u8>> {
        let (_, bytes) = self.get(key, limit).await?.context("Durable database object is missing.")?;
        ensure!(hex::encode(Sha256::digest(&bytes)) == sha256, "Durable database object checksum differs.");
        Ok(bytes)
    }

    async fn get(&self, key: &str, limit: usize) -> Result<Option<(String, Vec<u8>)>> {
        Ok(self
            .get_envelope(key, limit)
            .await?
            .map(|(etag, plaintext, _)| (etag, plaintext)))
    }

    fn cached_envelope(&self, key: &str, limit: usize) -> Result<Option<(String, Vec<u8>, Vec<u8>)>> {
        if let Some(objects) = &self.copy_objects
            && let Some((etag, ciphertext)) = objects.read(&objects.name(&self.bucket, &self.scope, key))
            && ciphertext.len() <= limit + ENVELOPE_BYTES
            && let Some(plain) = self.open_envelope(key, &ciphertext, limit)?
        {
            return Ok(Some((etag, plain, ciphertext)));
        }
        Ok(None)
    }

    async fn get_envelope(
        &self,
        key: &str,
        limit: usize,
    ) -> Result<Option<(String, Vec<u8>, Vec<u8>)>> {
        if let Some(saved) = &self.saved {
            let envelope = saved.get(key).with_context(|| format!("The copy has no durable object {key}."))?;
            let ciphertext = std::fs::read(&envelope.path)?;
            ensure!(ciphertext.len() <= limit + ENVELOPE_BYTES, "Saved durable object exceeds its size limit.");
            let plain = self.open_envelope(key, &ciphertext, limit)?
                .context("Could not authenticate saved durable object.")?;
            return Ok(Some((envelope.etag.clone(), plain, ciphertext)));
        }
        let immutable = key.starts_with("sources/") || confirmed_object_limit(key).is_ok();
        let Some(objects) = self.copy_objects.as_ref().filter(|_| immutable) else {
            return self.fetch_envelope(key, limit, None).await;
        };
        if let Some(cached) = self.cached_envelope(key, limit)? {
            return Ok(Some(cached));
        }
        let name = objects.name(&self.bucket, &self.scope, key);
        let fetched = self.fetch_envelope(key, limit, None).await?;
        if let Some((etag, _, ciphertext)) = &fetched {
            if let Err(error) = objects.keep(&name, etag, ciphertext) {
                eprintln!("The next copy will download {key} again: {error:#}");
            }
        }
        Ok(fetched)
    }

    fn encode(&self, bytes: Vec<u8>) -> Result<Vec<u8>> {
        if self.layout == BucketLayout::V1 {
            return Ok(bytes);
        }
        let mut packed = vec![CODEC_ZSTD];
        zstd::stream::copy_encode(bytes.as_slice(), &mut packed, ZSTD_LEVEL)?;
        if packed.len() > bytes.len() {
            packed.clear();
            packed.push(CODEC_RAW);
            packed.extend_from_slice(&bytes);
        }
        Ok(packed)
    }

    /// `None` when the envelope was not sealed with this key for this place.
    fn open_envelope(&self, key: &str, ciphertext: &[u8], limit: usize) -> Result<Option<Vec<u8>>> {
        if let Some(block) = UploadBlock::parse(key) {
            return Ok(block.holds(ciphertext).then(|| ciphertext.to_vec()));
        }
        let Some(packed) = self.key.open(&self.scope, key, ciphertext) else {
            return Ok(None);
        };
        if self.layout == BucketLayout::V1 {
            return Ok(Some(packed));
        }
        let (codec, body) = packed.split_first().context("Durable database object is empty.")?;
        let plain = match *codec {
            CODEC_RAW => body.to_vec(),
            CODEC_ZSTD => {
                let mut plain = Vec::new();
                zstd::stream::Decoder::new(body)?.take(limit as u64 + 1).read_to_end(&mut plain)?;
                plain
            }
            other => bail!("Durable database object uses unknown codec {other}."),
        };
        ensure!(plain.len() <= limit, "Durable database object exceeds its size limit.");
        Ok(Some(plain))
    }

    async fn fetch_envelope(
        &self,
        key: &str,
        limit: usize,
        trace: Option<HeadTrace>,
    ) -> Result<Option<(String, Vec<u8>, Vec<u8>)>> {
        let request = self.client.get_object().bucket(&self.bucket);
        let request = match UploadBlock::parse(key) {
            Some(block) => {
                let folder = self.uploads_folder().context("Only an app's own database names its uploads.")?;
                request.key(format!("{folder}{}", block.file))
                    .range(format!("bytes={}-{}", block.offset, block.offset + limit as u64 - 1))
            }
            None => request.key(format!("{}/{key}", self.scope)),
        };
        let response = match trace {
            Some(trace) => request.customize().interceptor(trace).send().boxed().await,
            None => request.send().boxed().await,
        };
        let response = match response {
            Ok(response) => response,
            Err(failure) if crate::s3_status(&failure) == Some(404) => {
                return Ok(None);
            }
            Err(failure) => return Err(failure).context("Could not read durable database object."),
        };
        let etag = response.e_tag().context("Durable database object has no ETag.")?.to_owned();
        let ciphertext = crate::s3::read_bounded_s3_body(response.body, limit + ENVELOPE_BYTES, || {
            anyhow::anyhow!("Durable database object exceeds its size limit.") }).await?;
        let plain = self.open_envelope(key, &ciphertext, limit)?
            .context("Could not authenticate durable database object.")?;
        Ok(Some((etag, plain, ciphertext)))
    }
}

fn open_segment(reference: &SegmentRef, payload: &[u8]) -> Result<(SegmentMetadata, Segment)> {
    let size = u32::from_be_bytes(
        payload.get(..4).context("WAL segment envelope is incomplete.")?.try_into()?) as usize;
    ensure!(
        size <= SEGMENT_METADATA_BYTES && size + 4 <= payload.len(),
        "WAL segment metadata is incomplete.");
    let metadata: SegmentMetadata = serde_json::from_slice(&payload[4..4 + size])?;
    ensure!(
        metadata.first == reference.first && metadata.last == reference.last,
        "WAL segment sequence differs from its reference.");
    let segment = Segment::decode(&payload[4 + size..])?;
    ensure!(
        reference.last - reference.first + 1 == u64::from(segment.commit_count()),
        "WAL segment has the wrong commit count.");
    Ok((metadata, segment))
}

fn read_block(input: &mut impl Read, size: usize) -> Result<Option<Vec<u8>>> {
    let mut bytes = Vec::with_capacity(size);
    input.take(size as u64).read_to_end(&mut bytes)?;
    Ok((!bytes.is_empty()).then_some(bytes))
}

fn validate_image(path: &Path) -> Result<()> {
    ensure!(crate::sqlite_files::check_image(path)?, "SQLite integrity check refused the durable image.");
    Ok(())
}

fn id() -> String {
    Uuid::new_v4().simple().to_string()
}

fn now_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}


struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(crate::sqlite_files::with_suffix(&self.0, suffix));
        }
    }
}

struct RemoveDirectory(PathBuf, bool);
impl Drop for RemoveDirectory {
    fn drop(&mut self) {
        if !self.1 {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn app_files(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let metadata = std::fs::symlink_metadata(root).context("App-cut staging directory is missing.")?;
    ensure!(metadata.file_type().is_dir(), "App-cut staging path must be a directory.");
    let mut files = Vec::new();
    crate::writer::visit_leaves(root, &mut |path, kind| {
        ensure!(kind.is_file(), "App-cut staging cannot contain links or special files.");
        let relative = path.strip_prefix(root)?;
        let relative = relative.components()
            .map(|part| match part {
                std::path::Component::Normal(value) => {
                    value.to_str().context("App-cut paths must be UTF-8.")
                }
                _ => anyhow::bail!("App-cut path escapes its staging directory."),
            }).collect::<Result<Vec<_>>>()?.join("/");
        ensure!(crate::safe_relative_path(&relative) && !relative.contains('\0'), "App-cut path is invalid.");
        files.push((relative, path));
        Ok(()) })?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(files)
}
