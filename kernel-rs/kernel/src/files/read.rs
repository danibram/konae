use super::*;
use sha2::Digest;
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
    files.serve(FileReader::session(actor.as_ref()), &id, &headers).await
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

    pub(crate) async fn serve(&self, reader: FileReader<'_>, id: &str, headers: &HeaderMap) -> Response {
        if let Err(response) = reader.admit(self.deployment) {
            return response;
        }
        let not_found = || error(StatusCode::NOT_FOUND, "File not found.");
        if matches!(reader, FileReader::ApiKey(_)) && !valid_file_id(id) {
            return not_found();
        }
        let _index = match super::index::lock_published_index(self.state, &self.deployment.id).await {
            Ok(guard) => guard,
            Err(response) => return response,
        };
        let Some(metadata) = find_file_metadata(self.state, &self.deployment.id, id).await else {
            return not_found();
        };
        if !reader.can_read(self.deployment, &metadata) {
            return not_found();
        }
        file_response(self.state, &self.deployment.id, &metadata, headers).await
    }
}

pub fn requested_range(headers: &HeaderMap, size: u64) -> Result<Option<std::ops::Range<u64>>, ()> {
    let Some(value) = headers.get(header::RANGE).and_then(|value| value.to_str().ok()) else {
        return Ok(None);
    };
    let Some(spec) = value.trim().strip_prefix("bytes=") else { return Ok(None) };
    if spec.contains(',') {
        return Ok(None);
    }
    let Some((first, last)) = spec.split_once('-') else { return Ok(None) };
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

async fn file_response(state: &AppState, deployment: &str, metadata: &Value, headers: &HeaderMap) -> Response {
    let not_found = || error(StatusCode::NOT_FOUND, "File not found.");
    let Some(id) = metadata["id"].as_str() else { return not_found() };
    let size = metadata["size"].as_u64().unwrap_or(0);

    let Ok(etag) = HeaderValue::from_str(&format!("\"{id}-{size}\"")) else { return not_found() };
    if if_none_match(headers, &etag) {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        response.headers_mut().insert(header::ETAG, etag);
        response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(FILE_CACHE_CONTROL));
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
    let protected = state.app_recovery.protects(deployment);
    if protected
        && let Err(failure) = state.app_recovery.verify_available(deployment).await
    {
        return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
    }
    let blob = match state.files.store.get(deployment, id, if protected { None } else { range.clone() }).await {
        Ok(Some(blob)) => blob,
        Ok(None) => return not_found(),
        Err(e) => {
            eprintln!("konae: could not read file {id}: {e:#}");
            return not_found();
        }
    };
    let content_type = metadata["type"]
        .as_str()
        .unwrap_or("application/octet-stream");
    let inline = [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/avif",
    ]
    .contains(&content_type);
    let (body, length) = if protected {
        let expected_size = usize::try_from(size).unwrap_or(usize::MAX);
        if size > state.files.limits.max_file_bytes || blob.length != size {
            return error(StatusCode::SERVICE_UNAVAILABLE, "Protected file size differs from its published index.");
        }
        let mut bytes = Vec::with_capacity(expected_size);
        let mut reader = blob.reader;
        if let Err(failure) = reader.read_to_end(&mut bytes).await {
            return error(StatusCode::SERVICE_UNAVAILABLE, &format!("Protected file could not be read: {failure}"));
        }
        if bytes.len() as u64 != size
            || metadata["sha256"].as_str().is_some_and(|expected| hex::encode(sha2::Sha256::digest(&bytes)) != expected)
        {
            return error(StatusCode::SERVICE_UNAVAILABLE, "Protected file bytes differ from their published digest.");
        }
        if let Err(failure) = state.app_recovery.verify_available(deployment).await {
            return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
        }
        let bytes = if let Some(range) = &range {
            let start = usize::try_from(range.start).unwrap_or(usize::MAX);
            let end = usize::try_from(range.end).unwrap_or(usize::MAX);
            if end > bytes.len() || start > end {
                return error(StatusCode::SERVICE_UNAVAILABLE, "Protected file range differs from its published index.");
            }
            bytes[start..end].to_vec()
        } else {
            bytes
        };
        let length = bytes.len() as u64;
        (Body::from(bytes), length)
    } else {
        let length = blob.length;
        (Body::from_stream(tokio_util::io::ReaderStream::with_capacity(blob.reader, 64 * 1024)), length)
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(range) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        if let Ok(value) = HeaderValue::from_str(&format!("bytes {}-{}/{size}", range.start, range.end.saturating_sub(1))) {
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
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(FILE_CACHE_CONTROL));
    response
}

pub const FILE_CACHE_CONTROL: &str = "private, no-cache";

fn if_none_match(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    let Some(value) = headers.get(header::IF_NONE_MATCH).and_then(|value| value.to_str().ok()) else { return false };
    let Ok(etag) = etag.to_str() else { return false };
    value.split(',').map(str::trim).any(|tag| tag == "*" || tag.trim_start_matches("W/") == etag)
}

pub fn served_type(stored: &str) -> &str {
    let essence = stored.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let scriptable = ["javascript", "ecmascript", "jscript", "livescript", "html", "xml", "svg"]
        .iter()
        .any(|word| essence.contains(word));
    if scriptable || essence.is_empty() { "application/octet-stream" } else { stored }
}
