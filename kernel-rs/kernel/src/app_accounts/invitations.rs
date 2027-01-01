use super::identity::writable_identity_deployment;
use crate::*;
use accounts::app_store;
use auth::{AuthSession, IssuedChallenge, NewPassword, Purpose};
use rusqlite::params;

pub const MAX_BATCH: usize = 50;
pub const MAX_PAGE: usize = 100;
const IDEMPOTENCY_SECONDS: i64 = 7 * 24 * 60 * 60;
pub const LOCAL_MAILBOX_INVITATION: &str = "No email left this server. The development mail transport writes the invitation to mailbox.jsonl in the Kernel's data directory instead of sending it. Send acceptUrl to the person yourself; it works once.";
pub const TEST_MAILBOX_INVITATION: &str = "Local test email stays in mail-testbox.jsonl in the app's data directory. Send acceptUrl to the person yourself; it works once.";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/_konae/invitation", get(invitation_page))
        .route("/_konae/auth/invitation", post(inspect_route))
        .route("/_konae/auth/accept", post(accept_route))
}

fn install(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS app_invitations (
           id TEXT PRIMARY KEY,
           email TEXT NOT NULL COLLATE NOCASE,
           deployment TEXT NOT NULL,
           inviter TEXT NOT NULL,
           user_id TEXT,
           created_user INTEGER NOT NULL DEFAULT 0,
           state TEXT NOT NULL CHECK (state IN ('pending', 'accepted', 'revoked')),
           token_hash TEXT,
           created_at INTEGER NOT NULL,
           expires_at INTEGER NOT NULL,
           sends INTEGER NOT NULL DEFAULT 0,
           delivery TEXT NOT NULL DEFAULT 'not-sent' CHECK (delivery IN ('not-sent', 'queued', 'failed')),
           accepted_at INTEGER,
           revoked_at INTEGER);
         CREATE TABLE IF NOT EXISTS app_account_names (
           user_id TEXT PRIMARY KEY REFERENCES app_users(id) ON DELETE CASCADE,
           name TEXT NOT NULL);
         CREATE UNIQUE INDEX IF NOT EXISTS app_invitations_one_pending ON app_invitations(email) WHERE state = 'pending';
         CREATE INDEX IF NOT EXISTS app_invitations_created ON app_invitations(created_at, id);
         CREATE TABLE IF NOT EXISTS app_invitation_requests (
           inviter TEXT NOT NULL,
           key TEXT NOT NULL,
           request TEXT NOT NULL,
           response TEXT NOT NULL,
           created_at INTEGER NOT NULL,
           PRIMARY KEY (inviter, key)
         );",
    )
}

pub fn forget_tokens(connection: &Connection) -> rusqlite::Result<()> {
    install(connection)?;
    connection.execute_batch(
        "UPDATE app_invitations SET token_hash = NULL, delivery = 'not-sent' WHERE token_hash IS NOT NULL;
         DELETE FROM app_invitation_requests;",
    )
}

pub(super) fn cancel_pending(db: &Connection, user: &str, now: i64) -> Result<()> {
    if crate::table_exists(db, "app_invitations")? {
        db.execute(
            "UPDATE app_invitations SET state='revoked', revoked_at=?2, token_hash=NULL
             WHERE user_id=?1 AND state='pending'",
            params![user, now],
        )?;
    }
    db.execute("DELETE FROM account_challenges WHERE user_id=?1 AND consumed_at IS NULL", [user])?;
    Ok(())
}

pub fn store(state: &AppState, deployment: &Deployment) -> Result<AuthService, AuthError> {
    let auth = app_store(state, deployment)?;
    auth.read(|connection| install(connection).map_err(AuthError::Storage))?;
    Ok(auth)
}

