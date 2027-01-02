#[cfg(test)]
use std::sync::Mutex;
use std::time::Duration;

use axum::{extract::Query, http::Method};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::params;
use sha2::{Digest, Sha256};

use super::{identity::writable_identity_deployment, session::ReturnQuery};
use crate::*;
use auth::{IdentityIntent, IdentityOutcome, VerifiedIdentity};

mod provider;
pub use provider::{Client, Google};
#[cfg(test)]
use provider::{google_vouches_for, local_http};

const FLOW_TTL_SECONDS: i64 = 10 * 60;
pub const CALLBACK_PATH: &str = "/_konae/auth/google/callback";
const START_PATH: &str = "/_konae/auth/google/start";

pub const CLIENT_ID: &str = "google_client_id";
pub const CLIENT_SECRET: &str = "google_client_secret";

pub fn is_client_name(name: &str) -> bool {
    name == CLIENT_ID || name == CLIENT_SECRET
}

pub const NOT_ON: &str = "Google sign-in is not turned on for this app.";
pub const NEEDS_CLIENT: &str = "Set this app's Google client ID and client secret before turning Google on.";
pub const NAMES_RESERVED: &str =
    "google_client_id and google_client_secret hold this app's Google client. Set them with use google.";
pub const NAMES_ONLY: &str = "A secret with use google is named google_client_id or google_client_secret.";
pub const ID_LOOKS_LIKE_SECRET: &str =
    "This looks like the client secret. The client ID ends with .apps.googleusercontent.com.";
const FAILED: &str = "Google sign-in failed. Start again from the sign-in page.";
const UNVERIFIED: &str = "Google has not verified this email address, so it cannot sign in here.";
pub const NOT_AUTHORITATIVE: &str = "This Google account uses an email address Google does not manage, so it cannot sign in here. Sign in with email and password.";
const CHECKS: &str = "Google's answer did not pass its checks. Start again from the sign-in page.";
const STALE: &str = "This Google sign-in expired or was already used. Start again from the sign-in page.";
const OTHER_BROWSER: &str = "This Google sign-in started in another browser. Start again from the sign-in page.";
pub const NOT_ON_HOME: &str = "Google sign-in does not run on the installation's home address. Open this app on its own address to continue with Google.";

pub fn still_on(name: &str) -> String {
    format!("Google sign-in is on for this app and needs {name}. Turn Google off before deleting it.")
}

#[derive(Default)]
pub struct StoredClient {
    pub id: Option<String>,
    pub secret: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientSet {
    pub id: bool,
    pub secret: bool,
}

impl ClientSet {
    pub fn complete(self) -> bool {
        self.id && self.secret
    }
}

fn client(state: &AppState, deployment: &Deployment) -> Option<Client> {
    match stored_client(&state.data_root, &deployment.id) {
        Ok(StoredClient { id: Some(id), secret: Some(secret) }) => Some(Client { id, secret }),
        Ok(_) => None,
        Err(error) => {
            eprintln!("The Google client of {} could not be read: {error:#}", deployment.id);
            None
        }
    }
}

fn stored_client(root: &std::path::Path, app: &str) -> Result<StoredClient> {
    let db = http::read_secrets(root, app)?;
    http::google_client(&db)
}

pub fn client_set(state: &AppState, deployment: &Deployment) -> Result<ClientSet> {
    let stored = stored_client(&state.data_root, &deployment.id)?;
    Ok(ClientSet { id: stored.id.is_some(), secret: stored.secret.is_some() })
}

pub fn requested_sign_in_methods(
    root: &std::path::Path,
    app: &str,
    requested: &Value,
) -> Result<Vec<SignInMethod>, crate::refusal::Refusal> {
    use crate::refusal::refuse;
    super::policy::check_passkeys(requested, true, &crate::SignupPolicy::initial())?;
    let requested = serde_json::from_value::<Vec<SignInMethod>>(requested.clone())
        .map_err(|_| refuse("signin.methods-invalid", "Name the methods as password and google."))?;
    let methods =
        crate::sign_in_methods_from_input(&requested).map_err(|message| refuse("signin.password-required", message))?;
    if methods.contains(&SignInMethod::Google) {
        let stored = stored_client(root, app).map_err(|error| {
            eprintln!("The Google client of {app} could not be read: {error:#}");
            refuse("signin.google-client-unset", "The app's Google client could not be read. Try again.")
        })?;
        if stored.id.is_none() || stored.secret.is_none() {
            return Err(refuse("signin.google-client-unset", NEEDS_CLIENT));
        }
    }
    Ok(methods)
}

pub fn offered(state: &AppState, deployment: &Deployment) -> bool {
    !state.execution_mode.is_test()
        && deployment.sign_in_methods.contains(&SignInMethod::Google)
        && client(state, deployment).is_some()
}

pub fn offered_here(state: &AppState, deployment: &Deployment, headers: &HeaderMap) -> bool {
    offered(state, deployment) && !(path::on_path_host(state, headers) && path::prefix(headers).is_none())
}

pub fn redirect_uris(state: &AppState, deployment: &Deployment) -> Vec<String> {
    let mut hosts = vec![deployment.hostname.clone()];
    if let Some(record) = domain::read_record(state, &deployment.id).filter(|record| record.verified) {
        hosts.push(record.hostname);
    }
    let mut uris: Vec<String> = hosts
        .into_iter()
        .map(|host| format!("{}{CALLBACK_PATH}", deployment_url(&state.public_origin, &host)))
        .collect();
    if let Some(uri) = path_callback(state, deployment) {
        uris.push(uri);
    }
    uris
}

fn path_callback(state: &AppState, deployment: &Deployment) -> Option<String> {
    let origin = state.path_origin.as_deref()?.trim_end_matches('/');
    path::read_record(state, &deployment.id)
        .filter(|record| record.enabled)
        .map(|_| format!("{origin}/p/{}{CALLBACK_PATH}", deployment.id))
}

fn callback_uri(
    state: &AppState,
    deployment: &Deployment,
    headers: &HeaderMap,
    origin: &str,
) -> std::result::Result<String, &'static str> {
    if path::on_path_host(state, headers) {
        return match path::prefix(headers) {
            Some(_) => path_callback(state, deployment).ok_or(FAILED),
            None => Err(NOT_ON_HOME),
        };
    }
    Ok(format!("{origin}{CALLBACK_PATH}"))
}

const GOOGLE_DATABASE: &str = "google.sqlite";

fn open(state: &AppState) -> Result<Connection> {
    let db = Connection::open(state.data_root.join(GOOGLE_DATABASE))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE IF NOT EXISTS google_flows (
           state_hash TEXT PRIMARY KEY,
           browser_hash TEXT NOT NULL,
           deployment_id TEXT NOT NULL,
           app_origin TEXT NOT NULL,
           nonce TEXT NOT NULL,
           verifier TEXT NOT NULL,
           intent TEXT NOT NULL,
           intent_value TEXT NOT NULL DEFAULT '',
           expires_at INTEGER NOT NULL
         );",
    )?;
    // A store from before 0.29.0 has no return page.
    if !db.prepare("SELECT 1 FROM pragma_table_info('google_flows') WHERE name = 'return_to'")?.exists([])? {
        match db.execute_batch("ALTER TABLE google_flows ADD COLUMN return_to TEXT NOT NULL DEFAULT '/'") {
            Err(failure) if !failure.to_string().contains("duplicate column") => return Err(failure.into()),
            _ => {}
        }
    }
    Ok(db)
}

fn random_hex() -> String {
    let mut bytes = [0_u8; 32];
    SystemRandom::new().fill(&mut bytes).expect("system randomness");
    hex::encode(bytes)
}

