use std::{collections::BTreeMap, fmt, io::Cursor, path::PathBuf};

use anyhow::{Result, ensure};
use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    file_store::{Blob, FileLimits},
    files::OpenFile,
};

const MAX_METADATA: u64 = 512 * 1024;
pub(crate) const MAX_EVENT_BYTES: u64 = 16 * 1024 * 1024 + MAX_METADATA + 4;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EmailMetadata {
    message_id: Option<String>,
    subject: String,
    headers: BTreeMap<String, Vec<String>>,
    text: Option<String>,
    html: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Attachment {
    name: String,
    content_type: String,
    size: u64,
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    version: u8,
    from: String,
    to: String,
    #[serde(flatten)]
    metadata: EmailMetadata,
    attachments: Vec<Attachment>,
}

pub(super) struct Envelope<'a> {
    pub from: &'a str,
    pub to: &'a str,
}

#[derive(Debug)]
pub(super) struct EventTooLarge;

impl fmt::Display for EventTooLarge {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("The stored email exceeds the file size limit.")
    }
}

impl std::error::Error for EventTooLarge {}

pub(in crate::file_intake) fn event_byte_limit(limits: &FileLimits) -> u64 {
    limits.max_file_bytes.min(MAX_EVENT_BYTES)
}

pub(super) struct PackedHeader(Vec<u8>);

impl PackedHeader {
    pub(super) fn prepare(
        envelope: &Envelope<'_>,
        metadata: EmailMetadata,
        attachments: &[super::Attachment],
        limits: &FileLimits,
    ) -> Result<Self> {
        let manifest = Manifest {
            version: 1,
            from: envelope.from.to_owned(),
            to: envelope.to.to_owned(),
            metadata,
            attachments: attachments
                .iter()
                .map(|attachment| Attachment {
                    name: attachment.name.clone(),
                    content_type: attachment.content_type.clone(),
                    size: attachment.size,
                })
                .collect(),
        };
        let json = serde_json::to_vec(&manifest)?;
        let size = attachments
            .iter()
            .try_fold(4 + json.len() as u64, |total, attachment| {
                total.checked_add(attachment.size)
            });
        if json.len() as u64 > MAX_METADATA
            || size.is_none_or(|size| size > event_byte_limit(limits))
        {
            return Err(EventTooLarge.into());
        }
        Ok(Self(json))
    }

    pub(super) async fn write(
        &self,
        stage: &super::Stage,
        attachments: &[super::Attachment],
    ) -> Result<PathBuf> {
        let path = stage.0.join("email-event");
        let mut output = tokio::fs::File::create(&path).await?;
        output.write_u32(self.0.len() as u32).await?;
        output.write_all(&self.0).await?;
        for (offset, attachment) in attachments.iter().enumerate() {
            let path = stage.0.join(format!("1.{}", offset + 1));
            let mut file = tokio::fs::File::open(path).await?.take(attachment.size + 1);
            ensure!(
                tokio::io::copy(&mut file, &mut output).await? == attachment.size,
                "Email attachment size changed."
            );
        }
        output.flush().await?;
        Ok(path)
    }
}

pub(crate) struct EmailIndex {
    manifest: Manifest,
    version: String,
    payload: Bytes,
}

impl EmailIndex {
    pub(crate) async fn read_verified(
        blob: Blob,
        version: &str,
        expected_digest: [u8; 32],
    ) -> Result<Self> {
        let size = blob.length;
        ensure!(
            (4..=MAX_EVENT_BYTES).contains(&size),
            "Invalid email event size."
        );
        let mut bytes = Vec::with_capacity(size as usize);
        blob.reader.take(size + 1).read_to_end(&mut bytes).await?;
        ensure!(
            bytes.len() as u64 == size && Sha256::digest(&bytes)[..] == expected_digest,
            "The email event differs from the accepted bytes."
        );
        let length = u32::from_be_bytes(bytes[..4].try_into()?) as usize;
        let start = 4 + length;
        ensure!(
            length > 0 && length as u64 <= MAX_METADATA && start <= bytes.len(),
            "Invalid email event metadata size."
        );
        let manifest: Manifest = serde_json::from_slice(&bytes[4..start])?;
        ensure!(manifest.version == 1, "Unsupported email event version.");
        let end = manifest
            .attachments
            .iter()
            .try_fold(start as u64, |position, attachment| {
                position.checked_add(attachment.size)
            });
        ensure!(
            end == Some(size),
            "Email attachment lengths differ from the accepted event size."
        );
        Ok(Self {
            manifest,
            version: version.to_owned(),
            payload: Bytes::from(bytes).slice(start..),
        })
    }

    pub(crate) fn json(&self, received_at: u64) -> Vec<u8> {
        let attachments = self
            .manifest
            .attachments
            .iter()
            .enumerate()
            .map(|(index, attachment)| {
                serde_json::json!({
                    "id": self.id(index), "name": attachment.name,
                    "contentType": attachment.content_type, "size": attachment.size,
                })
            })
            .collect::<Vec<_>>();
        let mut email =
            serde_json::to_value(&self.manifest.metadata).expect("email metadata serializes");
        email["id"] = serde_json::json!(self.version);
        email["from"] = serde_json::json!(self.manifest.from);
        email["to"] = serde_json::json!([self.manifest.to]);
        email["receivedAt"] = serde_json::json!(received_at);
        email["attachments"] = serde_json::json!(attachments);
        email["authentication"] =
            serde_json::json!({"spf": "unverified", "dkim": "unverified", "dmarc": "unverified"});
        serde_json::to_vec(&serde_json::json!({"type": "email", "email": email}))
            .expect("email event serializes")
    }

    pub(crate) fn open(&self, id: &str, maximum: u64) -> Result<Option<OpenFile>, String> {
        let mut offset = 0;
        for (index, attachment) in self.manifest.attachments.iter().enumerate() {
            let end = offset + attachment.size as usize;
            if id == self.id(index) {
                if attachment.size > maximum {
                    return Err("function.files-limit".into());
                }
                let blob = Blob {
                    length: attachment.size,
                    reader: Box::pin(Cursor::new(self.payload.slice(offset..end))),
                };
                return Ok(Some(OpenFile::from_blob(
                    id.to_owned(),
                    attachment.name.clone(),
                    attachment.content_type.clone(),
                    None,
                    blob,
                )));
            }
            offset = end;
        }
        Ok(None)
    }

    fn id(&self, index: usize) -> String {
        format!("{}:{}", self.version, index + 1)
    }
}
