use super::*;
use super::download::VerifiedReader;
use crate::file_store::{Blob, UntilOpened};
use std::{io::Cursor, ops::Range};
use tokio::io::AsyncReadExt;

const RESPONSE_CHUNK: usize = 64 * 1024;

pub async fn serve_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let Some(deployment) = deployment_for(&state, &headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    let files = match FileReads::open(&state, &deployment) { Ok(v) => v, Err(refused) => return refusal_error(&refused) };
    let actor = match authenticate_deployment(&state, &deployment, &headers).await { Ok(v) => v, Err(response) => return response };
    files
        .serve(FileReader::session(actor.as_ref()), &id, &headers)
        .await
}

pub(crate) struct FileReads<'a> {
    state: &'a AppState,
    deployment: &'a Deployment,
}

impl<'a> FileReads<'a> {
    pub(crate) fn open(
        state: &'a AppState,
        deployment: &'a Deployment,
    ) -> Result<Self, crate::refusal::Refusal> {
        modules::require_on(&deployment.modules, "files")?;
        Ok(Self { state, deployment })
    }

    pub(crate) async fn serve(
        &self,
        reader: FileReader<'_>,
        id: &str,
        headers: &HeaderMap,
    ) -> Response {
        match self.resolve(reader, id).await {
            Ok(Some(file)) => file_response(file, headers).await,
            Ok(None) => file_not_found(),
            Err(failure) => failure.into_response(),
        }
    }

    pub(crate) async fn open_file(
        &self,
        actor_id: Option<&str>,
        id: &str,
        maximum: u64,
    ) -> Result<Option<OpenFile>, FileReadError> {
        let Some(file) = self.resolve(FileReader::from_actor_id(actor_id), id).await? else { return Ok(None);
        };
        let size = file.metadata["size"].as_u64().ok_or_else(|| {
            FileReadError::Unavailable("File size is missing from its published index.".into()) })?;
        if size > maximum {
            return Err(FileReadError::Limit);
        }
        let name = file.metadata["name"].as_str().unwrap_or(id).to_owned();
        let content_type = file.content_type().to_owned();
        let folder = file.metadata["folder"].as_str().map(str::to_owned);
        let blob = file.open(None).await?;
        if blob.length != size {
            return Err(FileReadError::Unavailable("File size differs from its published index.".into()));
        }
        Ok(Some(OpenFile::from_blob(id.to_owned(), name, content_type, folder, blob)))
    }

    async fn resolve(
        &self,
        reader: FileReader<'_>,
        id: &str,
    ) -> Result<Option<AuthorizedFile<'_>>, FileReadError> {
        match reader.admit(self.deployment) {
            Ok(()) => {}
            Err(super::policy::ReadAccess::AuthenticationRequired) => {
                return Err(FileReadError::AuthenticationRequired);
            }
            Err(super::policy::ReadAccess::NotFound) => return Ok(None),
        }
        if matches!(reader, FileReader::ApiKey(_)) && !valid_file_id(id) {
            return Ok(None);
        }
        let index = published_index(self.state, &self.deployment.id).await?;
        let Some(metadata) = find_file_metadata(self.state, &self.deployment.id, id)
            .await
            .map_err(|failure| {
                eprintln!("konae: could not read the file index for {}: {failure:#}", self.deployment.id);
                FileReadError::Index })? else { return Ok(None);
        };
        let readable = reader.readable(self.state, self.deployment, &metadata).await.map_err(|failure| {
            eprintln!("konae: could not read the file permissions for {}: {failure:#}", self.deployment.id);
            FileReadError::Index
        })?;
        if !readable {
            return Ok(None);
        }
        Ok(Some(AuthorizedFile {
            state: self.state,
            deployment: &self.deployment.id,
            metadata,
            _index: UntilOpened::hold(self.state.files.store.as_ref(), index),
        }))
    }
}

