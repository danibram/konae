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

/// Authenticated pointer to the immutable non-WAL parts of one app cut.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCutRef {
    pub key: String,
    pub sha256: String,
    pub sequence: u64,
    pub published_revision: u64,
    pub permissions_sha256: String,
}

/// An uploaded app-cut manifest that has not yet been installed in the head.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PreparedAppCut {
    scope: String,
    object: Object,
    published_revision: u64,
    permissions_sha256: String,
}

/// The authenticated app metadata and immutable file blocks selected by a head.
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

/// Immutable dependencies of the authenticated, previously confirmed app cut.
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

/// An observed head of one repository. All updates consume its version.
pub struct Lease {
    scope: String,
    version: VersionedHead,
    deadline: tokio::time::Instant,
    usable: bool,
    recovered: bool,
}

impl Lease {
    pub fn sequence(&self) -> u64 {
        self.version.head.sequence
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

    pub(super) fn deadline(&self) -> tokio::time::Instant {
        self.deadline
    }

    pub fn app_cut_ref(&self) -> Option<&AppCutRef> {
        self.version.head.app_cut.as_ref()
    }
}

/// A claimed and replayed database that has not been opened to the Kernel.
/// The caller validates and installs its app cut before handing it to `Database`.
pub struct Recovery {
    repository: Repository,
    lease: Lease,
    destination: PathBuf,
    app_cut_manifest: Option<Vec<u8>>,
    readiness: CutReadiness,
}

#[derive(PartialEq, Eq)]
enum CutReadiness {
    NeedsMaterialization,
    NeedsValidation,
    Ready,
}

impl Recovery {
    pub(super) fn heartbeat_interval(&self) -> Duration {
        self.repository.heartbeat_interval()
    }

    pub fn app_cut_ref(&self) -> Option<&AppCutRef> {
        self.lease.app_cut_ref()
    }

    pub fn app_cut_manifest(&self) -> Option<&[u8]> {
        self.app_cut_manifest.as_deref()
    }

    pub fn destination(&self) -> &Path {
        &self.destination
    }

    /// Verifies that no other owner replaced the head during staging.
    pub async fn verify_lease(&mut self) -> Result<()> {
        self.repository.verify_lease(&mut self.lease).await
    }

    /// Updates the unopened database path after the staged app tree is installed.
    pub fn relocate_database(&mut self, destination: &Path) -> Result<()> {
        if destination == self.destination {
            return Ok(());
        }
        let current = self.destination.try_exists()?;
        let target = destination.try_exists()?;
        ensure!(
            current ^ target,
            "Recovery database must exist at exactly one of its staging or final paths."
        );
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

    /// Downloads and verifies every file selected by the authenticated cut manifest.
    pub async fn materialize_app_cut(&mut self, destination: &Path) -> Result<AppCutPackage> {
        ensure!(
            self.readiness == CutReadiness::NeedsMaterialization,
            "This recovery does not need app-cut materialization."
        );
        let manifest = self
            .app_cut_manifest
            .as_deref()
            .context("Durable database head has no app cut.")?;
        let reference = self
            .lease
            .app_cut_ref()
            .context("Durable database head has no app cut.")?
            .clone();
        let package = self
            .repository
            .materialize_package(
                manifest,
                &reference,
                destination,
                Some(&mut self.lease),
                u64::MAX,
            )
            .await?;
        self.readiness = CutReadiness::NeedsValidation;
        Ok(package)
    }

    /// The Kernel calls this after validating and installing the materialized app cut.
    pub async fn mark_app_cut_ready(&mut self) -> Result<()> {
        ensure!(
            self.readiness == CutReadiness::NeedsValidation,
            "The app cut must be materialized before it can open."
        );
        self.verify_lease().await?;
        self.readiness = CutReadiness::Ready;
        Ok(())
    }

    pub async fn renew(&mut self) -> Result<()> {
        self.repository.renew(&mut self.lease).await
    }

    pub(super) fn into_parts(self) -> Result<(Repository, Lease, PathBuf)> {
        ensure!(
            self.readiness == CutReadiness::Ready,
            "The recovered app cut must be validated before it can open."
        );
        Ok((self.repository, self.lease, self.destination))
    }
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
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "Invalid durable database ID."
        );
        ensure!(!bucket.is_empty(), "A durable database needs an S3 bucket.");
        ensure!(
            (Duration::from_millis(250)..=Duration::from_secs(300)).contains(&duration),
            "Durable database lease must be between 250 ms and five minutes."
        );
        Ok(Self {
            client,
            bucket,
            scope: format!("sqlite-wal/v1/{database_id}"),
            key,
            duration,
        })
    }

