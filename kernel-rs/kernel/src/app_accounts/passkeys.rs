use super::{accounts, auth, policy};
use crate::{AppLock, AppState, Deployment};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use webauthn_rs::prelude::*;

const CHALLENGE_SECONDS: i64 = 300;

pub(super) fn migrate(db: &Connection) -> rusqlite::Result<()> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('app_users') WHERE name='handle')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch("CREATE TABLE migrated_users(
            id TEXT PRIMARY KEY, email TEXT UNIQUE COLLATE NOCASE, password_hash TEXT NOT NULL,
            created_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('pending','active','suspended')),
            verified_at INTEGER, display_name TEXT, handle TEXT UNIQUE,
            CHECK((email IS NOT NULL AND handle IS NULL AND display_name IS NULL)
                OR (email IS NULL AND handle IS NOT NULL AND display_name IS NOT NULL AND verified_at IS NULL AND password_hash='unset')));
            INSERT INTO migrated_users(id,email,password_hash,created_at,state,verified_at)
              SELECT id,email,password_hash,created_at,state,verified_at FROM app_users;
            DROP TABLE app_users;
            ALTER TABLE migrated_users RENAME TO app_users;")?;
    }
    db.execute_batch("CREATE TABLE IF NOT EXISTS passkeys(
        id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES app_users(id), rp TEXT NOT NULL,
        credential TEXT NOT NULL, created INTEGER NOT NULL, used INTEGER, revoked INTEGER);
        CREATE INDEX IF NOT EXISTS passkeys_account ON passkeys(user_id);
        CREATE TABLE IF NOT EXISTS passkey_links(
        hash TEXT PRIMARY KEY, user_id TEXT NOT NULL UNIQUE REFERENCES app_users(id), origin TEXT NOT NULL, expires INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS passkey_challenges(
        hash TEXT PRIMARY KEY, origin TEXT NOT NULL, purpose TEXT NOT NULL, state TEXT NOT NULL,
        user_id TEXT, link TEXT, expires INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS passkey_audit(
        actor TEXT NOT NULL, operation TEXT NOT NULL, user_id TEXT NOT NULL, created INTEGER NOT NULL);")
}

fn credential(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": row.get::<_, String>(0)?,
        "rp": row.get::<_, String>(1)?,
        "created": row.get::<_, i64>(2)?,
        "used": row.get::<_, Option<i64>>(3)?,
        "revoked": row.get::<_, Option<i64>>(4)?,
    }))
}

fn list(db: &Connection, user: &str) -> rusqlite::Result<Vec<Value>> {
    db.prepare(
        "SELECT id,rp,created,used,revoked FROM passkeys WHERE user_id=?1 ORDER BY created,id",
    )?
    .query_map([user], credential)?
    .collect()
}

pub(super) fn list_for_users<'a>(
    db: &Connection,
    ids: impl ExactSizeIterator<Item = &'a str>,
) -> rusqlite::Result<std::collections::HashMap<String, Vec<Value>>> {
    let mut keys = std::collections::HashMap::<String, Vec<Value>>::new();
    if ids.len() == 0 {
        return Ok(keys);
    }
    let slots = vec!["?"; ids.len()].join(",");
    let mut query = db.prepare(&format!(
        "SELECT id,rp,created,used,revoked,user_id FROM passkeys
         WHERE user_id IN ({slots}) ORDER BY created,id"
    ))?;
    let mut rows = query.query(rusqlite::params_from_iter(ids))?;
    while let Some(row) = rows.next()? {
        keys.entry(row.get(5)?).or_default().push(credential(row)?);
    }
    Ok(keys)
}

pub(super) fn invalidate(db: &Connection, user: &str) -> rusqlite::Result<()> {
    for table in ["app_sessions", "passkey_links", "passkey_challenges"] {
        db.execute(&format!("DELETE FROM {table} WHERE user_id=?1"), [user])?;
    }
    Ok(())
}

// A replacement can predate enrollment. Keep restrictions until the matching rows return.
fn ensure_restrictions(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS main.passkey_restrictions(
            kind TEXT NOT NULL CHECK(kind IN ('credential','account')),
            subject TEXT NOT NULL, recorded INTEGER NOT NULL,
            PRIMARY KEY(kind,subject));",
    )
}

pub(crate) fn carry_restrictions(db: &Connection, live: &Connection) -> Result<()> {
    let has_keys = crate::table_exists(live, "passkeys")?;
    let has_pending = crate::table_exists(live, "passkey_restrictions")?;
    if !has_keys && !has_pending {
        return Ok(());
    }
    ensure_restrictions(db)?;
    if has_pending {
        db.execute_batch(
            "INSERT INTO main.passkey_restrictions(kind,subject,recorded)
             SELECT kind,subject,recorded FROM live.passkey_restrictions WHERE true
             ON CONFLICT(kind,subject) DO UPDATE SET recorded=excluded.recorded;",
        )?;
    }
    if has_keys {
        db.execute_batch(
            "INSERT INTO main.passkey_restrictions(kind,subject,recorded)
             SELECT 'credential',id,revoked FROM live.passkeys WHERE revoked IS NOT NULL
             ON CONFLICT(kind,subject) DO UPDATE SET recorded=excluded.recorded;
             INSERT INTO main.passkey_restrictions(kind,subject,recorded)
             SELECT 'account',id,unixepoch() FROM live.app_users WHERE state='suspended' AND (handle IS NOT NULL OR id IN (SELECT user_id FROM live.passkeys))
             ON CONFLICT(kind,subject) DO NOTHING;",
        )?;
    }
    db.execute_batch(
        "UPDATE main.passkeys SET revoked=r.recorded FROM main.passkey_restrictions r
         WHERE r.kind='credential' AND r.subject=passkeys.id AND passkeys.revoked IS NULL;
         UPDATE main.app_users SET state='suspended'
         WHERE (handle IS NOT NULL OR id IN (SELECT user_id FROM main.passkeys))
         AND id IN (SELECT subject FROM main.passkey_restrictions WHERE kind='account');
         DELETE FROM main.passkey_restrictions
         WHERE (kind='credential' AND subject IN (SELECT id FROM main.passkeys WHERE revoked IS NOT NULL))
            OR (kind='account' AND subject IN (SELECT id FROM main.app_users WHERE state='suspended'
                AND (handle IS NOT NULL OR id IN (SELECT user_id FROM main.passkeys))));"
    )?;
    Ok(())
}

