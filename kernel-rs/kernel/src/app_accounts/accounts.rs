
use crate::*;
use auth::{
    AuthSession, IssuedChallenge, NewPassword, Purpose, Verification,
    deployment_scope,
};

#[derive(Clone)]
pub struct AccountSettings {
    pub verification: Verification,
    pub mail: Option<Arc<dyn AccountMail>>,
    pub queue: Option<Arc<mail::MailQueue>>,
    pub google: Arc<google::Google>,
}

impl AccountSettings {
    #[cfg(any(test, feature = "testing"))]
    pub fn local() -> Self {
        Self {
            verification: Verification::Local,
            mail: None,
            queue: None,
            google: Arc::new(google::Google::real()),
        }
    }

    pub fn from_env(data_root: &Path, mail_key: &str, public_origin: &str, installation: &crate::installation::Installation, mode: crate::execution::ExecutionMode) -> Result<Self> {
        let verification = Verification::from_env().map_err(anyhow::Error::msg)?;
        let queue = mail::MailQueue::from_env(data_root, mail_key, installation, mode.is_test())?;
        let google = Arc::new(google::Google::from_env(public_origin)?);
        Ok(Self { verification, mail: None, queue, google })
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccountMessage {
    pub to: String,
    pub purpose: Purpose,
    pub scope: String,
    pub link: String,
    pub expires_at: i64,
}

pub trait AccountMail: Send + Sync {
    fn deliver(&self, message: &AccountMessage) -> Result<()>;
}

pub struct DevelopmentMailbox {
    path: PathBuf,
    lock: std::sync::Mutex<()>,
}

impl DevelopmentMailbox {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: std::sync::Mutex::new(()),
        }
    }
}

impl AccountMail for DevelopmentMailbox {
    fn deliver(&self, message: &AccountMessage) -> Result<()> {
        self.append(message)
    }
}

impl DevelopmentMailbox {
    pub fn append(&self, message: &impl Serialize) -> Result<()> {
        use std::io::Write;
        let _guard = self.lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&self.path)?.write_all(&line)?;
        Ok(())
    }
}

#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
pub struct MemoryMailbox(pub std::sync::Mutex<Vec<AccountMessage>>);

#[cfg(any(test, feature = "testing"))]
impl AccountMail for MemoryMailbox {
    fn deliver(&self, message: &AccountMessage) -> Result<()> {
        self.0.lock().unwrap().push(message.clone());
        Ok(())
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/_konae/account", get(app_account_page))
        .route("/_konae/auth/verify", post(app_verify))
        .route("/_konae/auth/reset", post(app_reset))
        .route("/_konae/auth/recover", post(app_recover))
}

const LINK_SENT: &str = "If this email can use the app, a link is on its way. Open it to choose your password.";

pub const SIGNUP_HINT: &str = "Email or password is incorrect. If you signed up with this email in this browser, open the link we emailed to choose your password first.";

pub const SIGNUP_HINT_LOCAL: &str = "Email or password is incorrect. If you signed up with this email in this browser, open your confirmation link to choose your password first. This installation sends no email, so the link is in the mailbox.jsonl file on its server.";
pub const SIGNUP_HINT_TEST_LOCAL: &str = "Email or password is incorrect. If you signed up with this email in this browser, open your confirmation link to choose your password first. Local test email goes to mail-testbox.jsonl in this app's data directory.";

pub fn signup_hint(state: &AppState) -> &'static str {
    if state.accounts.queue.as_ref().is_some_and(|queue| queue.local_mailbox().is_some()) {
        if state.execution_mode.is_test() { SIGNUP_HINT_TEST_LOCAL } else { SIGNUP_HINT_LOCAL }
    } else { SIGNUP_HINT }
}

