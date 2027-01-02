use anyhow::Result;
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use super::identity::{session_token, write_identity};
use crate::auth::AuthError;
use crate::{
    AppState, SIGNUP_REFUSED, accounts, app_cookie_name, auth, authenticate_deployment, database_lock, deployment_for,
    error, modules, same_origin, usage,
};

pub async fn session(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(deployment) = deployment_for(&state, &headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if !modules::is_on(&deployment.modules, "auth") {
        return error(StatusCode::NOT_FOUND, "Authentication is not enabled for this app.");
    }
    match authenticate_deployment(&state, &deployment, &headers).await {
        Ok(Some(user)) => Json(json!({"result": user})).into_response(),
        Ok(None) => {
            Json(json!({"result": {"userId": "anonymous", "name": "Anonymous", "role": "anonymous"}})).into_response()
        }
        Err(response) => response,
    }
}

/// The page a person asked for before signing in.
#[derive(Default, Deserialize)]
pub struct ReturnQuery {
    #[serde(default, rename = "returnTo")]
    return_to: Option<String>,
}

impl ReturnQuery {
    #[cfg(test)]
    pub fn for_test(return_to: &str) -> Self {
        Self { return_to: Some(return_to.into()) }
    }

    pub fn path(&self, state: &AppState, headers: &HeaderMap) -> String {
        // The home shares its origin with every path address, so `/p/` names another app there.
        let home = crate::path::on_path_host(state, headers) && crate::path::prefix(headers).is_none();
        self.page().map(past_sign_in).filter(|page| !home || !page.starts_with("/p/")).unwrap_or_else(|| "/".into())
    }

    /// The app's sign-in page asked for a sign-in itself, so sending the visitor back to it would loop.
    pub fn asked_by_sign_in(&self) -> bool {
        self.page().is_some_and(|page| super::screens::is_sign_in(&page))
    }

    fn page(&self) -> Option<String> {
        self.return_to.as_deref().and_then(app_page)
    }
}

/// The app's sign-in page names the page the person wanted. A signed-in person goes there.
fn past_sign_in(page: String) -> String {
    if !super::screens::is_sign_in(&page) {
        return page;
    }
    let wanted = url::Url::parse("http://app.invalid").and_then(|base| base.join(&page)).ok().and_then(|page| {
        page.query_pairs().find(|(name, _)| name == "returnTo").and_then(|(_, value)| app_page(&value))
    });
    wanted.filter(|page| !super::screens::is_sign_in(page)).unwrap_or_else(|| "/".into())
}

/// Reads a path of this app as a browser would. Another origin and Konae's own routes are not pages of the app.
fn app_page(raw: &str) -> Option<String> {
    if raw.len() > 2048 || !raw.starts_with('/') || raw.contains('\\') || raw.chars().any(char::is_control) {
        return None;
    }
    let base = url::Url::parse("http://app.invalid").ok()?;
    let page = base.join(raw).ok().filter(|page| page.origin() == base.origin())?;
    let path = &page[url::Position::BeforePath..];
    let reserved = path.get(..7).is_some_and(|start| start.eq_ignore_ascii_case("/_konae"));
    (!path.starts_with("//") && !reserved).then(|| path.to_owned())
}

#[derive(Deserialize)]
pub struct AuthInput {
    pub email: String,

    #[serde(default)]
    pub password: String,
}

pub async fn signup(State(state): State<AppState>, headers: HeaderMap, request: Request) -> Response {
    auth_request(&state, &headers, request, true).await
}

pub async fn login(State(state): State<AppState>, headers: HeaderMap, request: Request) -> Response {
    auth_request(&state, &headers, request, false).await
}

pub async fn auth_request(state: &AppState, headers: &HeaderMap, request: Request, signup: bool) -> Response {
    if !same_origin(headers) {
        return error(StatusCode::FORBIDDEN, "Cross-origin auth request rejected.");
    }
    let Some(deployment) = deployment_for(state, headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if !modules::is_on(&deployment.modules, "auth") {
        return error(StatusCode::NOT_FOUND, "Authentication is not enabled for this app.");
    }
    if super::policy::passkeys_only(&deployment) {
        return error(StatusCode::FORBIDDEN, super::policy::PASSKEY_POLICY);
    }
    if signup && let Err(failure) = state.app_recovery.allow_store_change(&deployment.id, "change app accounts") {
        return error(StatusCode::CONFLICT, &failure.to_string());
    }
    let peer = crate::request_peer(&request);
    let input: AuthInput = match accounts::read_account_json(
        request,
        "Authentication request is too large.",
        "Authentication request must include email and password.",
    )
    .await
    {
        Ok(input) => input,
        Err(response) => return response,
    };
    let client = state.guards.client_ip(peer, headers);
    if let Err(wait) = state.guards.auth_attempt(&deployment.id, client, &input.email) {
        return too_many_attempts(wait);
    }
    if signup && state.accounts.verification == auth::Verification::Required {
        return match accounts::signup_app(state, &deployment, &input.email, client).await {
            Ok(()) => {
                let mut response = accounts::signup_link_sent();
                if let Some(cookie) = accounts::signup_hint_cookie(state, &deployment, &input.email) {
                    response.headers_mut().insert(header::SET_COOKIE, cookie);
                }
                response
            }
            Err(error_value) => auth_error(error_value),
        };
    }
    if signup {
        if let Err(error_value) =
            auth::normalize_email(&input.email).and_then(|_| auth::validate_password(&input.password))
        {
            return auth_error(error_value);
        }
        if !deployment.signup_policy.allows(&input.email) {
            return error(StatusCode::FORBIDDEN, SIGNUP_REFUSED);
        }
    }

    let identity = format!("identity:{}", deployment.id);
    let (email, password) = (input.email, input.password);
    let failed_email = email.clone();
    let result = if signup {
        let requested = email.clone();
        match blocking(move || auth::NewAccount::prepare(&email, &password)).await {
            Ok(account) => {
                let _identity_guard = database_lock(state, &identity).await;

                let allowed = state
                    .deployments
                    .read()
                    .await
                    .by_id(&deployment.id)
                    .map(|current| current.signup_policy.allows(&requested));
                match allowed {
                    None => return error(StatusCode::NOT_FOUND, "Deployment not found."),
                    Some(false) => return error(StatusCode::FORBIDDEN, SIGNUP_REFUSED),
                    Some(true) => {}
                }
                let auth = accounts::app_store(state, &deployment);
                blocking(move || auth?.create_account(account)).await
            }
            Err(error_value) => Err(error_value),
        }
    } else {
        password_session(state, &deployment, email, password).await
    };
    if !signup && matches!(result, Err(AuthError::InvalidCredentials)) {
        state.guards.auth_failed(&deployment.id, client, &failed_email);
        if accounts::signup_hint_applies(state, &deployment, headers, &failed_email) {
            return error(StatusCode::UNAUTHORIZED, accounts::signup_hint(state));
        }
    }
    match result {
        Ok(session) => {
            let operation = if signup { usage::Operation::Signup } else { usage::Operation::Login };
            usage::count(&state.data_root, &deployment.id, operation);
            let cookie_name = app_cookie_name(state, &deployment.id, headers);
            accounts::app_session_response(&cookie_name, session)
        }

        Err(AuthError::AccountPending) => {
            let invited = accounts::invitation_pending(state, &deployment, &failed_email).await;
            error(StatusCode::FORBIDDEN, &accounts::pending_message(state, invited))
        }
        Err(error_value) => auth_error(error_value),
    }
}

async fn password_session(
    state: &AppState,
    deployment: &crate::Deployment,
    email: String,
    password: String,
) -> Result<auth::AuthSession, AuthError> {
    let lookup_password = password.clone();
    let stored = write_identity(state, &deployment.id, move |auth| auth.find_login(&email, &lookup_password)).await?;
    let verified = blocking(move || auth::check_password(&password, stored)).await?;
    write_identity(state, &deployment.id, move |auth| auth.start_password_session(verified)).await
}

pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AuthError> + Send + 'static,
) -> Result<T, AuthError> {
    tokio::task::spawn_blocking(work).await.unwrap_or(Err(AuthError::PasswordHash))
}

pub fn too_many_attempts(wait: std::time::Duration) -> Response {
    let mut response = error(StatusCode::TOO_MANY_REQUESTS, "Too many sign-in attempts. Try again later.");
    response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait.as_secs().max(1)));
    response
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "Cross-origin auth request rejected.");
    }
    let Some(deployment) = deployment_for(&state, &headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    let token = session_token(&state, &deployment, &headers);
    let revoked = write_identity(&state, &deployment.id, move |auth| auth.logout(token.as_deref())).await;
    if let Err(error_value) = revoked {
        return error(StatusCode::INTERNAL_SERVER_ERROR, &error_value.to_string());
    }
    let mut response = Json(json!({"result": {"ok": true}})).into_response();
    response.headers_mut().insert(header::SET_COOKIE, cleared_app_cookie(&state, &deployment.id, &headers));
    response
}