fn remember_missing(db: &Connection, kind: &str, subject: &str) -> Result<usize> {
    ensure_restrictions(db)?;
    Ok(db.execute(
        "INSERT INTO passkey_restrictions(kind,subject,recorded) VALUES(?1,?2,?3)
         ON CONFLICT(kind,subject) DO NOTHING",
        params![kind, subject, auth::now_seconds()],
    )?)
}

fn pending(db: &Connection, kind: &str, subject: &str) -> Result<bool> {
    Ok(crate::table_exists(db, "passkey_restrictions")?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM passkey_restrictions WHERE kind=?1 AND subject=?2)",
            params![kind, subject],
            |r| r.get::<_, bool>(0),
        )?)
}

fn account_exists(db: &Connection, user: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM app_users WHERE id=?1)",
        [user],
        |r| r.get(0),
    )
}

pub(crate) fn app_suspended(db: &Connection, user: &str) -> Result<bool> {
    if account_exists(db, user)? {
        return auth::is_suspended(db, user);
    }
    pending(db, "account", user)
}

pub(crate) fn restore_app_suspension(db: &Connection, user: &str) -> Result<usize> {
    let mut changed = auth::restore_suspension(db, user)?;
    if crate::table_exists(db, "passkeys")? {
        invalidate(db, user)?;
    }
    if !account_exists(db, user)? {
        changed += remember_missing(db, "account", user)?;
    }
    Ok(changed)
}

pub(crate) fn revoked(db: &Connection, key: &str) -> Result<bool> {
    if pending(db, "credential", key)? {
        return Ok(true);
    }
    Ok(crate::table_exists(db, "passkeys")?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM passkeys WHERE id=?1 AND revoked IS NOT NULL)",
            [key],
            |r| r.get(0),
        )?)
}

pub(crate) fn restore(db: &Connection, key: &str) -> Result<usize> {
    if !crate::table_exists(db, "passkeys")? {
        return remember_missing(db, "credential", key);
    }
    let changed = db.execute(
        "UPDATE passkeys SET revoked=?2 WHERE id=?1 AND revoked IS NULL",
        params![key, auth::now_seconds()],
    )?;
    if changed > 0 {
        let user: String =
            db.query_row("SELECT user_id FROM passkeys WHERE id=?1", [key], |r| {
                r.get(0)
            })?;
        invalidate(db, &user)?;
    } else if !revoked(db, key)? {
        return remember_missing(db, "credential", key);
    }
    Ok(changed)
}

pub(crate) fn origin(address: &str) -> Result<Url> {
    let url = Url::parse(address)?;
    let host = url.domain().context("Passkeys need an app hostname.")?;
    ensure!(
        (url.scheme() == "https" || url.scheme() == "http" && host.ends_with(".localhost"))
            && url.path() == "/"
            && url.origin().ascii_serialization() == address.trim_end_matches('/'),
        "Passkeys require an isolated HTTPS app hostname or a local app under .localhost."
    );
    Ok(url)
}

fn selected(state: &AppState, app: &Deployment) -> Result<Url> {
    policy::validate_app(app)?;
    ensure!(policy::passkeys(app), policy::PASSKEY_POLICY);
    let url = origin(&crate::domain::passkey_url(state, app))?;
    ensure!(
        url.domain() != Url::parse(&state.public_origin)?.domain()
            && url.domain() != crate::path::path_host(state).as_deref(),
        "Use a separate hostname for this app."
    );
    Ok(url)
}

// Sign-ins write to the same capped database, so signup stops while they still have room.
const SIGNUP_DATABASE_BYTES: u64 = auth::MAX_IDENTITY_DATABASE_BYTES / 2;
const SIGNUP_CLOSED: &str = "This app does not let people create an account with only a passkey.";
const SIGNUP_FULL: &str = "This app cannot take more accounts created with only a passkey. Ask its owner.";
const NAME_INVALID: &str = "Give the account a display name of up to 100 characters.";

fn display_name(input: &str) -> Result<&str> {
    let name = input.trim();
    ensure!(
        !name.is_empty() && name.chars().count() <= 100 && !name.chars().any(char::is_control),
        NAME_INVALID
    );
    Ok(name)
}

fn insert_personal(db: &Connection, account: &NewAccount, state: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO app_users(id,display_name,handle,password_hash,created_at,state)
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![account.id, account.name, account.handle, auth::NO_PASSWORD, auth::now_seconds(), state],
    )?;
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct NewAccount {
    id: String,
    handle: String,
    name: String,
}