pub fn pending_message(state: &AppState, invited: bool) -> String {
    let mailbox = state.accounts.queue.as_ref().and_then(|queue| queue.local_mailbox());
    let mailbox_name = mailbox.as_deref().and_then(Path::file_name).and_then(|name| name.to_str()).unwrap_or(mail::MAILBOX_FILE);
    let local = mailbox.is_some();
    match (invited, local) {
        (false, false) => AuthError::AccountPending.to_string(),
        (true, false) => "An invitation to this app is waiting for this email. Open the link in the invitation email to choose your password, or ask the app's owner to resend it.".into(),
        (true, true) => format!("An invitation to this app is waiting for this email. This installation sends no email, so the invitation link is in the {mailbox_name} file on its server. Ask the app's owner for the link; resending the invitation hands it to them."),
        (false, true) => format!("Confirm your email before signing in. This installation sends no email, so confirmation links go to the {mailbox_name} file on its server, not to you. Ask for a new link, then ask the installation's operator to read it from that file."),
    }
}

pub async fn invitation_pending(state: &AppState, deployment: &Deployment, email: &str) -> bool {
    let Ok(email) = auth::normalize_email(email) else { return false };
    let auth = app_store(state, deployment);
    tokio::task::spawn_blocking(move || {
        auth.and_then(|auth| {
            auth.read(|db| {
                Ok(db
                    .query_row("SELECT 1 FROM app_invitations WHERE email = ?1 AND state = 'pending'", [&email], |_| Ok(()))
                    .optional()?
                    .is_some())
            })
        })
        .unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

fn signup_hint_name(state: &AppState) -> &'static str {
    if state.public_origin.starts_with("https://") { "__Host-konae_signup" } else { "konae_signup" }
}

fn signup_hint_value(deployment: &Deployment, email: &str) -> Option<String> {
    let email = auth::normalize_email(email).ok()?.to_lowercase();
    Some(auth::hash_token(&format!("{}\n{email}", deployment.id)))
}

pub fn signup_hint_cookie(state: &AppState, deployment: &Deployment, email: &str) -> Option<HeaderValue> {
    let value = signup_hint_value(deployment, email)?;
    let name = signup_hint_name(state);
    let secure = if name.starts_with("__Host-") { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
        auth::VERIFICATION_TTL_SECONDS
    ))
    .ok()
}

pub fn signup_hint_applies(state: &AppState, deployment: &Deployment, headers: &HeaderMap, email: &str) -> bool {
    let Some(expected) = signup_hint_value(deployment, email) else { return false };
    let name = signup_hint_name(state);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|part| part.trim().strip_prefix(name)?.strip_prefix('='))
        .any(|value| value == expected)
}

pub fn app_store(state: &AppState, deployment: &Deployment) -> Result<AuthService, AuthError> {
    open_app_store(&state.data_root, &deployment.id, state.accounts.verification)
}

pub(super) fn open_app_store(root: &Path, deployment: &str, verification: Verification) -> Result<AuthService, AuthError> {
    AuthService::open_in(crate::layout::identity(root, deployment), &deployment_scope(deployment), verification)
}

#[derive(Clone)]
pub enum Outbox {
    Queue(Arc<mail::MailQueue>),
    Direct(Arc<dyn AccountMail>),
}

pub fn mail(state: &AppState) -> Result<Outbox, AuthError> {
    match (&state.accounts.queue, &state.accounts.mail) {
        (Some(queue), _) => Ok(Outbox::Queue(queue.clone())),
        (None, Some(mail)) => Ok(Outbox::Direct(mail.clone())),
        (None, None) => Err(AuthError::MailUnavailable),
    }
}

pub struct Delivery {
    pub email: String,
    pub client: Option<std::net::IpAddr>,
    pub scope: String,
    pub creator: Option<String>,
    pub app_name: String,
    pub inviter: Option<String>,
    pub page: String,
}

