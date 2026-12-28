use axum::body::{Body, Bytes};
use futures_util::{Stream, StreamExt};
use sha2::Digest;
use std::{io, pin::Pin, task::{Context, Poll, ready}};
use tokio::{io::{AsyncRead, ReadBuf}, sync::mpsc, task::JoinSet};

const SIZE_DIFFERS: &str = "The stored file size differs from its published index.";
const DIGEST_DIFFERS: &str = "The stored file differs from its published digest.";

pub(super) struct VerifiedReader {
    source: Pin<Box<dyn AsyncRead + Send>>,
    id: String,
    expected: Option<String>,
    digest: sha2::Sha256,
    progress: Progress,
}

#[derive(Clone, Copy)]
enum Progress {
    Body { left: u64 },
    LastByte,
    End { last: Option<u8> },
    Verified,
    Refused(&'static str),
}

impl Progress {
    fn before_last_byte(left: u64) -> Self {
        if left == 0 { Self::LastByte } else { Self::Body { left } }
    }
}

impl VerifiedReader {
    pub(super) fn new(id: String, source: Pin<Box<dyn AsyncRead + Send>>, size: u64, expected: Option<String>) -> Self {
        let progress = size.checked_sub(1).map_or(Progress::End { last: None }, Progress::before_last_byte);
        Self { source, id, expected, digest: sha2::Sha256::new(), progress }
    }

    fn poll_source(&mut self, context: &mut Context<'_>, bytes: &mut [u8]) -> Poll<io::Result<usize>> {
        let mut part = ReadBuf::new(bytes);
        if let Err(failure) = ready!(self.source.as_mut().poll_read(context, &mut part)) {
            eprintln!("konae: could not finish reading file {}: {failure}", self.id);
            self.progress = Progress::Refused("The stored file could not be read.");
            return Poll::Ready(Err(failure));
        }
        Poll::Ready(Ok(part.filled().len()))
    }

    fn refuse(&mut self, reason: &'static str) -> Poll<io::Result<()>> {
        eprintln!("konae: stopped reading file {}: {reason}", self.id);
        self.progress = Progress::Refused(reason);
        Poll::Ready(Err(io::Error::other(reason)))
    }
}

impl AsyncRead for VerifiedReader {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if output.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let mut byte = [0];
        loop {
            match this.progress {
                Progress::Body { left } => {
                    let length = left.min(output.remaining() as u64) as usize;
                    let read = ready!(this.poll_source(context, output.initialize_unfilled_to(length)))?;
                    if read == 0 {
                        return this.refuse(SIZE_DIFFERS);
                    }
                    this.digest.update(&*output.initialize_unfilled_to(read));
                    output.advance(read);
                    this.progress = Progress::before_last_byte(left - read as u64);
                    return Poll::Ready(Ok(()));
                }
                Progress::LastByte => {
                    if ready!(this.poll_source(context, &mut byte))? == 0 {
                        return this.refuse(SIZE_DIFFERS);
                    }
                    this.digest.update(byte);
                    this.progress = Progress::End { last: Some(byte[0]) };
                }
                Progress::End { last } => {
                    if ready!(this.poll_source(context, &mut byte))? != 0 {
                        return this.refuse(SIZE_DIFFERS);
                    }
                    let digest = hex::encode(this.digest.finalize_reset());
                    if this.expected.as_ref().is_some_and(|expected| *expected != digest) {
                        return this.refuse(DIGEST_DIFFERS);
                    }
                    this.progress = Progress::Verified;
                    output.put_slice(last.as_slice());
                }
                Progress::Verified => return Poll::Ready(Ok(())),
                Progress::Refused(reason) => return Poll::Ready(Err(io::Error::other(reason))),
            }
        }
    }
}

struct Download {
    chunks: mpsc::UnboundedReceiver<io::Result<Bytes>>,
    _producer: JoinSet<()>,
}

impl Download {
    fn start(mut stored: impl Stream<Item = io::Result<Bytes>> + Send + Unpin + 'static) -> Self {
        let (sender, chunks) = mpsc::unbounded_channel();
        let mut producer = JoinSet::new();
        producer.spawn(async move {
            while let Some(chunk) = stored.next().await {
                let failed = chunk.is_err();
                if sender.send(chunk).is_err() || failed {
                    return;
                }
            }
        });
        Self { chunks, _producer: producer }
    }
}

impl Stream for Download {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.chunks.poll_recv(context)
    }
}