#[derive(Debug)]
pub(crate) enum FileReadError {
    AuthenticationRequired,
    Limit,
    Index,
    BlobMissing,
    Store,
    Unavailable(String),
}

impl FileReadError {
    fn into_response(self) -> Response {
        match self {
            Self::AuthenticationRequired => {
                super::policy::ReadAccess::AuthenticationRequired.into_response()
            }
            Self::Limit => error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "File exceeds the read limit.",
            ),
            Self::BlobMissing => file_not_found(),
            Self::Index | Self::Store => error(StatusCode::SERVICE_UNAVAILABLE, "The file could not be read. Try again."),
            Self::Unavailable(message) => error(StatusCode::SERVICE_UNAVAILABLE, &message),
        }
    }
}

pub(crate) struct OpenFile {
    pub id: String,
    pub name: String,
    pub content_type: String,
    pub folder: Option<String>,
    pub size: u64,
    blob: Blob,
    remaining: u64,
}

impl OpenFile {
    pub(crate) fn from_blob(
        id: String,
        name: String,
        content_type: String,
        folder: Option<String>,
        blob: Blob,
    ) -> Self {
        let size = blob.length;
        Self {
            id,
            name,
            content_type,
            folder,
            size,
            blob,
            remaining: size,
        }
    }

    pub(crate) async fn read_chunk(&mut self, maximum: usize) -> std::io::Result<(Vec<u8>, bool)> {
        let length = self.remaining.min(maximum as u64) as usize;
        let mut bytes = vec![0; length];
        self.blob.reader.read_exact(&mut bytes).await?;
        self.remaining -= length as u64;
        let done = self.remaining == 0;
        if done && self.blob.reader.read(&mut [0]).await? != 0 {
            return Err(std::io::Error::other("File exceeds its published size."));
        }
        Ok((bytes, done))
    }
}

struct AuthorizedFile<'a> {
    state: &'a AppState,
    deployment: &'a str,
    metadata: Value,
    _index: UntilOpened<Option<NamedLockGuard>>,
}

impl<'a> AuthorizedFile<'a> {
    fn id(&self) -> &str {
        self.metadata["id"]
            .as_str()
            .expect("The Files index matched this ID")
    }

    fn size(&self) -> u64 {
        self.metadata["size"].as_u64().unwrap_or(0)
    }

    fn content_type(&self) -> &str {
        self.metadata["type"]
            .as_str()
            .unwrap_or("application/octet-stream")
    }

    fn verifies_while_sending(&self, range: Option<&Range<u64>>) -> bool {
        range.is_none() && self.size() > RESPONSE_CHUNK as u64 && self.state.app_recovery.protects(self.deployment)
    }

    async fn open(self, range: Option<Range<u64>>) -> Result<Blob, FileReadError> {
        let (state, deployment) = (self.state, self.deployment);
        if !state.app_recovery.protects(deployment) {
            return self.stored_blob(range).await;
        }
        let mut blob = self.open_verified().await?;
        let mut bytes = Vec::with_capacity(blob.length as usize);
        blob.reader.read_to_end(&mut bytes).await.map_err(|failure| {
            FileReadError::Unavailable(format!("Protected file could not be read: {failure}"))
        })?;
        verify_recovery(state, deployment).await?;
        let mut bytes = axum::body::Bytes::from(bytes);
        if let Some(range) = range {
            let start = usize::try_from(range.start).unwrap_or(usize::MAX);
            let end = usize::try_from(range.end).unwrap_or(usize::MAX);
            if end > bytes.len() || start > end {
                return Err(FileReadError::Unavailable(
                    "Protected file range differs from its published index.".into(),
                ));
            }
            bytes = bytes.slice(start..end);
        }
        Ok(Blob {
            length: bytes.len() as u64,
            reader: Box::pin(Cursor::new(bytes)),
        })
    }