pub async fn issue_and_send(
    outbox: Outbox,
    delivery: Delivery,
    issue: impl FnOnce(Option<&dyn auth::ChallengeOutbox>) -> Result<Option<IssuedChallenge>, AuthError> + Send + 'static,
) -> Result<Option<String>, AuthError> {
    match outbox {
        Outbox::Queue(queue) => {
            let recipient = delivery.email.trim().to_lowercase();
            let admitted = queue.clone();
            let (scope, creator) = (delivery.scope.clone(), delivery.creator.clone());
            blocking(move || {
                admitted.admit(&mail::Admission {
                    recipient: &recipient,
                    client: delivery.client,
                    scope: &scope,
                    creator: creator.as_deref(),
                })
            })
            .await?;
            let worker = queue.clone();
            let issued = blocking(move || {
                let outbox = queue.outbox(
                    &delivery.scope,
                    delivery.creator.as_deref(),
                    &delivery.app_name,
                    delivery.inviter.as_deref(),
                    &delivery.page,
                );
                issue(Some(&outbox))
            })
            .await?;
            worker.wake();
            Ok(issued.map(|challenge| challenge.user_id))
        }
        Outbox::Direct(mail) => {
            let issued = blocking(move || issue(None)).await?;
            match issued {
                Some(challenge) => {
                    let user_id = challenge.user_id.clone();
                    send(&*mail, challenge, &delivery.page)?;
                    Ok(Some(user_id))
                }
                None => Ok(None),
            }
        }
    }
}

pub fn project_creator(state: &AppState, project_id: &str) -> Option<String> {
    (state.installation.mail_group)(&state.data_root, project_id)
}

fn app_delivery(state: &AppState, deployment: &Deployment, email: &str, client: std::net::IpAddr) -> Delivery {
    Delivery {
        email: email.to_owned(),
        client: Some(client),
        scope: deployment_scope(&deployment.id),
        creator: Some(project_creator(state, &deployment.project_id).unwrap_or_else(|| "operator".into())),
        app_name: deployment.project_name.clone(),
        inviter: None,
        page: format!("{}/_konae/account", crate::domain::app_url(state, deployment)),
    }
}

pub fn mail_ready(state: &AppState) -> Result<(), AuthError> {
    mail(state).map(|_| ())
}

pub async fn deliver_issued(
    state: &AppState,
    deployment: &Deployment,
    challenge: IssuedChallenge,
    page: String,
    client: Option<std::net::IpAddr>,
    inviter: Option<String>,
) -> Result<(), AuthError> {
    let mut delivery = app_delivery(state, deployment, &challenge.email, std::net::Ipv4Addr::UNSPECIFIED.into());
    delivery.client = client;
    delivery.page = page;
    delivery.inviter = inviter;
    let auth = app_store(state, deployment)?;
    issue_and_send(mail(state)?, delivery, move |outbox| {
        if let Some(outbox) = outbox {
            auth.record_issued(outbox, &challenge)?;
        }
        Ok(Some(challenge))
    })
    .await
    .map(|_| ())
}

fn send(mail: &dyn AccountMail, challenge: IssuedChallenge, page: &str) -> Result<(), AuthError> {
    let message = AccountMessage {
        link: format!("{page}#{}={}", challenge.purpose.as_str(), challenge.token),
        to: challenge.email,
        purpose: challenge.purpose,
        scope: challenge.scope,
        expires_at: challenge.expires_at,
    };
    mail.deliver(&message).map_err(|error_value| {
        eprintln!("Account email for {} failed: {error_value}", message.scope);
        AuthError::MailUnavailable
    })
}

fn current_deployment_admits(deployments: &HashMap<String, Deployment>, id: &str, email: &str) -> bool {
    deployments
        .values()
        .find(|current| current.id == id)
        .is_some_and(|current| current.signup_policy.allows(email))
}

pub async fn signup_app(
    state: &AppState,
    deployment: &Deployment,
    email: &str,
    client: std::net::IpAddr,
) -> Result<(), AuthError> {
    let email = auth::normalize_email(email)?;
    let mail = mail(state)?;
    if !deployment.signup_policy.allows(&email) {
        return Err(AuthError::SignupClosed);
    }
    let _identity_guard = database_lock(state, &format!("identity:{}", deployment.id)).await;
    if !current_deployment_admits(&*state.deployments.read().await, &deployment.id, &email) {
        return Err(AuthError::SignupClosed);
    }
    let auth = app_store(state, deployment)?;
    let delivery = app_delivery(state, deployment, &email, client);
    issue_and_send(mail, delivery, move |outbox| auth.request_signup_with(&email, outbox, |_, _| Ok(()))).await?;
    Ok(())
}