    pub(super) fn heartbeat_interval(&self) -> Duration {
        self.duration / 4
    }

    /// Seeds a new repository from a closed SQLite image.
    pub async fn create(&self, image: &Path) -> Result<Lease> {
        self.create_inner(image, None).await
    }

    /// Seeds a new repository and its first app cut under one conditional head write.
    pub async fn create_with_app_cut(
        &self,
        image: &Path,
        app_cut: PreparedAppCut,
    ) -> Result<Lease> {
        self.check_prepared(&app_cut).await?;
        self.create_inner(image, Some(app_cut)).await
    }

    async fn create_inner(&self, image: &Path, app_cut: Option<PreparedAppCut>) -> Result<Lease> {
        ensure!(
            self.read_head().await?.is_none(),
            "Durable database is already initialized."
        );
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

    /// Uploads an immutable cut manifest without changing the authoritative head.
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
        // The v1 envelope binds an operation payload with the same fields as an app cut.
        metadata.insert("publishedRevision".into(), 1.into());
        metadata.insert("permissionsSha256".into(), binding.clone().into());
        self.prepare_app_cut(staging, serde_json::Value::Object(metadata), 1, &binding).await
    }

    pub async fn app_cut_reuse(&self, reference: &AppCutRef) -> Result<AppCutReuse> {
        let bytes = self.read_app_cut(reference).await?;
        let package: AppCutPackage =
            serde_json::from_slice(&bytes).context("App-cut manifest has an unsupported shape.")?;
        ensure!(
            package.version == 1
                && package.metadata["publishedRevision"].as_u64() == Some(reference.published_revision)
                && package.metadata["permissionsSha256"].as_str() == Some(reference.permissions_sha256.as_str()),
            "App-cut manifest differs from its head reference."
        );
        let mut files = BTreeMap::new();
        let mut blocks = HashSet::new();
        for file in package.files {
            for block in &file.blocks {
                ensure!(
                    hex_lower(&block.sha256, 64)
                        && block.key.strip_prefix("app-data/") == Some(block.sha256.as_str()),
                    "App-cut file {} has an invalid block reference.",
                    file.path
                );
                blocks.insert(block.sha256.clone());
            }
            ensure!(
                files.insert(file.path.clone(), file).is_none(),
                "Duplicate app-cut path."
            );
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
        ensure!(
            metadata.is_object(),
            "App-cut metadata must be a JSON object."
        );
        ensure!(
            hex_lower(permissions_sha256, 64),
            "App-cut permissions need a lowercase SHA-256."
        );
        ensure!(
            metadata["publishedRevision"].as_u64() == Some(published_revision)
                && metadata["permissionsSha256"].as_str() == Some(permissions_sha256),
            "App-cut metadata differs from its head reference."
        );
        let mut files = BTreeMap::new();
        if let Some((previous, paths)) = &reuse {
            ensure!(
                previous.scope == self.scope,
                "App cut belongs to another durable database."
            );
            for path in paths {
                let file = previous
                    .file(path)
                    .context("Reused path is missing from its app cut.")?;
                files.insert(path.clone(), file.clone());
            }
        }
        for (relative, path) in app_files(staging)? {
            ensure!(
                relative != "data/database.sqlite"
                    && !relative.ends_with("-wal")
                    && !relative.ends_with("-shm")
                    && !relative.ends_with("-journal"),
                "The app cut stores business SQLite through the durable WAL head."
            );
            let mut input = std::fs::File::open(path)?;
            let mut content_hash = Sha256::new();
            let mut size = 0u64;
            let mut blocks = Vec::new();
            loop {
                let mut bytes = Vec::with_capacity(APP_BLOCK_BYTES);
                Read::by_ref(&mut input)
                    .take(APP_BLOCK_BYTES as u64)
                    .read_to_end(&mut bytes)?;
                if bytes.is_empty() {
                    break;
                }
                size = size
                    .checked_add(bytes.len() as u64)
                    .context("App-cut file size overflow.")?;
                content_hash.update(&bytes);
                let block_size = bytes.len() as u32;
                let sha256 = hex::encode(Sha256::digest(&bytes));
                let key = format!("app-data/{sha256}");
                if !reuse
                    .as_ref()
                    .is_some_and(|(previous, _)| previous.blocks.contains(&sha256))
                {
                    self.put_app_data(&key, &sha256, bytes).await?;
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
            ensure!(
                files.insert(relative, file).is_none(),
                "Duplicate app-cut path."
            );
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
            APP_CUT_BYTES / (1024 * 1024)
        );
        let object = self.put_object("app-cuts", manifest).await?;
        Ok(PreparedAppCut {
            scope: self.scope.clone(),
            object,
            published_revision,
            permissions_sha256: permissions_sha256.to_owned(),
        })
    }

    /// Materializes authenticated staged bytes without publishing them as the current head.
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
        self.check_prepared(prepared).await?;
        let reference = prepared.reference(0);
        let manifest = self.read_app_cut(&reference).await?;
        self.materialize_package(&manifest, &reference, destination, None, max_bytes)
            .await
    }

    async fn materialize_package(
        &self,
        manifest: &[u8],
        reference: &AppCutRef,
        destination: &Path,
        mut lease: Option<&mut Lease>,
        max_bytes: u64,
    ) -> Result<AppCutPackage> {
        let package: AppCutPackage = serde_json::from_slice(manifest)
            .context("App-cut manifest has an unsupported shape.")?;
        ensure!(
            package.version == 1,
            "App-cut manifest version is not supported."
        );
        ensure!(
            package.metadata.is_object(),
            "App-cut metadata must be a JSON object."
        );
        ensure!(
            package.metadata["publishedRevision"].as_u64() == Some(reference.published_revision)
                && package.metadata["permissionsSha256"].as_str()
                    == Some(reference.permissions_sha256.as_str()),
            "App-cut metadata differs from its head reference."
        );
        ensure!(
            !destination.try_exists()?,
            "App-cut materialization needs an empty staging path."
        );
        let mut paths = HashSet::new();
        let mut package_bytes = 0u64;
        for file in &package.files {
            ensure!(
                crate::safe_relative_path(&file.path)
                    && !file.path.contains('\0')
                    && paths.insert(file.path.as_str())
                    && hex_lower(&file.sha256, 64),
                "App-cut manifest has an invalid or duplicate path."
            );
            ensure!(
                file.size.div_ceil(APP_BLOCK_BYTES as u64) == file.blocks.len() as u64,
                "App-cut file {} has the wrong block count.",
                file.path
            );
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
                    file.path
                );
                block_bytes = block_bytes
                    .checked_add(u64::from(block.size))
                    .context("App-cut file size overflow.")?;
            }
            ensure!(
                block_bytes == file.size,
                "App-cut block sizes differ from the size of {}.",
                file.path
            );
            package_bytes = package_bytes
                .checked_add(file.size)
                .context("App-cut size overflow.")?;
            ensure!(
                package_bytes <= max_bytes,
                "App-cut package exceeds the {max_bytes}-byte staging limit."
            );
        }
        for file in &package.files {
            for (slash, _) in file.path.match_indices('/') {
                ensure!(
                    !paths.contains(&file.path[..slash]),
                    "App-cut path is both a file and a directory."
                );
            }
        }
        std::fs::create_dir_all(destination)?;
        let mut cleanup = RemoveDirectory(destination.to_owned(), false);
        for file in &package.files {
            let target = destination.join(&file.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)?;
            let mut file_hash = Sha256::new();
            let mut file_size = 0u64;
            for block in &file.blocks {
                if let Some(lease) = lease.as_deref_mut() {
                    self.renew_if_due(lease).await?;
                }
                let object = Object {
                    key: block.key.clone(),
                    sha256: block.sha256.clone(),
                };
                let bytes = self.get_object(&object, APP_BLOCK_BYTES).await?;
                ensure!(
                    bytes.len() == block.size as usize,
                    "App-cut block size differs for {}.",
                    file.path
                );
                file_size = file_size
                    .checked_add(bytes.len() as u64)
                    .context("App-cut file size overflow.")?;
                file_hash.update(&bytes);
                output.write_all(&bytes)?;
            }
            ensure!(
                file_size == file.size && hex::encode(file_hash.finalize()) == file.sha256,
                "App-cut file {} failed its size or SHA-256 check.",
                file.path
            );
            output.sync_all()?;
        }
        std::fs::File::open(destination)?.sync_all()?;
        cleanup.1 = true;
        Ok(package)
    }

