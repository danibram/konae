use std::sync::Arc;

use axum::{
    body::{Body, Bytes},
    extract::Request,
};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::{AppState, Deployment, Operation, file_intake::EmailIndex};

use super::http::{ResponseCode, Trigger, invoke};

#[derive(Clone)]
pub(crate) struct IntakeEvent {
    pub job_id: String,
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
    OpenEmail {
        index: Arc<EmailIndex>,
        metadata: Bytes,
        digest: [u8; 32],
    },
}

impl IntakeEvent {
    pub(super) async fn open_blob(
        &self,
        state: &AppState,
        deployment: &Deployment,
    ) -> anyhow::Result<crate::file_store::Blob> {
        let blob = state
            .files
            .store
            .get(&deployment.id, &self.version_id, None)
            .await?
            .ok_or_else(|| anyhow::anyhow!("The accepted Intake version has no blob."))?;
        anyhow::ensure!(
            blob.length == self.size,
            "The Intake blob size differs from the accepted version."
        );
        Ok(blob)
    }

    pub(super) fn content_type(&self) -> &'static str {
        let extension = self
            .path
            .rsplit_once('.')
            .map(|(_, extension)| extension)
            .unwrap_or_default();
        match extension.to_ascii_lowercase().as_str() {
            "pdf" => "application/pdf",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "tif" | "tiff" => "image/tiff",
            "webp" => "image/webp",
            _ => "application/octet-stream",
        }
    }

    pub(super) fn request_body_summary(&self) -> Option<(usize, [u8; 32])> {
        match &self.body {
            IntakeBody::File => self.stored_blob_summary(),
            IntakeBody::Email => None,
            IntakeBody::OpenEmail {
                metadata, digest, ..
            } => Some((metadata.len(), *digest)),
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
    Blocked(String),
    Uncertain(Option<u16>, String),
    Failed(Option<u16>, String),
}

pub(crate) async fn run_intake(
    state: &AppState,
    app: &str,
    operation: Operation,
    event: &IntakeEvent,
) -> IntakeResult {
    let Some(deployment) = crate::deployment_by_id(state, app).await
        .filter(|deployment| deployment.artifact_version == event.release_id) else {
        return IntakeResult::Blocked(format!(
            "The accepted release {} is no longer active.",
            event.release_id
        ));
    };
    let mut event = event.clone();
    if matches!(event.body, IntakeBody::Email) {
        let index = tokio::time::timeout(state.functions.deadline, async {
            let (_, digest) = event.stored_blob_summary().ok_or_else(|| {
                anyhow::anyhow!("The accepted email event has an invalid digest.")
            })?;
            let blob = event.open_blob(state, &deployment).await?;
            EmailIndex::read_verified(blob, &event.version_id, digest).await
        })
        .await;
        event.body = match index {
            Ok(Ok(index)) => {
                let metadata = Bytes::from(index.json(event.accepted_at));
                let digest = Sha256::digest(&metadata).into();
                IntakeBody::OpenEmail {
                    index: Arc::new(index),
                    metadata,
                    digest,
                }
            }
            Ok(Err(failure)) => return IntakeResult::Failed(None, failure.to_string()),
            Err(_) => {
                return IntakeResult::Failed(
                    None,
                    "Could not read the email event before the deadline.".into(),
                );
            }
        };
    }
    let request = match intake_request(state, &deployment, &event).await {
        Ok(request) => request,
        Err(error) => return IntakeResult::Failed(None, error.to_string()),
    };
    let mut request = request;
    request.extensions_mut().insert(operation);
    let Ok(response) = invoke(
        state,
        &deployment,
        event.function.clone(),
        request,
        Trigger::Intake(&event),
    )
    .await
    else {
        return IntakeResult::Blocked(
            "The accepted release could not select the Intake Function.".into(),
        );
    };
    let status = response.status();
    let code = response
        .extensions()
        .get::<ResponseCode>()
        .map(|code| code.0.as_str());
    if status.as_u16() < 400 || code == Some(super::invocation::IDEMPOTENCY_REPLAY_CODE) {
        return IntakeResult::Done(status.as_u16());
    }
    let reason = match code {
        Some(code) => format!("The Intake Function returned {status} with code {code}."),
        None => format!("The Intake Function returned {status}."),
    };
    match code {
        Some("intake.release-unavailable" | "function.artifact-changed") => {
            IntakeResult::Blocked(format!(
                "The Kernel could not invoke accepted release {}. {reason}",
                event.release_id
            ))
        }
        Some(
            "mutation_outcome_unknown"
            | "deadline_exceeded"
            | "cancelled"
            | "worker_failed"
            | "function.executor-failed",
        ) => IntakeResult::Uncertain(Some(status.as_u16()), reason),
        _ => IntakeResult::Failed(Some(status.as_u16()), reason),
    }
}

async fn intake_request(
    state: &AppState,
    deployment: &Deployment,
    event: &IntakeEvent,
) -> anyhow::Result<Request> {
    anyhow::ensure!(
        event.stored_blob_summary().is_some()
            && event.size <= super::http::MAX_FUNCTION_BODY_BYTES as u64,
        "The accepted Intake version has invalid request body metadata."
    );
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
        IntakeBody::OpenEmail { metadata, .. } => (
            Body::from(metadata.clone()),
            "application/json",
            metadata.len() as u64,
        ),
        IntakeBody::Email => anyhow::bail!("The email event has not been opened."),
        IntakeBody::File => {
            let blob = tokio::time::timeout(
                state.functions.deadline,
                event.open_blob(state, deployment),
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "The Kernel could not open the accepted Intake blob before the deadline."
                )
            })??;
            let body = Body::from_stream(tokio_util::io::ReaderStream::new(
                blob.reader.take(event.size + 1),
            ));
            (body, event.content_type(), event.size)
        }
    };
    Ok(Request::builder()
        .method("POST")
        .uri(format!("/?{query}"))
        .header("content-type", content_type)
        .header("content-length", size)
        .header("idempotency-key", format!("intake:{}", event.job_id))
        .body(body)?)
}