pub async fn recover_app(
    state: &AppState,
    deployment: &Deployment,
    email: &str,
    client: std::net::IpAddr,
) -> Result<(), AuthError> {
    let mail = mail(state)?;
    let email = email.to_owned();
    let _identity_guard = database_lock(state, &format!("identity:{}", deployment.id)).await;
    let auth = app_store(state, deployment)?;
    let delivery = app_delivery(state, deployment, &email, client);
    issue_and_send(mail, delivery, move |outbox| auth.request_recovery_with(&email, outbox)).await?;
    Ok(())
}

pub async fn complete_app(
    state: &AppState,
    deployment: &Deployment,
    purpose: Purpose,
    token: &str,
    password: &str,
) -> Result<AuthSession, AuthError> {
    let password = password.to_owned();
    let chosen = blocking(move || NewPassword::prepare(&password)).await?;
    let _identity_guard = database_lock(state, &format!("identity:{}", deployment.id)).await;
    let deployments = state.deployments.read().await.clone();
    let id = deployment.id.clone();
    let auth = app_store(state, deployment)?;
    let token = token.to_owned();
    let session = blocking(move || {
        auth.complete_challenge(purpose, &token, chosen, |email| {
            current_deployment_admits(&deployments, &id, email)
        })
    })
    .await?;
    let operation = if purpose == Purpose::Recovery { crate::usage::Operation::Login } else { crate::usage::Operation::Signup };
    crate::usage::count(&state.data_root, &deployment.id, operation);
    Ok(session)
}

#[derive(Deserialize)]
pub struct ChallengeAnswer {
    pub token: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct RecoveryRequest {
    pub email: String,
}

pub(super) async fn read_account_json<T: serde::de::DeserializeOwned>(
    request: Request, too_large: &str, malformed: &str,
) -> std::result::Result<T, Response> {
    let bytes = axum::body::to_bytes(request.into_body(), 4096)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, too_large))?;
    serde_json::from_slice(&bytes).map_err(|_| error(StatusCode::BAD_REQUEST, malformed))
}

pub async fn read_body<T: serde::de::DeserializeOwned>(
    state: &AppState,
    request: Request,
    scope: &str,
    key: impl FnOnce(&T) -> String,
) -> std::result::Result<(T, std::net::IpAddr), Response> {
    let headers = request.headers().clone();
    if !same_origin(&headers) {
        return Err(error(StatusCode::FORBIDDEN, "Cross-origin account request rejected."));
    }
    let peer = crate::request_peer(&request);
    let body = read_account_json(request, "Account request is too large.", "Account request is missing a field.").await?;
    let client = state.guards.client_ip(peer, &headers);
    state
        .guards
        .auth_attempt(scope, client, &key(&body))
        .map_err(too_many_attempts)?;
    Ok((body, client))
}

pub fn link_sent() -> Response {
    let mut response = (
        StatusCode::ACCEPTED,
        Json(json!({"result": {"status": "link-sent", "message": LINK_SENT}})),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub fn app_session_cookie(cookie_name: &str, session: &AuthSession) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{cookie_name}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        session.token,
        auth::SESSION_TTL_SECONDS,
        crate::cookie_secure(cookie_name)
    ))
    .unwrap()
}