fn base64url(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn app_origin(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let scheme = if state.public_origin.starts_with("https://") { "https" } else { "http" };
    let parsed = url::Url::parse(&format!("{scheme}://{host}")).ok()?;
    (parsed.path() == "/" && parsed.username().is_empty() && parsed.query().is_none())
        .then(|| parsed.origin().ascii_serialization())
}

fn cookie_name(state: &AppState, deployment: &Deployment, headers: &HeaderMap) -> String {
    let base = if state.public_origin.starts_with("https://") { "__Host-konae_google" } else { "konae_google" };
    if path::on_path_host(state, headers) { format!("{base}_{}", deployment.id) } else { base.to_owned() }
}

fn browser_cookie(
    state: &AppState,
    deployment: &Deployment,
    headers: &HeaderMap,
    value: &str,
    max_age: i64,
) -> HeaderValue {
    let name = cookie_name(state, deployment, headers);
    crate::http_only_cookie(&name, value, max_age, crate::CookieSameSite::Lax).unwrap()
}

pub fn routes() -> Router<AppState> {
    Router::new().route(START_PATH, get(start).post(start)).route(CALLBACK_PATH, get(callback))
}

#[derive(Deserialize)]
struct InvitationStart {
    invitation: String,
}

async fn start(State(state): State<AppState>, Query(back): Query<ReturnQuery>, request: Request) -> Response {
    let return_to = back.path(&state, request.headers());
    start_flow(state, return_to, request).await.into_response()
}

async fn start_flow(state: AppState, return_to: String, request: Request) -> Result<Response, Response> {
    if state.execution_mode.is_test() {
        return Err(error(StatusCode::FORBIDDEN, "Google sign-in is unavailable in local test mode."));
    }
    let accepting_invite = request.method() == Method::POST;
    let headers = request.headers().clone();
    if accepting_invite && !same_origin(&headers) {
        return Err(error(StatusCode::FORBIDDEN, "Cross-origin auth request rejected."));
    }
    let peer = crate::request_peer(&request);
    let not_found = if accepting_invite { "Deployment not found." } else { "Konae deployment not found." };
    let deployment = writable_identity_deployment(&state, &headers, not_found, "start Google sign-in").await?;
    let intent = if accepting_invite {
        let input: InvitationStart = crate::accounts::read_account_json(
            request,
            "Authentication request is too large.",
            "Send the invitation token.",
        )
        .await?;
        IdentityIntent::Invitation { token_hash: auth::hash_token(&input.invitation) }
    } else {
        IdentityIntent::SignIn
    };
    let (location, cookie) =
        begin(&state, &deployment, &headers, peer, intent, &return_to).await.map_err(|(status, message)| {
            if accepting_invite { error(status, &message) } else { login_link_page(status, &message, &return_to) }
        })?;
    let mut response = if accepting_invite {
        Json(json!({"result": {"location": location}})).into_response()
    } else {
        (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response()
    };
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(crate::security::no_store(response))
}

fn enabled_client(state: &AppState, deployment: &Deployment) -> Option<Client> {
    client(state, deployment).filter(|_| deployment.sign_in_methods.contains(&SignInMethod::Google))
}

async fn begin(
    state: &AppState,
    deployment: &Deployment,
    headers: &HeaderMap,
    peer: Option<std::net::SocketAddr>,
    intent: IdentityIntent,
    return_to: &str,
) -> std::result::Result<(String, HeaderValue), (StatusCode, String)> {
    state
        .app_recovery
        .allow_store_change(&deployment.id, "start Google sign-in")
        .map_err(|failure| (StatusCode::CONFLICT, failure.to_string()))?;
    let client = enabled_client(state, deployment).ok_or((StatusCode::NOT_FOUND, NOT_ON.into()))?;
    let ip = state.guards.client_ip(peer, headers);
    if let Err(wait) = state.guards.auth_attempt(&deployment.id, ip, "google") {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            format!("Too many sign-in attempts. Try again in {} seconds.", wait.as_secs().max(1)),
        ));
    }
    let origin = app_origin(state, headers).ok_or((StatusCode::BAD_REQUEST, FAILED.to_owned()))?;
    let redirect_uri = callback_uri(state, deployment, headers, &origin)
        .map_err(|message| (StatusCode::BAD_REQUEST, message.to_owned()))?;
    if !redirect_uris(state, deployment).contains(&redirect_uri) {
        return Err((StatusCode::BAD_REQUEST, FAILED.into()));
    }
    let (flow_state, browser, nonce, verifier) = (random_hex(), random_hex(), random_hex(), random_hex());
    let (intent_name, intent_value) = match &intent {
        IdentityIntent::SignIn => ("signin", String::new()),
        IdentityIntent::Invitation { token_hash } => ("invitation", token_hash.clone()),
    };
    let now = auth::now_seconds();
    let stored = (|| -> Result<()> {
        let db = open(state)?;
        db.execute("DELETE FROM google_flows WHERE expires_at <= ?1", [now])?;
        db.execute(
            "INSERT INTO google_flows (state_hash, browser_hash, deployment_id, app_origin, nonce, verifier, intent, intent_value, expires_at, return_to)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![crate::digest(flow_state.as_bytes()), crate::digest(browser.as_bytes()), deployment.id, origin, nonce, verifier, intent_name, intent_value, now + FLOW_TTL_SECONDS, return_to],
        )?;
        Ok(())
    })();
    if let Err(error_value) = stored {
        eprintln!("Google sign-in could not record a flow: {error_value}");
        return Err((StatusCode::INTERNAL_SERVER_ERROR, FAILED.into()));
    }
    let challenge = base64url(&Sha256::digest(verifier.as_bytes()));
    let mut location = url::Url::parse(state.accounts.google.authorization_endpoint())
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, FAILED.to_owned()))?;
    location
        .query_pairs_mut()
        .append_pair("client_id", &client.id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "openid email")
        .append_pair("state", &flow_state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("prompt", "select_account");
    Ok((location.into(), browser_cookie(state, deployment, headers, &browser, FLOW_TTL_SECONDS)))
}

#[derive(Deserialize)]
struct CallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

struct Flow {
    nonce: String,
    verifier: String,
    intent: IdentityIntent,
    return_to: String,
}

fn take_flow(
    db: &Connection,
    flow_state: &str,
    deployment_id: &str,
    origin: &str,
    browser: Option<&str>,
    now: i64,
) -> std::result::Result<Flow, &'static str> {
    type FlowRow = (String, String, String, String, String, String, String, i64, String);
    let row: Option<FlowRow> = db
        .query_row(
            "SELECT browser_hash, deployment_id, app_origin, nonce, verifier, intent, intent_value, expires_at, return_to
             FROM google_flows WHERE state_hash = ?1",
            [crate::digest(flow_state.as_bytes())],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?)),
).optional().map_err(|_| FAILED)?;
    let Some((
        browser_hash,
        flow_deployment,
        flow_origin,
        nonce,
        verifier,
        intent,
        intent_value,
        expires_at,
        return_to,
    )) = row
    else {
        return Err(STALE);
    };
    if expires_at <= now || flow_deployment != deployment_id || flow_origin != origin {
        return Err(STALE);
    }
    if browser.map(|value| crate::digest(value.as_bytes())).as_deref() != Some(browser_hash.as_str()) {
        return Err(OTHER_BROWSER);
    }
    let taken = db
        .execute("DELETE FROM google_flows WHERE state_hash = ?1", [crate::digest(flow_state.as_bytes())])
        .map_err(|_| FAILED)?;
    if taken != 1 {
        return Err(STALE);
    }
    let intent = match intent.as_str() {
        "invitation" => IdentityIntent::Invitation { token_hash: intent_value },
        _ => IdentityIntent::SignIn,
    };
    Ok(Flow { nonce, verifier, intent, return_to })
}

