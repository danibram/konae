use super::wal::{MAX_SEGMENT_BYTES, Segment};
use crate::CopyKey;
use anyhow::{Context, Result, bail, ensure};
use aws_sdk_s3::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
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
            },
            None,
        )
        .await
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

    pub async fn append(&self, lease: &mut Lease, segment: &Segment) -> Result<u64> {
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
        self.advance(lease, proposed).await?;
        Ok(last)
    }

    /// The image represents the lease's confirmed sequence.
    pub async fn checkpoint(&self, lease: &mut Lease, image: &Path) -> Result<()> {
        self.require_recovered(lease)?;
        let snapshot = self
            .put_snapshot(image, lease.sequence(), Some(lease))
            .await?;
        let mut proposed = lease.version.head.clone();
        proposed.snapshot = snapshot;
        proposed.tail = None;
        proposed.segments = 0;
        proposed.wal_bytes = 0;
        self.advance(lease, proposed).await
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
                && (head.snapshot.at == head.sequence) == head.tail.is_none(),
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
