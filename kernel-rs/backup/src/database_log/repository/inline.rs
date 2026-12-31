use super::*;
use futures_util::FutureExt;

pub(super) const INLINE_FORMAT: u32 = 2;
const MAX_PAYLOAD: usize = 128 * 1024;
const MAX_COMPRESSED: usize = 16 * 1024;
const SUFFIX_BYTES: usize = 12 * 1024;

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct InlineWal {
    suffix: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) prefix: Option<Object>,
}

impl std::fmt::Debug for InlineWal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InlineWal")
    }
}

pub(super) enum PlannedHead {
    Embedded(EmbeddedHead),
    Uploads(HeadWithUploads),
}

pub(super) struct EmbeddedHead(Head);

impl EmbeddedHead {
    pub(super) fn into_head(self) -> Head {
        self.0
    }
}

pub(super) struct HeadWithUploads {
    head: Head,
    uploads: Vec<SegmentUpload>,
}

enum SegmentUpload {
    EmbeddedTail(SegmentRef, Vec<u8>),
    New(String, Vec<u8>),
}

impl SegmentUpload {
    fn new(key: String, bytes: Vec<u8>) -> (Object, Self) {
        let object = Object { key: key.clone(), sha256: hex::encode(Sha256::digest(&bytes)) };
        (object, Self::New(key, bytes))
    }
}

impl InlineWal {
    fn pack(payload: &[u8]) -> Result<Option<String>> {
        if payload.len() <= MAX_PAYLOAD {
            let compressed = zstd::bulk::compress(payload, 1)?;
            if compressed.len() <= MAX_COMPRESSED {
                return Ok(Some(STANDARD.encode(compressed)));
            }
        }
        Ok(None)
    }

    fn suffix(&self, tail: &SegmentRef) -> Result<Vec<u8>> {
        let start = format!("segments/{:020}-", tail.last);
        let valid = |obj: &Object| {
            obj.key
                .strip_prefix(&start)
                .is_some_and(|id| hex_lower(id, 32))
                && hex_lower(&obj.sha256, 64)
        };
        ensure!(valid(&tail.object), "Invalid inline WAL key.");
        let compressed = STANDARD.decode(&self.suffix)?;
        ensure!(
            compressed.len() <= MAX_COMPRESSED,
            "Oversized compressed WAL."
        );
        let suffix = zstd::bulk::decompress(&compressed, MAX_PAYLOAD)?;
        if let Some(prefix) = &self.prefix {
            ensure!(
                valid(prefix) && prefix.key != tail.object.key && suffix.len() == SUFFIX_BYTES,
                "Invalid inline WAL prefix."
            );
        } else {
            ensure!(
                hex::encode(Sha256::digest(&suffix)) == tail.object.sha256,
                "Inline WAL checksum differs."
            );
        }
        Ok(suffix)
    }
}

impl Head {
    pub(super) fn validate_inline(&self) -> Result<()> {
        if let Some(inline) = &self.inline {
            let tail = self.tail.as_ref().context("Missing inline WAL tail.")?;
            let suffix = inline.suffix(tail)?;
            if inline.prefix.is_none() {
                self.open_tail(tail, &suffix)?;
            } else {
                self.check_tail_range(tail)?;
            }
        }
        Ok(())
    }

    fn check_tail_range(&self, tail: &SegmentRef) -> Result<()> {
        ensure!(
            tail.first > self.snapshot.at
                && tail.first <= tail.last
                && tail.last == self.sequence
                && self.segments > 0
                && (self.segments == 1) == (tail.first - 1 == self.snapshot.at),
            "Invalid inline WAL sequence."
        );
        Ok(())
    }

    fn open_tail(&self, tail: &SegmentRef, payload: &[u8]) -> Result<(SegmentMetadata, Segment)> {
        self.check_tail_range(tail)?;
        let (metadata, segment) = open_segment(tail, payload)?;
        let bytes = segment.encoded_len() as u64;
        let valid = match &metadata.prev {
            None => {
                self.segments == 1 && tail.first - 1 == self.snapshot.at && bytes == self.wal_bytes
            }
            Some(prev) => {
                self.segments > 1
                    && tail.first - 1 == prev.last
                    && prev.first > self.snapshot.at
                    && prev.first <= prev.last
                    && prev.object.key.starts_with("segments/")
                    && hex_lower(&prev.object.sha256, 64)
                    && bytes < self.wal_bytes
            }
        };
        ensure!(valid, "Invalid inline WAL ancestry.");
        Ok((metadata, segment))
    }

    pub(super) fn remove_inline_prefix(
        &self,
        metadata: &SegmentMetadata,
        segment: &mut Segment,
    ) -> Result<()> {
        let inline = self
            .inline
            .as_ref()
            .context("Cached immutable WAL segment changed.")?;
        let tail = self.tail.as_ref().context("Missing cached WAL tail.")?;
        ensure!(
            tail.first == metadata.first && tail.last == self.sequence && tail.first <= tail.last,
            "Cached WAL sequence differs."
        );
        ensure!(
            inline.prefix.is_none(),
            "A split WAL tail cannot be extended."
        );
        let (old, prefix) = self.open_tail(tail, &inline.suffix(tail)?)?;
        ensure!(old.prev == metadata.prev, "Cached WAL ancestry differs.");
        segment.remove_prefix(&prefix)
    }
}