    async fn stored_blob(&self, range: Option<Range<u64>>) -> Result<Blob, FileReadError> {
        let id = self.id();
        let blob = self.state.files.store.get(self.deployment, id, range).await
            .map_err(|failure| {
                eprintln!("konae: could not read file {id}: {failure:#}");
                FileReadError::Store
            })?
            .ok_or(FileReadError::BlobMissing)?;
        if !self.is_still_published().await? {
            let _confirmed = published_index(self.state, self.deployment).await?;
            if !self.is_still_published().await? {
                return Err(FileReadError::BlobMissing);
            }
        }
        Ok(blob)
    }

    async fn is_still_published(&self) -> Result<bool, FileReadError> {
        let published = find_file_metadata(self.state, self.deployment, self.id()).await.map_err(|_| FileReadError::Index)?;
        Ok(published.is_some_and(|now| ["size", "sha256", "createdAt"].iter().all(|field| now[field] == self.metadata[field])))
    }

    async fn open_verified(self) -> Result<Blob, FileReadError> {
        verify_recovery(self.state, self.deployment).await?;
        let expected = match self.metadata["sha256"].as_str() {
            Some(sha256) => Some(sha256.to_owned()),
            None => self.state.app_recovery.confirmed_blob_digest(self.deployment, self.id(), self.size()).await
                .map_err(|failure| FileReadError::Unavailable(failure.to_string()))?,
        };
        let blob = self.stored_blob(None).await?;
        let size = self.size();
        if size > self.state.files.limits.max_file_bytes || blob.length != size {
            return Err(FileReadError::Unavailable(
                "Protected file size differs from its published index.".into(),
            ));
        }
        Ok(Blob {
            length: size,
            reader: Box::pin(VerifiedReader::new(self.id().to_owned(), blob.reader, size, expected)),
        })
    }
}

async fn published_index(state: &AppState, deployment: &str) -> Result<Option<NamedLockGuard>, FileReadError> {
    super::index::lock_published_index(state, deployment).await
        .map_err(|failure| FileReadError::Unavailable(failure.to_string()))
}

async fn verify_recovery(state: &AppState, deployment: &str) -> Result<(), FileReadError> {
    state.app_recovery.verify_available(deployment).await
        .map_err(|failure| FileReadError::Unavailable(failure.to_string()))
}

fn file_not_found() -> Response {
    error(StatusCode::NOT_FOUND, "File not found.")
}

enum Validator {
    Strong(HeaderValue),
    Weak(HeaderValue),
}

impl Validator {
    fn of(file: &AuthorizedFile<'_>) -> Option<Self> {
        let tag = format!("\"{}-{}\"", file.id(), file.size());
        Some(if file.verifies_while_sending(None) {
            Self::Weak(HeaderValue::from_str(&format!("W/{tag}")).ok()?)
        } else {
            Self::Strong(HeaderValue::from_str(&tag).ok()?)
        })
    }

    fn header(&self) -> &HeaderValue {
        match self {
            Self::Strong(tag) | Self::Weak(tag) => tag,
        }
    }

    fn already_held_by(&self, headers: &HeaderMap) -> bool {
        if_none_match(headers, self.header())
    }

    fn accepts_range_of(&self, headers: &HeaderMap) -> bool {
        match headers.get(header::IF_RANGE) {
            None => true,
            Some(held) => matches!(self, Self::Strong(tag) if tag == held),
        }
    }
}

pub fn requested_range(headers: &HeaderMap, size: u64) -> Result<Option<std::ops::Range<u64>>, ()> {
    if size == 0 {
        return Ok(None);
    }
    let Some(value) = crate::server::header_text(headers, header::RANGE) else { return Ok(None);
    };
    let Some(spec) = value.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    if spec.contains(',') {
        return Ok(None);
    }
    let Some((first, last)) = spec.split_once('-') else {
        return Ok(None);
    };
    let (first, last) = (first.trim(), last.trim());
    let range = match (first.parse::<u64>().ok(), last.parse::<u64>().ok()) {
        (Some(start), _) if start >= size => return Err(()),
        (Some(start), Some(end)) if end >= start => start..end.saturating_add(1).min(size),
        (Some(start), None) if last.is_empty() => start..size,
        (None, Some(suffix)) if first.is_empty() && suffix > 0 => size.saturating_sub(suffix)..size,
        _ => return Ok(None),
    };
    Ok(Some(range))
}

