use std::sync::Arc;

use axum::{
    body::{Body, Bytes},
    extract::Request,
};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::{AppState, Deployment, Operation, file_intake::EmailIndex, file_store::Blob};

use super::http::{ResponseCode, Trigger, invoke};

#[derive(Clone)]
pub(crate) struct IntakeEvent {
    pub job_id: String,
    pub consumer_id: String,
    pub function: String,
    pub release_id: String,
    pub version_id: String,
    pub source_id: String,
    pub source_version: u64,
    pub path: String,
    pub sha256: String,
    pub size: u64,
    pub accepted_at: u64,
    pub body: IntakeBody,
}

#[derive(Clone)]
pub(crate) enum IntakeBody {
    File,
    Email,
    OpenEmail { index: Arc<EmailIndex>, metadata: Bytes, digest: [u8; 32] },
}

impl IntakeEvent {
    pub(super) async fn open_blob(&self, state: &AppState, deployment: &Deployment) -> anyhow::Result<Blob> {
        let blob = state
            .files
            .store
            .get(&deployment.id, &self.version_id, None)
            .await?
            .ok_or_else(|| anyhow::anyhow!("The accepted Intake version has no blob."))?;
        anyhow::ensure!(blob.length == self.size, "The Intake blob size differs from the accepted version.");
        Ok(blob)
    }

    pub(super) fn content_type(&self) -> &'static str {
        Self::path_content_type(&self.path)
    }

    fn path_content_type(path: &str) -> &'static str {
        let extension = path.rsplit_once('.').map(|(_, extension)| extension).unwrap_or_default();
        match extension.to_ascii_lowercase().as_str() {
            "pdf" => "application/pdf",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "tif" | "tiff" => "image/tiff",
            "webp" => "image/webp",
            ext => konae_processing::ocr::document_content_type(ext).unwrap_or("application/octet-stream"),
        }
    }

    pub(super) fn request_body_summary(&self) -> Option<(usize, [u8; 32])> {
        match &self.body {
            IntakeBody::File => self.stored_blob_summary(),
            IntakeBody::Email => None,
            IntakeBody::OpenEmail { metadata, digest, .. } => Some((metadata.len(), *digest)),
        }
    }

    pub(super) fn email_index(&self) -> Option<&EmailIndex> {
        match &self.body {
            IntakeBody::OpenEmail { index, .. } => Some(index),
            _ => None,
        }
    }

    pub(super) fn stored_blob_summary(&self) -> Option<(usize, [u8; 32])> {
        let mut digest = [0; 32];
        hex::decode_to_slice(&self.sha256, &mut digest).ok()?;
        Some((usize::try_from(self.size).ok()?, digest))
    }
}

pub(crate) enum IntakeResult {
    Done(u16),
    Computed(Bytes),
    Blocked(String),
    Uncertain(Option<u16>, String),
    NotStarted(String),
    Failed(Option<u16>, String),
}

