use crate::hex_lower;
use super::wal::{MAX_SEGMENT_BYTES, Segment};
use crate::CopyKey;
use anyhow::{Context, Result, bail, ensure};
use aws_sdk_s3::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const FORMAT: u32 = 1;
const BLOCK_BYTES: usize = 4 * 1024 * 1024;
const SNAPSHOT_READS: usize = 4;
const HEAD_BYTES: usize = 16 * 1024;
const MANIFEST_BYTES: usize = 8 * 1024 * 1024;
const SEGMENT_METADATA_BYTES: usize = 4096;
const MAX_CHAIN: usize = 4096;
const ENVELOPE_BYTES: usize = 28;
const SOURCE_OBJECT_BYTES: usize = 64 * 1024 * 1024;
const APP_CUT_BYTES: usize = 8 * 1024 * 1024;
const APP_BLOCK_BYTES: usize = 4 * 1024 * 1024;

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

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PreparedAppCut {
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

pub struct AppCutReuse {
    scope: String,
    files: BTreeMap<String, AppCutFile>,
    blocks: HashSet<String>,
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

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Head {
    format: u32,
    revision: String,
    owner: String,
    epoch: u64,
    until_ms: u64,
    sequence: u64,
    wal_bytes: u64,
    segments: u32,
    snapshot: Snapshot,
    tail: Option<SegmentRef>,
    #[serde(default)]
    app_cut: Option<AppCutRef>,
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
    epoch: u64,
    revision: String,
    deadline: tokio::time::Instant,
}

enum LeaseState {
    Held {
        deadline: tokio::time::Instant,
        pending: Option<PendingHead>,
    },
    Expired {
        pending: Option<PendingHead>,
    },
    Fenced,
    Faulted,
}

pub struct Lease {
    scope: String,
    version: VersionedHead,
    state: LeaseState,
    recovered: bool,
}

impl Lease {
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

    pub(super) fn remaining(&self) -> Duration {
        self.deadline()
            .map_or(Duration::ZERO, |deadline| deadline.saturating_duration_since(tokio::time::Instant::now()))
    }

    pub(super) fn snapshot_sha256(&self) -> &str {
        &self.version.head.snapshot.manifest.sha256
    }

    pub fn bytes_since_snapshot(&self) -> u64 {
        self.version.head.wal_bytes
    }

    pub fn segments_since_snapshot(&self) -> u32 {
        self.version.head.segments
    }

    pub(super) fn snapshot_age(&self) -> Result<Duration> {
        Ok(Duration::from_millis(
            now_ms()?.saturating_sub(self.version.head.snapshot.created_ms),
        ))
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
            LeaseState::Fenced | LeaseState::Faulted => None,
        }
    }

    fn set_pending(&mut self, next: Option<PendingHead>) {
        match &mut self.state {
            LeaseState::Held { pending, .. } | LeaseState::Expired { pending } => *pending = next,
            LeaseState::Fenced | LeaseState::Faulted => {}
        }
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
}

enum CutReadiness {
    Standalone,
    NeedsMaterialization(Vec<u8>),
    NeedsValidation(Vec<u8>),
    Ready(Vec<u8>),
}

impl Recovery {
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

    pub async fn materialize_app_cut(&mut self, destination: &Path) -> Result<AppCutPackage> {
        let CutReadiness::NeedsMaterialization(manifest) = &mut self.readiness else {
            bail!("This recovery does not need app-cut materialization.");
        };
        let reference = self.lease.app_cut_ref().context("Durable database head has no app cut.")?;
        let package: AppCutPackage = serde_json::from_slice(manifest)
            .context("App-cut manifest has an unsupported shape.")?;
        ensure!(package.version == 1, "App-cut manifest version is not supported.");
        ensure!(package.metadata.is_object(), "App-cut metadata must be a JSON object.");
        ensure!(reference.matches_metadata(&package.metadata), "App-cut metadata differs from its head reference.");
        let package = self.repository
.materialize_package(package, destination, Some(&mut self.lease), u64::MAX).await?;
        self.readiness = CutReadiness::NeedsValidation(std::mem::take(manifest));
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
        self.repository.renew(&mut self.lease).await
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
}

#[derive(Clone)]
pub struct Repository {
    client: Client,
    bucket: String,
    scope: String,
    key: Arc<CopyKey>,
    duration: Duration,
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
        ensure!(!bucket.is_empty(), "A durable database needs an S3 bucket.");
        ensure!(
            (Duration::from_millis(250)..=Duration::from_secs(300)).contains(&duration),
            "Durable database lease must be between 250 ms and five minutes.");
        Ok(Self {
            client,
            bucket,
            scope: format!("sqlite-wal/v1/{database_id}"),
            key,
            duration,
        })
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

    pub(super) async fn create_inner(&self, image: &Path, app_cut: Option<PreparedAppCut>) -> Result<Lease> {
        self.ensure_prepared_app_cut(app_cut.as_ref()).await?;
        ensure!(self.read_head().await?.is_none(), "Durable database is already initialized.");
        let snapshot = self.put_snapshot(image, 0, None).await?;
        self.claim_head(
            Head {
                format: FORMAT,
                revision: id(),
                owner: id(),
                epoch: 1,
                until_ms: 0,
                sequence: 0,
                wal_bytes: 0,
                segments: 0,
                snapshot,
                tail: None,
                app_cut: app_cut.map(|cut| cut.reference(0)),
            },
            None,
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
        let mut blocks = HashSet::new();
        for file in package.files {
            for block in &file.blocks {
                ensure!(
                    hex_lower(&block.sha256, 64)
                        && block.key.strip_prefix("app-data/") == Some(block.sha256.as_str()),
                    "App-cut file {} has an invalid block reference.",
                    file.path);
                blocks.insert(block.sha256.clone());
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
    ) -> Result<PreparedAppCut> {
        ensure!(metadata.is_object(), "App-cut metadata must be a JSON object.");
        ensure!(hex_lower(permissions_sha256, 64), "App-cut permissions need a lowercase SHA-256.");
        ensure!(
            matches_cut_metadata(&metadata, published_revision, permissions_sha256),
            "App-cut metadata differs from its head reference.");
        let mut files = BTreeMap::new();
        if let Some((previous, paths)) = &reuse {
            ensure!(previous.scope == self.scope, "App cut belongs to another durable database.");
            for path in paths {
                let file = previous.file(path).context("Reused path is missing from its app cut.")?;
                files.insert(path.clone(), file.clone());
            }
        }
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
                let key = format!("app-data/{sha256}");
                if !reuse
                    .as_ref()
.is_some_and(|(previous, _)| previous.blocks.contains(&sha256)) { self.put_app_data(&key, &sha256, bytes).await?;
                }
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
        self.materialize_package(package, destination, None, max_bytes).await
    }

    async fn materialize_package(
        &self,
        package: AppCutPackage,
        destination: &Path,
        mut lease: Option<&mut Lease>,
        max_bytes: u64,
    ) -> Result<AppCutPackage> {
        ensure!(!destination.try_exists()?, "App-cut materialization needs an empty staging path.");
        let mut paths = HashSet::new();
        let mut package_bytes = 0u64;
        for file in &package.files {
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
                    block.key.starts_with("app-data/")
                        && hex_lower(&block.sha256, 64)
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
        for file in &package.files {
            for (slash, _) in file.path.match_indices('/') {
                ensure!(!paths.contains(&file.path[..slash]), "App-cut path is both a file and a directory.");
            }
        }
        std::fs::create_dir_all(destination)?;
        let mut cleanup = RemoveDirectory(destination.to_owned(), false);
        for file in &package.files {
            let target = destination.join(&file.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(&target)?;
            let mut file_hash = Sha256::new();
            let mut file_size = 0u64;
            for block in &file.blocks {
                if let Some(lease) = lease.as_deref_mut() {
                    self.renew_if_due(lease).await?;
                }
                let bytes = self.get_verified(&block.key, &block.sha256, APP_BLOCK_BYTES).await?;
                ensure!(bytes.len() == block.size as usize, "App-cut block size differs for {}.", file.path);
                file_size = file_size.checked_add(bytes.len() as u64).context("App-cut file size overflow.")?;
                file_hash.update(&bytes);
                output.write_all(&bytes)?;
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
        bump_ownership(&mut proposed)?;
        self.claim_head(proposed, Some(&version.etag)).await
    }

    /// Process startup takes the head even when the previous lease has not expired.
    pub async fn claim_at_startup(&self) -> Result<Lease> {
        let version = self.versioned_head().await?;
        let mut proposed = version.head;
        let previous_until = proposed.until_ms;
        let now = now_ms()?;
        let still_valid = previous_until > now;
        bump_ownership(&mut proposed)?;
        let lease = self.claim_head(proposed, Some(&version.etag)).await?;
        if still_valid {
            let left = (previous_until - now) as f64 / 1000.0;
            eprintln!(
                "Took over {} from a lease still valid for {left:.1} s (until {previous_until} ms). If another Kernel is running against this bucket, stop it.",
                self.store_label());
        }
        Ok(lease)
    }

    pub(super) fn store_label(&self) -> &str {
        self.scope
            .strip_prefix("sqlite-wal/v1/")
            .unwrap_or(self.scope.as_str())
    }

    pub async fn renew(&self, lease: &mut Lease) -> Result<()> {
        self.require_writer(lease)?;
        if self.reconcile_pending_renewal(lease).await? {
            return Ok(());
        }
        let mut proposed = lease.version.head.clone();
        let start = tokio::time::Instant::now();
        self.update_revision(&mut proposed)?;
        let deadline = start + self.duration;
        lease.set_pending(Some(PendingHead {
            epoch: proposed.epoch,
            revision: proposed.revision.clone(),
            deadline,
        }));
        match self.put_head(&proposed, Some(&lease.version.etag)).await {
            Ok(version) => {
                if tokio::time::Instant::now() >= deadline {
                    lease.version = version;
                    lease.set_pending(None);
                    lease.expire();
                    bail!("Durable database lease expired during publication.");
                }
                lease.hold(version, deadline);
                Ok(())
            }
            Err(put_err) => {
                if put_err.is::<HeadTimeout>() {
                    return Err(put_err);
                }
                if self.reconcile_pending_renewal(lease).await? {
                    return Ok(());
                }
                Err(put_err)
            }
        }
    }

    pub async fn reclaim_if_unchanged(&self, lease: &mut Lease) -> Result<u64> {
        ensure!(lease.scope == self.scope && lease.is_reclaimable(), LeaseReplaced);
        let Some(observed) = self.read_head().await? else {
            lease.fence();
            bail!("Durable database head is missing.");
        };
        let owner = lease.version.head.owner.clone();
        let current_epoch = lease.version.head.epoch;
        let current_revision = lease.version.head.revision.clone();
        let matches_current = observed.head.owner == owner
            && observed.head.epoch == current_epoch
            && observed.head.revision == current_revision;
        let pending = lease.pending();
        let matches_pending = pending.as_ref().is_some_and(|pending| {
            observed.head.owner == owner
                && observed.head.epoch == pending.epoch
                && observed.head.revision == pending.revision
        });
        if !matches_current && !matches_pending {
            lease.fence();
            return Err(LeaseReplaced.into());
        }
        if matches_pending {
            if let Some(pending) = pending {
                if tokio::time::Instant::now() < pending.deadline {
                    lease.hold(observed, pending.deadline);
                    return Ok(lease.epoch());
                }
            }
        }
        let mut proposed = observed.head.clone();
        proposed.epoch = proposed
            .epoch
            .checked_add(1)
            .context("Durable database epoch exhausted.")?;
        let start = tokio::time::Instant::now();
        self.update_revision(&mut proposed)?;
        let deadline = start + self.duration;
        lease.set_pending(Some(PendingHead {
            epoch: proposed.epoch,
            revision: proposed.revision.clone(),
            deadline,
        }));
        match self.put_head(&proposed, Some(&observed.etag)).await {
            Ok(version) => {
                ensure!(
                    tokio::time::Instant::now() < deadline,
                    "Durable database lease expired during reclamation."
                );
                lease.hold(version, deadline);
                Ok(lease.epoch())
            }
            Err(put_err) => {
                if !put_err.is::<HeadTimeout>()
                    && let Ok(Some(after)) = self.read_head().await
                {
                    if after.head.owner == proposed.owner
                        && after.head.epoch == proposed.epoch
                        && after.head.revision == proposed.revision
                    {
                        ensure!(
                            tokio::time::Instant::now() < deadline,
                            "Durable database lease expired during reclamation."
                        );
                        lease.hold(after, deadline);
                        return Ok(lease.epoch());
                    }
                    if after.head.owner != owner || after.head.epoch != observed.head.epoch {
                        lease.fence();
                        return Err(LeaseReplaced.into());
                    }
                }
                Err(put_err)
            }
        }
    }

    pub async fn verify_lease(&self, lease: &mut Lease) -> Result<()> {
        self.require_writer(lease)?;
        if self.reconcile_pending_renewal(lease).await? {
            return self.require_writer(lease);
        }
        let Some(observed) = self.read_head().await? else {
            lease.fence();
            anyhow::bail!("Durable database head is missing.");
        };
        let current = &lease.version;
        if observed.etag != current.etag
            || observed.head.owner != current.head.owner
            || observed.head.epoch != current.head.epoch
            || observed.head.revision != current.head.revision
        {
            lease.fence();
            return Err(LeaseReplaced.into());
        }
        self.require_writer(lease)
    }

    async fn checked_package(&self, prepared: &PreparedAppCut) -> Result<AppCutPackage> {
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
        self.append_with_app_cut(lease, segment, None).await
    }

    pub async fn append_with_app_cut(
        &self,
        lease: &mut Lease,
        segment: &Segment,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<u64> {
        self.ensure_prepared_app_cut(app_cut.as_ref()).await?;
        self.require_recovered(lease)?;
        let mut proposed = lease.version.head.clone();
        let first = proposed.sequence.checked_add(1).context("Durable sequence exhausted.")?;
        let last = proposed
.sequence.checked_add(u64::from(segment.commit_count())).context("Durable sequence exhausted.")?;
        let metadata = serde_json::to_vec(&SegmentMetadata {
            first,
            last,
            prev: proposed.tail.clone(),
        })?;
        ensure!(metadata.len() <= SEGMENT_METADATA_BYTES, "WAL segment metadata too large.");
        let mut payload = (metadata.len() as u32).to_be_bytes().to_vec();
        payload.extend(metadata);
        let bytes = segment.encode();
        proposed.wal_bytes = proposed
.wal_bytes.checked_add(bytes.len() as u64).context("Durable WAL length overflow.")?;
        proposed.segments += 1;
        ensure!(proposed.segments as usize <= MAX_CHAIN, "Durable WAL chain needs a snapshot.");
        payload.extend(bytes);
        let object = self.put_object("segments", payload).await?;
        proposed.sequence = last;
        proposed.tail = Some(SegmentRef {
            first,
            last,
            object,
        });
        if let Some(cut) = app_cut {
            proposed.app_cut = Some(cut.reference(last));
        }
        self.advance(lease, proposed).await?;
        Ok(last)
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
        };
        self.recover_lease(lease, destination).await
    }

    pub async fn has_head(&self) -> Result<bool> {
        Ok(self.read_head().await?.is_some())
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
        let readiness = match lease.app_cut_ref() {
            Some(reference) => CutReadiness::NeedsMaterialization(self.read_app_cut(reference).await?),
            None => CutReadiness::Standalone,
        };
        Ok(Recovery {
            repository: self.clone(),
            lease,
            destination: destination.to_owned(),
            readiness,
        })
    }

    pub async fn read_app_cut(&self, reference: &AppCutRef) -> Result<Vec<u8>> {
        ensure!(reference.valid_object_reference(), "Invalid app-cut reference.");
        let bytes = self.get_verified(&reference.key, &reference.sha256, APP_CUT_BYTES).await?;
        serde_json::from_slice::<serde_json::Value>(&bytes).context("App-cut manifest is not valid JSON.")?;
        Ok(bytes)
    }

    pub async fn put_source_object(&self, bytes: &[u8]) -> Result<String> {
        ensure!(bytes.len() <= SOURCE_OBJECT_BYTES, "Source object exceeds 64 MiB.");
        let sha256 = hex::encode(Sha256::digest(bytes));
        let key = format!("sources/{sha256}");
        let result = self.prepare_conditional_put(&key, bytes.to_vec(), None)?.send().await;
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

    pub async fn read_source_object(&self, reference: &str) -> Result<Vec<u8>> {
        ensure!(hex_lower(reference, 64), "Invalid source object reference.");
        self.get_verified(&format!("sources/{reference}"), reference, SOURCE_OBJECT_BYTES).await
    }

    async fn put_app_data(&self, key: &str, sha256: &str, bytes: Vec<u8>) -> Result<()> {
        let result = self.prepare_conditional_put(key, bytes, None)?.send().await;
        match result {
            Ok(_) => Ok(()),
            Err(failure) if crate::s3_status(&failure) == Some(412) => {
                self.get_verified(key, sha256, APP_BLOCK_BYTES).await?;
                Ok(())
            }
            Err(failure) => Err(failure).context("Could not write immutable app-cut block."),
        }
    }

    pub async fn recover(&self, lease: &mut Lease, destination: &Path) -> Result<()> {
        self.require_writer(lease)?;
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
            self.renew_if_due(lease).await?;
            let mut reads = tokio::task::JoinSet::new();
            for (position, block) in blocks.iter().cloned().enumerate() {
                let repository = self.clone();
                reads.spawn(async move {
                    let plain = repository.get_verified(&block.key, &block.sha256, BLOCK_BYTES).await?;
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

        let mut chain = Vec::new();
        let mut expected = head.sequence;
        let mut next = head.tail;
        while let Some(reference) = next {
            ensure!(chain.len() < MAX_CHAIN, "Durable WAL chain exceeds the recovery limit.");
            ensure!(
                reference.last == expected
                    && reference.first > head.snapshot.at
                    && reference.first <= reference.last,
                "Durable WAL chain has an invalid sequence.");
            self.renew_if_due(lease).await?;
            let (metadata, segment) = self.get_segment(&reference).await?;
            expected = reference.first - 1;
            next = metadata.prev;
            let path = Temporary(directory.join(format!(".sqlite-segment-{}", id())));
            std::fs::write(&path.0, segment.encode())?;
            chain.push(path);
        }
        ensure!(chain.len() as u32 == head.segments, "Durable WAL chain has the wrong number of segments.");
        ensure!(expected == head.snapshot.at, "Durable WAL chain does not reach its snapshot.");
        for segment in chain.into_iter().rev() {
            self.renew_if_due(lease).await?;
            Segment::decode(&std::fs::read(&segment.0)?)?.apply(&mut image)?;
        }
        image.sync_all()?;
        drop(image);
        validate_image(&temporary.0)?;
        self.renew(lease).await?;
        std::fs::hard_link(&temporary.0, destination)?;
        std::fs::File::open(directory)?.sync_all()?;
        lease.recovered = true;
        Ok(())
    }

    async fn get_segment(&self, reference: &SegmentRef) -> Result<(SegmentMetadata, Segment)> {
        let payload = self
            .get_verified(
                &reference.object.key,
                &reference.object.sha256,
                4 + SEGMENT_METADATA_BYTES + MAX_SEGMENT_BYTES,
).await?;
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
        let mut image = std::fs::File::open(path)?;
        let mut bytes = 0;
        let mut blocks = Vec::new();
        while let Some(block) = read_block(&mut image, BLOCK_BYTES)? {
            if let Some(lease) = lease.as_deref_mut() {
                self.renew_if_due(lease).await?;
            }
            bytes += block.len() as u64;
            blocks.push(self.put_object("snapshots", block).await?);
        }
        let descriptor = serde_json::to_vec(&SnapshotManifest { bytes, blocks })?;
        ensure!(descriptor.len() <= MANIFEST_BYTES, "Durable snapshot descriptor exceeds its limit.");
        Ok(Snapshot {
            at,
            created_ms: now_ms()?,
            manifest: self.put_object("snapshots", descriptor).await?,
        })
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

    async fn reconcile_pending_renewal(&self, lease: &mut Lease) -> Result<bool> {
        let Some(pending) = lease.pending() else {
            return Ok(false);
        };
        let Some(observed) = self.read_head().await? else {
            lease.fence();
            bail!("Durable database head is missing.");
        };
        let current = &lease.version.head;
        if observed.head.owner != current.owner {
            lease.fence();
            return Err(LeaseReplaced.into());
        }
        if observed.head.epoch == pending.epoch && observed.head.revision == pending.revision {
            if tokio::time::Instant::now() >= pending.deadline {
                lease.version = observed;
                lease.set_pending(None);
                lease.expire();
                bail!("Durable database lease expired during publication.");
            }
            lease.hold(observed, pending.deadline);
            return Ok(true);
        }
        if observed.head.epoch == current.epoch && observed.head.revision == current.revision {
            lease.version = observed;
            lease.set_pending(None);
            return Ok(false);
        }
        lease.fence();
        Err(LeaseReplaced.into())
    }

    async fn advance(&self, lease: &mut Lease, mut proposed: Head) -> Result<()> {
        self.require_writer(lease)?;
        self.reconcile_pending_renewal(lease).await?;
        let start = tokio::time::Instant::now();
        self.update_revision(&mut proposed)?;
        let etag = lease.version.etag.clone();
        lease.fault();
        let (version, deadline) = self.confirm_lease_head(&proposed, Some(&etag), start, "publication").await?;
        lease.hold(version, deadline);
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

    fn head_call_timeout(&self) -> Duration {
        (self.duration / 5).clamp(Duration::from_secs(2), Duration::from_secs(4))
    }

    async fn read_head(&self) -> Result<Option<VersionedHead>> {
        let Some((etag, bytes)) =
            tokio::time::timeout(self.head_call_timeout(), self.get("head", HEAD_BYTES))
                .await
                .map_err(|_| HeadTimeout("Timed out reading durable database head."))??
        else {
            return Ok(None);
        };
        let head: Head = serde_json::from_slice(&bytes)?;
        ensure!(
            head.format == FORMAT
                && head.epoch > 0
                && head.snapshot.at <= head.sequence
                && head.segments as usize <= MAX_CHAIN
                && (head.segments == 0) == head.tail.is_none()
                && (head.snapshot.at == head.sequence) == head.tail.is_none()
                && head.app_cut.as_ref().is_none_or(|cut| {
                    cut.sequence <= head.sequence && cut.valid_object_reference()
                }),
            "Invalid durable database head.");
        Ok(Some(VersionedHead { head, etag }))
    }

    async fn put_head(&self, proposed: &Head, etag: Option<&str>) -> Result<VersionedHead> {
        let request = self.prepare_conditional_put("head", serde_json::to_vec(proposed)?, etag)?;
        let response = tokio::time::timeout(self.head_call_timeout(), request.send())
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
                .filter(|observed| {
                    observed.head.revision == proposed.revision
                        && observed.head.owner == proposed.owner
                })
                .context("Durable database head was not published by this writer.")?,
        };
        let deadline = start + self.duration;
        ensure!(tokio::time::Instant::now() < deadline, "Durable database lease expired during {phase}.");
        Ok((version, deadline))
    }

    fn prepare_conditional_put(
        &self, key: &str, bytes: Vec<u8>, etag: Option<&str>,
    ) -> Result<aws_sdk_s3::operation::put_object::builders::PutObjectFluentBuilder> {
        let encrypted = self.key.seal(&self.scope, key, bytes)?;
        let request = self.client.put_object().bucket(&self.bucket)
            .key(format!("{}/{key}", self.scope)).body(encrypted.into());
        Ok(crate::put_if_current(request, etag))
    }

    async fn put_object(&self, group: &str, bytes: Vec<u8>) -> Result<Object> {
        let key = format!("{group}/{}", id());
        let sha256 = hex::encode(Sha256::digest(&bytes));
        self.prepare_conditional_put(&key, bytes, None)?
.send().await.context("Could not write immutable durable database object.")?;
        Ok(Object { key, sha256 })
    }

    async fn get_verified(&self, key: &str, sha256: &str, limit: usize) -> Result<Vec<u8>> {
        let (_, bytes) = self.get(key, limit).await?.context("Durable database object is missing.")?;
        ensure!(hex::encode(Sha256::digest(&bytes)) == sha256, "Durable database object checksum differs.");
        Ok(bytes)
    }

    async fn get(&self, key: &str, limit: usize) -> Result<Option<(String, Vec<u8>)>> {
        let response = self
.client.get_object().bucket(&self.bucket).key(format!("{}/{key}", self.scope)).send().await;
        let response = match response {
            Ok(response) => response,
            Err(failure) if crate::s3_status(&failure) == Some(404) => {
                return Ok(None);
            }
            Err(failure) => return Err(failure).context("Could not read durable database object."),
        };
        let etag = response.e_tag().context("Durable database object has no ETag.")?.to_owned();
        let bytes = crate::s3::read_bounded_s3_body(response.body, limit + ENVELOPE_BYTES, || {
            anyhow::anyhow!("Durable database object exceeds its size limit.") }).await?;
        let plain = self
.key.open(&self.scope, key, &bytes).context("Could not authenticate durable database object.")?;
        Ok(Some((etag, plain)))
    }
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

fn bump_ownership(head: &mut Head) -> Result<()> {
    head.owner = id();
    head.epoch = head.epoch.checked_add(1).context("Durable database epoch exhausted.")?;
    Ok(())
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