fn download_body(blob: Blob) -> Body {
    Body::from_stream(tokio_util::io::ReaderStream::with_capacity(blob.reader, RESPONSE_CHUNK))
}

async fn file_response(file: AuthorizedFile<'_>, headers: &HeaderMap) -> Response {
    let size = file.size();
    let Some(validator) = Validator::of(&file) else {
        return file_not_found();
    };
    if validator.already_held_by(headers) {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        response.headers_mut().insert(header::ETAG, validator.header().clone());
        response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(FILE_CACHE_CONTROL));
        return response;
    }
    let range = if validator.accepts_range_of(headers) { requested_range(headers, size) } else { Ok(None) };
    let range = match range {
        Ok(range) => range,
        Err(()) => {
            let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{size}")) {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
            return response;
        }
    };
    let content_type = file.content_type().to_owned();
    let inline = [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/avif",
    ].contains(&content_type.as_str());
    let opened = if file.verifies_while_sending(range.as_ref()) {
        file.open_verified().await
    } else {
        file.open(range.clone()).await
    };
    let blob = match opened { Ok(v) => v, Err(failure) => return failure.into_response() };
    let length = blob.length;
    let mut response = Response::new(download_body(blob));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(range) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        if let Ok(value) = HeaderValue::from_str(&format!(
            "bytes {}-{}/{size}",
            range.start,
            range.end.saturating_sub(1))) { response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
    }
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(files::served_type(&content_type))
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static(if inline { "inline" } else { "attachment" }),
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; sandbox"));
    headers.insert(header::ETAG, validator.header().clone());
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(FILE_CACHE_CONTROL));
    response
}

pub const FILE_CACHE_CONTROL: &str = "private, no-cache";

fn if_none_match(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    let Some(value) = crate::server::header_text(headers, header::IF_NONE_MATCH) else { return false;
    };
    let Ok(etag) = etag.to_str() else {
        return false;
    };
    let etag = etag.trim_start_matches("W/");
    value
        .split(',')
        .map(str::trim)
        .any(|tag| tag == "*" || tag.trim_start_matches("W/") == etag)
}