pub(crate) async fn run_intake(state: &AppState, app: &str, operation: Operation, event: &IntakeEvent) -> IntakeResult {
    let Some(deployment) =
        crate::deployment_by_id(state, app).await.filter(|deployment| deployment.artifact_version == event.release_id)
    else {
        return IntakeResult::Blocked(format!("The accepted release {} is no longer active.", event.release_id));
    };
    let mut event = event.clone();
    if matches!(event.body, IntakeBody::Email) {
        let Some((_, digest)) = event.stored_blob_summary() else {
            return IntakeResult::Failed(None, "The accepted email event has an invalid digest.".into());
        };
        let blob = match open_accepted_blob(state, &deployment, &event).await {
            Ok(blob) => blob,
            Err(outcome) => return outcome,
        };
        let index = tokio::time::timeout(
            state.functions.processing.deadline(app, state.functions.deadline),
            EmailIndex::read_verified(blob, &event.version_id, digest),
        )
        .await;
        event.body = match index {
            Ok(Ok(index)) => {
                let metadata = Bytes::from(index.json(event.accepted_at));
                let digest = Sha256::digest(&metadata).into();
                IntakeBody::OpenEmail { index: Arc::new(index), metadata, digest }
            }
            Ok(Err(failure)) => return IntakeResult::Failed(None, failure.to_string()),
            Err(_) => {
                return IntakeResult::NotStarted("Could not read the email event before the deadline.".into());
            }
        };
    }
    let mut request = match intake_request(state, &deployment, &event).await {
        Ok(request) => request,
        Err(outcome) => return outcome,
    };
    request.extensions_mut().insert(operation);
    let Ok(response) = invoke(
        &std::sync::Arc::new(state.clone()),
        &deployment,
        event.function.clone(),
        request,
        Trigger::Intake(&event),
    )
    .await
    else {
        return IntakeResult::Blocked("The accepted release could not select the Intake Function.".into());
    };
    let status = response.status();
    let code = response.extensions().get::<ResponseCode>().map(|code| code.0.as_str());
    if event.source_id.starts_with("files:") && status.is_success() {
        return match axum::body::to_bytes(response.into_body(), 512 * 1024).await {
            Ok(bytes) => IntakeResult::Computed(bytes),
            Err(_) => IntakeResult::Failed(Some(422), "Invalid derivative response.".into()),
        };
    }
    if status.as_u16() < 400 || code == Some(super::invocation::IDEMPOTENCY_REPLAY_CODE) {
        return IntakeResult::Done(status.as_u16());
    }
    let reason = match code {
        Some(code) => format!("The Intake Function returned {status} with code {code}."),
        None => format!("The Intake Function returned {status}."),
    };
    match code {
        Some("intake.release-unavailable" | "function.artifact-changed") => IntakeResult::Blocked(format!(
            "The Kernel could not invoke accepted release {}. {reason}",
            event.release_id
        )),
        Some(
            "mutation_outcome_unknown"
            | "deadline_exceeded"
            | "cancelled"
            | "worker_failed"
            | "function.executor-failed",
        ) => IntakeResult::Uncertain(Some(status.as_u16()), reason),
        Some("queue_full" | "cache_busy") => IntakeResult::NotStarted(reason),
        _ => IntakeResult::Failed(Some(status.as_u16()), reason),
    }
}

async fn open_accepted_blob(
    state: &AppState,
    deployment: &Deployment,
    event: &IntakeEvent,
) -> Result<Blob, IntakeResult> {
    tokio::time::timeout(
        state.functions.processing.deadline(&deployment.id, state.functions.deadline),
        event.open_blob(state, deployment),
    )
    .await
    .map_err(|_| {
        IntakeResult::NotStarted("The Kernel could not open the accepted Intake blob before the deadline.".into())
    })?
    .map_err(|error| IntakeResult::NotStarted(format!("{error:#}")))
}

async fn intake_request(
    state: &AppState,
    deployment: &Deployment,
    event: &IntakeEvent,
) -> Result<Request, IntakeResult> {
    if event.stored_blob_summary().is_none() || event.size > super::http::MAX_FUNCTION_BODY_BYTES as u64 {
        return Err(IntakeResult::Failed(
            None,
            "The accepted Intake version has invalid request body metadata.".into(),
        ));
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("versionId", &event.version_id)
        .append_pair("sourceId", &event.source_id)
        .append_pair("sourceVersion", &event.source_version.to_string())
        .append_pair("path", &event.path)
        .append_pair("sha256", &event.sha256)
        .append_pair("size", &event.size.to_string())
        .append_pair("acceptedAt", &event.accepted_at.to_string())
        .finish();
    let (body, content_type, size) = match &event.body {
        IntakeBody::OpenEmail { metadata, .. } => {
            (Body::from(metadata.clone()), "application/json", metadata.len() as u64)
        }
        IntakeBody::Email => return Err(IntakeResult::Failed(None, "The email event has not been opened.".into())),
        IntakeBody::File => {
            let blob = open_accepted_blob(state, deployment, event).await?;
            let body = Body::from_stream(tokio_util::io::ReaderStream::new(blob.reader.take(event.size + 1)));
            (body, event.content_type(), event.size)
        }
    };
    Request::builder()
        .method("POST")
        .uri(format!("/?{query}"))
        .header("content-type", content_type)
        .header("content-length", size)
        .header("idempotency-key", format!("intake:{}", event.job_id))
        .body(body)
        .map_err(|error| IntakeResult::Failed(None, error.to_string()))
}

#[test]
fn office_intake_uses_the_same_content_type_as_a_files_upload() {
    assert_eq!(IntakeEvent::path_content_type("nas/invoice.CSV"), "text/csv");
    assert_eq!(
        IntakeEvent::path_content_type("nas/invoice.docx"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );
    assert_eq!(IntakeEvent::path_content_type("nas/invoice.bin"), "application/octet-stream");
}