    /// Publishes a cut whose dependencies were uploaded before this call.
    pub async fn publish_app_cut(
        &self,
        lease: &mut Lease,
        prepared: PreparedAppCut,
    ) -> Result<AppCutRef> {
        self.check_prepared(&prepared).await?;
        self.require_recovered(lease)?;
        let mut proposed = lease.version.head.clone();
        let reference = prepared.reference(proposed.sequence);
        proposed.app_cut = Some(reference.clone());
        self.advance(lease, proposed).await?;
        Ok(reference)
    }

    /// Takes an expired lease and pins the version the receiver must recover.
    pub async fn claim(&self) -> Result<Lease> {
        let version = self
            .read_head()
            .await?
            .context("Durable database head is missing.")?;
        let mut proposed = version.head;
        if proposed.until_ms > now_ms()? {
            return Err(LeaseHeld.into());
        }
        proposed.owner = id();
        proposed.epoch = proposed
            .epoch
            .checked_add(1)
            .context("Durable database epoch exhausted.")?;
        self.claim_head(proposed, Some(&version.etag)).await
    }

    pub async fn renew(&self, lease: &mut Lease) -> Result<()> {
        let proposed = lease.version.head.clone();
        self.advance(lease, proposed).await
    }

    /// Reads back the authoritative head to reject an owner displaced by clock skew.
    pub async fn verify_lease(&self, lease: &mut Lease) -> Result<()> {
        self.require_writer(lease)?;
        let observed = self
            .read_head()
            .await?
            .context("Durable database head is missing.")?;
        let current = &lease.version;
        if observed.etag != current.etag
            || observed.head.owner != current.head.owner
            || observed.head.epoch != current.head.epoch
            || observed.head.revision != current.head.revision
        {
            lease.usable = false;
            anyhow::bail!("Durable database writer lease was replaced.");
        }
        self.require_writer(lease)
    }

