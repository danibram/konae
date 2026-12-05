use super::*;
use crate::file_store::Blob;
use sha2::Digest;
use std::{io::Cursor, ops::Range};
use tokio::io::AsyncReadExt;

pub async fn serve_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let Some(deployment) = deployment_for(&state, &headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    let files = match FileReads::open(&state, &deployment) {
        Ok(files) => files,
        Err(refused) => return refusal_error(&refused),
    };
    let actor = match authenticate_deployment(&state, &deployment, &headers).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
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
        let Some(file) = self
            .resolve(FileReader::from_actor_id(actor_id), id)
            .await?
        else {
            return Ok(None);
        };
        let size = file.metadata["size"].as_u64().ok_or_else(|| {
            FileReadError::Unavailable("File size is missing from its published index.".into())
        })?;
        if size > maximum {
            return Err(FileReadError::Limit);
        }
        let blob = file.open_blob(None).await?;
        if blob.length != size {
            return Err(FileReadError::Unavailable(
                "File size differs from its published index.".into(),
            ));
        }
        Ok(Some(OpenFile::from_blob(
            file.id().to_owned(),
            file.metadata["name"].as_str().unwrap_or(id).to_owned(),
            file.content_type().to_owned(),
            file.metadata["folder"].as_str().map(str::to_owned),
            blob,
        )))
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
        let index = super::index::lock_published_index(self.state, &self.deployment.id)
            .await
            .map_err(|failure| FileReadError::Unavailable(failure.to_string()))?;
        let Some(metadata) = find_file_metadata(self.state, &self.deployment.id, id)
            .await
            .map_err(|failure| {
                eprintln!(
                    "konae: could not read the file index for {}: {failure:#}",
                    self.deployment.id
                );
                FileReadError::Index
            })?
        else {
            return Ok(None);
        };
        if !reader
            .readable(self.state, self.deployment, &metadata)
            .await
        {
            return Ok(None);
        }
        Ok(Some(AuthorizedFile {
            state: self.state,
            deployment: &self.deployment.id,
            metadata,
            _index: index,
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
            Self::Index | Self::BlobMissing | Self::Store => file_not_found(),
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
    _index: Option<NamedLockGuard>,
}

impl AuthorizedFile<'_> {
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

    async fn verify_recovery(&self) -> Result<(), FileReadError> {
        self.state
            .app_recovery
            .verify_available(self.deployment)
            .await
            .map_err(|failure| FileReadError::Unavailable(failure.to_string()))
    }

    async fn open_blob(&self, range: Option<Range<u64>>) -> Result<Blob, FileReadError> {
        let protected = self.state.app_recovery.protects(self.deployment);
        if protected {
            self.verify_recovery().await?;
        }
        let id = self.id();
        let blob = self
            .state
            .files
            .store
            .get(
                self.deployment,
                id,
                if protected { None } else { range.clone() },
            )
            .await
            .map_err(|failure| {
                eprintln!("konae: could not read file {id}: {failure:#}");
                FileReadError::Store
            })?
            .ok_or(FileReadError::BlobMissing)?;
        if !protected {
            return Ok(blob);
        }
        let size = self.size();
        let expected_size = usize::try_from(size).ok();
        let Some(expected_size) = expected_size
            .filter(|_| size <= self.state.files.limits.max_file_bytes && blob.length == size)
        else {
            return Err(FileReadError::Unavailable(
                "Protected file size differs from its published index.".into(),
            ));
        };
        let mut bytes = vec![0; expected_size];
        let mut reader = blob.reader;
        let complete = async {
            reader.read_exact(&mut bytes).await?;
            Ok::<_, std::io::Error>(reader.read(&mut [0]).await? == 0)
        }
        .await
        .map_err(|failure| {
            FileReadError::Unavailable(format!("Protected file could not be read: {failure}"))
        })?;
        if !complete
            || self.metadata["sha256"]
                .as_str()
                .is_some_and(|expected| hex::encode(sha2::Sha256::digest(&bytes)) != expected)
        {
            return Err(FileReadError::Unavailable(
                "Protected file bytes differ from their published digest.".into(),
            ));
        }
        self.verify_recovery().await?;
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
}

fn file_not_found() -> Response {
    error(StatusCode::NOT_FOUND, "File not found.")
}

pub fn requested_range(headers: &HeaderMap, size: u64) -> Result<Option<std::ops::Range<u64>>, ()> {
    let Some(value) = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
    else {
        return Ok(None);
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

async fn file_response(file: AuthorizedFile<'_>, headers: &HeaderMap) -> Response {
    let id = file.id();
    let size = file.size();

    let Ok(etag) = HeaderValue::from_str(&format!("\"{id}-{size}\"")) else {
        return file_not_found();
    };
    if if_none_match(headers, &etag) {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        response.headers_mut().insert(header::ETAG, etag);
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(FILE_CACHE_CONTROL),
        );
        return response;
    }
    let range = match requested_range(headers, size) {
        Ok(range) => range,
        Err(()) => {
            let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{size}")) {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
            return response;
        }
    };
    let blob = match file.open_blob(range.clone()).await {
        Ok(blob) => blob,
        Err(failure) => return failure.into_response(),
    };
    let content_type = file.content_type();
    let inline = [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/avif",
    ]
    .contains(&content_type);
    let length = blob.length;
    let body = Body::from_stream(tokio_util::io::ReaderStream::with_capacity(
        blob.reader,
        64 * 1024,
    ));
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(range) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        if let Ok(value) = HeaderValue::from_str(&format!(
            "bytes {}-{}/{size}",
            range.start,
            range.end.saturating_sub(1)
        )) {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
    }
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(files::served_type(content_type))
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static(if inline { "inline" } else { "attachment" }),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    headers.insert(header::ETAG, etag);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(FILE_CACHE_CONTROL),
    );
    response
}

pub const FILE_CACHE_CONTROL: &str = "private, no-cache";

fn if_none_match(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    let Some(value) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Ok(etag) = etag.to_str() else {
        return false;
    };
    value
        .split(',')
        .map(str::trim)
        .any(|tag| tag == "*" || tag.trim_start_matches("W/") == etag)
}

pub fn served_type(stored: &str) -> &str {
    let essence = stored
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let scriptable = [
        "javascript",
        "ecmascript",
        "jscript",
        "livescript",
        "html",
        "xml",
        "svg",
    ]
    .iter()
    .any(|word| essence.contains(word));
    if scriptable || essence.is_empty() {
        "application/octet-stream"
    } else {
        stored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(bytes: &'static [u8], size: u64) -> OpenFile {
        OpenFile {
            id: "file".into(),
            name: "test.txt".into(),
            content_type: "text/plain".into(),
            folder: None,
            size,
            blob: Blob {
                length: size,
                reader: Box::pin(Cursor::new(bytes)),
            },
            remaining: size,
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
