use super::index::WritableFileIndex;
use super::*;

#[cfg(any(test, feature = "testing"))]
pub async fn upload_file(State(state): State<AppState>, headers: HeaderMap, request: Request) -> Response {
    let deployment = match files_deployment(&state, &headers).await {
        Ok(v) => v,
        Err(response) => return response,
    };
    if let Err(response) = signed_in_file_actor(&state, &deployment, &headers).await {
        return response;
    }
    let limits = state.files.limits;
    let base64_bytes = (limits.max_file_bytes / 3).saturating_mul(4);
    let body_limit = base64_bytes.saturating_add(64 * 1024).min(usize::MAX as u64) as usize;
    let bytes = match axum::body::to_bytes(request.into_body(), body_limit).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!("File upload exceeds the {} limit.", limits.max_file()),
            );
        }
    };
    let input: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => {
            return error(StatusCode::BAD_REQUEST, "File upload must be JSON with name, type, and dataUrl.");
        }
    };
    let data = match input.get("dataUrl").and_then(Value::as_str).map(decode_base64).transpose() {
        Ok(Some(value)) => value,
        _ => {
            return error(StatusCode::BAD_REQUEST, "File upload dataUrl must contain base64 data.");
        }
    };
    if input.get("folder").is_some_and(|value| !value.is_string()) {
        return error(StatusCode::BAD_REQUEST, INVALID_FOLDER);
    }
    let scratch = state.data_root.join("transfers");
    let source = scratch.join(format!(".upload-{}", Uuid::new_v4()));
    let written = async {
        tokio::fs::create_dir_all(&scratch).await?;
        tokio::fs::write(&source, &data).await
    }
    .await;
    if let Err(e) = written {
        let _ = tokio::fs::remove_file(&source).await;
        return error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    let upload = Upload {
        name: input.get("name").and_then(Value::as_str),
        content_type: input.get("type").and_then(Value::as_str),
        visibility: input.get("visibility").and_then(Value::as_str),
        folder: input.get("folder").and_then(Value::as_str),
    };
    let response = upload_from_path(&state, &headers, upload, &source).await;
    let _ = tokio::fs::remove_file(&source).await;
    response
}

pub struct Upload<'a> {
    pub name: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub visibility: Option<&'a str>,
    pub folder: Option<&'a str>,
}

enum StoredVisibility {
    Private,
    Public,
}

pub(super) struct PreparedUpload<'a> {
    name: String,
    content_type: &'a str,
    visibility: StoredVisibility,
    folder: Option<&'a str>,
}

impl<'a> Upload<'a> {
    pub(super) fn prepare(self, deployment: &Deployment) -> Result<PreparedUpload<'a>, &'static str> {
        let visibility = match (app_user_files(deployment), self.visibility) {
            (true, None | Some("app-users")) | (false, None | Some("private")) => StoredVisibility::Private,
            (true, Some("private" | "public")) => return Err(super::FIXED_VISIBILITY),
            (false, Some("public")) => StoredVisibility::Public,
            (_, Some(_)) => return Err(super::change::BAD_VISIBILITY),
        };
        let name = self
            .name
            .unwrap_or("file")
            .replace(['/', '\\'], "-")
            .chars()
            .filter(|character| !character.is_control())
            .take(180)
            .collect();
        let content_type = self
            .content_type
            .filter(|value| {
                value.len() < 128
                    && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$&^_.+-/".contains(&byte))
            })
            .unwrap_or("application/octet-stream");
        let folder = self.folder.filter(|value| !value.is_empty());
        if folder.is_some_and(|value| !valid_folder(value)) {
            return Err(INVALID_FOLDER);
        }
        Ok(PreparedUpload { name, content_type, visibility, folder })
    }
}

impl PreparedUpload<'_> {
    pub(super) fn metadata(self, id: &str, owner_id: &str, size: u64, sha256: &str) -> Value {
        let visibility = match self.visibility {
            StoredVisibility::Private => "private",
            StoredVisibility::Public => "public",
        };
        let mut metadata = json!({
            "id": id, "name": self.name, "type": self.content_type, "size": size,
            "sha256": sha256, "visibility": visibility, "ownerId": owner_id, "createdAt": now_ms(),
        });
        if let Some(folder) = self.folder {
            metadata["folder"] = json!(folder);
        }
        metadata
    }
}

async fn publish_upload(
    state: &AppState,
    deployment: &Deployment,
    owner_id: &str,
    size: u64,
    metadata: Value,
    staged: Option<&Path>,
) -> Result<Value, Response> {
    let index = WritableFileIndex::open(state, deployment).await?;
    index.check_room(size).await?;
    publish_index_entry(index, deployment, owner_id, metadata, staged).await
}

