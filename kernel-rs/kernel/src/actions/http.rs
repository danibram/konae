use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::{ActionFailure, ActionReply, invoke::Invocation};
use crate::app_accounts::{IdentityFailure, authenticate_session};

use crate::{AppState, deployment_for, error, http, refusal_error};

pub async fn invoke_action(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Response {
    let reply = invoke_action_for_runtime(state, name, headers.clone(), input, None).await;
    let mut response = match reply.result {
        Ok(value) => Json(json!({"result": value})).into_response(),
        Err(failure) => action_failure_response(failure),
    };
    crate::functions::trace::attach_request_response(&headers, &mut response);
    response
}

pub(crate) fn action_failure_response(failure: ActionFailure) -> Response {
    let (status, message) = match failure {
        ActionFailure::Missing(message) => (StatusCode::NOT_FOUND, message),
        ActionFailure::Invalid(message) => (StatusCode::BAD_REQUEST, message),
        ActionFailure::Forbidden(message) => (StatusCode::FORBIDDEN, message),
        ActionFailure::Unauthorized(message) => (StatusCode::UNAUTHORIZED, message),
        ActionFailure::Conflict(message) => (StatusCode::CONFLICT, message),
        ActionFailure::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
        ActionFailure::Internal(message) => (StatusCode::INTERNAL_SERVER_ERROR, message),
        ActionFailure::Refused(refused) => return refusal_error(&refused),
        ActionFailure::Busy(wait) => return http::rate_limited(wait),
        ActionFailure::CallQueueFull(message) => {
            return error(StatusCode::TOO_MANY_REQUESTS, message);
        }
    };
    error(status, &message)
}

pub(crate) async fn invoke_action_for_runtime(
    state: AppState,
    name: String,
    headers: HeaderMap,
    input: Value,
    deferred_app: Option<&str>,
) -> ActionReply {
    run_action(state, name, headers, input, None, deferred_app).await
}

pub(crate) enum RuntimeActionActor {
    Sdk(Option<crate::auth::AuthUser>),
    AppMcp(crate::auth::AuthUser),
}

pub(crate) async fn invoke_action_pinned(
    state: AppState,
    deployment: crate::Deployment,
    actor: RuntimeActionActor,
    name: String,
    headers: HeaderMap,
    input: Value,
    deferred_app: Option<&str>,
) -> ActionReply {
    run_action(
        state,
        name,
        headers,
        input,
        Some((deployment, actor)),
        deferred_app,
    )
    .await
}

async fn run_action(
    state: AppState,
    name: String,
    headers: HeaderMap,
    input: Value,
    pinned: Option<(crate::Deployment, RuntimeActionActor)>,
    deferred_app: Option<&str>,
) -> ActionReply {
    let (deployment, actor) = match pinned {
        Some((deployment, actor)) => (deployment, Some(actor)),
        None => match deployment_for(&state, &headers).await {
            Some(deployment) => (deployment, None),
            None => {
                return ActionReply {
                    result: Err(ActionFailure::Missing("Deployment not found.".into())),
                    database_read: false,
                };
            }
        },
    };
    let invocation = Invocation {
        state: &state,
        deployment: &deployment,
        app_mcp: matches!(&actor, Some(RuntimeActionActor::AppMcp(_))),
        deferred: deferred_app == Some(deployment.id.as_str()),
        batch: crate::server::ACTION_REQUEST.try_with(Clone::clone).ok(),
        traceparent: state.otlp.as_ref().and_then(|_| {
            let name = crate::functions::trace::TRACEPARENT;
            (headers.get_all(name).iter().count() == 1)
                .then(|| headers.get(name).and_then(|value| value.to_str().ok()))
                .flatten()
        }),
    };
    invocation
        .run(name, input, async {
            match actor {
                Some(RuntimeActionActor::Sdk(actor)) => Ok(actor),
                Some(RuntimeActionActor::AppMcp(actor)) => Ok(Some(actor)),
                None => authenticate_session(&state, &deployment, &headers)
                    .await
                    .map_err(|failure| match failure {
                        IdentityFailure::Busy(wait) => ActionFailure::Busy(wait),
                        IdentityFailure::Storage(message) => ActionFailure::Internal(message),
                    }),
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_actions_keep_the_retry_delay_in_http_and_mcp() {
        let wait = std::time::Duration::from_millis(100);
        let response = action_failure_response(ActionFailure::Busy(wait));
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[axum::http::header::RETRY_AFTER], "1");
        let error = ActionFailure::Busy(wait).into_tool_error();
        assert_eq!(error.downcast_ref::<crate::limits::Busy>().unwrap().0.as_secs(), 1);
    }
}