impl NewAccount {
    fn named(input: &str) -> Result<Self> {
        Ok(Self {
            id: Uuid::new_v4().to_string(),
            handle: Uuid::new_v4().to_string(),
            name: display_name(input)?.to_owned(),
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SignupChallenge {
    account: NewAccount,
    registration: PasskeyRegistration,
}

fn signup_has_room(db: &Connection) -> rusqlite::Result<bool> {
    let used: u64 = db.query_row(
        "SELECT (page_count-freelist_count)*page_size FROM pragma_page_count,pragma_freelist_count,pragma_page_size",
        [],
        |row| row.get(0),
    )?;
    Ok(used < SIGNUP_DATABASE_BYTES)
}

/// A link that adds or replaces a key opens an account that already holds data.
const REPLACEMENT_LINK_SECONDS: i64 = 600;

fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn revocation_keys(
    db: &Connection,
    user: &str,
    action: &str,
    key: &str,
    retry: bool,
) -> Result<Vec<String>> {
    let ids = db
        .prepare(
            "SELECT id FROM passkeys WHERE user_id=?1 AND
        ((revoked IS NULL AND (?2='reset' OR id=?3)) OR (?4 AND revoked IS NOT NULL))",
        )?
        .query_map(params![user, action, key, retry], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    ensure!(
        action == "reset" || ids.iter().any(|id| id == key),
        "Choose an active credential for this account."
    );
    Ok(ids)
}

pub(super) struct Account<'a> {
    pub state: &'a str,
    pub email: Option<&'a str>,
    pub email_verified: bool,
    pub approved: bool,
    pub password_unset: bool,
}

pub(super) struct Access {
    pub enroll: bool,
    pub reset: bool,
    pub add: bool,
    pub needs_password: bool,
}

impl Account<'_> {
    pub fn access(&self, app: &Deployment, keys: &[Value]) -> Access {
        let only = policy::passkeys_only(app);
        let active = self.state == "active";
        let pending = self.state == "pending";
        let first = keys.is_empty() && self.password_unset && !self.email_verified;
        let needs_password = first && active && self.approved && self.email.is_some();
        let allowed = self.email.is_none_or(|email| app.signup_policy.allows_invitation(email));
        let owner_recovery = self.email.is_none()
            || (self.password_unset && (self.approved || self.email_verified))
            || (only && self.email_verified);
        Access {
            enroll: first && (pending || needs_password) && allowed,
            reset: (pending || active) && !keys.is_empty() && owner_recovery,
            add: active && ((!only && !self.password_unset) || keys.iter().any(|k| k["revoked"].is_null())),
            needs_password,
        }
    }
}

fn prepare_enrollment(db: &Connection, user: &str, now: i64) -> Result<()> {
    let email_account = db.execute(
        "UPDATE app_users SET state='pending', owner_verified_at=coalesce(owner_verified_at, ?2)
         WHERE id=?1 AND email IS NOT NULL AND verified_at IS NULL",
        params![user, now],
    )?;
    if email_account != 0 {
        super::invitations::cancel_pending(db, user, now)?;
    }
    Ok(())
}

pub async fn manage(
    state: &AppState,
    app: &Deployment,
    actor: &str,
    action: &str,
    target: &str,
    key: &str,
    email: Option<&str>,
) -> Result<Value> {
    let _publication =
        AppLock::lock_project_publication(state, &app.project_id, &app.id, false).await;
    let _identity = AppLock::Identity.acquire(state, &app.id, true).await;
    state
        .app_recovery
        .allow_store_change(&app.id, "manage passkeys")?;
    let current = crate::find_project_deployment(&*state.deployments.read().await, &app.id)
        .context("App not published.")?;
    manage_locked(state, &current, actor, action, target, key, email).await
}

async fn manage_locked(
    state: &AppState,
    app: &Deployment,
    actor: &str,
    action: &str,
    target: &str,
    key: &str,
    email: Option<&str>,
) -> Result<Value> {
    let current = app;
    let address = selected(state, current)?.origin().ascii_serialization();
    let service = super::invitations::store(state, current)?;
    let mut pending = Vec::new();
    let (result, keys) = service.change(|db| {
        let now = auth::now_seconds();
        let mut keys = Vec::new();
        let user = if action == "enroll" {
            if let Some(email) = email {
                let email = auth::normalize_email(email)?;
                ensure!(app.signup_policy.allows_invitation(&email), "Add this email to the allowlist first.");
                ensure!(auth::account_state(db, &email)?.is_none(), "This email already has an account. Open Passkeys beside that user.");
                let id = auth::insert_pending_account(db, &email)?;
                db.execute("INSERT INTO app_account_names(user_id,name) VALUES(?1,?2)", params![id, display_name(target)?])?;
                id
            } else {
                let account = NewAccount::named(target)?;
                insert_personal(db, &account, "pending")?;
                account.id
            }
        } else {
            let (suspended, access) = db
                .query_row(
                    "SELECT state,email,verified_at IS NOT NULL,owner_verified_at IS NOT NULL,password_hash=?2
                     FROM app_users WHERE id=?1",
                    params![target, auth::NO_PASSWORD],
                    |row| {
                        let state = row.get::<_, String>(0)?;
                        let email = row.get::<_, Option<String>>(1)?;
                        let account = Account {
                            state: &state, email: email.as_deref(), email_verified: row.get(2)?,
                            approved: row.get(3)?, password_unset: row.get(4)?,
                        };
                        Ok((state == "suspended", account.access(app, &list(db, target)?)))
                    },
                )
                .context("Choose an app account by ID.")?;
            ensure!(!suspended || action == "revoke", "This account is suspended.");
            match action {
                "add" => ensure!(
                    access.add,
                    "This account needs a way to sign in first. Register its first passkey or recover access."
                ),
                "cancel" => {
                    let hash: String = db
                        .query_row(
                            "SELECT hash FROM passkey_links WHERE user_id=?1",
                            [target],
                            |r| r.get(0),
                        )
                        .context("This link is no longer active.")?;
                    ensure!(
                        auth::hash_token(&hash) == key,
                        "The link changed. Refresh the account."
                    );
                    db.execute("DELETE FROM passkey_links WHERE hash=?1", [&hash])?;
                    db.execute("DELETE FROM passkey_challenges WHERE link=?1", [&hash])?;
                }
                "restart" => ensure!(
                    access.enroll,
                    "Choose an allowed account that has never had a sign-in method."
                ),
                "reset" | "revoke" => {
                    ensure!(action == "revoke" || access.reset, "Use email recovery for this account.");
                    let subject = format!("{}/{target}", app.id);
                    let phase = "revoking passkeys";
                    pending =
                        crate::copies::Pending::unfinished(&state.data_root, &subject, phase)?;
                    keys = revocation_keys(db, target, action, key, !pending.is_empty())?;
                    if !keys.is_empty() {
                        pending.push(crate::copies::Pending::begin(
                            &state.data_root,
                            &subject,
                            phase,
                        )?);
                    }
                    for id in &keys {
                        crate::copies::disk::queue_revocation(
                            &state.data_root,
                            &crate::recovery::Entry::new("passkey", Some(&app.id), id, "revoked"),
                        )?;
                        restore(db, id)?;
                    }
                    invalidate(db, target)?;
                    if action == "reset" {
                        db.execute(
                            "UPDATE app_users SET state='pending', password_hash=?2 WHERE id=?1",
                            params![target, auth::NO_PASSWORD],
                        )?;
                    }
                }
                _ => anyhow::bail!("Choose enroll, add, restart, cancel, reset or revoke."),
            }
            target.to_owned()
        };
        if matches!(action, "enroll" | "restart" | "reset") {
            prepare_enrollment(db, &user, now)?;
        }
        db.execute(
            "INSERT INTO passkey_audit VALUES(?1,?2,?3,?4)",
            params![actor, action, user, now],
        )?;
        let mut result = json!({"userId":user});
        if !matches!(action, "revoke" | "cancel") {
            let token = if action == "add" { format!("add_{}", secret()) } else { secret() };
            let grant = link_grant(&token);
            let expires = now + if matches!(action, "enroll" | "restart") { auth::INVITATION_TTL_SECONDS } else { REPLACEMENT_LINK_SECONDS };
            if action == "add" {
                db.execute("DELETE FROM passkey_links WHERE user_id=?1", [&user])?;
            } else {
                invalidate(db, &user)?;
            }
            db.execute(
                "INSERT INTO passkey_links VALUES(?1,?2,?3,?4)",
                params![grant, user, address, expires],
            )?;
            let name: String = db.query_row(
                "SELECT coalesce(u.display_name,n.name,u.email) FROM app_users u
                 LEFT JOIN app_account_names n ON n.user_id=u.id WHERE u.id=?1",
                [&user],
                |r| r.get(0),
            )?;
            result["name"] = json!(name);
            result["expiresAt"] = json!(expires);
            result["enrollmentId"] = json!(auth::hash_token(&grant));
            let kind = if action == "add" { "add" } else { "enroll" };
            result["url"] = json!(format!("{address}/_konae/passkeys#{kind}={token}"));
        }
        Ok((result, keys))
    })?;
    if matches!(action, "reset" | "revoke") {
        crate::server::app_oauth::revoke_user_tokens_at(&state.data_root, &app.id, target)?;
    }
    for id in keys {
        crate::recovery::record_targets(
            state,
            crate::recovery::Entry::new("passkey", Some(&app.id), &id, "revoked"),
        )
        .await?;
    }
    for record in pending {
        record.finish()?;
    }
    Ok(result)
}

fn matches_host(headers: &HeaderMap, url: &Url) -> bool {
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|host| {
            host.eq_ignore_ascii_case(&url[url::Position::BeforeHost..url::Position::AfterPort])
        })
}

pub(super) fn session_key(address: &str, token: &str) -> String {
    let digest = auth::hash_token(&format!("passkey:{address}\0{token}"));
    if token.starts_with("pk_") {
        format!("pk\0{digest}")
    } else {
        digest
    }
}

pub(crate) fn selected_origin(
    state: &AppState,
    app: &Deployment,
    headers: &HeaderMap,
) -> Option<String> {
    let url = selected(state, app).ok()?;
    let host = headers.get(header::HOST)?.to_str().ok()?;
    (host.split(':').next() == url.domain()).then(|| url.origin().ascii_serialization())
}

const JOIN_BY_LINK: &str = r#"<p id="join">Only people the owner of this app invites can create an account. Open the link they sent you.</p>"#;
pub(crate) const SIGNUP_FORM: &str = r#"<form id="passkey-signup"><label>Your name <input name="name" required maxlength="100" autocomplete="name"></label><button>Create account with a passkey</button><p>You need no email or password. If you lose every device with your passkey, only the app's owner can let you back in.</p></form>"#;

pub(crate) fn login_page(state: &AppState, app: &Deployment, headers: &HeaderMap, signup: bool) -> Response {
    let Ok(url) = selected(state, app) else {
        return crate::error(StatusCode::FORBIDDEN, policy::PASSKEY_POLICY);
    };
    if !matches_host(headers, &url) {
        // The script keeps the page and its fragment, which a redirect from here cannot see.
        let address = url.origin().ascii_serialization();
        return accounts::html_page(format!(r#"<!doctype html><html lang="en"><meta charset="utf-8"><title>Opening the app</title><p><a href="{address}/">Open the app</a></p><script>location.replace("{address}"+location.pathname+location.search+location.hash)</script></html>"#));
    }
    accounts::html_page(
        crate::own_page::style(include_str!("passkeys.html"))
            .replace("{{signup}}", &if signup { format!("<h2>New here?</h2>{SIGNUP_FORM}") } else { JOIN_BY_LINK.to_owned() })
            .replace("{{script}}", include_str!("passkeys.js"))
            .replace("{{app}}", &crate::own_page::escape(&app.project_name)),
    )
}

pub(super) async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(app) = crate::deployment_for(&state, &headers).await else {
        return crate::error(StatusCode::NOT_FOUND, "Unknown app.");
    };
    login_page(&state, &app, &headers, false)
}

pub(super) async fn request(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let Some(app) = crate::deployment_for(&state, &headers).await else {
        return crate::error(StatusCode::NOT_FOUND, "Unknown app.");
    };
    let client = state
        .guards
        .client_ip(crate::request_peer(&request), &headers);
    let refused = || {
        crate::error(
            StatusCode::FORBIDDEN,
            "Passkey verification failed. Try again or ask the owner for a new link.",
        )
    };
    let Ok(bytes) = axum::body::to_bytes(request.into_body(), 65536).await else {
        return refused();
    };
    let Ok(input) = serde_json::from_slice::<Value>(&bytes) else {
        return refused();
    };
    let starting = input["credential"].is_null();
    let check_addition = starting && input["purpose"] == "addition";
    let phase = if starting { "start" } else { "finish" };
    let limit = if check_addition {
        state.guards.auth_attempt(&format!("passkey-link:{}", app.id), client, "status")
    } else {
        state.guards.auth_attempt(&app.id, client, &format!("passkey-{phase}-{client}"))
    };
    if let Err(wait) = limit {
        return crate::too_many_attempts(wait);
    }
    let token = if starting {
        secret()
    } else {
        let Some(token) = crate::cookie_value(&headers, browser_cookie(&state)) else {
            return refused();
        };
        token
    };
    let _project = AppLock::Project
        .acquire(&state, &app.project_id, false)
        .await;
    let _guard = AppLock::Identity.acquire(&state, &app.id, true).await;
    let Some(app) = crate::find_project_deployment(&*state.deployments.read().await, &app.id)
    else {
        return refused();
    };
    let Ok(url) = selected(&state, &app) else {
        return refused();
    };
    if !matches_host(&headers, &url)
        || headers.get(header::ORIGIN).and_then(|h| h.to_str().ok())
            != Some(&url.origin().ascii_serialization())
        || state
            .app_recovery
            .allow_store_change(&app.id, "use passkeys")
            .is_err()
    {
        return refused();
    }
    let Ok(service) = accounts::app_store(&state, &app) else {
        return refused();
    };
    if input["purpose"] == "signup" {
        if !policy::passkey_signup(&app) {
            return crate::error(StatusCode::FORBIDDEN, SIGNUP_CLOSED);
        }
        if starting && display_name(input["name"].as_str().unwrap_or_default()).is_err() {
            return crate::error(StatusCode::BAD_REQUEST, NAME_INVALID);
        }
        if !service.change(|db| Ok(signup_has_room(db)?)).unwrap_or(false) {
            return crate::error(StatusCode::SERVICE_UNAVAILABLE, SIGNUP_FULL);
        }
    }
    let operation = if matches!(input["purpose"].as_str(), Some("register" | "signup" | "invite")) {
        crate::usage::Operation::Signup
    } else {
        crate::usage::Operation::Login
    };
    let session = super::identity::session_token(&state, &app, &headers);
    let purpose = input["purpose"].as_str().unwrap_or_default();
    if check_addition {
        let Some(link) = input["token"].as_str() else { return refused() };
        let address = url.origin().ascii_serialization();
        let Ok(status) = service.read(|db| {
            Ok(link_status(db, &link_grant(link), &address, session.as_deref())?)
        }) else { return refused() };
        return crate::security::no_store(Json(json!({
            "valid": matches!(status, Some(Link::Addition { .. })),
            "ready": matches!(status, Some(Link::Addition { ready: true, .. })),
            "password": !policy::passkeys_only(&app) && matches!(status, Some(Link::Addition { password: true, .. }))
        })));
    }
    if starting
        && (matches!(purpose, "account" | "remove")
            || (purpose == "register" && input["token"].is_null()))
    {
        let Some(token) = session.as_deref() else {
            return refused();
        };
        let Ok(Some(user)) = service.authenticate(Some(token)) else {
            return refused();
        };
        if user.entered_by.is_some() {
            return refused();
        }
        let password = input["password"].as_str().unwrap_or_default();
        if !password.is_empty() && purpose != "account" {
            if state
                .guards
                .auth_attempt(&app.id, client, &user.user_id)
                .is_err()
            {
                return refused();
            }
            let check = user.user_id.clone();
            let proof = password.to_owned();
            let Ok(auth) = accounts::app_store(&state, &app) else {
                return refused();
            };
            if crate::blocking(move || auth.confirm_password(&check, &proof))
                .await
                .is_err()
            {
                state.guards.auth_failed(&app.id, client, &user.user_id);
                return refused();
            }
            if service.change(|db| Ok(confirm(db, token)?)).is_err() {
                return refused();
            }
        }
        let Ok(mut details) = service.change(|db| account_details(db, token)) else {
            return refused();
        };
        let can_remove_last = !policy::passkeys_only(&app) && details["personal"] == false;
        let needs_password = can_remove_last && accounts::mail_ready(&state).is_err();
        details["canRemoveLast"] = json!(can_remove_last);
        details["removeLastNeedsPassword"] = json!(needs_password);
        if purpose == "account" {
            return crate::security::no_store(Json(details));
        }
        if details["fresh"] != true {
            return refused();
        }
        if purpose == "remove" {
            let key = input["key"].as_str().unwrap_or_default();
            if (!can_remove_last || (needs_password && password.is_empty()))
                && details["keys"].as_array().is_none_or(|keys| {
                    !keys.iter().any(|k| k["rp"] == url.domain().unwrap_or_default() && k["id"] != key)
                })
            {
                return refused();
            }
            return match manage_locked(
                &state,
                &app,
                &format!("user:{}", user.user_id),
                "revoke",
                &user.user_id,
                key,
                None,
            )
            .await
            {
                Ok(result) => crate::security::no_store(Json(result)),
                Err(_) => refused(),
            };
        }
    }
    let scope = auth::deployment_scope(&app.id);
    let site = Site { url: &url, scope: &scope, policy: &app.signup_policy };
    let result = service.change(|db| ceremony(db, site, &token, input, session.as_deref()));
    match result {
        Ok(Step::Session(session)) => {
            crate::usage::count(&state.data_root, &app.id, operation);
            accounts::app_session_response(
                &crate::app_cookie_name(&state, &app.id, &headers),
                session,
            )
        }
        Ok(Step::Challenge(options)) => {
            let mut response = crate::security::no_store(Json(options));
            response.headers_mut().insert(
                header::SET_COOKIE,
                crate::http_only_cookie(
                    browser_cookie(&state),
                    &token,
                    CHALLENGE_SECONDS,
                    crate::CookieSameSite::Strict,
                )
                .unwrap(),
            );
            response
        }
        Err(_) => refused(),
    }
}

fn browser_cookie(state: &AppState) -> &'static str {
    if state.public_origin.starts_with("https://") {
        "__Host-konae_webauthn"
    } else {
        "konae_webauthn"
    }
}

enum Step {
    Session(auth::AuthSession),
    Challenge(Value),
}

pub(super) fn confirm(db: &Connection, token: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE app_sessions SET confirmed_at=?1 WHERE token_hash=?2 AND entered_by IS NULL",
        params![auth::now_seconds(), auth::hash_token(token)],
    )?;
    Ok(())
}

fn account_details(db: &Connection, token: &str) -> Result<Value> {
    let (id, name, personal, fresh): (String, String, bool, bool) = db.query_row(
        "SELECT u.id,coalesce(u.email,u.display_name),u.password_hash=?3,coalesce(s.confirmed_at>?2-300,0)
         FROM app_sessions s JOIN app_users u ON u.id=s.user_id
         WHERE s.token_hash=?1 AND s.entered_by IS NULL AND s.expires_at>?2 AND u.state='active'
         AND (u.email IS NULL OR u.verified_at IS NOT NULL OR (u.owner_verified_at IS NOT NULL
             AND EXISTS (SELECT 1 FROM passkeys k WHERE k.user_id=u.id AND k.revoked IS NULL)))",
        params![auth::hash_token(token),auth::now_seconds(),auth::NO_PASSWORD],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let keys: Vec<_> = list(db, &id)?
        .into_iter()
        .filter(|k| k["revoked"].is_null())
        .collect();
    Ok(json!({"userId":id,"name":name,"personal":personal,"fresh":fresh,"keys":keys}))
}

fn session_account(db: &Connection, grant: &str, session: Option<&str>) -> Result<String> {
    let token = session.context("Missing account session")?;
    ensure!(
        grant == format!("session:{}", auth::hash_token(token)),
        "Wrong session"
    );
    let details = account_details(db, token)?;
    ensure!(details["fresh"] == true, "Sign in again");
    Ok(details["userId"]
        .as_str()
        .context("Missing account")?
        .to_owned())
}

fn link_grant(token: &str) -> String {
    let hash = auth::hash_token(token);
    if token.starts_with("add_") { format!("add:{hash}") } else { hash }
}

enum Link {
    Enrollment { user: String, email: Option<String> },
    Addition { user: String, ready: bool, password: bool },
}

fn link_status(
    db: &Connection,
    grant: &str,
    address: &str,
    session: Option<&str>,
) -> rusqlite::Result<Option<Link>> {
    db.query_row(
        "SELECT u.id, u.state, u.email, EXISTS(
            SELECT 1 FROM app_sessions s WHERE s.user_id=u.id AND s.token_hash=?4
            AND s.entered_by IS NULL AND s.expires_at>?3),
            EXISTS(SELECT 1 FROM passkeys k WHERE k.user_id=u.id), u.password_hash<>?5
         FROM passkey_links l JOIN app_users u ON u.id=l.user_id
         WHERE l.hash=?1 AND l.origin=?2 AND l.expires>?3 AND (
            (u.state='active' AND (u.password_hash<>?5 OR EXISTS(
                SELECT 1 FROM passkeys k WHERE k.user_id=u.id AND k.revoked IS NULL)))
            OR (u.state='pending' AND l.hash NOT LIKE 'add:%'
              AND (u.email IS NULL OR u.verified_at IS NOT NULL OR
                 (u.owner_verified_at IS NOT NULL AND u.password_hash=?5))))",
        params![
            grant,
            address,
            auth::now_seconds(),
            session.map(auth::hash_token),
            auth::NO_PASSWORD
        ],
        |r| {
            let user = r.get(0)?;
            if r.get::<_, String>(1)? == "active" {
                Ok(Link::Addition { user, ready: r.get(3)?, password: r.get(5)? })
            } else {
                let previous = r.get::<_, bool>(4)?;
                Ok(Link::Enrollment { user, email: if previous { None } else { r.get(2)? } })
            }
        },
    ).optional()
}

fn link_account(
    db: &Connection,
    grant: &str,
    address: &str,
    session: Option<&str>,
    policy: &policy::SignupPolicy,
) -> Result<String> {
    match link_status(db, grant, address, session)? {
        Some(Link::Enrollment { user, email }) => {
            ensure!(email.is_none_or(|email| policy.allows_invitation(&email)), auth::AuthError::SignupClosed);
            Ok(user)
        }
        Some(Link::Addition { user, ready: true, .. }) => Ok(user),
        _ => anyhow::bail!("Sign in with the intended account or request a new link."),
    }
}

fn start_registration(
    web: &Webauthn,
    handle: &str,
    name: &str,
    exclude: Vec<CredentialID>,
) -> Result<(Value, PasskeyRegistration)> {
    let (options, state) =
        web.start_passkey_registration(Uuid::parse_str(handle)?, name, name, Some(exclude))?;
    let mut options = json!(options)["publicKey"].take();
    options["authenticatorSelection"]["residentKey"] = json!("required");
    options["authenticatorSelection"]["requireResidentKey"] = json!(true);
    Ok((options, state))
}

fn save_key(
    db: &Connection,
    web: &Webauthn,
    rp: &str,
    user: &str,
    credential: Value,
    registration: &PasskeyRegistration,
) -> Result<()> {
    let credential: RegisterPublicKeyCredential = serde_json::from_value(credential)?;
    // Registration requires a discoverable key. WebAuthn makes the browser's rk report optional.
    let resident = credential
        .extensions
        .cred_props
        .as_ref()
        .and_then(|props| props.rk);
    ensure!(resident != Some(false), "Discoverable credential required");
    let key = web.finish_passkey_registration(&credential, registration)?;
    let kid = URL_SAFE_NO_PAD.encode(key.cred_id());
    ensure!(credential.id == kid, "Credential mismatch");
    ensure!(!revoked(db, &kid)?, "Revoked credential");
    db.execute(
        "INSERT INTO passkeys(id,user_id,rp,credential,created) VALUES(?1,?2,?3,?4,?5)",
        params![kid, user, rp, serde_json::to_string(&key)?, auth::now_seconds()],
    )?;
    Ok(())
}

/// What a ceremony checks against the published app.
struct Site<'a> {
    url: &'a Url,
    scope: &'a str,
    policy: &'a policy::SignupPolicy,
}