pub fn app_session_response(cookie_name: &str, session: AuthSession) -> Response {
    let cookie = app_session_cookie(cookie_name, &session);
    let mut response =
        Json(json!({"result": {"user": session.user, "expiresAt": session.expires_at}})).into_response();
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub async fn runtime_tool(
    state: &AppState,
    headers: &HeaderMap,
    client: std::net::IpAddr,
    name: &str,
    arguments: &Value,
) -> Result<(Value, Option<HeaderValue>)> {
    let deployment = deployment_for(state, headers)
        .await
        .ok_or_else(|| anyhow::anyhow!("Deployment not found."))?;
    state.app_recovery.allow_store_change(&deployment.id, "change app identity or challenges")?;
    let text = |key: &str| arguments[key].as_str().unwrap_or("").to_owned();
    let limit_key = if name == "auth_signup" || name == "auth_recover" { text("email") } else { "account-link".into() };
    if state.guards.auth_attempt(&deployment.id, client, &limit_key).is_err() {
        anyhow::bail!("Too many sign-in attempts. Try again later.");
    }
    let signed_in = |session: AuthSession| {
        let cookie = app_session_cookie(&app_cookie_name(state, &deployment.id, headers), &session);
        (json!({"user": session.user, "expiresAt": session.expires_at}), Some(cookie))
    };
    let sent = || (json!({"status": "link-sent", "message": LINK_SENT}), None);
    let outcome = match name {
        "auth_signup" if state.accounts.verification == Verification::Required => {
            let hint = signup_hint_cookie(state, &deployment, &text("email"));
            signup_app(state, &deployment, &text("email"), client)
                .await
                .map(|()| (json!({"status": "link-sent", "message": LINK_SENT}), hint))
        }
        "auth_signup" => signup_app_unverified(state, &deployment, &text("email"), &text("password"))
            .await
            .map(signed_in),
        "auth_recover" => recover_app(state, &deployment, &text("email"), client).await.map(|()| sent()),
        "auth_verify" => complete_app(state, &deployment, Purpose::Verification, &text("token"), &text("password"))
            .await
            .map(signed_in),
        "auth_reset" => complete_app(state, &deployment, Purpose::Recovery, &text("token"), &text("password"))
            .await
            .map(signed_in),
        _ => anyhow::bail!("Unknown account tool."),
    };
    outcome.map_err(|error_value| anyhow::anyhow!(error_value.to_string()))
}

async fn signup_app_unverified(
    state: &AppState,
    deployment: &Deployment,
    email: &str,
    password: &str,
) -> Result<AuthSession, AuthError> {
    let (email, password) = (email.to_owned(), password.to_owned());
    let account = blocking(move || auth::NewAccount::prepare(&email, &password)).await?;
    let requested = account.email().to_owned();
    if !deployment.signup_policy.allows(&requested) {
        return Err(AuthError::SignupClosed);
    }
    let _identity_guard = database_lock(state, &format!("identity:{}", deployment.id)).await;
    if !current_deployment_admits(&*state.deployments.read().await, &deployment.id, &requested) {
        return Err(AuthError::SignupClosed);
    }
    let auth = app_store(state, deployment)?;
    let session = blocking(move || auth.create_account(account)).await?;
    crate::usage::count(&state.data_root, &deployment.id, crate::usage::Operation::Signup);
    Ok(session)
}

async fn app_account_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if deployment_for(&state, &headers).await.is_none() {
        return error(StatusCode::NOT_FOUND, "Konae deployment not found.");
    }
    html_page(APP_ACCOUNT_PAGE)
}

async fn app_verify(State(state): State<AppState>, request: Request) -> Response {
    app_complete(state, request, Purpose::Verification).await
}

async fn app_reset(State(state): State<AppState>, request: Request) -> Response {
    app_complete(state, request, Purpose::Recovery).await
}

async fn app_complete(state: AppState, request: Request, purpose: Purpose) -> Response {
    password_challenge(&state, request, "change app identity or challenges", async |state, deployment, answer| {
        complete_app(state, deployment, purpose, &answer.token, &answer.password).await
    }).await
}