fn envelope(first: u64, last: u64, prev: Option<SegmentRef>, bytes: &[u8]) -> Result<Vec<u8>> {
    let metadata = serde_json::to_vec(&SegmentMetadata { first, last, prev })?;
    ensure!(
        metadata.len() <= SEGMENT_METADATA_BYTES,
        "WAL segment metadata too large."
    );
    let mut payload = Vec::with_capacity(4 + metadata.len() + bytes.len());
    payload.extend((metadata.len() as u32).to_be_bytes());
    payload.extend(metadata);
    payload.extend(bytes);
    Ok(payload)
}

impl Repository {
    pub(super) async fn open_inline(
        &self,
        head: &Head,
        inline: &InlineWal,
        tail: &SegmentRef,
    ) -> Result<(SegmentMetadata, Segment, Vec<u8>)> {
        let suffix = inline.suffix(tail)?;
        let payload = if let Some(prefix) = &inline.prefix {
            let mut payload = self
                .get_verified(
                    &prefix.key,
                    &prefix.sha256,
                    SEGMENT_OBJECT_BYTES - SUFFIX_BYTES,
                )
                .await?;
            ensure!(!payload.is_empty(), "Empty inline WAL prefix.");
            payload.extend(suffix);
            ensure!(
                hex::encode(Sha256::digest(&payload)) == tail.object.sha256,
                "Inline WAL checksum differs."
            );
            payload
        } else {
            suffix
        };
        let (metadata, segment) = head.open_tail(tail, &payload)?;
        Ok((metadata, segment, payload))
    }

    pub(super) async fn plan_tail(&self, mut head: Head, segment: &Segment, last: u64) -> Result<PlannedHead> {
        let key = format!("segments/{last:020}-{}", id());
        let mut uploads = Vec::new();
        let business = self.app_read_window.is_some() && head.app_cut.is_some();
        let mut joined = None;
        if let Some(inline) = head.inline.take() {
            let tail = head.tail.as_ref().context("Missing inline WAL tail.")?;
            let (metadata, prior, payload) = self.open_inline(&head, &inline, tail).await?;
            if inline.prefix.is_none()
                && let Some(bytes) = prior.encode_with(segment, MAX_PAYLOAD)?
            {
                let merged = envelope(metadata.first, last, metadata.prev, &bytes)?;
                if let Some(suffix) = InlineWal::pack(&merged)? {
                    head.wal_bytes = head
                        .wal_bytes
                        .checked_sub(prior.encoded_len() as u64)
                        .context("Invalid prior WAL byte count.")?;
                    joined = Some((metadata.first, bytes.len(), merged, Some(suffix)));
                }
            }
            if joined.is_none() {
                uploads.push(SegmentUpload::EmbeddedTail(tail.clone(), payload));
            }
        }
        let (first, size, payload, packed) = match joined {
            Some(joined) => joined,
            None => {
                let first = head.sequence + 1;
                let bytes = segment.encode();
                head.segments += 1;
                ensure!(
                    head.segments as usize <= MAX_CHAIN,
                    "Durable WAL chain needs a snapshot."
                );
                let payload = envelope(first, last, head.tail.take(), &bytes)?;
                let packed = if business {
                    InlineWal::pack(&payload)?
                } else {
                    None
                };
                (first, bytes.len(), payload, packed)
            }
        };
        head.wal_bytes = head
            .wal_bytes
            .checked_add(size as u64)
            .context("Durable WAL length overflow.")?;
        let object = if business {
            let (prefix, suffix) = if let Some(suffix) = packed {
                (None, suffix)
            } else {
                let (prefix, suffix) = payload.split_at(payload.len() - SUFFIX_BYTES);
                let (object, upload) = SegmentUpload::new(format!("segments/{last:020}-{}", id()), prefix.to_vec());
                uploads.push(upload);
                (
                    Some(object),
                    STANDARD.encode(zstd::bulk::compress(suffix, 1)?),
                )
            };
            head.inline = Some(InlineWal { suffix, prefix });
            head.format = INLINE_FORMAT;
            Object {
                key,
                sha256: hex::encode(Sha256::digest(&payload)),
            }
        } else {
            head.format = FORMAT;
            let (object, upload) = SegmentUpload::new(key, payload);
            uploads.push(upload);
            object
        };
        head.sequence = last;
        head.tail = Some(SegmentRef {
            first,
            last,
            object,
        });
        Ok(if uploads.is_empty() {
            PlannedHead::Embedded(EmbeddedHead(head))
        } else {
            PlannedHead::Uploads(HeadWithUploads { head, uploads })
        })
    }