fn ceremony(
    db: &Connection,
    Site { url, scope, policy }: Site<'_>,
    token: &str,
    input: Value,
    session_token: Option<&str>,
) -> Result<Step> {
    let now = auth::now_seconds();
    let address = url.origin().ascii_serialization();
    let rp = url.domain().context("Missing RP")?;
    let web = WebauthnBuilder::new(rp, url)?
        .timeout(std::time::Duration::from_secs(CHALLENGE_SECONDS as u64))
        .build()?;
    let hash = auth::hash_token(token);
    let purpose = input["purpose"].as_str().context("Missing purpose")?;
    let credential = input["credential"].clone();
    let mut link = None;
    let mut account = None;
    db.execute("DELETE FROM passkey_challenges WHERE expires<=?1", [now])?;
    db.execute("DELETE FROM passkey_links WHERE expires<=?1", [now])?;
    if !credential.is_null() {
        let (stored, user, grant): (String, Option<String>, Option<String>) = db.query_row(
            "DELETE FROM passkey_challenges WHERE hash=?1 AND origin=?2 AND purpose=?3
             RETURNING state,user_id,link",
            params![hash, address, purpose],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        ensure!(
            credential["id"].is_string()
                && credential["id"] == credential["rawId"]
                && credential["type"] == "public-key",
            "Invalid credential"
        );
        let encoded = credential["response"]["clientDataJSON"]
            .as_str()
            .context("Missing client data")?;
        let client: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded)?)?;
        ensure!(
            client["origin"] == address && client["crossOrigin"] != true,
            "Wrong app origin"
        );
        if purpose == "signup" {
            let SignupChallenge { account, registration } = serde_json::from_str(&stored)?;
            insert_personal(db, &account, "active")?;
            save_key(db, &web, rp, &account.id, credential, &registration)?;
            return session(db, account.id, account.name, &address);
        }
        if purpose == "invite" {
            let id = user.context("Missing account")?;
            let grant = grant.context("Missing invitation")?;
            ensure!(auth::invited_account(db, scope, policy, &grant)? == id, "Wrong account");
            auth::accept_without_password(db, &id, &grant)?;
            save_key(db, &web, rp, &id, credential, &serde_json::from_str(&stored)?)?;
            let name = db.query_row("SELECT email FROM app_users WHERE id=?1", [&id], |r| r.get(0))?;
            return session(db, id, name, &address);
        }
        if purpose == "register" {
            let id = user.context("Missing account")?;
            if let Some(grant) = grant.as_deref().filter(|g| g.starts_with("session:")) {
                ensure!(
                    session_account(db, grant, session_token)? == id,
                    "Wrong account"
                );
            } else if let Some(grant) = grant {
                ensure!(
                    link_account(db, &grant, &address, session_token, policy)? == id,
                    "Wrong account"
                );
                ensure!(
                    db.execute(
                        "DELETE FROM passkey_links WHERE hash=?1 AND user_id=?2 AND origin=?3",
                        params![grant, id, address]
                    )? == 1,
                    "Expired link"
                );
                let activated = db.execute(
                    "UPDATE app_users SET state='active' WHERE id=?1 AND state='pending'",
                    [&id],
                )?;
                if activated != 0 {
                    super::invitations::cancel_pending(db, &id, now)?;
                }
            }
            let name: String = db.query_row(
                "SELECT coalesce(email,display_name) FROM app_users WHERE id=?1 AND state='active'",
                [&id],
                |r| r.get(0),
            )?;
            save_key(db, &web, rp, &id, credential, &serde_json::from_str(&stored)?)?;
            return session(db, id, name, &address);
        }
        let assertion: PublicKeyCredential = serde_json::from_value(credential)?;
        let (handle, raw) = web.identify_discoverable_authentication(&assertion)?;
        let kid = URL_SAFE_NO_PAD.encode(raw);
        let (id,name,key):(String,String,String) = db.query_row(
            "SELECT u.id,coalesce(u.email,u.display_name),k.credential FROM passkeys k JOIN app_users u ON u.id=k.user_id
             WHERE k.id=?1 AND k.rp=?2 AND k.revoked IS NULL AND coalesce(u.handle,u.id)=?3 AND u.state='active'",
            params![kid,rp,handle.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        )?;
        let mut key: Passkey = serde_json::from_str(&key)?;
        let proof = web.finish_discoverable_authentication_v2(
            &assertion,
            serde_json::from_str(&stored)?,
            &key,
        )?;
        ensure!(
            proof.user_verified() && key.update_credential(&proof).is_some(),
            "Invalid assertion"
        );
        db.execute(
            "UPDATE passkeys SET credential=?2, used=?3 WHERE id=?1",
            params![kid, serde_json::to_string(&key)?, now],
        )?;
        if purpose == "login" {
            return session(db, id, name, &address);
        }
        ensure!(purpose == "add", "Invalid proof");
        account = Some(id);
    } else if purpose == "register" && input["token"].is_null() {
        let grant = format!(
            "session:{}",
            auth::hash_token(session_token.context("Missing session")?)
        );
        account = Some(session_account(db, &grant, session_token)?);
        link = Some(grant);
    } else if purpose == "invite" {
        let grant = auth::hash_token(input["token"].as_str().context("Missing invitation")?);
        account = Some(auth::invited_account(db, scope, policy, &grant)?);
        link = Some(grant);
    } else if purpose == "register" {
        let grant = link_grant(input["token"].as_str().context("Missing link")?);
        account = Some(link_account(db, &grant, &address, session_token, policy)?);
        link = Some(grant);
    }
    let signup = (purpose == "signup")
        .then(|| NewAccount::named(input["name"].as_str().context("Missing name")?))
        .transpose()?;
    let (purpose, options, state) = if let Some(account) = signup {
        let (options, registration) = start_registration(&web, &account.handle, &account.name, Vec::new())?;
        ("signup", options, serde_json::to_string(&SignupChallenge { account, registration })?)
    } else if let Some(id) = &account {
        let (handle, name): (String, String) = db.query_row(
            "SELECT coalesce(handle,id),coalesce(email,display_name) FROM app_users WHERE id=?1 AND state!='suspended'",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let exclude = list(db, id)?
            .into_iter()
            .filter(|k| k["rp"] == rp && k["revoked"].is_null())
            .map(|k| URL_SAFE_NO_PAD.decode(k["id"].as_str().unwrap_or_default()))
            .collect::<Result<_, _>>()?;
        let (options, state) = start_registration(&web, &handle, &name, exclude)?;
        (if purpose == "invite" { purpose } else { "register" }, options, serde_json::to_string(&state)?)
    } else {
        ensure!(matches!(purpose, "login" | "add"), "Unknown purpose");
        let (options, state) = web.start_discoverable_authentication()?;
        (
            purpose,
            json!(options)["publicKey"].take(),
            serde_json::to_string(&state)?,
        )
    };
    db.execute("DELETE FROM passkey_challenges WHERE rowid NOT IN (SELECT rowid FROM passkey_challenges ORDER BY rowid DESC LIMIT 127)",[])?;
    db.execute(
        "INSERT INTO passkey_challenges VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![hash, address, purpose, state, account, link, now + CHALLENGE_SECONDS],
    )?;
    Ok(Step::Challenge(
        json!({"options":options,"purpose":purpose}),
    ))
}

fn session(db: &Connection, user_id: String, name: String, address: &str) -> Result<Step> {
    let session = auth::issue_session_at(
        db,
        auth::AuthUser {
            user_id,
            name,
            entered_by: None,
        },
        Some(address),
    )?;
    confirm(db, &session_key(address, &session.token))?;
    Ok(Step::Session(session))
}

pub(crate) fn validate_store(
    path: &std::path::Path,
    methods: &[crate::SignInMethod],
) -> Result<()> {
    let passkeys = methods.contains(&crate::SignInMethod::Passkey);
    let only = methods == [crate::SignInMethod::Passkey];
    let db = crate::app_recovery::open_read_only(path)?;
    let mismatch: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM app_users WHERE
            (email IS NULL AND (NOT ?1 OR handle IS NULL OR verified_at IS NOT NULL OR password_hash!='unset' OR display_name IS NULL))
            OR (email IS NOT NULL AND (handle IS NOT NULL OR (?2 AND state='active'
                AND NOT EXISTS(SELECT 1 FROM passkeys k WHERE k.user_id=app_users.id)))))",
        [passkeys, only],
        |row| row.get(0),
    )?;
    ensure!(
        !mismatch,
        "Imported accounts require the same sign-in method."
    );
    if passkeys {
        let mut handles = db.prepare("SELECT handle FROM app_users WHERE handle IS NOT NULL")?;
        for handle in handles.query_map([], |row| row.get::<_, String>(0))? {
            let handle = handle?;
            ensure!(
                Uuid::parse_str(&handle)?.to_string() == handle,
                "Invalid passkey account."
            );
        }
    }
    {
        let mut query = db.prepare(
            "SELECT k.id,k.rp,k.credential,coalesce(u.handle,u.id),k.revoked IS NOT NULL FROM passkeys k
             LEFT JOIN app_users u ON k.user_id=u.id",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let key: Passkey = serde_json::from_str(&row.get::<_, String>(2)?)?;
            let rp = row.get::<_, String>(1)?;
            let account = row.get::<_, Option<String>>(3)?;
            ensure!(
                (passkeys || row.get::<_, bool>(4)?)
                    && URL_SAFE_NO_PAD.encode(key.cred_id()) == row.get::<_, String>(0)?
                    && origin(&format!("https://{rp}"))?.domain() == Some(rp.as_str())
                    && account
                        .is_some_and(|handle| Uuid::parse_str(&handle)
                            .is_ok_and(|id| id.to_string() == handle)),
                "Invalid passkey record."
            );
        }
    }
    db.verify_read()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn another_address_of_the_app_opens_the_passkey_address_at_the_same_page() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-passkey-address-{}", Uuid::new_v4()));
        let state = AppState { public_origin: "http://localhost:8790".into(), ..AppState::for_test(&root) };
        let mut app = accounts::tests::deployment("club.localhost:8790");
        app.url = "http://club.localhost:8790".into();
        app.modules = crate::modules::auth_enabled_defaults();
        app.sign_in_methods = vec![policy::SignInMethod::Passkey];
        app.signup_policy = policy::SignupPolicy::initial();
        let page = async |host: &'static str| {
            let headers = HeaderMap::from_iter([(header::HOST, axum::http::HeaderValue::from_static(host))]);
            let body = login_page(&state, &app, &headers, false).into_body();
            String::from_utf8(axum::body::to_bytes(body, 1 << 20).await.unwrap().to_vec()).unwrap()
        };
        assert!(page("club.localhost:8790").await.contains("Sign in with a passkey"));
        let moved = page("other.localhost:8790").await;
        assert!(moved.contains(r#"location.replace("http://club.localhost:8790"+location.pathname"#), "{moved}");
        assert!(!moved.contains("Sign in with a passkey"));
        let _ = std::fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn retry_replays_revocations_only_for_the_same_account() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE passkeys(id TEXT, user_id TEXT, revoked INTEGER);
            INSERT INTO passkeys VALUES('lost','one',42),('current','one',NULL),('other','two',22);")?;
        assert!(revocation_keys(&db, "one", "revoke", "lost", false).is_err());
        assert_eq!(
            revocation_keys(&db, "one", "revoke", "lost", true)?,
            ["lost"]
        );
        assert!(revocation_keys(&db, "one", "revoke", "other", true).is_err());
        assert_eq!(revocation_keys(&db, "one", "reset", "", true)?.len(), 2);
        Ok(())
    }

    #[test]
    fn signup_stops_while_sign_ins_still_have_room() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE filler(bytes BLOB);")?;
        assert!(signup_has_room(&db)?);
        db.execute("INSERT INTO filler VALUES(zeroblob(?1))", [SIGNUP_DATABASE_BYTES as i64])?;
        assert!(!signup_has_room(&db)?);
        db.execute("DELETE FROM filler", [])?;
        assert!(signup_has_room(&db)?, "freed pages count as room");
        Ok(())
    }

    #[test]
    fn registration_requires_a_live_link_for_the_selected_origin() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE app_users(id TEXT PRIMARY KEY, email TEXT, password_hash TEXT,
            created_at INTEGER, state TEXT, verified_at INTEGER);",
        )?;
        migrate(&db)?;
        db.execute_batch("ALTER TABLE app_users ADD COLUMN owner_verified_at INTEGER;
            CREATE TABLE app_sessions(token_hash TEXT, user_id TEXT, entered_by TEXT, expires_at INTEGER);")?;
        db.execute(
            "INSERT INTO app_users(id,display_name,handle,password_hash,created_at,state)
                    VALUES('a','Dani',?1,'unset',1,'pending')",
            [Uuid::new_v4().to_string()],
        )?;
        let url = origin("https://private.example.org")?;
        let policy = policy::SignupPolicy::default();
        let site = |url| Site { url, scope: "", policy: &policy };
        let request = json!({"purpose":"register", "token":"link"});
        let address = url.origin().ascii_serialization();
        let add = link_grant("add_token");
        db.execute(
            "INSERT INTO passkey_links VALUES(?1,'a',?2,?3)",
            params![add, address, auth::now_seconds() + 60],
        )?;
        assert!(link_status(&db, &add, &address, None)?.is_none());
        db.execute("UPDATE app_users SET state='active'", [])?;
        assert!(link_status(&db, &add, &address, None)?.is_none());
        db.execute("INSERT INTO passkeys VALUES('key','a','private.example.org','{}',1,NULL,NULL)", [])?;
        assert!(matches!(link_status(&db, &add, &address, None)?, Some(Link::Addition { ready: false, password: false, .. })));
        db.execute("INSERT INTO app_sessions VALUES(?1,'a',NULL,?2)", params![auth::hash_token("session"), auth::now_seconds() + 60])?;
        assert_eq!(link_account(&db, &add, &address, Some("session"), &policy)?, "a");
        assert!(link_account(&db, &add, &address, None, &policy).is_err());
        db.execute("UPDATE app_users SET state='pending'", [])?;
        assert!(link_account(&db, &add, &address, None, &policy).is_err());
        db.execute("DELETE FROM passkeys", [])?;
        db.execute("DELETE FROM passkey_links", [])?;
        db.execute(
            "INSERT INTO passkey_links VALUES(?1,'a',?2,?3)",
            params![
                auth::hash_token("link"),
                url.origin().ascii_serialization(),
                auth::now_seconds() + 60
            ],
        )?;
        let other = origin("https://other.example.org")?;
        assert!(ceremony(&db, site(&other), "browser", request.clone(), None).is_err());
        assert!(matches!(
            ceremony(&db, site(&url), "browser", request.clone(), None)?,
            Step::Challenge(_)
        ));
        db.execute("UPDATE passkey_challenges SET expires=0", [])?;
        db.execute("UPDATE passkey_links SET expires=0", [])?;
        assert!(ceremony(&db, site(&url), "browser", request, None).is_err());
        let remaining: i64 =
            db.query_row("SELECT count(*) FROM passkey_challenges", [], |r| r.get(0))?;
        assert_eq!(remaining, 0);
        for address in [
            "http://app.example.org",
            "https://app.example.org/p/app",
            "http://localhost:3000",
        ] {
            assert!(origin(address).is_err());
        }
        Ok(())
    }
}