    async fn check_prepared(&self, prepared: &PreparedAppCut) -> Result<()> {
        ensure!(
            prepared.scope == self.scope,
            "Prepared app cut belongs to another durable database."
        );
        let reference = prepared.reference(0);
        let bytes = self.read_app_cut(&reference).await?;
        let package: AppCutPackage = serde_json::from_slice(&bytes)?;
        ensure!(
            package.version == 1
                && package.metadata["publishedRevision"].as_u64()
                    == Some(prepared.published_revision)
                && package.metadata["permissionsSha256"].as_str()
                    == Some(prepared.permissions_sha256.as_str()),
            "Prepared app-cut metadata differs from its authenticated manifest."
        );
        Ok(())
    }

    pub async fn append(&self, lease: &mut Lease, segment: &Segment) -> Result<u64> {
        self.append_with_app_cut(lease, segment, None).await
    }

    /// Publishes the WAL segment and optional app cut with the same head CAS.
    pub async fn append_with_app_cut(
        &self,
        lease: &mut Lease,
        segment: &Segment,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<u64> {
        if let Some(cut) = app_cut.as_ref() {
            self.check_prepared(cut).await?;
        }
        self.require_recovered(lease)?;
        let mut proposed = lease.version.head.clone();
        let first = proposed
            .sequence
            .checked_add(1)
            .context("Durable sequence exhausted.")?;
        let last = proposed
            .sequence
            .checked_add(u64::from(segment.commit_count()))
            .context("Durable sequence exhausted.")?;
        let metadata = serde_json::to_vec(&SegmentMetadata {
            first,
            last,
            prev: proposed.tail.clone(),
        })?;
        ensure!(
            metadata.len() <= SEGMENT_METADATA_BYTES,
            "WAL segment metadata too large."
        );
        let mut payload = (metadata.len() as u32).to_be_bytes().to_vec();
        payload.extend(metadata);
        let bytes = segment.encode();
        proposed.wal_bytes = proposed
            .wal_bytes
            .checked_add(bytes.len() as u64)
            .context("Durable WAL length overflow.")?;
        proposed.segments += 1;
        ensure!(
            proposed.segments as usize <= MAX_CHAIN,
            "Durable WAL chain needs a snapshot."
        );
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

    /// The image represents the lease's confirmed sequence.
    pub async fn checkpoint(&self, lease: &mut Lease, image: &Path) -> Result<()> {
        self.checkpoint_with_app_cut(lease, image, None).await
    }

    /// Publishes a closed database image and optional app cut with the same head CAS.
    pub async fn checkpoint_with_app_cut(
        &self,
        lease: &mut Lease,
        image: &Path,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<()> {
        if let Some(cut) = app_cut.as_ref() {
            self.check_prepared(cut).await?;
        }
        self.require_recovered(lease)?;
        let snapshot = self
            .put_snapshot(image, lease.sequence(), Some(lease))
            .await?;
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

    /// Replaces the durable database image and app cut in one head CAS.
    pub async fn replace_with_app_cut(
        &self,
        lease: &mut Lease,
        image: &Path,
        app_cut: PreparedAppCut,
    ) -> Result<()> {
        self.checkpoint_with_app_cut(lease, image, Some(app_cut))
            .await
    }

    /// Claims and replays one repository without opening the recovered database.
    pub async fn begin_recovery(&self, destination: &Path) -> Result<Recovery> {
        let lease = self.claim().await?;
        self.recover_lease(lease, destination).await
    }

    /// Distinguishes an absent head from an unavailable or unreadable backend.
    pub async fn has_head(&self) -> Result<bool> {
        Ok(self.read_head().await?.is_some())
    }

    /// Creates an independent database head and returns its recovered lease.
    pub async fn seed_database_recovery(
        &self,
        image: &Path,
        destination: &Path,
    ) -> Result<Recovery> {
        let lease = self.create(image).await?;
        self.recover_lease(lease, destination).await
    }

    /// Creates an app head and hands its lease to the normal recovery path.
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
        let app_cut_manifest = match lease.app_cut_ref() {
            Some(reference) => Some(self.read_app_cut(reference).await?),
            None => None,
        };
        let readiness = if app_cut_manifest.is_some() {
            CutReadiness::NeedsMaterialization
        } else {
            CutReadiness::Ready
        };
        Ok(Recovery {
            repository: self.clone(),
            lease,
            destination: destination.to_owned(),
            app_cut_manifest,
            readiness,
        })
    }

    /// Reads and authenticates the immutable manifest selected by the head.
    pub async fn read_app_cut(&self, reference: &AppCutRef) -> Result<Vec<u8>> {
        ensure!(
            reference.key.starts_with("app-cuts/")
                && hex_lower(&reference.sha256, 64)
                && hex_lower(&reference.permissions_sha256, 64),
            "Invalid app-cut reference."
        );
        let object = Object {
            key: reference.key.clone(),
            sha256: reference.sha256.clone(),
        };
        let bytes = self.get_object(&object, APP_CUT_BYTES).await?;
        serde_json::from_slice::<serde_json::Value>(&bytes)
            .context("App-cut manifest is not valid JSON.")?;
        Ok(bytes)
    }

    /// Uploads immutable source bytes, then reads them back before returning their reference.
    pub async fn put_source_object(&self, bytes: &[u8]) -> Result<String> {
        ensure!(
            bytes.len() <= 64 * 1024 * 1024,
            "Source object exceeds 64 MiB."
        );
        let sha256 = hex::encode(Sha256::digest(bytes));
        let key = format!("sources/{sha256}");
        let encrypted = self.key.seal(&self.scope, &key, bytes.to_vec())?;
        let result = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(format!("{}/{key}", self.scope))
            .if_none_match("*")
            .body(encrypted.into())
            .send()
            .await;
        // A lost PUT response is resolved by reading the content-addressed object.
        let observed = self.read_source_object(&sha256).await;
        match observed {
            Ok(observed) if observed == bytes => Ok(sha256),
            Ok(_) => bail!("Source object bytes differ."),
            Err(failure) => {
                if let Err(upload) = result {
                    return Err(failure)
                        .context(format!("Source upload could not be confirmed: {upload}"));
                }
                Err(failure)
            }
        }
    }

    pub async fn read_source_object(&self, reference: &str) -> Result<Vec<u8>> {
        ensure!(hex_lower(reference, 64), "Invalid source object reference.");
        self.get_object(
            &Object {
                key: format!("sources/{reference}"),
                sha256: reference.to_owned(),
            },
            64 * 1024 * 1024,
        )
        .await
    }

    async fn put_app_data(&self, key: &str, sha256: &str, bytes: Vec<u8>) -> Result<()> {
        let encrypted = self.key.seal(&self.scope, key, bytes)?;
        let result = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(format!("{}/{key}", self.scope))
            .if_none_match("*")
            .body(encrypted.into())
            .send()
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(failure)
                if failure
                    .raw_response()
                    .is_some_and(|response| response.status().as_u16() == 412) =>
            {
                let object = Object {
                    key: key.to_owned(),
                    sha256: sha256.to_owned(),
                };
                self.get_object(&object, APP_BLOCK_BYTES).await?;
                Ok(())
            }
            Err(failure) => Err(failure).context("Could not write immutable app-cut block."),
        }
    }

    /// Rebuilds an unopened image. The caller must hold admission closed through this call.
    pub async fn recover(&self, lease: &mut Lease, destination: &Path) -> Result<()> {
        self.require_writer(lease)?;
        ensure!(
            !destination.try_exists()?,
            "Durable recovery needs an empty destination file."
        );
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut path = destination.as_os_str().to_os_string();
            path.push(suffix);
            ensure!(
                !PathBuf::from(path).try_exists()?,
                "Durable recovery needs an empty SQLite destination."
            );
        }
        let head = lease.version.head.clone();
        let directory = destination
            .parent()
            .context("Durable database needs a parent directory.")?;
        std::fs::create_dir_all(directory)?;
        let temporary = Temporary(directory.join(format!(".sqlite-recover-{}", id())));
        let mut image = std::fs::OpenOptions::new()
            .write(true)
            .read(true)
            .create_new(true)
            .open(&temporary.0)?;
        let descriptor = self
            .get_object(&head.snapshot.manifest, MANIFEST_BYTES)
            .await?;
        let descriptor: SnapshotManifest = serde_json::from_slice(&descriptor)?;
        let mut bytes = 0u64;
        for blocks in descriptor.blocks.chunks(SNAPSHOT_READS) {
            self.renew_if_due(lease).await?;
            let mut reads = tokio::task::JoinSet::new();
            for (position, block) in blocks.iter().cloned().enumerate() {
                let repository = self.clone();
                reads.spawn(async move {
                    let plain = repository.get_object(&block, BLOCK_BYTES).await?;
                    Ok::<_, anyhow::Error>((position, plain))
                });
            }
            let mut received = Vec::with_capacity(blocks.len());
            while let Some(result) = reads.join_next().await {
                received.push(result??);
            }
            received.sort_unstable_by_key(|(position, _)| *position);
            for (_, plain) in received {
                bytes = bytes
                    .checked_add(plain.len() as u64)
                    .context("Snapshot length overflow.")?;
                ensure!(
                    bytes <= descriptor.bytes,
                    "Durable snapshot is longer than its descriptor."
                );
                image.write_all(&plain)?;
            }
        }
        ensure!(bytes == descriptor.bytes, "Durable snapshot is incomplete.");

        // The links point backwards, so stage them in reverse order before applying.
        let mut chain = Vec::new();
        let mut expected = head.sequence;
        let mut next = head.tail;
        while let Some(reference) = next {
            ensure!(
                chain.len() < MAX_CHAIN,
                "Durable WAL chain exceeds the recovery limit."
            );
            ensure!(
                reference.last == expected
                    && reference.first > head.snapshot.at
                    && reference.first <= reference.last,
                "Durable WAL chain has an invalid sequence."
            );
            self.renew_if_due(lease).await?;
            let (metadata, segment) = self.get_segment(&reference).await?;
            expected = reference.first - 1;
            next = metadata.prev;
            let path = Temporary(directory.join(format!(".sqlite-segment-{}", id())));
            std::fs::write(&path.0, segment.encode())?;
            chain.push(path);
        }
        ensure!(
            chain.len() as u32 == head.segments,
            "Durable WAL chain has the wrong number of segments."
        );
        ensure!(
            expected == head.snapshot.at,
            "Durable WAL chain does not reach its snapshot."
        );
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
            .get_object(
                &reference.object,
                4 + SEGMENT_METADATA_BYTES + MAX_SEGMENT_BYTES,
            )
            .await?;
        let size = u32::from_be_bytes(
            payload
                .get(..4)
                .context("WAL segment envelope is incomplete.")?
                .try_into()?,
        ) as usize;
        ensure!(
            size <= SEGMENT_METADATA_BYTES && size + 4 <= payload.len(),
            "WAL segment metadata is incomplete."
        );
        let metadata: SegmentMetadata = serde_json::from_slice(&payload[4..4 + size])?;
        ensure!(
            metadata.first == reference.first && metadata.last == reference.last,
            "WAL segment sequence differs from its reference."
        );
        let segment = Segment::decode(&payload[4 + size..])?;
        ensure!(
            reference.last - reference.first + 1 == u64::from(segment.commit_count()),
            "WAL segment has the wrong commit count."
        );
        Ok((metadata, segment))
    }

    async fn put_snapshot(
        &self,
        path: &Path,
        at: u64,
        mut lease: Option<&mut Lease>,
    ) -> Result<Snapshot> {
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        if let Ok(metadata) = std::fs::metadata(wal) {
            ensure!(
                metadata.len() == 0,
                "Durable snapshots must be closed SQLite images."
            );
        }
        ensure!(
            std::fs::metadata(path)?.len() >= 512,
            "Durable snapshot is not a SQLite image."
        );
        validate_image(path)?;
        let mut image = std::fs::File::open(path)?;
        let mut bytes = 0;
        let mut blocks = Vec::new();
        loop {
            let mut block = Vec::with_capacity(BLOCK_BYTES);
            Read::by_ref(&mut image)
                .take(BLOCK_BYTES as u64)
                .read_to_end(&mut block)?;
            if block.is_empty() {
                break;
            }
            if let Some(lease) = lease.as_deref_mut() {
                self.renew_if_due(lease).await?;
            }
            bytes += block.len() as u64;
            blocks.push(self.put_object("snapshots", block).await?);
        }
        let descriptor = serde_json::to_vec(&SnapshotManifest { bytes, blocks })?;
        ensure!(
            descriptor.len() <= MANIFEST_BYTES,
            "Durable snapshot descriptor exceeds its limit."
        );
        Ok(Snapshot {
            at,
            created_ms: now_ms()?,
            manifest: self.put_object("snapshots", descriptor).await?,
        })
    }

    async fn claim_head(&self, mut proposed: Head, etag: Option<&str>) -> Result<Lease> {
        let start = tokio::time::Instant::now();
        self.update_revision(&mut proposed)?;
        let version = self.replace_head(&proposed, etag).await?;
        let deadline = start + self.duration;
        ensure!(
            tokio::time::Instant::now() < deadline,
            "Durable database lease expired during acquisition."
        );
        Ok(Lease {
            scope: self.scope.clone(),
            version,
            deadline,
            usable: true,
            recovered: false,
        })
    }

    async fn advance(&self, lease: &mut Lease, mut proposed: Head) -> Result<()> {
        self.require_writer(lease)?;
        let start = tokio::time::Instant::now();
        self.update_revision(&mut proposed)?;
        lease.usable = false;
        let version = self
            .replace_head(&proposed, Some(&lease.version.etag))
            .await?;
        let deadline = start + self.duration;
        ensure!(
            tokio::time::Instant::now() < deadline,
            "Durable database lease expired during publication."
        );
        lease.version = version;
        lease.deadline = deadline;
        lease.usable = true;
        Ok(())
    }

    pub(super) async fn renew_if_due(&self, lease: &mut Lease) -> Result<()> {
        if tokio::time::Instant::now() + self.duration / 2 >= lease.deadline {
            self.renew(lease).await?;
        }
        Ok(())
    }

    pub(super) fn require_writer(&self, lease: &Lease) -> Result<()> {
        ensure!(
            lease.scope == self.scope
                && lease.usable
                && tokio::time::Instant::now() < lease.deadline,
            "Durable database writer lease expired or was lost."
        );
        Ok(())
    }

    fn require_recovered(&self, lease: &Lease) -> Result<()> {
        self.require_writer(lease)?;
        ensure!(
            lease.recovered,
            "Durable database must recover before it can publish."
        );
        Ok(())
    }

    fn update_revision(&self, head: &mut Head) -> Result<()> {
        head.revision = id();
        head.until_ms = now_ms()?
            .checked_add(self.duration.as_millis() as u64)
            .context("Lease deadline overflow.")?;
        Ok(())
    }

    async fn read_head(&self) -> Result<Option<VersionedHead>> {
        let Some((etag, bytes)) = self.get("head", HEAD_BYTES).await? else {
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
                    cut.sequence <= head.sequence
                        && cut.key.starts_with("app-cuts/")
                        && hex_lower(&cut.sha256, 64)
                        && hex_lower(&cut.permissions_sha256, 64)
                }),
            "Invalid durable database head."
        );
        Ok(Some(VersionedHead { head, etag }))
    }

    async fn replace_head(&self, proposed: &Head, etag: Option<&str>) -> Result<VersionedHead> {
        let bytes = self
            .key
            .seal(&self.scope, "head", serde_json::to_vec(proposed)?)?;
        let request = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(format!("{}/head", self.scope))
            .body(bytes.into());
        let result = match etag {
            Some(version) => request.if_match(version),
            None => request.if_none_match("*"),
        }
        .send()
        .await;
        if let Ok(response) = &result {
            if let Some(etag) = response.e_tag() {
                return Ok(VersionedHead {
                    head: proposed.clone(),
                    etag: etag.to_owned(),
                });
            }
        }
        // A lost response is only a success if this exact head is still current.
        let observed = self.read_head().await?;
        if let Some(observed) = observed {
            if observed.head.revision == proposed.revision && observed.head.owner == proposed.owner
            {
                return Ok(observed);
            }
        }
        bail!("Durable database head was not published by this writer.");
    }

    async fn put_object(&self, group: &str, bytes: Vec<u8>) -> Result<Object> {
        let key = format!("{group}/{}", id());
        let sha256 = hex::encode(Sha256::digest(&bytes));
        let encrypted = self.key.seal(&self.scope, &key, bytes)?;
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(format!("{}/{key}", self.scope))
            .if_none_match("*")
            .body(encrypted.into())
            .send()
            .await
            .context("Could not write immutable durable database object.")?;
        Ok(Object { key, sha256 })
    }

    async fn get_object(&self, object: &Object, limit: usize) -> Result<Vec<u8>> {
        let (_, bytes) = self
            .get(&object.key, limit)
            .await?
            .context("Durable database object is missing.")?;
        ensure!(
            hex::encode(Sha256::digest(&bytes)) == object.sha256,
            "Durable database object checksum differs."
        );
        Ok(bytes)
    }

    async fn get(&self, key: &str, limit: usize) -> Result<Option<(String, Vec<u8>)>> {
        let response = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(format!("{}/{key}", self.scope))
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(failure)
                if failure
                    .raw_response()
                    .is_some_and(|response| response.status().as_u16() == 404) =>
            {
                return Ok(None);
            }
            Err(failure) => return Err(failure).context("Could not read durable database object."),
        };
        let etag = response
            .e_tag()
            .context("Durable database object has no ETag.")?
            .to_owned();
        let mut body = response.body;
        let mut bytes = Vec::new();
        while let Some(chunk) = body.try_next().await? {
            ensure!(
                chunk.len() <= limit + ENVELOPE_BYTES - bytes.len(),
                "Durable database object exceeds its size limit."
            );
            bytes.extend_from_slice(&chunk);
        }
        let plain = self
            .key
            .open(&self.scope, key, &bytes)
            .context("Could not authenticate durable database object.")?;
        Ok(Some((etag, plain)))
    }
}