pub(super) fn body_that_reads_ahead(stored: impl Stream<Item = io::Result<Bytes>> + Send + Unpin + 'static) -> Body {
    Body::from_stream(futures_util::stream::once(async move { Download::start(stored) }).flatten())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::{io::AsyncReadExt, sync::oneshot, time::timeout};

    struct PendingFirst {
        bytes: &'static [u8],
        ready: bool,
    }

    impl AsyncRead for PendingFirst {
        fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            self.ready = !self.ready;
            if self.ready {
                context.waker().wake_by_ref();
                return Poll::Pending;
            }
            let read = self.bytes.len().min(output.remaining()).min(2);
            let (now, later) = self.bytes.split_at(read);
            output.put_slice(now);
            self.bytes = later;
            Poll::Ready(Ok(()))
        }
    }

    fn reader(stored: &'static [u8], size: u64, published: &[u8]) -> VerifiedReader {
        let source = Box::pin(PendingFirst { bytes: stored, ready: false });
        VerifiedReader::new("photo".into(), source, size, Some(hex::encode(sha2::Sha256::digest(published))))
    }

    #[tokio::test]
    async fn a_verified_reader_ends_only_a_file_that_matches() {
        for stored in [&b""[..], b"p", b"ph", b"photo"] {
            let mut bytes = Vec::new();
            reader(stored, stored.len() as u64, stored).read_to_end(&mut bytes).await.unwrap();
            assert_eq!(bytes, stored);
        }
        for (stored, size, published, sent) in [
            (&b"phot0"[..], 5, &b"photo"[..], 4),
            (b"photo and more", 5, b"photo", 4),
            (b"pho", 5, b"photo", 3),
            (b"xy", 1, b"x", 0),
            (b"x", 1, b"y", 0),
            (b"", 1, b"", 0),
            (b"", 0, b"photo", 0),
            (b"photo", 0, b"", 0),
        ] {
            let mut refused = reader(stored, size, published);
            let mut bytes = Vec::new();
            assert!(refused.read_to_end(&mut bytes).await.is_err());
            assert_eq!(bytes, stored[..sent]);
            for _ in 0..3 {
                assert!(refused.read(&mut [0; 8]).await.is_err(), "a refused file continued");
            }
        }
    }

    #[tokio::test]
    async fn a_download_reads_the_store_to_its_end_before_the_client_asks_for_more() {
        let (drained, store) = oneshot::channel();
        let chunks = futures_util::stream::iter((0..200).map(|_| Ok(Bytes::from_static(&[7; 1024]))));
        let end = futures_util::stream::once(async move {
            drained.send(()).unwrap();
            Ok(Bytes::from_static(b"end"))
        });
        let mut body = body_that_reads_ahead(Box::pin(chunks.chain(end))).into_data_stream();
        let first = body.next().await.unwrap().unwrap().len();
        timeout(Duration::from_secs(5), store).await.unwrap().unwrap();
        let rest = body.fold(0, async |total, chunk| total + chunk.unwrap().len()).await;
        assert_eq!(first + rest, 200 * 1024 + 3);
    }

    #[tokio::test]
    async fn a_client_that_leaves_releases_a_store_that_stopped_answering() {
        let (held, released) = oneshot::channel::<()>();
        let stalled = futures_util::stream::iter([Ok(Bytes::from_static(b"start"))])
            .chain(futures_util::stream::once(async move {
                let _held = held;
                std::future::pending().await
            }));
        let mut body = body_that_reads_ahead(Box::pin(stalled)).into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), "start");
        drop(body);
        assert!(timeout(Duration::from_secs(5), released).await.unwrap().is_err());
    }

    #[tokio::test]
    async fn a_body_that_nobody_reads_never_asks_the_store_for_bytes() {
        let (asked, mut store) = oneshot::channel();
        let body = body_that_reads_ahead(Box::pin(futures_util::stream::once(async move {
            asked.send(()).unwrap();
            Ok(Bytes::from_static(b"photo"))
        })));
        tokio::task::yield_now().await;
        assert!(store.try_recv().is_err());
        drop(body);
    }

    #[tokio::test]
    async fn a_failed_read_ends_the_body_with_an_error() {
        let chunks = [Ok(Bytes::from_static(b"start")), Err(io::Error::other("lost")), Ok(Bytes::from_static(b"more"))];
        let mut body = body_that_reads_ahead(futures_util::stream::iter(chunks)).into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), "start");
        assert!(body.next().await.unwrap().is_err());
    }
}
