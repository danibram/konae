use std::{io, ops::Range};

use anyhow::{Context, Result, ensure};
use aws_sdk_s3::{operation::get_object::builders::GetObjectFluentBuilder, primitives::ByteStream};
use axum::body::Bytes;
use futures_util::{FutureExt, stream};
use tokio::io::AsyncRead;
use tokio_util::io::StreamReader;

pub(super) fn http_range(bytes: &Range<u64>) -> String {
    format!("bytes={}-{}", bytes.start, bytes.end - 1)
}

pub(super) struct ObjectRead {
    pub(super) file: String,
    pub(super) request: GetObjectFluentBuilder,
    pub(super) etag: Option<String>,
    pub(super) body: ByteStream,
    pub(super) unread: Range<u64>,
}

impl ObjectRead {
    pub(super) fn into_reader(self) -> impl AsyncRead + Send + 'static {
        StreamReader::new(stream::try_unfold(self, |mut object| async move {
            Ok::<_, io::Error>(object.next_bytes().await?.map(|bytes| (bytes, object)))
        }))
    }

    async fn next_bytes(&mut self) -> io::Result<Option<Bytes>> {
        let cut = match self.body.next().await {
            Some(Ok(bytes)) => return Ok(Some(self.advance(bytes))),
            None if self.unread.is_empty() => return Ok(None),
            Some(Err(failure)) => anyhow::Error::new(failure),
            None => anyhow::anyhow!("S3 ended the object early"),
        };
        if self.unread.is_empty() {
            eprintln!("konae: S3 failed after the last byte of file {}: {cut:#}", self.file);
            return Err(io::Error::other("S3 failed after the last byte of the file"));
        }
        let bytes = self.resume().await.map_err(|failure| {
            eprintln!("konae: could not resume file {} after {cut:#}: {failure:#}", self.file);
            io::Error::other("S3 cut the file and did not send the rest")
        })?;
        Ok(Some(self.advance(bytes)))
    }

    async fn resume(&mut self) -> Result<Bytes> {
        let etag = self.etag.as_deref().context("The object has no ETag to resume with")?;
        let object = self
            .request
            .clone()
            .range(http_range(&self.unread))
            .if_match(etag)
            .send()
            .boxed()
            .await
            .context("S3 did not resume the object")?;
        ensure!(object.e_tag() == Some(etag), "S3 resumed a different object");
        let length = object.content_length().and_then(|length| u64::try_from(length).ok());
        ensure!(length == Some(self.unread.end - self.unread.start), "S3 resumed the object at a different byte");
        self.body = object.body;
        self.body
            .next()
            .await
            .context("S3 resumed the object without bytes")?
            .context("S3 cut the resumed object before its first byte")
    }

    fn advance(&mut self, bytes: Bytes) -> Bytes {
        self.unread.start += bytes.len() as u64;
        bytes
    }
}