pub async fn inspect(state: &AppState, deployment: &Deployment, token: &str) -> Result<Value, AuthError> {
    state
        .app_recovery
        .allow_store_change(&deployment.id, "read app invitation challenges")
        .map_err(|_| AuthError::InvalidChallenge)?;
    let auth = store(state, deployment)?;
    let token_hash = auth::hash_token(token);
    let scope = auth::deployment_scope(&deployment.id);
    let found: Option<(String, String)> = blocking(move || {
        auth.read(|connection| {
            connection
                .query_row(
                    "SELECT u.email, u.state FROM account_challenges c
                     JOIN app_users u ON u.id = c.user_id
                     JOIN app_invitations i ON i.token_hash = c.token_hash AND i.state = 'pending'
                     WHERE c.token_hash = ?1 AND c.purpose = 'invitation' AND c.scope = ?2
                       AND c.consumed_at IS NULL AND c.expires_at > ?3",
                    params![token_hash, scope, auth::now_seconds()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(Into::into)
        })
    })
    .await?;
    let Some((email, account)) = found else {
        return Err(AuthError::InvalidChallenge);
    };
    let status = match account.as_str() {
        "active" => "existing-account",
        "suspended" => return Err(AuthError::AccountSuspended),
        _ if !deployment.signup_policy.allows_invitation(&email) => "signup-closed",
        _ => "new-account",
    };
    Ok(json!({"email": email, "app": deployment.project_name, "status": status}))
}

pub async fn accept(
    state: &AppState,
    deployment: &Deployment,
    token: &str,
    password: &str,
) -> Result<AuthSession, AuthError> {
    state
        .app_recovery
        .allow_store_change(&deployment.id, "accept an app invitation")
        .map_err(|_| AuthError::InvalidChallenge)?;
    let password = password.to_owned();
    let chosen = blocking(move || NewPassword::prepare(&password)).await?;
    let _identity_guard = database_lock(state, &format!("identity:{}", deployment.id)).await;
    let auth = store(state, deployment)?;
    let deployments = state.deployments.clone();
    let id = deployment.id.clone();
    let token = token.to_owned();
    let session = blocking(move || {
        accept_in(&auth, &token, chosen, |email| {
            deployments.blocking_read().by_id(&id).is_some_and(|current| {
                !super::policy::passkeys_only(current) && current.signup_policy.allows_invitation(email)
            })
        })
    })
    .await?;
    crate::usage::count(&state.data_root, &deployment.id, crate::usage::Operation::Signup);
    Ok(session)
}

fn accept_in(
    auth: &AuthService,
    token: &str,
    chosen: NewPassword,
    admits: impl FnOnce(&str) -> bool,
) -> Result<AuthSession, AuthError> {
    auth.complete_challenge_with(Purpose::Invitation, token, chosen, admits, mark_accepted)
}

pub fn mark_accepted(transaction: &Connection, user_id: &str, token_hash: &str) -> Result<(), AuthError> {
    let marked = transaction.execute(
        "UPDATE app_invitations SET state = 'accepted', accepted_at = ?1, user_id = ?2, token_hash = NULL
             WHERE token_hash = ?3 AND state = 'pending'",
        params![auth::now_seconds(), user_id, token_hash],
    )?;
    if marked == 1 { Ok(()) } else { Err(AuthError::InvalidChallenge) }
}

#[derive(Deserialize)]
struct TokenInput {
    token: String,
}

async fn inspect_route(State(state): State<AppState>, request: Request) -> Result<Response, Response> {
    let deployment = writable_identity_deployment(
        &state,
        request.headers(),
        "Deployment not found.",
        "read app invitation challenges",
    )
    .await?;
    let (input, _): (TokenInput, _) =
        accounts::read_body(&state, request, &deployment.id, |_| "account-link".into()).await?;
    inspect(&state, &deployment, &input.token)
        .await
        .map(|value| crate::security::no_store(Json(json!({"result": value}))))
        .map_err(auth_error)
}

async fn accept_route(State(state): State<AppState>, request: Request) -> Response {
    accounts::password_challenge(&state, request, "accept an app invitation", async |state, deployment, answer| {
        accept(state, deployment, &answer.token, &answer.password).await
    })
    .await
    .into_response()
}

async fn invitation_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(deployment) = deployment_for(&state, &headers).await else {
        return error(StatusCode::NOT_FOUND, "Konae deployment not found.");
    };
    if let Some(own) = super::screens::replaced(&state, &deployment, super::screens::INVITATION, "").await {
        return own;
    }
    let password = !super::policy::passkeys_only(&deployment);
    let passkey = super::passkeys::selected_origin(&state, &deployment, &headers).is_some();
    let methods = [
        if password { PASSWORD_ACCEPT } else { "" },
        if google::offered_here(&state, &deployment, &headers) { r#"<button id="google" type="button">Accept with Google</button>"# } else { "" },
        if passkey { r#"<button id="passkey" type="button">Accept with a passkey</button><p id="passkey-error" role="alert"></p>"# } else { "" },
    ].concat();
    let note = match (password, passkey) {
        (true, false) => "Choose the password for your account. Accepting activates it and signs you in.",
        (true, true) => {
            "Choose a password, or accept with a passkey and use your fingerprint, face or device PIN instead. Accepting activates your account and signs you in."
        }
        (false, false) => "This address of the app cannot create passkeys. Ask whoever invited you for a new link.",
        (false, true) => {
            "Confirm with your fingerprint, face or device PIN. That creates the passkey you sign in with."
        }
    };
    let script = if passkey { concat!("<script>", include_str!("passkeys.js"), "</script>") } else { "" };
    accounts::account_link_page(
        INVITATION_PAGE.replace("{{methods}}", &methods).replace("{{note}}", note).replace("{{passkeys}}", script),
    )
}

const PASSWORD_ACCEPT: &str = r#"<label>Choose a password, at least 8 characters <input name="password" type="password" minlength="8" required autocomplete="new-password"></label><button>Accept and enter</button>"#;

const INVITATION_PAGE: &str = crate::own_page::inline_stylesheet!(
    r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><title>Your invitation</title>"#,
    r#"<link rel="icon" href="data:,">
<main><h1 id="title">Your invitation</h1><p id="note">Checking your invitation.</p>
<form id="accept" hidden><label>Email <input id="email" type="email" readonly></label>{{methods}}</form>
<p id="error" role="alert"></p><p><a id="signin" href="/_konae/login">Sign in instead</a></p></main>
{{passkeys}}<script>
const token=new URLSearchParams(location.hash.slice(1)).get('invitation');const $=s=>document.querySelector(s);const pathMatch=/^\/p\/([^\/]+)(\/|$)/.exec(location.pathname);const prefix=pathMatch?'/p/'+pathMatch[1]:'';$('#signin').href=prefix+'/_konae/login';
async function post(path,body){const r=await fetch(path,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});const b=await r.json().catch(()=>({}));if(!r.ok)throw Error(b.error||'Request failed.');return b.result;}
if(!token){$('#note').textContent='This page needs the link from your invitation email.';}else{history.replaceState(null,'',location.pathname);post(prefix+'/_konae/auth/invitation',{token}).then(r=>{$('#title').textContent='Join '+r.app;$('#email').value=r.email;if(r.status==='existing-account'){$('#note').textContent='This email already has an account here. Sign in instead.';return}if(r.status==='signup-closed'){$('#note').textContent='This app is not accepting new accounts right now. Ask whoever invited you.';return}$('#note').textContent='{{note}}';$('#accept').hidden=false;},x=>{$('#note').textContent='';$('#error').textContent=x.message});}
$('#google')?.addEventListener('click',async()=>{try{const r=await post(prefix+'/_konae/auth/google/start',{invitation:token});location.assign(r.location);}catch(x){$('#error').textContent=x.message}});
$('#accept').addEventListener('submit',async e=>{e.preventDefault();try{await post(prefix+'/_konae/auth/accept',{token,password:new FormData(e.currentTarget).get('password')});location.replace(prefix+'/');}catch(x){$('#error').textContent=x.message}});
</script></html>"#
);

pub struct Inviter {
    pub id: String,
    pub email: Option<String>,
}

enum Refusal {
    Said(&'static str),
    Auth(AuthError),
}

impl From<AuthError> for Refusal {
    fn from(value: AuthError) -> Self {
        Self::Auth(value)
    }
}

impl From<rusqlite::Error> for Refusal {
    fn from(value: rusqlite::Error) -> Self {
        Self::Auth(AuthError::Storage(value))
    }
}

fn write<T>(auth: &AuthService, work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, Refusal>) -> Result<T> {
    let mut refused = None;
    let result = auth.transaction(|tx| match work(tx) {
        Ok(value) => Ok(value),
        Err(Refusal::Auth(error_value)) => Err(error_value),
        Err(Refusal::Said(message)) => {
            refused = Some(message);
            Err(AuthError::InvalidChallenge)
        }
    });
    match (result, refused) {
        (_, Some(message)) => anyhow::bail!(message),
        (result, None) => Ok(result?),
    }
}

async fn off<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| anyhow::anyhow!("The request did not complete."))?
}

pub(crate) async fn emails(
    state: &AppState,
    deployment: &Deployment,
    ids: std::collections::BTreeSet<String>,
) -> Result<std::collections::HashMap<String, String>> {
    if ids.is_empty() || crate::modules::require_on(&deployment.modules, "auth").is_err() {
        return Ok(Default::default());
    }
    let _identity_guard = database_lock(state, &format!("identity:{}", deployment.id)).await;
    let auth = store(state, deployment)?;
    off(move || {
        Ok(auth.read(|db| {
            let mut query = db.prepare("SELECT email FROM app_users WHERE id=?1 AND email IS NOT NULL")?;
            let found = ids
                .into_iter()
                .filter_map(|id| match query.query_row([&id], |row| row.get(0)).optional() {
                    Ok(email) => email.map(|email| Ok((id, email))),
                    Err(cause) => Some(Err(cause)),
                })
                .collect::<rusqlite::Result<_>>()?;
            Ok(found)
        })?)
    })
    .await
}

pub async fn run(state: &AppState, deployment: &Deployment, sender: &Inviter, name: &str, a: &Value) -> Result<Value> {
    crate::modules::require_on(&deployment.modules, "auth")?;
    if !matches!(name, "app_users_list" | "app_invitations_list") {
        state.app_recovery.allow_store_change(&deployment.id, "change app accounts or invitations")?;
    }
    let inviter = sender.id.as_str();
    let limit = a["limit"].as_u64().map_or(50, |value| value as usize).clamp(1, MAX_PAGE);
    let cursor = a["cursor"].as_str().map(str::to_owned);
    let text = |key: &str| a[key].as_str().unwrap_or_default().to_owned();
    let _identity_guard = database_lock(state, &format!("identity:{}", deployment.id)).await;
    let auth = Arc::new(store(state, deployment)?);
    let (inviter, target) = (inviter.to_owned(), deployment.clone());
    match name {
        "app_users_list" => {
            let account = a["userId"].as_str().map(str::to_owned);
            let filter = a["state"].as_str().map(str::to_owned);
            off(move || {
                Ok(auth.read(|db| {
                    list_users(db, &target, account.as_deref(), filter.as_deref(), cursor.as_deref(), limit)
                })?)
            })
            .await
        }
        "app_invitations_list" => {
            off(move || Ok(auth.read(|db| list_invitations(db, cursor.as_deref(), limit))?)).await
        }
        "app_user_verify" => {
            let current = crate::deployment_by_id(state, &deployment.id)
                .await
                .ok_or_else(|| anyhow::anyhow!("Deployment not found."))?;
            crate::modules::require_on(&current.modules, "auth")?;
            anyhow::ensure!(!super::policy::passkeys_only(&current), "This app uses passkeys only.");
            let page = crate::domain::app_url(state, &current);
            let user_id = text("userId");
            let email = auth::normalize_email(&text("email"))?;
            let replace = a["replaceSetupLink"] == true;
            off(move || {
                let setup = auth.verify_by_owner(&user_id, &email, &current.signup_policy, replace)?;
                let mut result = json!({"userId":user_id,"email":email,"state":"active","verified":true});
                if let Some(link) = setup {
                    result["setupId"] = json!(accounts::verification_reference(&auth::hash_token(&link.token)));
                    result["setupUrl"] = json!(format!("{page}/_konae/account/setup#setup={}", link.token));
                    result["expiresAt"] = json!(link.expires_at);
                }
                Ok(result)
            })
            .await
        }
        "app_user_send_verification" => {
            accounts::send_verification(state, deployment, auth, text("userId"), text("email")).await
        }
        "app_user_suspend" | "app_user_resume" => {
            let (user_id, suspend) = (text("userId"), name == "app_user_suspend");
            let root = state.data_root.clone();
            let app = deployment.id.clone();
            let (value, pending) = off(move || set_suspended(&auth, &user_id, suspend, &root, &app)).await?;
            if let Some(pending) = pending {
                let entry = crate::recovery::Entry::new("app-user", Some(&deployment.id), &text("userId"), "suspended");
                crate::recovery::record_targets(state, entry).await?;
                pending.finish()?;
            }
            Ok(value)
        }
        "app_invitation_revoke" => {
            let invitation = text("invitationId");
            let entry = crate::recovery::Entry::new("invitation", Some(&deployment.id), &invitation, "revoked");
            let root = state.data_root.clone();
            let intent = entry.clone();
            let result = off(move || {
                write(&auth, |tx| {
                    let value = revoke(tx, &invitation)?;
                    crate::copies::disk::queue_revocation(&root, &intent)
                        .map_err(|_| Refusal::Said("Could not record invitation revocation."))?;
                    Ok(value)
                })
            })
            .await?;
            crate::recovery::record_targets(state, entry).await?;
            Ok(result)
        }
        "app_invitations_create" | "app_invitation_resend" => {
            accounts::mail_ready(state)?;
            let key = text("idempotencyKey");
            let prepared = if name == "app_invitations_create" {
                let emails: Vec<String> = serde_json::from_value(a["emails"].clone())?;
                anyhow::ensure!(emails.len() <= MAX_BATCH, "Invite at most {MAX_BATCH} people per call.");
                let display = text("displayName").trim().to_owned();
                anyhow::ensure!(
                    display.is_empty()
                        || (emails.len() == 1 && display.len() <= 100 && !display.chars().any(char::is_control)),
                    "Give a single account a display name of up to 100 bytes."
                );
                let (auth, inviter, key) = (auth.clone(), inviter.clone(), key.clone());
                off(move || write(&auth, |tx| create(tx, &auth, &target, &inviter, &key, &emails, &display))).await?
            } else {
                let invitation = text("invitationId");
                let (auth, inviter, key) = (auth.clone(), inviter.clone(), key.clone());
                off(move || write(&auth, |tx| resend(tx, &auth, &target, &inviter, &key, &invitation))).await?
            };
            let Prepared { mut response, issued, request } = prepared;
            if issued.is_empty() {
                return Ok(response);
            }
            let page = format!(
                "{}/_konae/invitation",
                if super::policy::passkeys(deployment) {
                    crate::domain::passkey_url(state, deployment)
                } else {
                    crate::domain::app_url(state, deployment)
                }
            );
            let invited_by = sender.email.clone();
            let local_mailbox = state.accounts.queue.as_ref().is_some_and(|queue| queue.local_mailbox().is_some());
            let mut outcomes: HashMap<String, &'static str> = HashMap::new();
            let mut links: HashMap<String, String> = HashMap::new();
            for (invitation, challenge) in issued {
                let scope = challenge.scope.clone();
                let link = format!("{page}#{}={}", challenge.purpose.as_str(), challenge.token);
                let delivery = match accounts::deliver_issued(
                    state,
                    deployment,
                    challenge,
                    page.clone(),
                    None,
                    invited_by.clone(),
                )
                .await
                {
                    Ok(()) => {
                        if local_mailbox {
                            links.insert(invitation.clone(), link);
                        }
                        "queued"
                    }
                    Err(error_value) => {
                        eprintln!("Invitation email for {scope} failed: {error_value}");
                        "failed"
                    }
                };
                outcomes.insert(invitation, delivery);
            }
            let mark = |entry: &mut Value| {
                if let Some(delivery) = entry["invitationId"].as_str().and_then(|id| outcomes.get(id)) {
                    entry["delivery"] = json!(delivery);
                }
            };
            match response.get_mut("results").and_then(Value::as_array_mut) {
                Some(results) => results.iter_mut().for_each(mark),
                None => mark(&mut response),
            }
            let stored = response.clone();
            let link = |entry: &mut Value| {
                if let Some(url) = entry["invitationId"].as_str().and_then(|id| links.get(id)) {
                    entry["delivery"] = json!("local-mailbox");
                    entry["acceptUrl"] = json!(url);
                    entry["note"] = json!(if state.execution_mode.is_test() {
                        TEST_MAILBOX_INVITATION
                    } else {
                        LOCAL_MAILBOX_INVITATION
                    });
                }
            };
            match response.get_mut("results").and_then(Value::as_array_mut) {
                Some(results) => results.iter_mut().for_each(link),
                None => link(&mut response),
            }
            off(move || {
                auth.transaction(|tx| {
                    for (invitation, delivery) in &outcomes {
                        tx.execute(
                            "UPDATE app_invitations SET delivery = ?1, sends = sends + 1 WHERE id = ?2",
                            params![delivery, invitation],
                        )?;
                    }
                    remember(tx, &inviter, &key, &request, &stored).map_err(Into::into)
                })?;
                Ok(response)
            })
            .await
        }
        _ => anyhow::bail!("Unknown tool."),
    }
}

struct Prepared {
    response: Value,
    issued: Vec<(String, IssuedChallenge)>,
    request: String,
}

fn replay(tx: &Connection, inviter: &str, key: &str, request: &str) -> Result<Option<Value>, Refusal> {
    tx.execute(
        "DELETE FROM app_invitation_requests WHERE created_at < ?1",
        [auth::now_seconds() - IDEMPOTENCY_SECONDS],
    )?;
    let stored: Option<(String, String)> = tx
        .query_row(
            "SELECT request, response FROM app_invitation_requests WHERE inviter = ?1 AND key = ?2",
            params![inviter, key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match stored {
        None => Ok(None),
        Some((previous, response)) if previous == request => {
            Ok(Some(serde_json::from_str(&response).unwrap_or(Value::Null)))
        }
        Some(_) => Err(Refusal::Said("This idempotencyKey was already used for a different request. Use a new key.")),
    }
}

fn remember(tx: &Connection, inviter: &str, key: &str, request: &str, response: &Value) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO app_invitation_requests (inviter, key, request, response, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(inviter, key) DO UPDATE SET response = excluded.response",
        params![inviter, key, request, response.to_string(), auth::now_seconds()],
    )?;
    Ok(())
}

fn pending_account(tx: &Connection, email: &str) -> Result<Result<(String, bool), &'static str>, Refusal> {
    Ok(match auth::account_state(tx, email)? {
        Some((_, state)) if state == "active" => Err("already-member"),
        Some((_, state)) if state == "suspended" => Err("suspended"),
        Some((id, _)) => Ok((id, false)),
        None => Ok((auth::insert_pending_account(tx, email)?, true)),
    })
}

fn create(
    tx: &rusqlite::Transaction<'_>,
    auth: &AuthService,
    deployment: &Deployment,
    inviter: &str,
    key: &str,
    emails: &[String],
    display: &str,
) -> Result<Prepared, Refusal> {
    let mut request = format!("create:{}", serde_json::to_string(emails).unwrap_or_default());
    if !display.is_empty() {
        request.push_str(display);
    }
    if let Some(response) = replay(tx, inviter, key, &request)? {
        return Ok(Prepared { response, issued: Vec::new(), request });
    }
    let now = auth::now_seconds();
    let mut results = Vec::new();
    let mut issued = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in emails {
        let Ok(email) = auth::normalize_email(raw) else {
            results.push(json!({"email": raw, "status": "invalid-email"}));
            continue;
        };
        if !seen.insert(email.clone()) {
            continue;
        }
        let acceptable = deployment.signup_policy.allows_invitation(&email);
        let pending: Option<String> = tx
            .query_row("SELECT id FROM app_invitations WHERE email = ?1 AND state = 'pending'", [&email], |row| {
                row.get(0)
            })
            .optional()?;
        if let Some(id) = pending {
            results.push(
                json!({"email": email, "status": "already-invited", "invitationId": id, "acceptable": acceptable}),
            );
            continue;
        }
        let (user_id, created_user) = match pending_account(tx, &email)? {
            Ok(account) => account,
            Err(status) => {
                results.push(json!({"email": email, "status": status}));
                continue;
            }
        };
        if created_user && !display.is_empty() {
            tx.execute("INSERT INTO app_account_names(user_id,name) VALUES(?1,?2)", params![user_id, display])?;
        }
        let challenge = auth.issue_challenge(tx, &user_id, &email, Purpose::Invitation)?;
        let invitation = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO app_invitations (id, email, deployment, inviter, user_id, created_user, state, token_hash, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8, ?9)",
            params![invitation, email, deployment.id, inviter, user_id, created_user, auth::hash_token(&challenge.token), now, challenge.expires_at],
        )?;
        results.push(json!({"email": email, "status": "invited", "invitationId": invitation, "expiresAt": challenge.expires_at, "acceptable": acceptable, "delivery": "not-sent"}));
        issued.push((invitation, challenge));
    }
    let response = json!({"deploymentId": deployment.id, "policy": deployment.signup_policy.mode, "results": results});
    remember(tx, inviter, key, &request, &response)?;
    Ok(Prepared { response, issued, request })
}