pub fn served_type(stored: &str) -> &str {
    let essence = stored.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let scriptable = [
        "javascript",
        "ecmascript",
        "jscript",
        "livescript",
        "html",
        "xml",
        "svg",
    ].iter().any(|word| essence.contains(word));
    if scriptable || essence.is_empty() {
        "application/octet-stream"
    } else {
        stored
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use futures_util::{FutureExt, Stream, StreamExt};
    use std::io;
    use tokio::{sync::oneshot, time::timeout};

    fn stored(length: u64, chunks: impl Stream<Item = io::Result<Bytes>> + Send + 'static) -> Blob {
        Blob { length, reader: Box::pin(tokio_util::io::StreamReader::new(chunks)) }
    }

    #[tokio::test]
    async fn a_download_reads_the_store_only_when_the_client_asks_for_more() {
        let (asked, mut store) = oneshot::channel();
        let first = Bytes::from_static(&[7; RESPONSE_CHUNK]);
        let chunks = futures_util::stream::iter([Ok(first.clone())])
            .chain(futures_util::stream::once(async move {
                asked.send(()).unwrap();
                Ok(Bytes::from_static(b"end"))
            }));
        let mut body = download_body(stored(RESPONSE_CHUNK as u64 + 3, chunks)).into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), first);
        tokio::task::yield_now().await;
        assert_eq!(store.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        assert_eq!(body.next().await.unwrap().unwrap(), "end");
        assert_eq!(store.try_recv(), Ok(()));
        assert!(body.next().await.is_none());
    }

    #[tokio::test]
    async fn a_client_that_leaves_releases_a_store_that_stopped_answering() {
        let (held, released) = oneshot::channel::<()>();
        let stalled = futures_util::stream::iter([Ok(Bytes::from_static(b"start"))])
            .chain(futures_util::stream::once(async move {
                let _held = held;
                std::future::pending().await
            }));
        let mut body = download_body(stored(8, stalled)).into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), "start");
        assert!(body.next().now_or_never().is_none());
        drop(body);
        assert!(timeout(Duration::from_secs(5), released).await.unwrap().is_err());
    }

    #[tokio::test]
    async fn a_body_that_nobody_reads_never_asks_the_store_for_bytes() {
        let (asked, mut store) = oneshot::channel();
        let body = download_body(stored(5, futures_util::stream::once(async move {
            asked.send(()).unwrap();
            Ok(Bytes::from_static(b"photo"))
        })));
        tokio::task::yield_now().await;
        assert_eq!(store.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        drop(body);
    }

    #[tokio::test]
    async fn a_failed_read_ends_the_body_with_an_error() {
        let chunks = [Ok(Bytes::from_static(b"start")), Err(io::Error::other("lost")), Ok(Bytes::from_static(b"more"))];
        let mut body = download_body(stored(9, futures_util::stream::iter(chunks))).into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), "start");
        assert!(body.next().await.unwrap().is_err());
        assert!(body.next().await.is_none());
    }

    fn opened(bytes: &'static [u8], size: u64) -> OpenFile {
        OpenFile {
            id: "file".into(),
            name: "test.txt".into(),
            content_type: "text/plain".into(),
            folder: None,
            size,
            blob: Blob { length: size, reader: Box::pin(Cursor::new(bytes)), },
            remaining: size,
        }
    }

    #[test]
    fn only_a_resumable_file_continues_a_download_that_stopped() {
        let sent = |name, value: &str| HeaderMap::from_iter([(name, HeaderValue::from_str(value).unwrap())]);
        let resumable = Validator::Strong(HeaderValue::from_static("\"a-9\""));
        let whole = Validator::Weak(HeaderValue::from_static("W/\"a-9\""));
        for (validator, held, resumes) in [
            (&resumable, "\"a-9\"", true),
            (&resumable, "W/\"a-9\"", false),
            (&resumable, "\"b-9\"", false),
            (&whole, "\"a-9\"", false),
            (&whole, "W/\"a-9\"", false),
        ] {
            assert_eq!(validator.accepts_range_of(&sent(header::IF_RANGE, held)), resumes, "{held}");
        }
        for validator in [&resumable, &whole] {
            assert!(validator.accepts_range_of(&HeaderMap::new()));
            assert!(validator.already_held_by(&sent(header::IF_NONE_MATCH, "\"b-9\", W/\"a-9\"")));
            assert!(!validator.already_held_by(&sent(header::IF_NONE_MATCH, "\"b-9\"")));
        }
        for range in ["bytes=-1", "bytes=0-", "bytes=0-0"] {
            assert_eq!(requested_range(&sent(header::RANGE, range), 0), Ok(None), "{range}");
        }
    }

    #[tokio::test]
    async fn a_files_reader_returns_bounded_chunks_and_checks_the_final_size() {
        let mut file = opened(b"abc", 3);
        assert_eq!(file.read_chunk(2).await.unwrap(), (b"ab".to_vec(), false));
        assert_eq!(file.read_chunk(2).await.unwrap(), (b"c".to_vec(), true));
        assert_eq!(opened(b"", 0).read_chunk(2).await.unwrap(), (vec![], true));
        assert!(opened(b"a", 2).read_chunk(2).await.is_err());
        assert!(opened(b"ab", 1).read_chunk(2).await.is_err());
    }
}
