use std::{collections::HashMap, time::Duration};

use anyhow::Result;
use axum::{
    Json, Router,
    body::Body,
    extract::{Extension, Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::StreamExt;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{sync::Semaphore, time::timeout};

use super::{
    config,
    event::{Envelope, EventTooLarge},
    message::{StagedMessage, deployment_for_source},
};
use crate::{
    AppState, Deployment, error,
    file_intake::accept::{AcceptOutcome, IntakeSource},
    limits::RateLimiter,
    server::Operation,
};

const ADMISSION_PERIOD: Duration = Duration::from_secs(60);
const BODY_TIMEOUT: Duration = Duration::from_secs(10);

struct Endpoint {
    app_id: String,
    source_id: String,
    token_hash: [u8; 32],
    address: Option<String>,
    max_message_bytes: usize,
    rate: RateLimiter,
    active: Semaphore,
}

pub(crate) struct Webhooks {
    endpoints: HashMap<String, Endpoint>,
    rate: RateLimiter,
    active: Semaphore,
}

impl Default for Webhooks {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl Webhooks {
    pub(super) fn new(webhooks: Vec<config::Webhook>) -> Self {
        let endpoints = webhooks
            .into_iter()
            .map(|webhook| {
                (
                    webhook.id,
                    Endpoint {
                        app_id: webhook.app_id,
                        source_id: webhook.source_id,
                        address: webhook.address,
                        token_hash: Sha256::digest(webhook.token.as_bytes()).into(),
                        max_message_bytes: webhook.max_message_bytes,
                        rate: RateLimiter::new(webhook.messages_per_minute, ADMISSION_PERIOD, 1),
                        active: Semaphore::new(1),
                    },
                )
            })
            .collect();
        Self {
            endpoints,
            rate: RateLimiter::new(30, ADMISSION_PERIOD, 1),
            active: Semaphore::new(2),
        }
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/_konae/email/inbound/{id}", post(receive))
}

async fn receive(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Extension(operation): Extension<Operation>,
    request: Request,
) -> Response {
    let webhooks = &state.email_webhooks;
    if webhooks.endpoints.is_empty() {
        return error(StatusCode::NOT_FOUND, "Email webhooks are disabled.");
    }
    let endpoint = webhooks.endpoints.get(&id);
    let mut credentials = request.headers().get_all(header::AUTHORIZATION).iter();
    let token = credentials
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| config::valid_token(value) && credentials.next().is_none());
    let Some(endpoint) = endpoint.zip(token).and_then(|(endpoint, token)| {
        let supplied: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        bool::from(endpoint.token_hash.ct_eq(&supplied)).then_some(endpoint)
    }) else {
        return error(
            StatusCode::UNAUTHORIZED,
            "Invalid email webhook credentials.",
        );
    };

    let media_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if !media_type.is_some_and(|value| value.eq_ignore_ascii_case("message/rfc822"))
        || request.headers().contains_key(header::CONTENT_ENCODING)
    {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Send the raw email as message/rfc822.",
        );
    }
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|length| length > endpoint.max_message_bytes)
    {
        return message_too_large();
    }

    let (Ok(_endpoint_slot), Ok(_installation_slot)) =
        (endpoint.active.try_acquire(), webhooks.active.try_acquire())
    else {
        return busy(Duration::from_secs(2));
    };
    if let Err(wait) = endpoint
        .rate
        .check("")
        .and_then(|()| webhooks.rate.check(""))
    {
        return busy(wait);
    }

    let Ok((deployment, is_email)) =
        deployment_for_source(&state, &endpoint.app_id, &endpoint.source_id).await
    else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The email webhook's File Intake source is unavailable.",
        );
    };

    let envelope = if is_email {
        let Some(address) = endpoint.address.as_deref() else {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "The email event webhook has no configured recipient address.",
            );
        };
        let from = request
            .headers()
            .get("x-konae-mail-from")
            .and_then(|value| value.to_str().ok());
        let to = request
            .headers()
            .get("x-konae-mail-to")
            .and_then(|value| value.to_str().ok());
        let Some((from, to)) = from
            .zip(to)
            .filter(|(from, to)| from.len() <= 254 && config::valid_address(to))
        else {
            return error(
                StatusCode::BAD_REQUEST,
                "An email event requires X-Konae-Mail-From and X-Konae-Mail-To.",
            );
        };
        if !address.eq_ignore_ascii_case(to) {
            return error(
                StatusCode::FORBIDDEN,
                "The recipient differs from the email webhook address.",
            );
        }
        Some((from.to_owned(), address.to_owned()))
    } else {
        None
    };

    let raw = match timeout(
        BODY_TIMEOUT,
        read_message(request.into_body(), endpoint.max_message_bytes),
    )
    .await
    {
        Ok(Ok(raw)) if !raw.is_empty() => raw,
        Ok(Ok(_)) => return error(StatusCode::BAD_REQUEST, "The email message is empty."),
        Ok(Err(response)) => return response,
        Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "The email upload timed out."),
    };

    if let Some((from, to)) = envelope {
        let result = async {
            let Some(message) =
                StagedMessage::parse(&state, &raw, endpoint.max_message_bytes, true).await?
            else {
                return Ok::<_, anyhow::Error>(None);
            };
            let envelope = Envelope {
                from: &from,
                to: &to,
            };
            message
                .prepare_email(&envelope, &state.files.limits)?
                .accept(&state, &deployment, &endpoint.source_id, Some(&operation))
                .await
                .map(Some)
        }
        .await;
        return response_for(&id, result, |event| json!({"event": event}));
    }
    let result = deliver(&state, &deployment, endpoint, &operation, &raw).await;
    response_for(
        &id,
        result,
        |attachments| json!({"attachments": attachments}),
    )
}

fn response_for<T>(
    id: &str,
    result: Result<Option<T>>,
    serialize: impl FnOnce(T) -> serde_json::Value,
) -> Response {
    match result {
        Ok(Some(value)) => Json(serialize(value)).into_response(),
        Ok(None) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid MIME or an attachment exceeds the email limits.",
        ),
        Err(failure) if failure.is::<EventTooLarge>() => error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The stored email exceeds the file size limit.",
        ),
        Err(failure) => {
            eprintln!("Email webhook {id} could not confirm delivery: {failure:#}");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Could not confirm all email attachments. Retry the same message.",
            )
        }
    }
}

async fn read_message(body: Body, limit: usize) -> Result<Vec<u8>, Response> {
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|_| error(StatusCode::BAD_REQUEST, "Could not read the email message."))?;
        if chunk.len() > limit - bytes.len() {
            return Err(message_too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn message_too_large() -> Response {
    error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "The email exceeds maxMessageBytes.",
    )
}

fn busy(wait: Duration) -> Response {
    let mut response = error(
        StatusCode::TOO_MANY_REQUESTS,
        "The email webhook is at capacity. Retry later.",
    );
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(seconds.max(1)));
    response
}

async fn deliver(
    state: &AppState,
    deployment: &Deployment,
    endpoint: &Endpoint,
    operation: &Operation,
    raw: &[u8],
) -> Result<Option<Vec<AcceptOutcome>>> {
    let Some(message) = StagedMessage::parse(state, raw, endpoint.max_message_bytes, false).await?
    else {
        return Ok(None);
    };
    message
        .accept_attachments(
            state,
            deployment,
            IntakeSource::DeclaredDuringRequest(&endpoint.source_id, operation),
        )
        .await
        .map(Some)
}

#[cfg(test)]
mod tests;
