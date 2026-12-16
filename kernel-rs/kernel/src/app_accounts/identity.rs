use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;

use crate::auth::{AuthError, AuthService, AuthUser};
use crate::{AppLock, AppState, Deployment, accounts, auth, error, http, layout, path};

pub(super) async fn writable_identity_deployment(
    state: &AppState, headers: &HeaderMap, not_found: &str, operation: &str,
) -> Result<Deployment, Response> {
    let deployment = crate::deployment_for(state, headers).await
        .ok_or_else(|| error(StatusCode::NOT_FOUND, not_found))?;
    state.app_recovery.allow_store_change(&deployment.id, operation)
        .map_err(|failure| error(StatusCode::CONFLICT, &failure.to_string()))?;
    Ok(deployment)
}

pub(super) async fn write_identity<T: Send + 'static>(
    state: &AppState,
    deployment: &str,
    work: impl FnOnce(AuthService) -> Result<T, AuthError> + Send + 'static,
) -> Result<T, AuthError> {
    let guard = AppLock::Identity.acquire(state, deployment, true).await;
    let root = state.data_root.clone();
    let deployment = deployment.to_owned();
    let verification = state.accounts.verification;
    crate::blocking(move || {
        let _guard = guard;
        work(accounts::open_app_store(&root, &deployment, verification)?)
    }).await
}

pub(super) fn session_token(state: &AppState, deployment: &Deployment, headers: &HeaderMap) -> Option<String> {
    let token = crate::runtime::bearer(headers)
        .map(str::to_owned)
        .or_else(|| cookie_value(headers, &app_cookie_name(state, &deployment.id, headers)))
        .filter(|token| !token.is_empty() && token.len() <= 128)?;
    if super::policy::passkeys_only(deployment) || token.starts_with("pk_") {
        let address = super::passkeys::selected_origin(state, deployment, headers)?;
        return Some(super::passkeys::session_key(&address, &token));
    }
    Some(token)
}

pub fn open_auth(
    state: &AppState,
    deployment: &Deployment,
) -> std::result::Result<AuthService, AuthError> {
    accounts::app_store(state, deployment)
}

pub async fn authenticate_deployment(
    state: &AppState,
    deployment: &Deployment,
    headers: &HeaderMap,
) -> std::result::Result<Option<AuthUser>, Response> {
    authenticate_session(state, deployment, headers).await.map_err(IdentityFailure::response)
}

pub(crate) enum IdentityFailure {
    Busy(std::time::Duration),
    Storage(String),
}

impl IdentityFailure {
    fn response(self) -> Response {
        match self {
            Self::Busy(wait) => http::rate_limited(wait),
            Self::Storage(message) => error(StatusCode::INTERNAL_SERVER_ERROR, &message),
        }
    }
}

pub(crate) async fn authenticate_session(
    state: &AppState,
    deployment: &Deployment,
    headers: &HeaderMap,
) -> Result<Option<AuthUser>, IdentityFailure> {
    let Some(token) = session_token(state, deployment, headers) else {
        return Ok(None);
    };
    let path = layout::identity(&state.data_root, &deployment.id);
    let scope = auth::deployment_scope(&deployment.id);
    let verification = state.accounts.verification;
    read_identity(state, &deployment.id, move || auth::runtime_session(&path, &scope, verification, &token))
        .await?
        .map_err(|e| IdentityFailure::Storage(e.to_string()))
}

pub(crate) async fn runtime_identity<T: Send + 'static>(
    state: &AppState,
    deployment: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::result::Result<T, Response> {
    read_identity(state, deployment, work).await.map_err(IdentityFailure::response)
}

async fn read_identity<T: Send + 'static>(
    state: &AppState,
    deployment: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, IdentityFailure> {
    let guard = AppLock::Identity.acquire(state, deployment, false).await;
    let permit = state.guards.statement_permit(deployment).await.map_err(IdentityFailure::Busy)?;
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let _permit = permit;
        work()
    })
    .await
    .map_err(|e| IdentityFailure::Storage(e.to_string()))
}

pub fn app_cookie_name(state: &AppState, deployment_id: &str, headers: &HeaderMap) -> String {
    let https = state.public_origin.starts_with("https://");
    if path::on_path_host(state, headers) {
        return format!("{}konae_app_session_{deployment_id}", if https { "__Secure-" } else { "" });
    }
    if https { "__Host-konae_app_session" } else { "konae_app_session" }.to_owned()
}

pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix(&format!("{name}=")).map(str::to_owned))
}