fn resend(
    tx: &rusqlite::Transaction<'_>,
    auth: &AuthService,
    deployment: &Deployment,
    inviter: &str,
    key: &str,
    invitation: &str,
) -> Result<Prepared, Refusal> {
    let request = format!("resend:{invitation}");
    if let Some(response) = replay(tx, inviter, key, &request)? {
        return Ok(Prepared { response, issued: Vec::new(), request });
    }
    let row: Option<(String, String, Option<String>)> = tx
        .query_row("SELECT email, state, token_hash FROM app_invitations WHERE id = ?1", [invitation], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let Some((email, state, old_hash)) = row else {
        return Err(Refusal::Said("No invitation with that ID on this deployment."));
    };
    if state != "pending" {
        return Err(Refusal::Said("Only a pending invitation can be sent again."));
    }
    let (user_id, created_user) = match pending_account(tx, &email)? {
        Ok(account) => account,
        Err("already-member") => {
            return Err(Refusal::Said("This email already has an active account. Ask the person to sign in."));
        }
        Err(_) => return Err(Refusal::Said("This account is suspended. Resume it before inviting it again.")),
    };
    if let Some(old_hash) = old_hash {
        tx.execute("DELETE FROM account_challenges WHERE token_hash = ?1", [&old_hash])?;
    }
    let challenge = auth.issue_challenge(tx, &user_id, &email, Purpose::Invitation)?;
    tx.execute(
        "UPDATE app_invitations SET token_hash = ?1, expires_at = ?2, deployment = ?3, user_id = ?4,
           created_user = MAX(created_user, ?5), delivery = 'not-sent' WHERE id = ?6",
        params![
            auth::hash_token(&challenge.token),
            challenge.expires_at,
            deployment.id,
            user_id,
            created_user,
            invitation
        ],
    )?;
    let response = json!({"invitationId": invitation, "email": email, "status": "invited", "expiresAt": challenge.expires_at, "delivery": "not-sent"});
    remember(tx, inviter, key, &request, &response)?;
    Ok(Prepared { response, issued: vec![(invitation.to_owned(), challenge)], request })
}

pub(crate) fn revoked(db: &Connection, invitation: &str) -> Result<bool> {
    Ok(!crate::table_exists(db, "app_invitations")?
        || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM app_invitations WHERE id=?1 AND state='pending')",
            [invitation],
            |row| row.get::<_, bool>(0),
        )?)
}

pub(crate) fn restore_revocation(db: &Connection, invitation: &str) -> Result<usize> {
    if revoked(db, invitation)? {
        return Ok(0);
    }
    revoke(db, invitation).map_err(|_| anyhow::anyhow!("Could not restore invitation revocation."))?;
    Ok(1)
}