pub(super) async fn password_challenge(
    state: &AppState,
    request: Request,
    operation: &str,
    apply: impl AsyncFnOnce(&AppState, &Deployment, &ChallengeAnswer) -> Result<AuthSession, AuthError>,
) -> Response {
    let Some(deployment) = deployment_for(state, request.headers()).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if let Err(failure) = state.app_recovery.allow_store_change(&deployment.id, operation) {
        return error(StatusCode::CONFLICT, &failure.to_string());
    }
    let cookie_name = app_cookie_name(state, &deployment.id, request.headers());
    let answer = match read_body(state, request, &deployment.id, |_| "account-link".into()).await {
        Ok((answer, _)) => answer,
        Err(response) => return response,
    };
    match apply(state, &deployment, &answer).await {
        Ok(session) => app_session_response(&cookie_name, session),
        Err(error_value) => auth_error(error_value),
    }
}

async fn app_recover(State(state): State<AppState>, request: Request) -> Response {
    let Some(deployment) = deployment_for(&state, request.headers()).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if let Err(failure) = state.app_recovery.allow_store_change(&deployment.id, "change app identity or challenges") {
        return error(StatusCode::CONFLICT, &failure.to_string());
    }
    let (input, client): (RecoveryRequest, _) =
        match read_body(&state, request, &deployment.id, |input: &RecoveryRequest| input.email.clone()).await {
            Ok(input) => input,
            Err(response) => return response,
        };
    match recover_app(&state, &deployment, &input.email, client).await {
        Ok(()) => link_sent(),
        Err(error_value) => auth_error(error_value),
    }
}

pub fn html_page(body: impl Into<Body>) -> Response {
    let mut response = (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Into::<Body>::into(body),
    )
        .into_response();
    response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
    response
}

const APP_ACCOUNT_PAGE: &str = crate::own_page::inline_stylesheet!(
    r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><title>Your account</title>"#,
    r#"<link rel="icon" href="data:,">
<main><h1 id="title">Reset your password</h1><p id="note">Enter the email of your account. If it can use this app, we send a link to choose a new password.</p>
<form id="recover"><label>Email <input name="email" type="email" required autocomplete="email"></label><button>Send link</button></form>
<form id="answer" hidden><label>New password <input name="password" type="password" minlength="8" required autocomplete="new-password"></label><button id="confirm">Confirm</button></form>
<p id="error" role="alert"></p><p><a id="login" href="/_konae/login">Back to sign in</a></p></main>
<script>
const match=/^\/p\/([^\/]+)(\/|$)/.exec(location.pathname);const prefix=match?'/p/'+match[1]:'';const at=path=>prefix+path;document.querySelector('#login').href=at('/_konae/login');
const params=new URLSearchParams(location.hash.slice(1));const purpose=params.has('verification')?'verification':params.has('recovery')?'recovery':null;const token=purpose&&params.get(purpose);
const $=s=>document.querySelector(s);
if(token){history.replaceState(null,'',location.pathname);$('#recover').hidden=true;$('#answer').hidden=false;$('#title').textContent=purpose==='verification'?'Confirm your email':'Choose a new password';$('#note').textContent=purpose==='verification'?'Choose the password for your account. Confirming activates it.':'Your other sessions end when you confirm.';}
async function post(path,body){const r=await fetch(path,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});const b=await r.json().catch(()=>({}));if(!r.ok)throw Error(b.error||'Request failed.');return {status:r.status,body:b};}
$('#recover').addEventListener('submit',async e=>{e.preventDefault();try{const r=await post(at('/_konae/auth/recover'),{email:new FormData(e.currentTarget).get('email')});$('#note').textContent=r.body.result.message;$('#error').textContent='';}catch(x){$('#error').textContent=x.message}});
$('#answer').addEventListener('submit',async e=>{e.preventDefault();try{await post(at(purpose==='verification'?'/_konae/auth/verify':'/_konae/auth/reset'),{token,password:new FormData(e.currentTarget).get('password')});location.replace(at('/'));}catch(x){$('#error').textContent=x.message}});
</script></html>"#
);

#[cfg(any(test, feature = "testing"))]
#[allow(dead_code, unused_imports)]
pub mod tests;