pub fn cleared_app_cookie(state: &AppState, deployment_id: &str, headers: &HeaderMap) -> HeaderValue {
    let name = app_cookie_name(state, deployment_id, headers);
    http_only_cookie(&name, "", 0, CookieSameSite::Lax).unwrap()
}

pub enum CookieSameSite {
    Lax,
    Strict,
}

pub fn http_only_cookie(
    name: &str,
    value: &str,
    max_age: i64,
    same_site: CookieSameSite,
) -> Result<HeaderValue, header::InvalidHeaderValue> {
    let same_site = match same_site {
        CookieSameSite::Lax => "Lax",
        CookieSameSite::Strict => "Strict",
    };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; SameSite={same_site}; Max-Age={max_age}{}",
        cookie_secure(name)
    ))
}

pub fn cookie_secure(name: &str) -> &'static str {
    if name.starts_with("__Host-") || name.starts_with("__Secure-") { "; Secure" } else { "" }
}

pub fn auth_error(error_value: AuthError) -> Response {
    let status = match error_value {
        AuthError::InvalidEmail | AuthError::InvalidCursor | AuthError::WeakPassword => StatusCode::BAD_REQUEST,
        AuthError::EmailTaken | AuthError::AccountExists => StatusCode::CONFLICT,
        AuthError::InvitedEmailDiffers => StatusCode::FORBIDDEN,
        AuthError::InvalidCredentials => StatusCode::UNAUTHORIZED,
        AuthError::AccountPending
        | AuthError::AccountSuspended
        | AuthError::SignupClosed
        | AuthError::AdmissionRefused(_) => StatusCode::FORBIDDEN,
        AuthError::InvalidChallenge => StatusCode::GONE,
        AuthError::MailUnavailable | AuthError::MailBlocked(_) => StatusCode::SERVICE_UNAVAILABLE,
        AuthError::MailLimit(_) => StatusCode::TOO_MANY_REQUESTS,
        AuthError::VerificationRequired | AuthError::Storage(_) | AuthError::PasswordHash => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    error(status, &error_value.to_string())
}

#[cfg(test)]
mod return_tests {
    use super::*;

    #[test]
    fn a_sign_in_returns_only_to_a_page_of_the_app() {
        let path = |raw: &str| ReturnQuery::for_test(raw).page().unwrap_or_else(|| "/".into());
        for page in ["/", "/nota.html?id=12", "/nota.html?id=12#fin", "/a/b?next=//other.example"] {
            assert_eq!(path(page), page);
        }
        assert_eq!(path("/caf\u{e9}"), "/caf%C3%A9");
        assert_eq!(ReturnQuery::default().page(), None);
        assert_eq!(past_sign_in("/auth/sign-in.html?returnTo=%2Fnota.html%3Fid%3D12".into()), "/nota.html?id=12");
        for nested in [
            "/auth/sign-in",
            "/auth/sign-in.html?returnTo=%2F%2Fother.example",
            "/auth/sign-in.html?returnTo=%2Fauth%2Fsign-in.html",
        ] {
            assert_eq!(past_sign_in(nested.into()), "/", "{nested}");
        }
        let long = format!("/{}", "a".repeat(2048));
        for refused in [
            "",
            "nota.html",
            "https://other.example/",
            "//other.example",
            "/\\other.example",
            "/.//other.example",
            "/a/..//other.example",
            "/%2e//other.example",
            "/\t/other.example",
            "/a\r\nset-cookie: x",
            "/_konae/login",
            "/_KONAE/login",
            "/a/../_konae/auth/google/start",
            &long,
        ] {
            assert_eq!(path(refused), "/", "{refused:?}");
        }
    }
}