pub(super) async fn publish_index_entry(
    mut index: WritableFileIndex<'_>,
    deployment: &Deployment,
    owner_id: &str,
    metadata: Value,
    staged: Option<&Path>,
) -> Result<Value, Response> {
    let view = file_view(deployment, &metadata, Some(owner_id));
    let id = metadata["id"].as_str().expect("Upload has a file ID").to_owned();
    index.files.insert(0, metadata);
    index.publish_upload(staged.map(|path| (id.as_str(), path))).await?;
    Ok(view)
}

pub async fn upload_body(
    state: &AppState,
    deployment: &Deployment,
    actor: &AuthUser,
    upload: Upload<'_>,
    body: axum::body::Body,
    expected: (&str, u64, &str),
) -> Result<Value, Response> {
    let (id, size, sha256) = expected;
    if let Err(refused) = modules::require_on(&deployment.modules, "files") {
        return Err(refusal_error(&refused));
    }
    if size == 0 || size > state.files.limits.max_file_bytes {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, &state.files.limits.file_size_refused()));
    }
    let upload = upload.prepare(deployment).map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    let directory = crate::layout::files(&state.data_root, &deployment.id);
    {
        let index = WritableFileIndex::open(state, deployment).await?;
        if let Some(stored) = index.files.iter().find(|file| file["id"] == id) {
            if stored["ownerId"] != actor.user_id || stored["sha256"] != sha256 || stored["size"] != size {
                return Err(error(StatusCode::CONFLICT, "This upload already names a different file."));
            }
            index.sync().await?;
            return Ok(file_view(deployment, stored, Some(&actor.user_id)));
        }
        index.check_room(size).await?;
    }
    use crate::file_store::{UploadStream, UploadStreamError};
    let stream = UploadStream { body, size, sha256 };
    let staged = async {
        if state.app_recovery.protects(&deployment.id) && state.files.store.kind() == "s3" {
            let file = crate::file_store::stage_upload(&directory, id, stream).await?;
            state.files.store.put(&deployment.id, id, file.path()).await.map_err(UploadStreamError::Store)?;
            Ok(Some(file))
        } else {
            state.files.store.put_stream(&deployment.id, id, &directory, stream).await?;
            Ok(None)
        }
    }
    .await
    .map_err(|failure| match failure {
        UploadStreamError::Receive(failure) => error(StatusCode::BAD_REQUEST, &failure.to_string()),
        UploadStreamError::Flush(failure) => error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string()),
        UploadStreamError::Store(failure) => {
            error(StatusCode::INTERNAL_SERVER_ERROR, &format!("The file could not be stored: {failure:#}"))
        }
    })?;
    let metadata = upload.metadata(id, &actor.user_id, size, sha256);
    publish_upload(state, deployment, &actor.user_id, size, metadata, staged.as_ref().map(|file| file.path())).await
}

pub async fn upload_from_path(state: &AppState, headers: &HeaderMap, upload: Upload<'_>, source: &Path) -> Response {
    upload_staged_file(state, headers, upload, source).await.into_response()
}

async fn upload_staged_file(
    state: &AppState,
    headers: &HeaderMap,
    upload: Upload<'_>,
    source: &Path,
) -> Result<Json<Value>, Response> {
    let deployment = files_deployment(state, headers).await?;
    let actor = signed_in_file_actor(state, &deployment, headers).await?;
    let upload = upload.prepare(&deployment).map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    let size = tokio::fs::metadata(source)
        .await
        .map_err(|failure| error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string()))?
        .len();
    if size == 0 || size > state.files.limits.max_file_bytes {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, &state.files.limits.file_size_refused()));
    }
    WritableFileIndex::open(state, &deployment).await?.check_room(size).await?;
    let path = source.to_owned();
    let sha256 = match tokio::task::spawn_blocking(move || copies::checksum_file(&path)).await {
        Ok(Ok((length, digest))) if length == size => digest,
        Ok(Ok(_)) => return Err(error(StatusCode::INTERNAL_SERVER_ERROR, "The upload changed size before storage.")),
        Ok(Err(e)) => return Err(error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())),
        Err(e) => return Err(error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())),
    };
    let id = Uuid::new_v4().to_string();
    state
        .files
        .store
        .put(&deployment.id, &id, source)
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, &format!("The file could not be stored: {e:#}")))?;
    let metadata = upload.metadata(&id, &actor.user_id, size, &sha256);
    let view = publish_upload(state, &deployment, &actor.user_id, size, metadata, Some(source)).await?;
    Ok(Json(json!({"result": view})))
}