fn revoke(tx: &Connection, invitation: &str) -> Result<Value, Refusal> {
    type InvitationRow = (String, String, Option<String>, Option<String>, bool);
    let row: Option<InvitationRow> = tx
        .query_row(
            "SELECT email, state, token_hash, user_id, created_user FROM app_invitations WHERE id = ?1",
            [invitation],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    let Some((email, state, token_hash, user_id, created_user)) = row else {
        return Err(Refusal::Said("No invitation with that ID on this deployment."));
    };
    let revoked = json!({"invitationId": invitation, "email": email, "status": "revoked"});
    match state.as_str() {
        "revoked" => return Ok(revoked),
        "accepted" => return Err(Refusal::Said("This invitation was already accepted. Suspend the account instead.")),
        _ => {}
    }
    if let Some(token_hash) = token_hash {
        tx.execute("DELETE FROM account_challenges WHERE token_hash = ?1", [&token_hash])?;
    }
    tx.execute(
        "UPDATE app_invitations SET state = 'revoked', revoked_at = ?1, token_hash = NULL WHERE id = ?2",
        params![auth::now_seconds(), invitation],
    )?;
    if let (Some(user_id), true) = (user_id, created_user) {
        tx.execute(
            "DELETE FROM app_users WHERE id = ?1 AND state = 'pending' AND verified_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM account_challenges WHERE user_id = ?1 AND consumed_at IS NULL)",
            [&user_id],
        )?;
    }
    Ok(revoked)
}

fn set_suspended(
    auth: &AuthService,
    user_id: &str,
    suspend: bool,
    root: &std::path::Path,
    app: &str,
) -> Result<(Value, Option<crate::copies::Pending>)> {
    let email: Option<Option<String>> = auth.read(|db| {
        db.query_row("SELECT email FROM app_users WHERE id = ?1", [user_id], |row| row.get(0))
            .optional()
            .map_err(Into::into)
    })?;
    let Some(email) = email else {
        anyhow::bail!("No account with that ID on this deployment.");
    };
    let mut pending = None;
    let state = if suspend {
        pending = Some(crate::copies::Pending::begin(
            root,
            &format!("{app}/{user_id}"),
            "suspending the app account and recording its revocation",
        )?);
        crate::copies::disk::queue_revocation(
            root,
            &crate::recovery::Entry::new("app-user", Some(app), user_id, "suspended"),
        )?;
        crate::server::app_oauth::revoke_user_tokens_at(root, app, user_id)?;
        if let Some(address) = &email {
            auth.suspend_with(address, |db, id| super::passkeys::invalidate(db, id))?;
        } else {
            auth.transaction(|db| {
                db.execute("UPDATE app_users SET state='suspended' WHERE id=?1", [user_id])?;
                super::passkeys::invalidate(db, user_id)?;
                Ok(())
            })?;
        }
        "suspended".to_owned()
    } else if let Some(address) = &email {
        match auth.resume(address) {
            Ok((_, state)) => state,
            Err(AuthError::InvalidCredentials) => anyhow::bail!("This account is not suspended."),
            Err(other) => return Err(other.into()),
        }
    } else {
        auth.transaction(|db| {
            let changed = db.execute("UPDATE app_users SET state=CASE WHEN EXISTS(SELECT 1 FROM passkeys WHERE user_id=?1 AND revoked IS NULL) THEN 'active' ELSE 'pending' END WHERE id=?1 AND state='suspended'",[user_id])?;
            if changed == 0 { return Err(AuthError::InvalidCredentials); }
            Ok(db.query_row("SELECT state FROM app_users WHERE id=?1",[user_id],|r|r.get(0))?)
        })?
    };
    Ok((json!({"userId": user_id, "email": email, "state": state}), pending))
}

fn list_users(
    db: &Connection,
    app: &Deployment,
    account: Option<&str>,
    state: Option<&str>,
    cursor: Option<&str>,
    limit: usize,
) -> Result<Value, AuthError> {
    let sql = "SELECT page.id, page.email, page.state, page.verified_at, page.created_at,
                    coalesce(display_name, names.name), links.hash, links.expires,
                    c.token_hash, i.id, page.owner_verified_at, coalesce(page.password_hash = 'unset', 0), setup.token_hash
             FROM (
                 SELECT id, email, state, verified_at, created_at, display_name, password_hash, owner_verified_at FROM app_users
                 WHERE (?4 IS NULL OR id = ?4) AND (?1 IS NULL OR state = ?1)
                   AND (?2 IS NULL OR coalesce(email,id) COLLATE NOCASE > ?2)
                 ORDER BY coalesce(email,id) COLLATE NOCASE LIMIT ?3
             ) AS page
             LEFT JOIN app_account_names AS names ON names.user_id = page.id
             LEFT JOIN passkey_links AS links ON links.user_id = page.id AND links.expires > ?5
             LEFT JOIN account_challenges c ON c.user_id=page.id AND page.verified_at IS NULL
               AND c.purpose=CASE page.state WHEN 'active' THEN 'recovery' WHEN 'pending' THEN 'verification' END
               AND c.consumed_at IS NULL AND c.expires_at>?5
             LEFT JOIN account_challenges setup ON setup.user_id=page.id AND setup.purpose='verification'
               AND setup.scope LIKE 'setup:%' AND setup.consumed_at IS NULL AND setup.expires_at>?5
             LEFT JOIN app_invitations i ON page.state='pending' AND i.email=page.email AND i.state='pending'
             ORDER BY coalesce(page.email,page.id) COLLATE NOCASE";
    let args = params![state, cursor, limit as i64 + 1, account, auth::now_seconds()];
    let mut links = Vec::new();
    let mut users = crate::query_rows(db, sql, args, |row| {
        let verified_at: Option<i64> = row.get(3)?;
        let owner_verified_at: Option<i64> = row.get(10)?;
        if links.len() < limit {
            let expires: Option<i64> = row.get(7)?;
            links.push(expires.map(|at| (at, row.get::<_, String>(6))));
        }
        Ok(json!({
            "userId": row.get::<_, String>(0)?,
            "email": row.get::<_, Option<String>>(1)?,
            "displayName": row.get::<_, Option<String>>(5)?,
            "state": row.get::<_, String>(2)?,
            "verified": verified_at.is_some() || owner_verified_at.is_some(),
            "verifiedAt": verified_at.or(owner_verified_at),
            "emailVerified": verified_at.is_some(),
            "ownerVerifiedAt": owner_verified_at,
            "needsPassword": row.get::<_, bool>(11)?,
            "setupId": row.get::<_, Option<String>>(12)?.as_deref().map(accounts::verification_reference),
            "verificationId": row.get::<_, Option<String>>(8)?.as_deref().map(accounts::verification_reference),
            "pendingInvitationId": row.get::<_, Option<String>>(9)?,
            "createdAt": row.get::<_, i64>(4)?,
        }))
    })?;
    let next = if users.len() > limit {
        users.truncate(limit);
        users.last().map(|user| if user["email"].is_null() { user["userId"].clone() } else { user["email"].clone() })
    } else {
        None
    };
    let ids = users.iter().map(|user| user["userId"].as_str().unwrap_or_default());
    let mut keys = super::passkeys::list_for_users(db, ids)?;
    for (user, link) in users.iter_mut().zip(links) {
        let id = user["userId"].as_str().unwrap_or_default();
        let credentials = keys.remove(id).unwrap_or_default();
        let account = super::passkeys::Account {
            state: user["state"].as_str().unwrap_or_default(),
            email: user["email"].as_str(),
            email_verified: user["emailVerified"] == true,
            approved: !user["ownerVerifiedAt"].is_null(),
            password_unset: user["needsPassword"] == true,
        };
        let access = account.access(app, &credentials);
        user["canEnrollPasskey"] = json!(access.enroll);
        user["canResetPasskeys"] = json!(access.reset);
        user["canAddPasskey"] = json!(access.add);
        user["needsPassword"] = json!(access.needs_password);
        let (enrollment, expires) = match link {
            Some((at, hash)) if at > auth::now_seconds() => (Some(auth::hash_token(&hash?)), Some(at)),
            _ => (None, None),
        };
        user["enrollmentId"] = enrollment.into();
        user["enrollmentExpiresAt"] = expires.into();
        user["name"] = user["displayName"].as_str().map_or_else(|| user["email"].clone(), |name| json!(name));
        user["passkeys"] = Value::Array(
            credentials
                .iter()
                .filter(|k| k["revoked"].is_null())
                .map(|k| json!({"id":k["id"], "rp":k["rp"], "createdAt":k["created"]}))
                .collect(),
        );
        user["credentials"] = Value::Array(credentials);
    }
    let mut page = json!({"users": null, "nextCursor": next});
    page["users"] = Value::Array(users);
    Ok(page)
}

fn list_invitations(db: &Connection, cursor: Option<&str>, limit: usize) -> Result<Value, AuthError> {
    let (before_at, before_id) = match cursor {
        None => (i64::MAX, ""),
        Some(cursor) => cursor
            .split_once(':')
            .and_then(|(at, id)| Some((at.parse::<i64>().ok()?, id)))
            .filter(|(_, id)| !id.is_empty())
            .ok_or(AuthError::InvalidCursor)?,
    };
    let now = auth::now_seconds();
    let sql = "SELECT i.id, i.email, i.state, i.inviter, i.created_at, i.expires_at, i.accepted_at, i.revoked_at,
                    i.delivery, i.sends, c.token_hash IS NOT NULL, c.expires_at, u.state = 'active'
             FROM app_invitations i
             LEFT JOIN account_challenges c ON c.token_hash = i.token_hash AND c.consumed_at IS NULL
             LEFT JOIN app_users u ON u.email = i.email
             WHERE i.created_at < ?1 OR (i.created_at = ?1 AND i.id < ?2) OR ?2 = ''
             ORDER BY i.created_at DESC, i.id DESC LIMIT ?3";
    let mut rows = crate::query_rows(db, sql, params![before_at, before_id, limit as i64 + 1], |row| {
        let state: String = row.get(2)?;
        let expires_at: i64 = row.get(5)?;
        let live: bool = row.get(10)?;
        let challenge_expires: Option<i64> = row.get(11)?;
        let member: Option<bool> = row.get(12)?;
        let status = match state.as_str() {
            "pending" if member == Some(true) => "already-member",
            "pending" if !live => "needs-resend",
            "pending" if challenge_expires.unwrap_or(expires_at) <= now => "expired",
            other => other,
        }
        .to_owned();
        let created_at: i64 = row.get(4)?;
        let id: String = row.get(0)?;
        Ok((
            format!("{created_at}:{id}"),
            json!({
                "invitationId": id,
                "email": row.get::<_, String>(1)?,
                "status": status,
                "invitedBy": row.get::<_, String>(3)?,
                "createdAt": created_at,
                "expiresAt": expires_at,
                "acceptedAt": row.get::<_, Option<i64>>(6)?,
                "revokedAt": row.get::<_, Option<i64>>(7)?,
                "delivery": row.get::<_, String>(8)?,
                "sends": row.get::<_, i64>(9)?,
            }),
        ))
    })?;
    let next = (rows.len() > limit).then(|| {
        rows.truncate(limit);
        rows.last().map(|(cursor, _)| cursor.clone())
    });
    Ok(json!({"invitations": rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>(), "nextCursor": next.flatten()}))
}
#[cfg(test)]
mod tests {
    use super::*;
    use accounts::{AccountMail, AccountSettings, MemoryMailbox};
    use auth::Verification;

    const APP_HOST: &str = "invite-test.localhost";
    const OTHER_HOST: &str = "invite-other.localhost";
    const OWNER: &str = "owner-1";
    const PASSWORD: &str = "correct horse battery";

    fn user_page_db() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE app_users(id TEXT PRIMARY KEY, email TEXT, password_hash TEXT,
                created_at INTEGER, state TEXT, verified_at INTEGER);",
        )?;
        crate::passkeys::migrate(&db)?;
        db.execute_batch("ALTER TABLE app_users ADD COLUMN owner_verified_at INTEGER;
            CREATE TABLE account_challenges(user_id TEXT, purpose TEXT, scope TEXT, token_hash TEXT, consumed_at INTEGER, expires_at INTEGER);")?;
        install(&db)?;
        Ok(db)
    }

    #[test]
    fn enrollment_errors_only_affect_the_page_that_shows_the_link() -> Result<()> {
        let db = user_page_db()?;
        db.execute_batch(
            "INSERT INTO app_users(id,email,password_hash,created_at) VALUES
                ('one','a@example.org','unset',1),('two','b@example.org','unset',2);
             INSERT INTO passkey_links VALUES('link','two','origin','bad');",
        )?;
        let app = accounts::tests::deployment(APP_HOST);
        let first = list_users(&db, &app, None, None, None, 1)?;
        assert_eq!(first["users"][0]["userId"], "one");
        assert_eq!(first["nextCursor"], "a@example.org");
        assert!(list_users(&db, &app, None, None, first["nextCursor"].as_str(), 1).is_err());
        Ok(())
    }

    #[test]
    fn user_page_keeps_credentials_and_live_links_with_their_account() -> Result<()> {
        let db = user_page_db()?;
        db.execute_batch(
            "INSERT INTO app_users(id,email,password_hash,created_at) VALUES
                ('one','a@example.org','unset',1),('three','C@example.org','unset',2);
             INSERT INTO app_users(id,display_name,handle,password_hash,created_at,state)
                VALUES('b','Bea','handle','unset',3,'pending');
             INSERT INTO passkeys VALUES
                ('z','one','rp','{}',1,NULL,NULL),('c','one','rp','{}',2,NULL,NULL),
                ('a','one','rp','{}',2,3,4),('other','three','rp','{}',1,NULL,NULL);
             INSERT INTO passkey_links VALUES('expired','one','origin',1);",
        )?;
        let expires = auth::now_seconds() + 3600;
        db.execute("INSERT INTO passkey_links VALUES('live','b','origin',?1)", [expires])?;

        let app = accounts::tests::deployment(APP_HOST);
        let page = list_users(&db, &app, None, None, None, 2)?;
        assert_eq!(page["nextCursor"], "b");
        assert_eq!(page["users"].as_array().unwrap().len(), 2);
        let one = &page["users"][0];
        assert_eq!(one["userId"], "one");
        assert_eq!(one["enrollmentId"], Value::Null);
        assert_eq!(one["enrollmentExpiresAt"], Value::Null);
        assert_eq!(
            one["credentials"],
            json!([
                {"id":"z","rp":"rp","created":1,"used":null,"revoked":null},
                {"id":"a","rp":"rp","created":2,"used":3,"revoked":4},
                {"id":"c","rp":"rp","created":2,"used":null,"revoked":null}
            ])
        );
        assert_eq!(
            one["passkeys"],
            json!([
                {"id":"z","rp":"rp","createdAt":1}, {"id":"c","rp":"rp","createdAt":2}
            ])
        );
        let bea = &page["users"][1];
        assert_eq!(bea["name"], "Bea");
        assert_eq!(bea["enrollmentId"], auth::hash_token("live"));
        assert_eq!(bea["enrollmentExpiresAt"], expires);
        assert_eq!(bea["credentials"], json!([]));
        assert_eq!(bea["passkeys"], json!([]));

        let last = list_users(&db, &app, None, None, page["nextCursor"].as_str(), 2)?;
        assert_eq!(last["nextCursor"], Value::Null);
        assert_eq!(last["users"].as_array().unwrap().len(), 1);
        assert_eq!(last["users"][0]["userId"], "three");
        assert_eq!(last["users"][0]["credentials"][0]["id"], "other");
        assert_eq!(last["users"][0]["enrollmentId"], Value::Null);
        let filtered = list_users(&db, &app, Some("one"), Some("pending"), None, 2)?;
        assert_eq!(filtered, json!({"users":[], "nextCursor":null}));
        Ok(())
    }

    #[test]
    #[ignore = "manual benchmark of list_users on an in-memory identity database"]
    fn bench_user_page() -> Result<()> {
        for count in [1, 50] {
            let db = user_page_db()?;
            for i in 0..count {
                let id = format!("user{i:02}");
                db.execute(
                    "INSERT INTO app_users(id,email,password_hash,created_at)
                     VALUES(?1,?1 || '@example.org','unset',1)",
                    [&id],
                )?;
                db.execute("INSERT INTO passkeys VALUES(?1,?1,'rp','{}',1,NULL,NULL)", [&id])?;
            }
            let app = accounts::tests::deployment(APP_HOST);
            let read = || list_users(&db, &app, None, None, None, 50).unwrap();
            assert_eq!(read()["users"].as_array().unwrap().len(), count);
            for _ in 0..50 {
                std::hint::black_box(read());
            }
            let mut samples = [0; 501];
            for sample in &mut samples {
                let start = std::time::Instant::now();
                std::hint::black_box(read());
                *sample = start.elapsed().as_nanos();
            }
            samples.sort_unstable();
            eprintln!("list_users users={count} median_ns={}", samples[samples.len() / 2]);
        }
        Ok(())
    }

    struct Fixture {
        state: AppState,
        mailbox: Arc<MemoryMailbox>,
        root: PathBuf,
        inviter_email: Option<String>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn fixture(mode: SignupMode) -> Fixture {
        let root = std::env::temp_dir().join(format!("konae-invitations-{}", Uuid::new_v4()));
        let mut deployments = crate::deployments::LiveDeployments::default();
        for host in [APP_HOST, OTHER_HOST] {
            let app_id = Uuid::new_v4().to_string();
            let item = Deployment {
                id: app_id.clone(),
                project_id: app_id,
                project_name: "Invitation test".into(),
                slug: "app".into(),
                url: format!("http://{host}"),
                created_at: now_ms(),
                released_at: 0,
                source_digest: None,
                manifest: json!({"visibility": "private"}),
                hostname: host.into(),
                actions: "{}".into(),
                artifact_version: "v1".into(),
                signup_policy: SignupPolicy::from_input(mode, &[]).unwrap(),
                sign_in_methods: default_sign_in_methods(),
                contact_email: None,
                modules: crate::modules::auth_enabled_defaults(),
                released_schema: String::new(),
                server: None,
            };
            std::fs::create_dir_all(crate::layout::data(&root, &item.id)).unwrap();
            deployments.insert(host.to_owned(), item);
        }
        let mailbox = Arc::new(MemoryMailbox::default());
        let state = AppState {
            deployments: Arc::new(RwLock::new(deployments)),
            accounts: AccountSettings {
                verification: Verification::Required,
                mail: Some(mailbox.clone() as Arc<dyn AccountMail>),
                queue: None,
                google: Arc::new(crate::google::Google::real()),
            },
            ..AppState::for_test(&root)
        };
        Fixture { state, mailbox, root, inviter_email: None }
    }

    impl Fixture {
        async fn app(&self, host: &str) -> Deployment {
            self.state.deployments.read().await.get(host).cloned().unwrap()
        }

        async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
            let app = self.app(APP_HOST).await;
            run(&self.state, &app, &Inviter { id: OWNER.into(), email: self.inviter_email.clone() }, name, &arguments)
                .await
        }

        async fn invite(&self, emails: &[&str], key: &str) -> Value {
            self.call(
                "app_invitations_create",
                json!({"deploymentId": "unused", "emails": emails, "idempotencyKey": key}),
            )
            .await
            .unwrap()
        }

        fn sent(&self) -> usize {
            self.mailbox.0.lock().unwrap().len()
        }

        /// The token in the newest message, which must be an invitation.
        fn last_token(&self) -> String {
            let messages = self.mailbox.0.lock().unwrap();
            let message = messages.last().expect("a message was sent");
            assert_eq!(message.purpose, Purpose::Invitation);
            message.link.split_once("#invitation=").unwrap().1.to_owned()
        }

        async fn set_policy(&self, mode: SignupMode, allowlist: &[&str]) {
            let entries: Vec<String> = allowlist.iter().map(|entry| entry.to_string()).collect();
            for item in self.state.deployments.write().await.values_mut() {
                item.signup_policy = SignupPolicy::from_input(mode, &entries).unwrap();
            }
        }

        async fn db(&self) -> Connection {
            let app = self.app(APP_HOST).await;
            store(&self.state, &app).unwrap();
            Connection::open(crate::layout::identity(&self.root, &app.id)).unwrap()
        }

        async fn accounts_named(&self, email: &str) -> Vec<(String, String)> {
            let db = self.db().await;
            let mut query = db.prepare("SELECT id, state FROM app_users WHERE email = ?1").unwrap();
            query.query_map([email], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect()
        }

        async fn answer(&self, host: &str, token: &str, password: &str) -> Response {
            let body = json!({"token": token, "password": password}).to_string();
            let request = Request::builder()
                .method("POST")
                .uri("/_konae/auth/accept")
                .header(header::HOST, host)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap();
            accept_route(State(self.state.clone()), request).await
        }

        async fn login(&self, email: &str, password: &str) -> StatusCode {
            let body = json!({"email": email, "password": password}).to_string();
            let request = Request::builder()
                .method("POST")
                .uri("/_konae/auth/login")
                .header(header::HOST, APP_HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap();
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_static(APP_HOST));
            crate::login(State(self.state.clone()), headers, request).await.status()
        }

        async fn signup(&self, email: &str) -> StatusCode {
            let body = json!({"email": email}).to_string();
            let request = Request::builder()
                .method("POST")
                .uri("/_konae/auth/signup")
                .header(header::HOST, APP_HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap();
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_static(APP_HOST));
            crate::signup(State(self.state.clone()), headers, request).await.status()
        }
    }

    #[tokio::test]
    async fn owner_enrolls_an_email_account_without_mail() -> Result<()> {
        let mut f = fixture(SignupMode::Invitation);
        f.state.accounts.mail = None;
        for app in f.state.deployments.write().await.values_mut() {
            app.sign_in_methods = vec![crate::SignInMethod::Passkey];
        }
        let app = f.app(APP_HOST).await;
        let enroll =
            async |email: &str| crate::passkeys::manage(&f.state, &app, OWNER, "enroll", "Dani", "", Some(email)).await;
        let email = "dani@example.test";
        f.set_policy(SignupMode::Allowlist, &["else@example.test"]).await;
        assert!(enroll(email).await.is_err());
        f.set_policy(SignupMode::Invitation, &[]).await;
        let link = enroll("Dani@example.test").await?;
        assert!(enroll(email).await.is_err());
        let all = f.call("app_users_list", json!({})).await?;
        let row = &all["users"][0];
        assert_eq!(row["userId"], link["userId"]);
        assert_eq!(row["email"], email);
        assert_eq!(row["name"], "Dani");
        assert_eq!(row["state"], "pending");
        assert_eq!(row["canEnrollPasskey"], true);
        assert_eq!(row["emailVerified"], false);
        assert_eq!(row["enrollmentId"], link["enrollmentId"]);
        let token = link["url"].as_str().unwrap().split_once("#enroll=").unwrap().1;
        let register = async || {
            let body = json!({"purpose":"register", "token":token});
            let req = accounts::tests::request("POST", APP_HOST, "/_konae/passkeys", body);
            let mut headers = accounts::tests::host_headers(APP_HOST);
            headers.insert(header::ORIGIN, HeaderValue::from_str(&app.url).unwrap());
            crate::passkeys::request(State(f.state.clone()), headers, req).await.status()
        };
        assert_eq!(register().await, StatusCode::OK);
        f.set_policy(SignupMode::Allowlist, &["else@example.test"]).await;
        assert_eq!(register().await, StatusCode::FORBIDDEN);
        f.set_policy(SignupMode::Invitation, &[]).await;
        let id = row["userId"].as_str().unwrap();
        let enrollment = row["enrollmentId"].as_str().unwrap();
        crate::passkeys::manage(&f.state, &app, OWNER, "cancel", id, enrollment, None).await?;
        assert_eq!(register().await, StatusCode::FORBIDDEN);
        let target = json!({"userId": id});
        f.call("app_user_suspend", target.clone()).await?;
        assert!(crate::passkeys::manage(&f.state, &app, OWNER, "restart", id, "", None).await.is_err());
        f.call("app_user_resume", target.clone()).await?;
        let accounts = f.call("app_users_list", target).await?;
        assert_eq!(accounts["users"][0]["state"], "pending");
        assert_eq!(accounts["users"][0]["canEnrollPasskey"], true);
        Ok(())
    }

    #[tokio::test]
    async fn owner_can_approve_a_local_password_account_after_verification_becomes_required() -> Result<()> {
        let mut f = fixture(SignupMode::Open);
        f.state.accounts.mail = None;
        f.state.accounts.verification = Verification::Local;
        let app = f.app(APP_HOST).await;
        let email = "local@example.test";
        let id = store(&f.state, &app)?.signup(email, PASSWORD)?.user.user_id;
        f.state.accounts.verification = Verification::Required;
        let target = json!({"userId":id,"email":email});
        let approved = f.call("app_user_verify", target).await?;
        let token = approved["setupUrl"].as_str().unwrap().split_once("#setup=").unwrap().1;
        let auth = store(&f.state, &app)?;
        assert!(auth.login(email, PASSWORD).is_err());
        let session = auth.set_initial_password(token, NewPassword::prepare("a different password")?)?;
        assert_eq!(session.user.user_id, id);
        Ok(())
    }

    #[tokio::test]
    async fn legacy_invitee_stays_pending_during_passkey_recovery() -> Result<()> {
        let f = fixture(SignupMode::Invitation);
        for app in f.state.deployments.write().await.values_mut() {
            app.sign_in_methods = vec![crate::SignInMethod::Passkey];
        }
        let app = f.app(APP_HOST).await;
        let db = f.db().await;
        db.execute_batch(
            "INSERT INTO app_users(id,email,password_hash,state,created_at,verified_at)
             VALUES('legacy','legacy@example.test','legacy-random-hash','active',1,1);
             INSERT INTO passkeys VALUES('lost','legacy','invite-test.localhost','{}',1,NULL,NULL);",
        )?;
        crate::passkeys::manage(&f.state, &app, OWNER, "reset", "legacy", "", None).await?;
        let target = json!({"userId":"legacy"});
        f.call("app_user_suspend", target.clone()).await?;
        let resumed = f.call("app_user_resume", target.clone()).await?;
        assert_eq!(resumed["state"], "pending");
        for app in f.state.deployments.write().await.values_mut() {
            app.sign_in_methods.insert(0, crate::SignInMethod::Password);
        }
        let accounts = f.call("app_users_list", target).await?;
        assert_eq!(accounts["users"][0]["canResetPasskeys"], true);
        Ok(())
    }

    #[tokio::test]
    async fn without_mail_removing_the_last_key_requires_the_password() -> Result<()> {
        let mut f = fixture(SignupMode::Open);
        f.state.accounts.mail = None;
        f.state.accounts.verification = Verification::Local;
        for app in f.state.deployments.write().await.values_mut() {
            app.sign_in_methods.push(crate::SignInMethod::Passkey);
        }
        let app = f.app(APP_HOST).await;
        let session = store(&f.state, &app)?.signup("mixed@example.test", PASSWORD)?;
        let db = f.db().await;
        let id = session.user.user_id;
        db.execute("UPDATE app_users SET verified_at=1 WHERE id=?1", [&id])?;
        db.execute("INSERT INTO passkeys VALUES('key',?1,?2,'{}',1,NULL,NULL)", params![id, APP_HOST])?;
        crate::passkeys::confirm(&db, &session.token)?;
        let remove = async |password: &str| {
            let body = json!({"purpose":"remove","key":"key","password":password});
            let req = accounts::tests::request("POST", APP_HOST, "/_konae/passkeys", body);
            let mut headers = accounts::tests::host_headers(APP_HOST);
            headers.insert(header::ORIGIN, HeaderValue::from_str(&app.url).unwrap());
            headers.insert(header::AUTHORIZATION, format!("Bearer {}", session.token).parse().unwrap());
            crate::passkeys::request(State(f.state.clone()), headers, req).await.status()
        };
        assert_eq!(remove("").await, StatusCode::FORBIDDEN);
        assert_eq!(remove(PASSWORD).await, StatusCode::OK);
        Ok(())
    }

    #[tokio::test]
    async fn first_passkey_replaces_a_password_setup_on_the_same_account() -> Result<()> {
        let f = fixture(SignupMode::Invitation);
        for app in f.state.deployments.write().await.values_mut() {
            app.sign_in_methods.push(crate::SignInMethod::Passkey);
        }
        let app = f.app(APP_HOST).await;
        let email = "approved@example.test";
        f.invite(&[email], "invite-approved").await;
        let all = f.call("app_users_list", json!({})).await?;
        let id = all["users"][0]["userId"].as_str().unwrap();
        let target = json!({"userId":id,"email":email});
        let setup = f.call("app_user_verify", target.clone()).await?;
        let token = setup["setupUrl"].as_str().unwrap().split_once("#setup=").unwrap().1;
        let manage = async |action: &str| crate::passkeys::manage(&f.state, &app, OWNER, action, id, "", None).await;
        let first = manage("restart").await?;
        assert_eq!(first["userId"], id);
        assert!(first["url"].as_str().unwrap().contains("#enroll="));
        let accounts = f.call("app_users_list", target.clone()).await?;
        let row = &accounts["users"][0];
        assert_eq!(row["state"], "pending");
        assert_eq!(row["emailVerified"], false);
        assert_eq!(row["canEnrollPasskey"], true);
        assert_eq!(row["canResetPasskeys"], false);
        assert_eq!(row["needsPassword"], false);
        assert_eq!(row["setupId"], Value::Null);
        assert!(manage("add").await.is_err());
        assert!(manage("reset").await.is_err());
        let auth = store(&f.state, &app)?;
        assert!(matches!(
            auth.set_initial_password(token, NewPassword::prepare(PASSWORD)?),
            Err(AuthError::InvalidChallenge)
        ));
        let db = f.db().await;
        db.execute("INSERT INTO passkeys VALUES('lost',?1,'rp','{}',1,NULL,2)", [id])?;
        db.execute("UPDATE app_users SET state='active' WHERE id=?1", [id])?;
        assert!(manage("restart").await.is_err());
        assert!(manage("add").await.is_err());
        assert!(auth.verify_by_owner(id, email, &app.signup_policy, true).is_err());
        let accounts = f.call("app_users_list", target).await?;
        assert_eq!(accounts["users"][0]["canResetPasskeys"], true);
        Ok(())
    }

    #[tokio::test]
    async fn owner_verification_needs_no_mail_and_does_not_override_the_allowlist_or_suspension() {
        let mut f = fixture(SignupMode::Invitation);
        let email = "approved@example.test";
        f.invite(&[email], "invite-approved").await;
        let old_token = f.last_token();
        let users = f.call("app_users_list", json!({})).await.unwrap();
        let user = &users["users"][0];
        let target = json!({"userId":user["userId"],"email":email});
        f.state.accounts.mail = None;
        f.set_policy(SignupMode::Allowlist, &["other@example.test"]).await;
        assert!(f.call("app_user_verify", target.clone()).await.is_err());
        f.set_policy(SignupMode::Invitation, &[]).await;
        let result = f.call("app_user_verify", target.clone()).await.unwrap();
        let users = f.call("app_users_list", target.clone()).await.unwrap();
        assert_eq!(users["users"][0]["verified"], true);
        assert_eq!(users["users"][0]["emailVerified"], false);
        assert_eq!(users["users"][0]["state"], "active");
        assert_eq!(users["users"][0]["setupId"], result["setupId"]);
        let token = result["setupUrl"].as_str().unwrap().split_once("#setup=").unwrap().1;
        assert!(!users.to_string().contains(token));
        assert_eq!(f.sent(), 1);
        assert!(inspect(&f.state, &f.app(APP_HOST).await, &old_token).await.is_err());
        f.call("app_user_suspend", target.clone()).await.unwrap();
        assert!(f.call("app_user_verify", target.clone()).await.is_err());
        f.call("app_user_resume", target).await.unwrap();
        let auth = store(&f.state, &f.app(APP_HOST).await).unwrap();
        assert!(matches!(
            auth.set_initial_password(token, NewPassword::prepare(PASSWORD).unwrap()),
            Err(AuthError::InvalidChallenge)
        ));
    }

    #[tokio::test]
    async fn verification_keeps_the_link_private_and_respects_invitation_and_signup_rules() {
        let f = fixture(SignupMode::Open);
        let email = "test@example.test";
        assert_eq!(f.signup(email).await, StatusCode::ACCEPTED);
        let users = f.call("app_users_list", json!({})).await.unwrap();
        let user = &users["users"][0];
        let target = json!({"userId": user["userId"], "email": email});
        let tool = "app_user_send_verification";
        let result = f.call(tool, target.clone()).await.unwrap();
        assert_eq!(result["delivery"], "queued");
        assert!(result.get("url").is_none());
        assert_ne!(user["verificationId"], result["verificationId"]);
        let users = f.call("app_users_list", target.clone()).await.unwrap();
        assert_eq!(users["users"][0]["verificationId"], result["verificationId"]);
        assert_eq!(users["users"][0]["verified"], false);
        assert!(f.call(tool, json!({"userId": user["userId"], "email":"other@example.test"})).await.is_err());
        f.set_policy(SignupMode::Invitation, &[]).await;
        assert!(f.call(tool, target.clone()).await.is_err());
        assert_eq!(f.sent(), 2);
        let invited = f.invite(&[email], "invite").await;
        f.set_policy(SignupMode::Open, &[]).await;
        let users = f.call("app_users_list", target.clone()).await.unwrap();
        assert_eq!(users["users"][0]["pendingInvitationId"], invited["results"][0]["invitationId"]);
        assert!(f.call(tool, target.clone()).await.unwrap_err().to_string().contains("pending invitation"));
        f.call("app_user_suspend", target.clone()).await.unwrap();
        assert!(f.call(tool, target).await.unwrap_err().to_string().contains("suspended"));
        assert_eq!(f.sent(), 3);
    }

    fn has_cookie(response: &Response) -> bool {
        response.headers().get(header::SET_COOKIE).is_some()
    }

    /// Records what the queue's worker sends.
    #[derive(Default)]
    struct Recorded(std::sync::Mutex<Vec<mail::OutgoingEmail>>);

    impl mail::Transport for Recorded {
        fn name(&self) -> &'static str {
            "recorded"
        }
        fn send<'a>(
            &'a self,
            email: &'a mail::OutgoingEmail,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = mail::SendOutcome> + Send + 'a>> {
            self.0.lock().unwrap().push(email.clone());
            Box::pin(async { mail::SendOutcome::Accepted { provider_id: None, delivered: false } })
        }
        fn preflight<'a>(
            &'a self,
            _sender: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = mail::PreflightResult> + Send + 'a>> {
            Box::pin(async { mail::PreflightResult::Ready })
        }
    }

    #[tokio::test]
    async fn a_queued_invitation_names_the_inviting_owner_escaped() {
        let mut fixture = fixture(SignupMode::Invitation);
        let transport = Arc::new(Recorded::default());
        let queue = Arc::new(
            mail::MailQueue::open(
                &fixture.root,
                transport.clone(),
                "Konae <no-reply@mail.example.test>",
                "a mail secret that is long enough for tests",
                mail::Limits::default(),
                std::time::Duration::from_millis(50),
            )
            .unwrap(),
        );
        queue.run_preflight().await;
        fixture.state.accounts = AccountSettings {
            verification: Verification::Required,
            mail: None,
            queue: Some(queue.clone()),
            google: Arc::new(crate::google::Google::real()),
        };
        fixture.inviter_email = Some("o'neil&co@example.test".into());

        let answer = fixture.invite(&["ana@example.test"], "inviter-key-1").await;
        assert_eq!(answer["results"][0]["delivery"], "queued");
        let stored: Option<String> = Connection::open(fixture.root.join(mail::MAIL_DATABASE))
            .unwrap()
            .query_row("SELECT inviter FROM jobs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored.as_deref(), Some("o'neil&co@example.test"), "the job carries the inviter");
        assert_eq!(queue.run_once().await.unwrap(), 1);
        let sent = transport.0.lock().unwrap().clone();
        assert_eq!(sent[0].subject, "o'neil&co@example.test invited you to Invitation test");
        assert!(
            sent[0]
                .text
                .starts_with("o'neil&co@example.test invited you to join Invitation test with this email address.")
        );
        assert!(sent[0].html.contains(
            "<p>o&#39;neil&amp;co@example.test invited you to join Invitation test with this email address.</p>"
        ));

        // An inviter with no email, as a Clerk owner, is not named.
        let app = fixture.app(APP_HOST).await;
        run(
            &fixture.state,
            &app,
            &Inviter { id: "clerk-owner".into(), email: None },
            "app_invitations_create",
            &json!({"emails": ["ben@example.test"], "idempotencyKey": "inviter-key-2"}),
        )
        .await
        .unwrap();
        assert_eq!(queue.run_once().await.unwrap(), 1);
        assert_eq!(transport.0.lock().unwrap()[1].subject, "You are invited to Invitation test");
    }

    /// Stands in for the development transport, which only writes a file.
    struct Development;

    impl mail::Transport for Development {
        fn name(&self) -> &'static str {
            "development"
        }
        fn send<'a>(
            &'a self,
            _email: &'a mail::OutgoingEmail,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = mail::SendOutcome> + Send + 'a>> {
            Box::pin(async { mail::SendOutcome::Accepted { provider_id: None, delivered: true } })
        }
        fn preflight<'a>(
            &'a self,
            _sender: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = mail::PreflightResult> + Send + 'a>> {
            Box::pin(async { mail::PreflightResult::Ready })
        }
    }

    #[tokio::test]
    async fn the_development_transport_hands_the_link_to_the_inviter() {
        let mut fixture = fixture(SignupMode::Invitation);
        let queue = Arc::new(
            mail::MailQueue::open(
                &fixture.root,
                Arc::new(Development),
                "Konae <konae@localhost>",
                "a mail secret that is long enough for tests",
                mail::Limits::default(),
                std::time::Duration::from_millis(50),
            )
            .unwrap(),
        );
        queue.run_preflight().await;
        fixture.state.accounts = AccountSettings {
            verification: Verification::Required,
            mail: None,
            queue: Some(queue),
            google: Arc::new(crate::google::Google::real()),
        };

        let answer = fixture.invite(&["ana@example.test"], "local-key").await;
        let result = &answer["results"][0];
        assert_eq!(result["delivery"], "local-mailbox");
        assert_eq!(result["note"], LOCAL_MAILBOX_INVITATION);
        let url = result["acceptUrl"].as_str().unwrap();
        let token = url.strip_prefix(&format!("http://{APP_HOST}/_konae/invitation#invitation=")).expect(url);
        let replay = fixture.invite(&["ana@example.test"], "local-key").await;
        assert_eq!(replay["results"][0]["delivery"], "queued");
        assert!(replay["results"][0].get("acceptUrl").is_none());
        assert_eq!(fixture.answer(APP_HOST, token, PASSWORD).await.status(), StatusCode::OK);
        assert_eq!(fixture.accounts_named("ana@example.test").await[0].1, "active");
    }

    #[tokio::test]
    async fn an_invited_person_sets_a_password_and_enters_and_an_uninvited_one_cannot_sign_up() {
        let fixture = fixture(SignupMode::Invitation);
        assert_eq!(fixture.signup("stranger@example.test").await, StatusCode::FORBIDDEN);
        assert!(fixture.accounts_named("stranger@example.test").await.is_empty());
        assert_eq!(fixture.sent(), 0);

        let created = fixture.invite(&["Ana@Example.test"], "first-batch").await;
        let result = &created["results"][0];
        assert_eq!(result["email"], "ana@example.test");
        assert_eq!((result["status"].as_str(), result["delivery"].as_str()), (Some("invited"), Some("queued")));
        assert_eq!(created["policy"], "invitation");
        let link = fixture.mailbox.0.lock().unwrap()[0].clone();
        assert!(link.link.starts_with(&format!("http://{APP_HOST}/_konae/invitation#invitation=")));
        assert!(!created.to_string().contains(&fixture.last_token()), "no tool returns a token");
        assert_eq!(fixture.accounts_named("ana@example.test").await[0].1, "pending");
        assert_eq!(fixture.signup("ana@example.test").await, StatusCode::FORBIDDEN, "an invitation is not a signup");

        let page = invitation_page(State(fixture.state.clone()), {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_static(APP_HOST));
            headers
        })
        .await;
        assert_eq!(page.status(), StatusCode::OK);
        let token = fixture.last_token();
        let app = fixture.app(APP_HOST).await;
        let shown = inspect(&fixture.state, &app, &token).await.unwrap();
        assert_eq!(shown, json!({"email": "ana@example.test", "app": "Invitation test", "status": "new-account"}));
        assert_eq!(fixture.accounts_named("ana@example.test").await[0].1, "pending");

        let accepted = fixture.answer(APP_HOST, &token, PASSWORD).await;
        assert_eq!(accepted.status(), StatusCode::OK);
        assert!(has_cookie(&accepted));
        assert_eq!(fixture.accounts_named("ana@example.test").await[0].1, "active");
        assert_eq!(fixture.login("ana@example.test", PASSWORD).await, StatusCode::OK);
        assert_eq!(
            fixture.answer(APP_HOST, &token, "another password").await.status(),
            StatusCode::GONE,
            "a link works once"
        );

        let listed = fixture.call("app_invitations_list", json!({})).await.unwrap();
        assert_eq!(listed["invitations"][0]["status"], "accepted");
        let users = fixture.call("app_users_list", json!({})).await.unwrap();
        assert_eq!(users["users"][0]["verified"], true);
        assert_eq!(users["users"][0]["state"], "active");
    }

    #[tokio::test]
    async fn acceptance_rechecks_the_policy_and_a_refusal_keeps_the_link() {
        let fixture = fixture(SignupMode::Invitation);
        fixture.invite(&["ana@example.test"], "policy-batch").await;
        let token = fixture.last_token();
        fixture.set_policy(SignupMode::Allowlist, &["@other.test"]).await;
        let refused = fixture.answer(APP_HOST, &token, PASSWORD).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "an Allowlist must still list the email");
        assert!(!has_cookie(&refused));
        assert_eq!(fixture.accounts_named("ana@example.test").await[0].1, "pending");
        fixture.set_policy(SignupMode::Allowlist, &["@example.test"]).await;
        assert_eq!(
            fixture.answer(APP_HOST, &token, PASSWORD).await.status(),
            StatusCode::OK,
            "the refused link still works"
        );
    }

    #[tokio::test]
    async fn invitation_only_refuses_a_signup_and_accepts_an_owner_invitation() {
        let fixture = fixture(SignupMode::Invitation);
        assert_eq!(fixture.signup("stranger@example.test").await, StatusCode::FORBIDDEN);
        assert!(fixture.accounts_named("stranger@example.test").await.is_empty());

        let created = fixture.invite(&["ana@example.test"], "invited-batch").await;
        assert_eq!(created["policy"], "invitation");
        assert_eq!(created["results"][0]["acceptable"], true);
        assert_eq!(fixture.signup("ana@example.test").await, StatusCode::FORBIDDEN, "an invitation is not a signup");
        let token = fixture.last_token();
        let app = fixture.app(APP_HOST).await;
        assert_eq!(inspect(&fixture.state, &app, &token).await.unwrap()["status"], "new-account");

        let accepted = fixture.answer(APP_HOST, &token, PASSWORD).await;
        assert_eq!(accepted.status(), StatusCode::OK);
        assert!(has_cookie(&accepted));
        assert_eq!(fixture.accounts_named("ana@example.test").await[0].1, "active");
        assert_eq!(fixture.login("ana@example.test", PASSWORD).await, StatusCode::OK);
        assert_eq!(
            fixture.signup("another@example.test").await,
            StatusCode::FORBIDDEN,
            "Invitation only still refuses everyone else"
        );
    }

    #[tokio::test]
    async fn a_suspended_account_is_not_reactivated_by_an_invitation() {
        let fixture = fixture(SignupMode::Open);
        fixture.invite(&["held@example.test"], "first-held").await;
        let token = fixture.last_token();
        assert_eq!(fixture.answer(APP_HOST, &token, PASSWORD).await.status(), StatusCode::OK);
        let user_id = fixture.accounts_named("held@example.test").await[0].0.clone();
        fixture.call("app_user_suspend", json!({"userId": user_id})).await.unwrap();
        let sent = fixture.sent();
        let again = fixture.invite(&["held@example.test"], "second-held").await;
        assert_eq!(again["results"][0]["status"], "suspended");
        assert_eq!(fixture.sent(), sent);

        fixture.invite(&["late@example.test"], "late-batch").await;
        let token = fixture.last_token();
        let late_id = fixture.accounts_named("late@example.test").await[0].0.clone();
        fixture.call("app_user_suspend", json!({"userId": late_id})).await.unwrap();
        let refused = fixture.answer(APP_HOST, &token, PASSWORD).await;
        assert!(!has_cookie(&refused));
        assert_eq!(fixture.accounts_named("late@example.test").await[0].1, "suspended");

        fixture.invite(&["race@example.test"], "race-batch").await;
        let token = fixture.last_token();
        fixture
            .db()
            .await
            .execute("UPDATE app_users SET state = 'suspended' WHERE email = 'race@example.test'", [])
            .unwrap();
        let refused = fixture.answer(APP_HOST, &token, PASSWORD).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        assert!(!has_cookie(&refused));
        assert_eq!(fixture.accounts_named("race@example.test").await[0].1, "suspended");
    }

    #[tokio::test]
    async fn two_concurrent_acceptances_produce_one_account() {
        let fixture = fixture(SignupMode::Invitation);
        fixture.invite(&["twice@example.test"], "twice-batch").await;
        let token = fixture.last_token();
        let (first, second) = tokio::join!(
            fixture.answer(APP_HOST, &token, PASSWORD),
            fixture.answer(APP_HOST, &token, "other password")
        );
        let mut statuses = [first.status(), second.status()];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::GONE]);
        assert_eq!(fixture.accounts_named("twice@example.test").await.len(), 1);

        fixture.invite(&["threads@example.test"], "threads-batch").await;
        let token = fixture.last_token();
        let app = fixture.app(APP_HOST).await;
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let (auth, token, barrier) = (store(&fixture.state, &app).unwrap(), token.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let chosen = NewPassword::prepare(PASSWORD).unwrap();
                    barrier.wait();
                    accept_in(&auth, &token, chosen, |_| true).is_ok()
                })
            })
            .collect();
        let accepted = handles.into_iter().map(|handle| handle.join().unwrap()).filter(|ok| *ok).count();
        assert_eq!(accepted, 1);
        assert_eq!(fixture.accounts_named("threads@example.test").await.len(), 1);
        let consumed: i64 = fixture
            .db()
            .await
            .query_row(
                "SELECT COUNT(*) FROM account_challenges WHERE purpose = 'invitation' AND consumed_at IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(consumed, 2, "one consumption per invitation");
    }

    #[tokio::test]
    async fn a_token_from_another_deployment_an_expired_one_or_a_replaced_one_does_nothing() {
        let fixture = fixture(SignupMode::Invitation);
        fixture.invite(&["ana@example.test"], "scope-batch").await;
        let first = fixture.last_token();
        assert_eq!(fixture.answer(OTHER_HOST, &first, PASSWORD).await.status(), StatusCode::GONE, "another Deployment");

        let listed = fixture.call("app_invitations_list", json!({})).await.unwrap();
        let invitation = listed["invitations"][0]["invitationId"].as_str().unwrap().to_owned();
        let resent = fixture
            .call("app_invitation_resend", json!({"invitationId": invitation, "idempotencyKey": "resend-one"}))
            .await
            .unwrap();
        assert_eq!(resent["delivery"], "queued");
        let second = fixture.last_token();
        assert_ne!(first, second);
        assert_eq!(
            fixture.answer(APP_HOST, &first, PASSWORD).await.status(),
            StatusCode::GONE,
            "resend invalidates the earlier link"
        );

        fixture
            .db()
            .await
            .execute("UPDATE account_challenges SET expires_at = 1 WHERE purpose = 'invitation'", [])
            .unwrap();
        assert_eq!(fixture.answer(APP_HOST, &second, PASSWORD).await.status(), StatusCode::GONE, "expired");
        let listed = fixture.call("app_invitations_list", json!({})).await.unwrap();
        assert_eq!(listed["invitations"][0]["status"], "expired");

        fixture
            .call("app_invitation_resend", json!({"invitationId": invitation, "idempotencyKey": "resend-two"}))
            .await
            .unwrap();
        assert_eq!(fixture.answer(APP_HOST, &fixture.last_token(), PASSWORD).await.status(), StatusCode::OK);
        assert!(
            fixture
                .call("app_invitation_resend", json!({"invitationId": invitation, "idempotencyKey": "resend-three"}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_retried_create_with_the_same_key_produces_one_invitation_and_one_email() {
        let fixture = fixture(SignupMode::Invitation);
        let first = fixture
            .invite(&["ana@example.test", "ANA@example.test", "not an email", "bo@example.test"], "retry-key-1")
            .await;
        let statuses: Vec<_> =
            first["results"].as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap().to_owned()).collect();
        assert_eq!(statuses, ["invited", "invalid-email", "invited"]);
        assert_eq!(fixture.sent(), 2);
        let retried = fixture
            .invite(&["ana@example.test", "ANA@example.test", "not an email", "bo@example.test"], "retry-key-1")
            .await;
        assert_eq!(retried, first, "the retry returns the first answer");
        assert_eq!(fixture.sent(), 2, "and sends nothing");
        let rows: i64 =
            fixture.db().await.query_row("SELECT COUNT(*) FROM app_invitations", [], |row| row.get(0)).unwrap();
        assert_eq!(rows, 2);
        let reused = fixture
            .call("app_invitations_create", json!({"emails": ["cy@example.test"], "idempotencyKey": "retry-key-1"}))
            .await;
        assert!(reused.unwrap_err().to_string().contains("different request"));
        let again = fixture.invite(&["ana@example.test"], "retry-key-2").await;
        assert_eq!(again["results"][0]["status"], "already-invited");
        assert_eq!(fixture.sent(), 2);
    }

    #[tokio::test]
    async fn an_active_account_is_told_to_sign_in_and_keeps_its_password() {
        let fixture = fixture(SignupMode::Open);
        fixture.invite(&["ana@example.test"], "member-batch").await;
        assert_eq!(fixture.answer(APP_HOST, &fixture.last_token(), PASSWORD).await.status(), StatusCode::OK);
        let again = fixture.invite(&["ana@example.test"], "member-again").await;
        assert_eq!(again["results"][0]["status"], "already-member");

        fixture.invite(&["bo@example.test"], "bo-batch").await;
        let token = fixture.last_token();
        fixture
            .db()
            .await
            .execute("UPDATE app_users SET state = 'active' WHERE email = 'bo@example.test'", [])
            .unwrap();
        let app = fixture.app(APP_HOST).await;
        assert_eq!(inspect(&fixture.state, &app, &token).await.unwrap()["status"], "existing-account");
        assert_eq!(fixture.answer(APP_HOST, &token, PASSWORD).await.status(), StatusCode::CONFLICT);
        let listed = fixture.call("app_invitations_list", json!({})).await.unwrap();
        let invitation = listed["invitations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|invitation| invitation["email"] == "bo@example.test")
            .expect("The list contains Bo's invitation.");
        assert_eq!(invitation["status"], "already-member");
        let hash: String = fixture
            .db()
            .await
            .query_row("SELECT password_hash FROM app_users WHERE email = 'bo@example.test'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(hash, auth::NO_PASSWORD, "the invitation did not set a password");
    }

    #[tokio::test]
    async fn revoking_ends_the_link_and_removes_the_unused_account() {
        let fixture = fixture(SignupMode::Invitation);
        let created = fixture.invite(&["ana@example.test"], "revoke-batch").await;
        let invitation = created["results"][0]["invitationId"].as_str().unwrap().to_owned();
        let token = fixture.last_token();
        let revoked = fixture.call("app_invitation_revoke", json!({"invitationId": invitation})).await.unwrap();
        assert_eq!(revoked["status"], "revoked");
        assert_eq!(fixture.answer(APP_HOST, &token, PASSWORD).await.status(), StatusCode::GONE);
        assert!(fixture.accounts_named("ana@example.test").await.is_empty());
        assert!(
            fixture
                .call("app_invitation_resend", json!({"invitationId": invitation, "idempotencyKey": "after-revoke"}))
                .await
                .is_err()
        );
        assert_eq!(fixture.invite(&["ana@example.test"], "revoke-again").await["results"][0]["status"], "invited");
    }

    #[tokio::test]
    async fn without_mail_nothing_is_created() {
        let mut fixture = fixture(SignupMode::Invitation);
        fixture.state.accounts.mail = None;
        let refused = fixture
            .call("app_invitations_create", json!({"emails": ["ana@example.test"], "idempotencyKey": "no-mail-1"}))
            .await;
        assert!(refused.unwrap_err().to_string().contains("Email is not configured"));
        assert!(fixture.accounts_named("ana@example.test").await.is_empty());
        let too_many: Vec<String> = (0..=MAX_BATCH).map(|n| format!("p{n}@example.test")).collect();
        fixture.state.accounts.mail = Some(fixture.mailbox.clone() as Arc<dyn AccountMail>);
        let refused =
            fixture.call("app_invitations_create", json!({"emails": too_many, "idempotencyKey": "too-many-1"})).await;
        assert!(refused.is_err());
        assert_eq!(fixture.sent(), 0);
    }

    #[tokio::test]
    async fn a_copy_carries_recipients_and_history_but_no_working_link() {
        let fixture = fixture(SignupMode::Invitation);
        fixture.invite(&["ana@example.test", "bo@example.test"], "copy-batch").await;
        let first = fixture.mailbox.0.lock().unwrap()[0].link.split_once("#invitation=").unwrap().1.to_owned();
        let pending = fixture.last_token();
        assert_eq!(fixture.answer(APP_HOST, &first, PASSWORD).await.status(), StatusCode::OK);

        let app = fixture.app(APP_HOST).await;
        let carried = fixture.root.join("carried.sqlite");
        crate::copies::vacuum_into(&crate::layout::identity(&fixture.root, &app.id), &carried).unwrap();
        crate::package::revoke_access(&carried).unwrap();
        let copy = Connection::open(&carried).unwrap();
        let count = |sql: &str| copy.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM app_invitations"), 2, "the history travels");
        assert_eq!(
            count("SELECT COUNT(*) FROM app_invitations WHERE token_hash IS NOT NULL"),
            0,
            "no token hash travels"
        );
        assert_eq!(count("SELECT COUNT(*) FROM account_challenges"), 0);
        assert_eq!(count("SELECT COUNT(*) FROM app_invitation_requests"), 0);
        drop(copy);

        let imported_id = Uuid::new_v4().to_string();
        let directory = crate::layout::data(&fixture.root, &imported_id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::copy(&carried, crate::layout::identity(&fixture.root, &imported_id)).unwrap();
        let imported = Deployment {
            id: imported_id,
            hostname: "invite-imported.localhost".into(),
            url: "http://invite-imported.localhost".into(),
            ..app.clone()
        };
        fixture.state.deployments.write().await.insert(imported.hostname.clone(), imported.clone());
        let answer = |token: String| {
            let state = fixture.state.clone();
            let imported = imported.clone();
            async move { accept(&state, &imported, &token, PASSWORD).await }
        };
        assert!(
            matches!(answer(pending.clone()).await, Err(AuthError::InvalidChallenge)),
            "the old link fails at the destination"
        );
        let listed = run(
            &fixture.state,
            &imported,
            &Inviter { id: OWNER.into(), email: None },
            "app_invitations_list",
            &json!({"limit": 1}),
        )
        .await
        .unwrap();
        let rest = run(
            &fixture.state,
            &imported,
            &Inviter { id: OWNER.into(), email: None },
            "app_invitations_list",
            &json!({"cursor": listed["nextCursor"]}),
        )
        .await
        .unwrap();
        for damaged in ["x", "1700000000", "1700000000:", "later:id"] {
            let refused = run(
                &fixture.state,
                &imported,
                &Inviter { id: OWNER.into(), email: None },
                "app_invitations_list",
                &json!({"cursor": damaged}),
            )
            .await
            .unwrap_err();
            assert!(refused.to_string().contains("Invalid cursor."), "{damaged}: {refused}");
        }
        let mut statuses: Vec<(String, String)> = [&listed, &rest]
            .iter()
            .flat_map(|page| page["invitations"].as_array().unwrap().clone())
            .map(|row| (row["email"].as_str().unwrap().to_owned(), row["status"].as_str().unwrap().to_owned()))
            .collect();
        statuses.sort();
        assert_eq!(
            statuses,
            [("ana@example.test".into(), "accepted".into()), ("bo@example.test".into(), "needs-resend".into())]
        );
        assert_eq!(
            fixture.login("ana@example.test", PASSWORD).await,
            StatusCode::OK,
            "the accepted account keeps its password at the origin"
        );

        let bo = rest["invitations"]
            .as_array()
            .unwrap()
            .iter()
            .chain(listed["invitations"].as_array().unwrap())
            .find(|row| row["email"] == "bo@example.test")
            .unwrap()["invitationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let resent = run(
            &fixture.state,
            &imported,
            &Inviter { id: OWNER.into(), email: None },
            "app_invitation_resend",
            &json!({"invitationId": bo, "idempotencyKey": "copy-resend"}),
        )
        .await
        .unwrap();
        assert_eq!(resent["delivery"], "queued");
        let link = fixture.mailbox.0.lock().unwrap().last().unwrap().link.clone();
        assert!(link.starts_with("http://invite-imported.localhost/_konae/invitation#invitation="));
        assert!(answer(fixture.last_token()).await.is_ok());
    }

    #[tokio::test]
    async fn users_list_pages_and_suspension_round_trips() {
        let fixture = fixture(SignupMode::Open);
        fixture.invite(&["a@example.test", "b@example.test", "c@example.test"], "users-batch").await;
        let first = fixture.call("app_users_list", json!({"limit": 2})).await.unwrap();
        assert_eq!(first["users"].as_array().unwrap().len(), 2);
        let rest = fixture.call("app_users_list", json!({"cursor": first["nextCursor"]})).await.unwrap();
        assert_eq!(rest["users"][0]["email"], "c@example.test");
        assert!(rest["nextCursor"].is_null());
        let pending = fixture.call("app_users_list", json!({"state": "pending"})).await.unwrap();
        assert_eq!(pending["users"].as_array().unwrap().len(), 3);
        let user = first["users"][0]["userId"].as_str().unwrap().to_owned();
        assert_eq!(fixture.call("app_user_suspend", json!({"userId": user})).await.unwrap()["state"], "suspended");
        assert_eq!(
            fixture.call("app_user_resume", json!({"userId": user})).await.unwrap()["state"],
            "pending",
            "never verified"
        );
        assert!(fixture.call("app_user_resume", json!({"userId": user})).await.is_err());
        assert!(fixture.call("app_user_suspend", json!({"userId": "nobody"})).await.is_err());
    }
}