fn validate_image(path: &Path) -> Result<()> {
    let connection =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let check: String = connection.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    ensure!(
        check == "ok",
        "SQLite integrity check refused the durable image."
    );
    Ok(())
}

fn id() -> String {
    Uuid::new_v4().simple().to_string()
}

fn hex_lower(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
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
            let mut sidecar = self.0.as_os_str().to_os_string();
            sidecar.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(sidecar));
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
    let metadata =
        std::fs::symlink_metadata(root).context("App-cut staging directory is missing.")?;
    ensure!(
        metadata.file_type().is_dir(),
        "App-cut staging path must be a directory."
    );
    fn visit(root: &Path, directory: &Path, files: &mut Vec<(String, PathBuf)>) -> Result<()> {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                visit(root, &path, files)?;
            } else {
                ensure!(
                    kind.is_file(),
                    "App-cut staging cannot contain links or special files."
                );
                let relative = path.strip_prefix(root)?;
                let relative = relative
                    .components()
                    .map(|part| match part {
                        std::path::Component::Normal(value) => {
                            value.to_str().context("App-cut paths must be UTF-8.")
                        }
                        _ => anyhow::bail!("App-cut path escapes its staging directory."),
                    })
                    .collect::<Result<Vec<_>>>()?
                    .join("/");
                ensure!(
                    crate::safe_relative_path(&relative) && !relative.contains('\0'),
                    "App-cut path is invalid."
                );
                files.push((relative, path));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    visit(root, root, &mut files)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(files)
}