async fn callback(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<CallbackQuery>) -> Response {
    if state.execution_mode.is_test() {
        return error(StatusCode::FORBIDDEN, "Google sign-in is unavailable in local test mode.");
    }
    let deployment = match writable_identity_deployment(
        &state,
        &headers,
        "Konae deployment not found.",
        "change app identity through Google sign-in",
    )
    .await
    {
        Ok(deployment) => deployment,
        Err(response) => return response,
    };
    let mut response = callback_in(&state, &deployment, &headers, query).await.into_response();
    response.headers_mut().append(header::SET_COOKIE, browser_cookie(&state, &deployment, &headers, "", 0));
    response = crate::security::no_store(response);
    response.headers_mut().insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

async fn callback_in(
    state: &AppState,
    deployment: &Deployment,
    headers: &HeaderMap,
    query: CallbackQuery,
) -> Result<Response, Response> {
    let bad_request = || login_link_page(StatusCode::BAD_REQUEST, FAILED, "/");
    let origin = app_origin(state, headers).ok_or_else(bad_request)?;
    let flow_state = query.state.filter(|value| value.len() <= 128).ok_or_else(bad_request)?;
    let now = auth::now_seconds();
    let browser = cookie_value(headers, &cookie_name(state, deployment, headers));
    let flow = open(state)
        .map_err(|_| FAILED)
        .and_then(|db| take_flow(&db, &flow_state, &deployment.id, &origin, browser.as_deref(), now))
        .map_err(|message| login_link_page(StatusCode::GONE, message, "/"))?;
    let refused = |status, message: &str| login_link_page(status, message, &flow.return_to);
    if query.error.is_some() {
        return Err(refused(StatusCode::FORBIDDEN, "Google sign-in was cancelled."));
    }
    let code = query.code.filter(|code| !code.is_empty() && code.len() <= 2048).ok_or_else(bad_request)?;
    let client = enabled_client(state, deployment).ok_or_else(|| refused(StatusCode::NOT_FOUND, NOT_ON))?;
    let google = state.accounts.google.clone();
    let redirect_uri = callback_uri(state, deployment, headers, &origin).map_err(|_| bad_request())?;
    let token = google.exchange(&client, &code, &flow.verifier, &redirect_uri).await.map_err(|failure| {
        eprintln!("Google sign-in exchange failed: {failure}");
        refused(StatusCode::BAD_GATEWAY, FAILED)
    })?;
    let identity = google
        .verify(&token, &client.id, &flow.nonce, now)
        .await
        .map_err(|message| refused(StatusCode::FORBIDDEN, message))?;
    let email = identity.email.clone();
    let signed = match sign_in(state, deployment, flow.intent, identity).await {
        Ok(signed) => signed,
        Err(AuthError::AccountPending) => {
            let invited = accounts::invitation_pending(state, deployment, &email).await;
            return Err(refused(StatusCode::FORBIDDEN, &accounts::pending_message(state, invited)));
        }
        Err(error_value) => {
            let status = match &error_value {
                AuthError::Storage(_) | AuthError::PasswordHash => StatusCode::INTERNAL_SERVER_ERROR,
                AuthError::InvalidChallenge => StatusCode::GONE,
                AuthError::AccountExists => StatusCode::CONFLICT,
                _ => StatusCode::FORBIDDEN,
            };
            return Err(refused(status, &error_value.to_string()));
        }
    };
    let operation =
        if signed.outcome == IdentityOutcome::Created { usage::Operation::Signup } else { usage::Operation::Login };
    usage::count(&state.data_root, &deployment.id, operation);
    let mut response = (StatusCode::SEE_OTHER, [(header::LOCATION, flow.return_to.as_str())]).into_response();
    let session_cookie = crate::app_cookie_name(state, &deployment.id, headers);
    response.headers_mut().insert(header::SET_COOKIE, accounts::app_session_cookie(&session_cookie, &signed.session));
    Ok(response)
}

async fn sign_in(
    state: &AppState,
    deployment: &Deployment,
    intent: IdentityIntent,
    identity: VerifiedIdentity,
) -> std::result::Result<auth::IdentitySignIn, AuthError> {
    let _identity_guard = database_lock(state, &format!("identity:{}", deployment.id)).await;
    if state.deployments.read().await.by_id_where(&deployment.id, super::policy::passkeys_only).is_some() {
        return Err(AuthError::InvalidChallenge);
    }
    let auth = invitations::store(state, deployment)?;
    let deployments = state.deployments.clone();
    let (new_id, invited_id) = (deployment.id.clone(), deployment.id.clone());
    let deployments_too = deployments.clone();
    blocking(move || {
        auth.sign_in_with_identity(
            &identity,
            &intent,
            |email| {
                deployments.blocking_read().by_id(&new_id).is_some_and(|current| current.signup_policy.allows(email))
            },
            |email| {
                deployments_too
                    .blocking_read()
                    .by_id(&invited_id)
                    .is_some_and(|current| current.signup_policy.allows_invitation(email))
            },
            invitations::mark_accepted,
        )
    })
    .await
}

fn escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

const PAGE_HEAD: &str = crate::own_page::inline_stylesheet!(
    r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><title>Sign in with Google</title>"#,
    r#"<link rel="icon" href="data:,"><main><h1>Sign in with Google</h1><p role="alert">"#
);

fn html(status: StatusCode, body: String) -> Response {
    let mut response = (status, body).into_response();
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    response = crate::security::no_store(response);
    response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
    response
}

fn page_with_link(status: StatusCode, message: &str, link: &str) -> Response {
    html(
        status,
        format!(
            "{PAGE_HEAD}{}</p><p><a href=\"{}\">Back to sign in</a></p></main></html>",
            escape(message),
            escape(link)
        ),
    )
}

fn login_link_page(status: StatusCode, message: &str, return_to: &str) -> Response {
    let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("returnTo", return_to).finish();
    page_with_link(status, message, &format!("../../login?{query}"))
}

pub const BUTTON: &str = r##"<a class="google" href="/_konae/auth/google/start"><svg width="18" height="18" viewBox="0 0 48 48" aria-hidden="true"><path fill="#ea4335" d="M24 9.5c3.5 0 6.6 1.2 9.1 3.6l6.8-6.8C35.8 2.4 30.3 0 24 0 14.6 0 6.6 5.4 2.7 13.3l7.9 6.1C12.5 13.6 17.8 9.5 24 9.5z"/><path fill="#4285f4" d="M46.1 24.5c0-1.6-.1-3.1-.4-4.5H24v9h12.4c-.5 2.9-2.2 5.4-4.7 7l7.6 5.9c4.4-4.1 6.8-10.1 6.8-17.4z"/><path fill="#fbbc05" d="M10.5 28.6c-.5-1.4-.8-3-.8-4.6s.3-3.2.8-4.6l-7.9-6.1C1 16.6 0 20.2 0 24s1 7.4 2.7 10.7l7.8-6.1z"/><path fill="#34a853" d="M24 48c6.5 0 11.9-2.1 15.9-5.8l-7.6-5.9c-2.1 1.4-4.9 2.3-8.3 2.3-6.2 0-11.5-4.2-13.4-9.9l-7.9 6.1C6.6 42.6 14.6 48 24 48z"/></svg>Continue with Google</a><p class="or"><span>or</span></p><script>{const m=/^\/p\/([^\/]+)(\/|$)/.exec(location.pathname);const prefix=m?'/p/'+m[1]:'';const page=location.pathname.slice(prefix.length);const back=page==='/_konae/login'?new URLSearchParams(location.search).get('returnTo')||'/':page+location.search;/* Google drops a fragment. Send a client route, and keep anything else in the browser. */const route=location.hash.startsWith('#/')&&!back.includes('#')?location.hash:'';document.querySelector('a.google').href=prefix+'/_konae/auth/google/start'+'?returnTo='+encodeURIComponent(back+route)}</script>"##;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_error_pages_are_not_indexed() {
        assert_eq!(
            login_link_page(StatusCode::BAD_REQUEST, "Sign-in failed.", "/").headers()["x-robots-tag"],
            "noindex"
        );
    }
    use accounts::AccountSettings;
    use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const KERNEL: &str = "http://localhost:8790";
    const APP: &str = "practice.localhost:8790";
    const OTHER: &str = "other.localhost:8790";
    const PATH_ORIGIN: &str = "http://localhost:8790";
    const PATH_HOST: &str = "localhost:8790";
    const APP_CLIENT: &str = "1001-practice.apps.googleusercontent.com";
    const OTHER_CLIENT: &str = "1002-other.apps.googleusercontent.com";
    const CLIENT_SECRET_VALUE: &str = "GOCSPX-test-secret-value";

    #[derive(Clone)]
    struct Grant {
        claims: Value,
        challenge: String,
        redirect_uri: String,
        kid: &'static str,
    }

    #[derive(Clone, Default)]
    struct Fake {
        grants: Arc<Mutex<HashMap<String, Grant>>>,
        key_fetches: Arc<AtomicUsize>,
    }

    fn encode(bytes: &[u8]) -> String {
        base64url(bytes)
    }

    fn signed(kid: &str, claims: &Value) -> String {
        let key = RsaKeyPair::from_pkcs8(include_bytes!("../../../test-fixtures/clerk/test-key.pk8")).unwrap();
        let message = format!(
            "{}.{}",
            encode(json!({"alg": "RS256", "kid": kid}).to_string().as_bytes()),
            encode(claims.to_string().as_bytes())
        );
        let mut signature = vec![0; key.public().modulus_len()];
        key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), message.as_bytes(), &mut signature).unwrap();
        format!("{message}.{}", encode(&signature))
    }

    /// A local stand-in for Google's token and JWKS endpoints. The token
    async fn fake_google() -> (Fake, String) {
        let fake = Fake::default();
        let jwks_fake = fake.clone();
        let token_fake = fake.clone();
        let router = Router::new()
            .route(
                "/jwks",
                get(move || {
                    let fake = jwks_fake.clone();
                    async move {
                        fake.key_fetches.fetch_add(1, Ordering::SeqCst);
                        (
                            [(header::CACHE_CONTROL, "public, max-age=300")],
                            include_str!("../../../test-fixtures/clerk/jwks.json"),
                        )
                    }
                }),
            )
            .route(
                "/token",
                post(move |body: String| {
                    let fake = token_fake.clone();
                    async move {
                        let form: HashMap<String, String> =
                            url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
                        let grant =
                            fake.grants.lock().unwrap().remove(form.get("code").map(String::as_str).unwrap_or(""));
                        let Some(grant) = grant else {
                            return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
                        };
                        let verifier = form.get("code_verifier").cloned().unwrap_or_default();
                        if form.get("client_secret").map(String::as_str) != Some(CLIENT_SECRET_VALUE)
                            || form.get("redirect_uri") != Some(&grant.redirect_uri)
                            || base64url(&Sha256::digest(verifier.as_bytes())) != grant.challenge
                        {
                            return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_request"})));
                        }
                        (StatusCode::OK, Json(json!({"id_token": signed(grant.kid, &grant.claims)})))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (fake, base)
    }

    struct Fixture {
        state: AppState,
        fake: Fake,
        base: String,
        root: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn set_client(state: &AppState, project: &str, client_id: &str) {
        let db = http::secrets_store(&state.data_root, project).unwrap();
        http::secrets_call(
            &db,
            project,
            None,
            "secret_set",
            &json!({"name": CLIENT_ID, "value": client_id, "use": "google"}),
        )
        .unwrap();
        http::secrets_call(
            &db,
            project,
            None,
            "secret_set",
            &json!({"name": CLIENT_SECRET, "value": CLIENT_SECRET_VALUE}),
        )
        .unwrap();
    }

    async fn fixture(mode: SignupMode) -> Fixture {
        let (fake, base) = fake_google().await;
        let root = std::env::temp_dir().join(format!("konae-google-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let mut deployments = crate::deployments::LiveDeployments::default();
        for host in [APP, OTHER] {
            let hostname = host.split(':').next().unwrap();
            let app_id = Uuid::new_v4().to_string();
            let item = Deployment {
                id: app_id.clone(),
                project_id: app_id,
                project_name: "Practice".into(),
                slug: "app".into(),
                url: format!("http://{host}"),
                created_at: now_ms(),
                released_at: 0,
                source_digest: None,
                manifest: json!({"visibility": "private"}),
                hostname: hostname.into(),
                actions: "{}".into(),
                artifact_version: "v1".into(),
                signup_policy: SignupPolicy::from_input(mode, &["@practice.example".into()]).unwrap(),
                sign_in_methods: vec![SignInMethod::Password, SignInMethod::Google],
                contact_email: None,
                modules: crate::modules::auth_enabled_defaults(),
                released_schema: String::new(),
                server: None,
            };
            std::fs::create_dir_all(crate::layout::data(&root, &item.id)).unwrap();
            deployments.insert(hostname.to_owned(), item);
        }
        let state = AppState {
            deployments: Arc::new(RwLock::new(deployments)),
            accounts: AccountSettings {
                verification: auth::Verification::Required,
                mail: None,
                queue: None,
                google: Arc::new(Google::for_test(&base)),
            },
            public_origin: KERNEL.into(),
            path_origin: Some(PATH_ORIGIN.into()),
            ..AppState::for_test(&root)
        };
        let fixture = Fixture { state, fake, base, root };
        set_client(&fixture.state, &fixture.deployment(APP).await.project_id, APP_CLIENT);
        set_client(&fixture.state, &fixture.deployment(OTHER).await.project_id, OTHER_CLIENT);
        fixture
    }

    fn headers(host: &str, cookie: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        if let Some(cookie) = cookie {
            headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
        }
        headers
    }

    fn location(response: &Response) -> String {
        response.headers().get(header::LOCATION).expect("a redirect").to_str().unwrap().to_owned()
    }

    fn set_cookies(response: &Response) -> Vec<String> {
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().split(';').next().unwrap().to_owned())
            .collect()
    }

    async fn text(response: Response) -> String {
        String::from_utf8(axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap()
    }

    struct Person {
        subject: &'static str,
        email: &'static str,
        hd: Option<&'static str>,
    }

    /// A Gmail address: Google is its authority.
    const ANA: Person = Person { subject: "100000000000000000001", email: "ana@gmail.com", hd: None };
    /// A Workspace address: the `hd` claim names its domain.
    const BEA: Person =
        Person { subject: "100000000000000000002", email: "bea@practice.example", hd: Some("practice.example") };
    /// A Google account made with an outside address.
    const CARL: Person = Person { subject: "100000000000000000003", email: "carl@outside.example", hd: None };

    impl Fixture {
        async fn deployment(&self, host: &str) -> Deployment {
            self.state.deployments.read().await.get(host.split(':').next().unwrap()).cloned().unwrap()
        }

        fn identity(&self, deployment_id: &str) -> Connection {
            Connection::open(crate::layout::identity(&self.root, deployment_id)).unwrap()
        }

        /// Starts a flow on `host` and returns the browser cookie and the
        /// authorization URL's query.
        async fn start(&self, host: &str) -> (String, HashMap<String, String>) {
            let request = Request::builder().uri(START_PATH).header(header::HOST, host).body(Body::empty()).unwrap();
            let response = start(State(self.state.clone()), Query(ReturnQuery::default()), request).await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER, "{}", text(response).await);
            let url = url::Url::parse(&location(&response)).unwrap();
            assert!(url.as_str().starts_with(&format!("{}/authorize?", self.base)));
            let cookie = set_cookies(&response).into_iter().find(|c| c.starts_with("konae_google=")).unwrap();
            (cookie, url.query_pairs().into_owned().collect())
        }

        async fn google(
            &self,
            host: &str,
            cookie: &str,
            query: &HashMap<String, String>,
            person: &Person,
            kid: &'static str,
            edit: impl FnOnce(&mut Value),
        ) -> Response {
            let now = auth::now_seconds();
            let mut claims = json!({
                "iss": self.base, "aud": query["client_id"], "azp": query["client_id"], "sub": person.subject,
                "email": person.email, "email_verified": true, "nonce": query["nonce"], "iat": now, "exp": now + 3600,
            });
            if let Some(hd) = person.hd {
                claims["hd"] = json!(hd);
            }
            edit(&mut claims);
            let code = format!("code-{}", Uuid::new_v4());
            let grant = Grant {
                claims,
                challenge: query["code_challenge"].clone(),
                redirect_uri: query["redirect_uri"].clone(),
                kid,
            };
            self.fake.grants.lock().unwrap().insert(code.clone(), grant);
            let callback_query = CallbackQuery { code: Some(code), state: Some(query["state"].clone()), error: None };
            callback(State(self.state.clone()), headers(host, Some(cookie)), Query(callback_query)).await
        }

        /// One whole sign-in. Returns the callback's response.
        async fn sign_in(&self, host: &str, person: &Person) -> Response {
            let (cookie, query) = self.start(host).await;
            self.google(host, &cookie, &query, person, "local-test", |_| {}).await
        }

        async fn session_user(&self, host: &str, response: &Response) -> Value {
            let cookie = set_cookies(response)
                .into_iter()
                .find(|c| c.starts_with("konae_app_session="))
                .expect("a session cookie");
            let response = session(State(self.state.clone()), headers(host, Some(&cookie))).await;
            serde_json::from_str::<Value>(&text(response).await).unwrap()["result"].clone()
        }

        async fn password_account(&self, host: &str, email: &str) -> String {
            let deployment = self.deployment(host).await;
            let store = AuthService::open_in(
                crate::layout::identity(&self.root, &deployment.id),
                &auth::deployment_scope(&deployment.id),
                auth::Verification::Local,
            )
            .unwrap();
            let session =
                store.create_account(auth::NewAccount::prepare(email, "correct horse battery").unwrap()).unwrap();
            self.identity(&deployment.id)
                .execute("UPDATE app_users SET verified_at = 1 WHERE email = ?1", [email])
                .unwrap();
            session.user.user_id
        }

        fn users(&self, deployment_id: &str) -> i64 {
            self.identity(deployment_id).query_row("SELECT COUNT(*) FROM app_users", [], |row| row.get(0)).unwrap_or(0)
        }
    }

    #[tokio::test]
    async fn a_person_signs_in_with_google_on_the_apps_own_host_and_gets_one_stable_account() {
        let fixture = fixture(SignupMode::Open).await;
        let (cookie, query) = fixture.start(APP).await;
        assert_eq!(query["client_id"], APP_CLIENT);
        assert_eq!(query["redirect_uri"], format!("http://{APP}{CALLBACK_PATH}"));
        let first = fixture.google(APP, &cookie, &query, &ANA, "local-test", |_| {}).await;
        assert_eq!(first.status(), StatusCode::SEE_OTHER, "{}", text(first).await);
        assert_eq!(location(&first), "/");
        assert!(set_cookies(&first).contains(&"konae_google=".to_owned()), "the callback clears the flow cookie");
        let user = fixture.session_user(APP, &first).await;
        assert_eq!(user["name"], ANA.email);
        assert_eq!(user["role"], "member");
        let again = fixture.sign_in(APP, &ANA).await;
        assert_eq!(fixture.session_user(APP, &again).await["userId"], user["userId"]);
        let app = fixture.deployment(APP).await;
        let (verified, hash): (Option<i64>, String) = fixture
            .identity(&app.id)
            .query_row("SELECT verified_at, password_hash FROM app_users", [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        assert!(verified.is_some());
        assert!(hash.starts_with("pbkdf2-sha256$600000$") && hash != auth::NO_PASSWORD);
        assert_eq!(fixture.users(&fixture.deployment(OTHER).await.id), 0);
    }

    #[tokio::test]
    async fn the_redirect_uris_shown_to_the_owner_are_the_ones_sent_and_no_other_host_starts() {
        let fixture = fixture(SignupMode::Open).await;
        let app = fixture.deployment(APP).await;
        let shown = redirect_uris(&fixture.state, &app);
        assert_eq!(shown, vec![format!("http://{APP}{CALLBACK_PATH}")]);
        let (_, query) = fixture.start(APP).await;
        assert!(shown.contains(&query["redirect_uri"]));
        let record = domain::Record {
            hostname: "practice.example.com".into(),
            token: "t".into(),
            passkeys_on_generated: false,
            verified: true,
            verified_at: Some(1),
            created_at: 1,
        };
        std::fs::create_dir_all(crate::layout::private(&fixture.root, &app.id)).unwrap();
        std::fs::write(
            crate::layout::private(&fixture.root, &app.id).join(domain::RECORD_FILE),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let shown = redirect_uris(&fixture.state, &app);
        assert_eq!(shown[1], format!("http://practice.example.com:8790{CALLBACK_PATH}"));
        let request = Request::builder()
            .uri(START_PATH)
            .header(header::HOST, "practice.localhost:9999")
            .body(Body::empty())
            .unwrap();
        let refused = start(State(fixture.state.clone()), Query(ReturnQuery::default()), request).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert!(text(refused).await.contains(&escape(FAILED)));
    }

    #[tokio::test]
    async fn a_path_address_signs_in_through_its_id_callback_and_the_home_offers_no_google() {
        use tower::ServiceExt;
        let fixture = fixture(SignupMode::Open).await;
        let app = fixture.deployment(APP).await;
        assert!(!redirect_uris(&fixture.state, &app).iter().any(|uri| uri.contains("/p/")));
        path::turn_on_for_test(&fixture.state, &app.id, Some("spring-practice")).await;
        let callback_uri = format!("{PATH_ORIGIN}/p/{}{CALLBACK_PATH}", app.id);
        assert_eq!(redirect_uris(&fixture.state, &app).last(), Some(&callback_uri));
        let router = |state: AppState| crate::stack(state, Router::new());
        let get = |uri: String, cookie: Option<String>| {
            let mut request = Request::builder().uri(uri).header(header::HOST, PATH_HOST);
            if let Some(cookie) = cookie {
                request = request.header(header::COOKIE, cookie);
            }
            request.body(Body::empty()).unwrap()
        };
        let started = router(fixture.state.clone())
            .oneshot(get(
                "/p/spring-practice/_konae/auth/google/start?returnTo=%2Fnota.html%3Fid%3D12%23fin".into(),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(started.status(), StatusCode::SEE_OTHER);
        let query: HashMap<String, String> =
            url::Url::parse(&location(&started)).unwrap().query_pairs().into_owned().collect();
        assert_eq!(query["redirect_uri"], callback_uri);
        let flow_cookie = set_cookies(&started)
            .into_iter()
            .find(|c| c.starts_with(&format!("konae_google_{}=", app.id)))
            .expect("a flow cookie named for the app");
        let now = auth::now_seconds();
        let claims = json!({"iss": fixture.base, "aud": APP_CLIENT, "azp": APP_CLIENT, "sub": ANA.subject, "email": ANA.email,
            "email_verified": true, "nonce": query["nonce"], "iat": now, "exp": now + 3600});
        fixture.fake.grants.lock().unwrap().insert(
            "path-code".into(),
            Grant {
                claims,
                challenge: query["code_challenge"].clone(),
                redirect_uri: callback_uri.clone(),
                kid: "local-test",
            },
        );
        let back = format!("/p/{}/_konae/auth/google/callback?code=path-code&state={}", app.id, query["state"]);
        let signed = router(fixture.state.clone()).oneshot(get(back, Some(flow_cookie))).await.unwrap();
        assert_eq!(signed.status(), StatusCode::SEE_OTHER, "{}", text(signed).await);
        assert_eq!(
            location(&signed),
            format!("/p/{}/nota.html?id=12#fin", app.id),
            "the person returns to the page they asked for"
        );
        assert!(
            set_cookies(&signed).iter().any(|c| c.starts_with(&format!("konae_app_session_{}=", app.id))),
            "the session is named for the app on the shared origin"
        );
        assert_eq!(fixture.users(&app.id), 1);
        path::turn_on_for_test(&fixture.state, &app.id, Some(path::HOME_NAME)).await;
        let home = router(fixture.state.clone()).oneshot(get("/_konae/auth/google/start".into(), None)).await.unwrap();
        assert_eq!(home.status(), StatusCode::BAD_REQUEST);
        assert!(text(home).await.contains(&escape(NOT_ON_HOME)));
        let page = router(fixture.state.clone()).oneshot(get("/_konae/login".into(), None)).await.unwrap();
        assert!(!text(page).await.contains("Continue with Google"), "the home's sign-in page offers no Google");
        let page =
            router(fixture.state.clone()).oneshot(get(format!("/p/{}/_konae/login", app.id), None)).await.unwrap();
        assert!(text(page).await.contains("Continue with Google"), "the path address's sign-in page does");
        let back = ReturnQuery::for_test("/p/other-app/");
        assert_eq!(
            back.path(&fixture.state, &headers(PATH_HOST, None)),
            "/",
            "the home does not return into another app"
        );
        assert_eq!(
            back.path(&fixture.state, &headers(APP, None)),
            "/p/other-app/",
            "an app may have its own /p/ pages"
        );
    }

    #[tokio::test]
    async fn an_older_flow_store_keeps_working_and_a_cancelled_sign_in_keeps_the_page() {
        use tower::ServiceExt;
        let fixture = fixture(SignupMode::Open).await;
        Connection::open(fixture.root.join(GOOGLE_DATABASE)).unwrap().execute_batch(
            "CREATE TABLE google_flows (state_hash TEXT PRIMARY KEY, browser_hash TEXT NOT NULL, deployment_id TEXT NOT NULL,
             app_origin TEXT NOT NULL, nonce TEXT NOT NULL, verifier TEXT NOT NULL, intent TEXT NOT NULL,
             intent_value TEXT NOT NULL DEFAULT '', expires_at INTEGER NOT NULL)").unwrap();
        let get = |uri: String, cookie: &str| {
            Request::builder()
                .uri(uri)
                .header(header::HOST, APP)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap()
        };
        let router = || crate::stack(fixture.state.clone(), Router::new());
        let started = router().oneshot(get(format!("{START_PATH}?returnTo=%2Fnota.html%3Fid%3D12"), "")).await.unwrap();
        assert_eq!(started.status(), StatusCode::SEE_OTHER);
        let query: HashMap<String, String> =
            url::Url::parse(&location(&started)).unwrap().query_pairs().into_owned().collect();
        let cookie = set_cookies(&started).into_iter().find(|c| c.starts_with("konae_google=")).unwrap();
        let cancelled = router()
            .oneshot(get(format!("{CALLBACK_PATH}?error=access_denied&state={}", query["state"]), &cookie))
            .await
            .unwrap();
        assert_eq!(cancelled.status(), StatusCode::FORBIDDEN);
        assert!(text(cancelled).await.contains("../../login?returnTo=%2Fnota.html%3Fid%3D12"));
        // 0.28.0 names its columns, so it still writes here after a rollback.
        open(&fixture.state).unwrap().execute(
            "INSERT INTO google_flows (state_hash, browser_hash, deployment_id, app_origin, nonce, verifier, intent, intent_value, expires_at)
             VALUES ('s','b','d','o','n','v','signin','',0)", []).unwrap();
    }

    #[tokio::test]
    async fn a_forged_expired_foreign_mismatched_or_unverified_token_is_refused() {
        let mut fixture = fixture(SignupMode::Open).await;
        type Forge = Box<dyn FnOnce(&mut Value)>;
        let cases: Vec<(&str, &'static str, Forge)> = vec![
            ("unknown key", "someone-else", Box::new(|_| {})),
            ("expired", "local-test", Box::new(|c| c["exp"] = json!(auth::now_seconds() - 1))),
            (
                "another app's client",
                "local-test",
                Box::new(|c| {
                    c["aud"] = json!(OTHER_CLIENT);
                    c["azp"] = json!(OTHER_CLIENT);
                }),
            ),
            ("wrong issuer", "local-test", Box::new(|c| c["iss"] = json!("https://issuer.example"))),
            ("wrong nonce", "local-test", Box::new(|c| c["nonce"] = json!("not-the-nonce"))),
            ("unverified email", "local-test", Box::new(|c| c["email_verified"] = json!(false))),
        ];
        for (case, kid, edit) in cases {
            fixture.state.guards = Arc::new(limits::Guards::new(Vec::new()));
            let (cookie, query) = fixture.start(APP).await;
            let response = fixture.google(APP, &cookie, &query, &ANA, kid, edit).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{case}");
            let body = text(response).await;
            let expected = if case == "unverified email" { UNVERIFIED } else { CHECKS };
            assert!(body.contains(&escape(expected)), "{case}: {body}");
        }
        let (_, query) = fixture.start(APP).await;
        let token = signed(
            "local-test",
            &json!({"iss": fixture.base, "aud": APP_CLIENT, "sub": "1", "email": ANA.email, "email_verified": true, "nonce": query["nonce"], "iat": 0, "exp": i64::MAX}),
        );
        let parts: Vec<&str> = token.split('.').collect();
        let forged = format!("{}.{}.{}", parts[0], encode(br#"{"iss":"x"}"#), parts[2]);
        let google = fixture.state.accounts.google.clone();
        assert_eq!(google.verify(&forged, APP_CLIENT, &query["nonce"], auth::now_seconds()).await, Err(CHECKS));
        assert!(google.verify(&token, APP_CLIENT, &query["nonce"], auth::now_seconds()).await.is_ok());
        assert_eq!(google.verify(&token, OTHER_CLIENT, &query["nonce"], auth::now_seconds()).await, Err(CHECKS));
        assert_eq!(fixture.fake.key_fetches.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.users(&fixture.deployment(APP).await.id), 0);
    }

    #[tokio::test]
    async fn an_unknown_key_fetches_googles_keys_again_at_most_once_a_minute() {
        let fixture = fixture(SignupMode::Open).await;
        let google = fixture.state.accounts.google.clone();
        let fetches = || fixture.fake.key_fetches.load(Ordering::SeqCst);
        assert!(google.key("local-test").await.is_some());
        assert_eq!(fetches(), 1);
        for _ in 0..5 {
            assert!(google.key("rotated-in").await.is_none());
        }
        assert_eq!(fetches(), 1, "fresh flows naming an unknown key do not reach Google each time");
        assert!(google.key("local-test").await.is_some());
        google.backdate_key_cache(false);
        assert!(google.key("rotated-in").await.is_none());
        assert!(google.key("rotated-in").await.is_none());
        assert_eq!(fetches(), 2);
        google.backdate_key_cache(true);
        assert!(google.key("local-test").await.is_some());
        assert_eq!(fetches(), 3);
    }

    #[tokio::test]
    async fn google_proves_only_an_address_it_manages() {
        let fixture = fixture(SignupMode::Open).await;
        let outside = fixture.sign_in(APP, &CARL).await;
        assert_eq!(outside.status(), StatusCode::FORBIDDEN);
        assert!(text(outside).await.contains(&escape(NOT_AUTHORITATIVE)));
        let (cookie, query) = fixture.start(APP).await;
        let foreign =
            fixture.google(APP, &cookie, &query, &BEA, "local-test", |c| c["hd"] = json!("other.example")).await;
        assert!(text(foreign).await.contains(&escape(NOT_AUTHORITATIVE)));
        assert_eq!(fixture.users(&fixture.deployment(APP).await.id), 0);
        let workspace = fixture.sign_in(APP, &BEA).await;
        assert_eq!(workspace.status(), StatusCode::SEE_OTHER, "{}", text(workspace).await);
        assert_eq!(fixture.session_user(APP, &workspace).await["name"], BEA.email);
        assert!(google_vouches_for("Ana@GMAIL.com", None) && !google_vouches_for("ana@googlemail.example", None));
    }

    #[tokio::test]
    async fn the_string_true_counts_as_a_verified_email() {
        let fixture = fixture(SignupMode::Open).await;
        let (cookie, query) = fixture.start(APP).await;
        let callback =
            fixture.google(APP, &cookie, &query, &ANA, "local-test", |c| c["email_verified"] = json!("true")).await;
        assert_eq!(callback.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn a_flow_works_once_only_on_its_deployment_origin_and_browser_and_only_until_it_expires() {
        let fixture = fixture(SignupMode::Open).await;
        let (cookie, query) = fixture.start(APP).await;
        let other = fixture.google(OTHER, &cookie, &query, &ANA, "local-test", |_| {}).await;
        assert_eq!(other.status(), StatusCode::GONE);
        assert!(text(other).await.contains(&escape(STALE)));
        let port = fixture.google("practice.localhost:9999", &cookie, &query, &ANA, "local-test", |_| {}).await;
        assert_eq!(port.status(), StatusCode::GONE);
        let stranger = fixture.google(APP, "konae_google=someone-else", &query, &ANA, "local-test", |_| {}).await;
        assert!(text(stranger).await.contains(&escape(OTHER_BROWSER)));
        assert_eq!(
            fixture.google(APP, &cookie, &query, &ANA, "local-test", |_| {}).await.status(),
            StatusCode::SEE_OTHER
        );
        let replay = fixture.google(APP, &cookie, &query, &ANA, "local-test", |_| {}).await;
        assert_eq!(replay.status(), StatusCode::GONE);
        let (cookie, query) = fixture.start(APP).await;
        open(&fixture.state)
            .unwrap()
            .execute("UPDATE google_flows SET expires_at = ?1", [auth::now_seconds() - 1])
            .unwrap();
        assert_eq!(fixture.google(APP, &cookie, &query, &ANA, "local-test", |_| {}).await.status(), StatusCode::GONE);
    }

    #[tokio::test]
    async fn each_signup_policy_admits_and_refuses_with_the_password_paths_words() {
        let open = fixture(SignupMode::Open).await;
        assert_eq!(open.sign_in(APP, &ANA).await.status(), StatusCode::SEE_OTHER);
        let list = fixture(SignupMode::Allowlist).await;
        assert_eq!(list.sign_in(APP, &BEA).await.status(), StatusCode::SEE_OTHER);
        for mode in [SignupMode::Allowlist, SignupMode::Invitation, SignupMode::Invitation] {
            let fixture = fixture(mode).await;
            let refused = fixture.sign_in(APP, &ANA).await;
            assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{mode:?}");
            assert!(text(refused).await.contains(SIGNUP_REFUSED), "{mode:?}");
        }
        let closed = fixture(SignupMode::Open).await;
        assert_eq!(closed.sign_in(APP, &ANA).await.status(), StatusCode::SEE_OTHER);
        for item in closed.state.deployments.write().await.values_mut() {
            item.signup_policy = SignupPolicy::from_input(SignupMode::Invitation, &[]).unwrap();
        }
        assert_eq!(closed.sign_in(APP, &ANA).await.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn a_password_account_is_signed_in_by_google_with_the_same_email() {
        let fixture = fixture(SignupMode::Invitation).await;
        let user_id = fixture.password_account(APP, "Ana@Gmail.com").await;
        let signed = fixture.sign_in(APP, &ANA).await;
        assert_eq!(signed.status(), StatusCode::SEE_OTHER, "{}", text(signed).await);
        assert_eq!(fixture.session_user(APP, &signed).await["userId"], user_id);
        assert_eq!(fixture.users(&fixture.deployment(APP).await.id), 1);
    }

    #[tokio::test]
    async fn a_package_moved_to_another_client_still_signs_the_same_person_in() {
        let fixture = fixture(SignupMode::Open).await;
        let first = fixture.sign_in(APP, &ANA).await;
        let user = fixture.session_user(APP, &first).await;
        let (app, other) = (fixture.deployment(APP).await, fixture.deployment(OTHER).await);
        let moved = crate::layout::identity(&fixture.root, &other.id);
        fixture.identity(&app.id).execute("VACUUM INTO ?1", [moved.to_string_lossy().as_ref()]).unwrap();
        for item in fixture.state.deployments.write().await.values_mut() {
            item.signup_policy = SignupPolicy::from_input(SignupMode::Invitation, &[]).unwrap();
        }
        let (cookie, query) = fixture.start(OTHER).await;
        assert_eq!(query["client_id"], OTHER_CLIENT);
        let there = fixture
            .google(OTHER, &cookie, &query, &ANA, "local-test", |c| c["sub"] = json!("a-different-subject"))
            .await;
        assert_eq!(there.status(), StatusCode::SEE_OTHER, "{}", text(there).await);
        assert_eq!(fixture.session_user(OTHER, &there).await["userId"], user["userId"]);
    }

    async fn invite(fixture: &Fixture, email: &str) -> String {
        let deployment = fixture.deployment(APP).await;
        let store = invitations::store(&fixture.state, &deployment).unwrap();
        let user_id = Uuid::new_v4().to_string();
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO app_users (id, email, password_hash, created_at, state) VALUES (?1, ?2, ?3, 0, 'pending')",
                    params![user_id, email, auth::NO_PASSWORD],
                )?;
                let issued = store.issue_challenge(tx, &user_id, email, auth::Purpose::Invitation)?;
                tx.execute(
                    "INSERT INTO app_invitations (id, email, deployment, inviter, user_id, created_user, state, token_hash, created_at, expires_at)
                     VALUES (?1, ?2, ?3, 'owner', ?4, 1, 'pending', ?5, 0, ?6)",
                    params![Uuid::new_v4().to_string(), email, deployment.id, user_id, auth::hash_token(&issued.token), issued.expires_at],
                )?;
                Ok(issued.token)
            })
            .unwrap()
    }

    async fn accept_with_google(fixture: &Fixture, token: &str, person: &Person) -> Response {
        let request = Request::builder()
            .method("POST")
            .uri(START_PATH)
            .header(header::HOST, APP)
            .body(Body::from(json!({"invitation": token}).to_string()))
            .unwrap();
        let started = start(State(fixture.state.clone()), Query(ReturnQuery::default()), request).await;
        assert_eq!(started.status(), StatusCode::OK);
        let cookie = set_cookies(&started).into_iter().next().unwrap();
        let body: Value = serde_json::from_str(&text(started).await).unwrap();
        let url = url::Url::parse(body["result"]["location"].as_str().unwrap()).unwrap();
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
        fixture.google(APP, &cookie, &query, person, "local-test", |_| {}).await
    }

    #[tokio::test]
    async fn the_invitation_page_offers_google_only_when_enabled() {
        use tower::ServiceExt;

        let fixture = fixture(SignupMode::Invitation).await;
        let get_invitation = || {
            invitations::routes().with_state(fixture.state.clone()).oneshot(
                Request::builder().uri("/_konae/invitation").header(header::HOST, APP).body(Body::empty()).unwrap(),
            )
        };

        let enabled = get_invitation().await.unwrap();
        assert_eq!(enabled.status(), StatusCode::OK);
        let button = r#"<button id="google" type="button">Accept with Google</button>"#;
        let page = text(enabled).await;
        assert_eq!(page.matches(button).count(), 1);
        assert!(page.contains(crate::own_page::CSS));
        assert!(!page.contains(crate::own_page::MARKER));

        let hostname = fixture.deployment(APP).await.hostname;
        fixture.state.deployments.write().await.get_mut(&hostname).unwrap().sign_in_methods =
            vec![SignInMethod::Password];
        let disabled = get_invitation().await.unwrap();
        assert_eq!(disabled.status(), StatusCode::OK);
        assert!(!text(disabled).await.contains(button));
    }

    #[tokio::test]
    async fn an_invitation_accepted_with_google_needs_the_invited_email_and_activates_the_account() {
        let fixture = fixture(SignupMode::Invitation).await;
        let token = invite(&fixture, BEA.email).await;
        let wrong = accept_with_google(&fixture, &token, &ANA).await;
        assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
        assert!(text(wrong).await.contains("This invitation is for another email."));
        let pending = fixture.sign_in(APP, &BEA).await;
        assert_eq!(pending.status(), StatusCode::FORBIDDEN);
        let accepted = accept_with_google(&fixture, &token, &BEA).await;
        assert_eq!(accepted.status(), StatusCode::SEE_OTHER, "{}", text(accepted).await);
        let app = fixture.deployment(APP).await;
        let (state, invitation): (String, String) = fixture
            .identity(&app.id)
            .query_row(
                "SELECT u.state, i.state FROM app_users u JOIN app_invitations i ON i.user_id = u.id WHERE u.email = ?1",
                [BEA.email],
                |row| Ok((row.get(0)?, row.get(1)?)),
).unwrap();
        assert_eq!((state.as_str(), invitation.as_str()), ("active", "accepted"));
        assert_eq!(accept_with_google(&fixture, &token, &BEA).await.status(), StatusCode::GONE);
        assert_eq!(fixture.sign_in(APP, &BEA).await.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn google_invitation_replaces_the_password_of_a_pending_unverified_account() {
        let mut fixture = fixture(SignupMode::Invitation).await;
        let app = fixture.deployment(APP).await;
        let old_password = "local fixture password";
        let local = AuthService::open_in(
            layout::identity(&fixture.root, &app.id),
            &auth::deployment_scope(&app.id),
            auth::Verification::Local,
        )
        .unwrap();
        let original = local.signup(BEA.email, old_password).unwrap();
        let mailbox = Arc::new(accounts::MemoryMailbox::default());
        fixture.state.accounts.mail = Some(mailbox.clone());
        let inviter = invitations::Inviter { id: "owner".into(), email: None };
        invitations::run(
            &fixture.state,
            &app,
            &inviter,
            "app_invitations_create",
            &json!({
            "emails":[BEA.email], "idempotencyKey":"google-invitation" }),
        )
        .await
        .unwrap();
        let token = mailbox.0.lock().unwrap()[0].link.split_once('=').unwrap().1.to_owned();
        let accepted = accept_with_google(&fixture, &token, &BEA).await;
        let status = accepted.status();
        assert_eq!(status, StatusCode::SEE_OTHER, "{}", text(accepted).await);
        let auth = accounts::app_store(&fixture.state, &app).unwrap();
        let stored: (String, String, i64) = auth
            .read(|db| {
                Ok(db.query_row("SELECT id, state, verified_at FROM app_users WHERE email=?1", [BEA.email], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?)
            })
            .unwrap();
        assert_eq!(stored.0, original.user.user_id);
        assert_eq!(stored.1, "active");
        assert!(stored.2 > 0);
        assert!(matches!(auth.login(BEA.email, old_password), Err(AuthError::InvalidCredentials)));
        assert!(auth.authenticate(Some(&original.token)).unwrap().is_none());
    }

    #[tokio::test]
    async fn an_app_without_google_turned_on_or_without_its_client_offers_none() {
        let fixture = fixture(SignupMode::Open).await;
        let start = |state: AppState| async move {
            let request = Request::builder().uri(START_PATH).header(header::HOST, APP).body(Body::empty()).unwrap();
            start(State(state), Query(ReturnQuery::default()), request).await
        };
        for item in fixture.state.deployments.write().await.values_mut() {
            item.sign_in_methods = vec![SignInMethod::Password];
        }
        let response = start(fixture.state.clone()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(text(response).await.contains(&escape(NOT_ON)));
        for item in fixture.state.deployments.write().await.values_mut() {
            item.sign_in_methods = vec![SignInMethod::Password, SignInMethod::Google];
        }
        let app = fixture.deployment(APP).await;
        http::secrets_store(&fixture.state.data_root, &app.id)
            .unwrap()
            .execute("DELETE FROM secrets WHERE name = ?1", [CLIENT_SECRET])
            .unwrap();
        assert!(!offered(&fixture.state, &app));
        assert_eq!(client_set(&fixture.state, &app).unwrap(), ClientSet { id: true, secret: false });
        assert!(text(start(fixture.state.clone()).await).await.contains(&escape(NOT_ON)));
        std::fs::write(crate::layout::secrets(&fixture.state.data_root, &app.id), [b'x'; 8192]).unwrap();
        assert!(client_set(&fixture.state, &app).is_err());
        assert!(!offered(&fixture.state, &app));
    }

    #[tokio::test]
    async fn test_mode_refuses_google_start_and_callback_without_contacting_google() {
        let mut fixture = fixture(SignupMode::Open).await;
        fixture.state.execution_mode = crate::execution::ExecutionMode::Test;
        let app = fixture.deployment(APP).await;
        assert!(!offered(&fixture.state, &app));
        let request = Request::builder().uri(START_PATH).header(header::HOST, APP).body(Body::empty()).unwrap();
        assert_eq!(
            start(State(fixture.state.clone()), Query(ReturnQuery::default()), request).await.status(),
            StatusCode::FORBIDDEN
        );
        let response = super::callback(
            State(fixture.state.clone()),
            headers(APP, None),
            Query(CallbackQuery { code: Some("code".into()), state: Some("state".into()), error: None }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(fixture.fake.key_fetches.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_test_issuer_needs_local_http() {
        assert!(
            local_http("http://localhost:8790")
                && local_http("http://127.0.0.1:9")
                && local_http("http://app.localhost")
        );
        assert!(
            !local_http("https://localhost")
                && !local_http("http://example.com")
                && !local_http("http://localhost.example.com")
        );
        assert_eq!(Google::real().key_endpoint(), "https://www.googleapis.com/oauth2/v3/certs");
    }
}