    pub(super) async fn upload(&self, planned: PlannedHead) -> Result<Head> {
        let HeadWithUploads { head, uploads } = match planned {
            PlannedHead::Embedded(head) => return Ok(head.into_head()),
            PlannedHead::Uploads(planned) => planned,
        };
        for upload in uploads {
            match upload {
                SegmentUpload::EmbeddedTail(tail, payload) => self.store_inline_segment(&tail, payload).await?,
                SegmentUpload::New(key, payload) => self.put_immutable(&key, payload).await?,
            }
        }
        Ok(head)
    }

    /// Prepare the captured head for inventory without changing the live head.
    pub async fn materialize_for_copy(&self, captured: &mut ConfirmedHead) -> Result<()> {
        ensure!(
            captured.scope == self.scope,
            "Confirmed head belongs to another encryption scope."
        );
        let head = &mut captured.head;
        if let Some(inline) = &head.inline {
            let tail = head.tail.as_ref().context("Missing inline WAL tail.")?;
            if let Some((_, payload, _)) =
                self.cached_envelope(&tail.object.key, SEGMENT_OBJECT_BYTES)?
            {
                ensure!(
                    hex::encode(Sha256::digest(&payload)) == tail.object.sha256,
                    "Cached WAL checksum differs."
                );
                head.open_tail(tail, &payload)?;
            } else {
                let (_, _, payload) = self.open_inline(head, inline, tail).await?;
                self.store_inline_segment(tail, payload).await?;
            }
            head.inline = None;
            head.format = FORMAT;
        }
        Ok(())
    }

    /// Moves the WAL tail of a closed database from its head to the bucket.
    /// The confirmed history, owner and epoch stay the same.
    pub async fn seal_tail(&self) -> Result<()> {
        ensure!(
            self.saved.is_none() && self.copy_objects.is_none(),
            "Only a live repository can seal a WAL tail."
        );
        let Some(VersionedHead { head, etag }) = self.read_head().await? else {
            return Ok(());
        };
        if head.inline.is_none() {
            return Ok(());
        }
        if head.until_ms > now_ms()? {
            return Err(LeaseHeld.into());
        }
        let mut sealed = ConfirmedHead { scope: self.scope.clone(), head };
        self.materialize_for_copy(&mut sealed).await?;
        sealed.head.revision = id();
        if let Err(failure) = self.put_head(&sealed.head, Some(&etag)).await {
            let observed = self.read_head().await?;
            ensure!(
                observed.is_some_and(|observed| observed.head == sealed.head),
                "Could not confirm the sealed head: {failure:#}"
            );
        }
        Ok(())
    }

    async fn store_inline_segment(&self, tail: &SegmentRef, payload: Vec<u8>) -> Result<()> {
        ensure!(self.saved.is_none(), "Cannot write to a saved history.");
        let object = &tail.object;
        let request = self.prepare_conditional_put(&object.key, payload, None)?;
        if let Err(upload) = request.send().boxed().await {
            // The local copy cache cannot confirm that S3 still has the reserved key.
            let (_, stored, _) = self
                .fetch_envelope(&object.key, SEGMENT_OBJECT_BYTES, None)
                .await?
                .with_context(|| format!("Could not confirm immutable WAL segment: {upload}"))?;
            ensure!(
                hex::encode(Sha256::digest(&stored)) == object.sha256,
                "Stored WAL segment checksum differs."
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_limits_and_digest_apply_before_replay() -> Result<()> {
        let mut bytes = vec![0; MAX_PAYLOAD];
        let mut tail = SegmentRef {
            first: 1,
            last: 1,
            object: Object {
                key: format!("segments/{:020}-{}", 1, id()),
                sha256: hex::encode(Sha256::digest(&bytes)),
            },
        };
        let suffix = InlineWal::pack(&bytes)?.unwrap();
        let inline = InlineWal {
            suffix,
            prefix: None,
        };
        assert_eq!(inline.suffix(&tail)?, bytes);
        let mut invalid = tail.clone();
        invalid.object.key = format!("segments/{:020}-{}", 2, id());
        assert!(inline.suffix(&invalid).is_err());
        invalid.object.key = "segments/../head".to_owned();
        assert!(inline.suffix(&invalid).is_err());
        bytes.push(0);
        assert!(InlineWal::pack(&bytes)?.is_none());
        tail.object.sha256 = hex::encode(Sha256::digest(&bytes));
        assert!(inline.suffix(&tail).is_err());
        let oversized = InlineWal {
            suffix: STANDARD.encode(zstd::bulk::compress(&bytes, 1)?),
            prefix: None,
        };
        assert!(oversized.suffix(&tail).is_err());
        let compressed = InlineWal {
            suffix: STANDARD.encode(vec![0; MAX_COMPRESSED + 1]),
            prefix: None,
        };
        assert!(compressed.suffix(&tail).is_err());
        Ok(())
    }
}
