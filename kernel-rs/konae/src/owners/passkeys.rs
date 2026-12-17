use super::*;
use anyhow::{Context, ensure};
use kernel::installation::database;
use rusqlite::params;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential, Webauthn, WebauthnBuilder,
};

mod dashboard;
pub(crate) use dashboard::{operator_command, remember_first_owner};

const TTL: u64 = 120;
const MAX_PENDING: usize = 1024;
const MAX_KEYS: usize = 16;

#[derive(Clone, Default)]
pub(crate) struct Challenges(Arc<Mutex<HashMap<String, (Instant, Ceremony)>>>);

enum Ceremony {
    Register {
        session: String,
        owner: String,
        name: String,
        state: PasskeyRegistration,
    },
    Login(DiscoverableAuthentication),
    Dashboard {
        session: String,
        owner: String,
        state: DiscoverableAuthentication,
    },
}

impl Challenges {
    fn start(&self, cookie: &str, options: Value, ceremony: Ceremony) -> Result<Response> {
        let mut pending = self.0.lock().unwrap();
        pending.retain(|_, (until, _)| *until > Instant::now());
        ensure!(pending.len() < MAX_PENDING, "Too many pending challenges");
        let token = Uuid::new_v4().simple().to_string();
        pending.insert(
            token.clone(),
            (Instant::now() + Duration::from_secs(TTL), ceremony),
        );
        let mut reply = Json(options).into_response();
        reply.headers_mut().insert(
            header::SET_COOKIE,
            http_only_cookie(cookie, &token, TTL as i64, CookieSameSite::Strict)?,
        );
        Ok(reply)
    }

    fn take(&self, headers: &HeaderMap, cookie: &str) -> Result<Ceremony> {
        let token = cookie_value(headers, cookie).context("No challenge")?;
        let (until, ceremony) = self
            .0
            .lock()
            .unwrap()
            .remove(&token)
            .context("Unknown challenge")?;
        ensure!(until > Instant::now(), "Expired challenge");
        Ok(ceremony)
    }
}

pub(crate) fn install(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS owner_passkeys(
        id TEXT PRIMARY KEY, owner TEXT NOT NULL, rp TEXT NOT NULL, name TEXT NOT NULL,
        credential BLOB UNIQUE NOT NULL, passkey TEXT NOT NULL, created INTEGER NOT NULL,
        dashboard INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS owner_passkeys_owner ON owner_passkeys(owner,rp);",
    )?;
    dashboard::upgrade(db)
}

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
enum Action {
    List,
    Register {
        password: String,
        name: String,
    },
    Save {
        credential: RegisterPublicKeyCredential,
    },
    Remove {
        password: String,
        id: String,
    },
    Login,
    Dashboard,
    Verify {
        credential: PublicKeyCredential,
    },
}

pub(crate) fn editor_origin(state: &Konae) -> Option<String> {
    let mut origin = url::Url::parse(&state.public_origin).ok()?;
    let domain = origin.domain()?;
    if origin.scheme() == "http" && domain == "localhost" {
        if let Ok(port) = std::env::var("KONAE_EDITOR_PORT") {
            origin.set_port(Some(port.parse().ok()?)).ok()?;
        }
    } else if origin.scheme() != "https" && !is_local_host(domain) {
        return None;
    }
    Some(origin.origin().ascii_serialization())
}

pub(super) async fn handle(State(state): State<Konae>, request: Request) -> Response {
    let headers = request.headers().clone();
    let Some(origin) = editor_origin(&state) else {
        return error(
            StatusCode::FORBIDDEN,
            "Passkeys require HTTPS or localhost.",
        );
    };
    if headers.contains_key(header::AUTHORIZATION)
        || !same_origin(&headers)
        || kernel::server::header_text(&headers, header::ORIGIN) != Some(origin.as_str())
        || !creator_host(&state, &headers).await
    {
        return error(
            StatusCode::FORBIDDEN,
            "Owner passkeys are unavailable on this origin.",
        );
    }
    let peer = state.guards.client_ip(request_peer(&request), &headers);
    let invalid = || error(StatusCode::BAD_REQUEST, "Invalid passkey request.");
    let (action, _) =
        match kernel::server::read_json_payload::<Action>(request, 65536, invalid, invalid).await {
            Ok(input) => input,
            Err(reply) => return reply,
        };
    if !matches!(
        action,
        Action::List | Action::Save { .. } | Action::Verify { .. }
    ) {
        let purpose = match action {
            Action::Login => "login",
            Action::Dashboard => "dashboard",
            _ => "manage",
        };
        if let Err(wait) = state.guards.auth_attempt("owner-passkey", peer, purpose) {
            return too_many_attempts(wait);
        }
    }
    let result =
        tokio::task::spawn_blocking(move || perform(&state, &headers, &origin, action)).await;
    security::no_store(match result {
        Ok(Ok(response)) => response,
        Ok(Err(err)) if err.is::<AuthError>() => auth_error(err.downcast::<AuthError>().unwrap()),
        Ok(Err(err)) if err.is::<rusqlite::Error>() => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Owner storage is unavailable.",
        ),
        Ok(Err(_)) => error(
            StatusCode::FORBIDDEN,
            "Passkey request refused. Check your credentials and try again.",
        ),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Owner sign-in is unavailable.",
        ),
    })
}

fn perform(state: &Konae, headers: &HeaderMap, origin: &str, action: Action) -> Result<Response> {
    let origin = url::Url::parse(origin)?;
    let rp = origin.domain().context("Passkeys need a hostname")?;
    let secure = origin.scheme() == "https";
    let cookie = if secure {
        "__Host-konae_passkey"
    } else {
        "konae_passkey"
    };
    let web = WebauthnBuilder::new(rp, &origin)?
        .rp_name("Konae")
        .build()?;
    let token = cookie_value(headers, mcp::owner_cookie_name(state));
    let session = token.as_deref().map(auth::hash_token);
    let owner = || -> Result<auth::AuthUser> {
        creator_store(state)?
            .authenticate(token.as_deref())?
            .filter(|u| u.entered_by.is_none())
            .context("Owner session required")
    };

    match action {
        Action::List => {
            let user = owner()?;
            let db = database::open(&state.data_root)?;
            let keys = kernel::query_rows(
                &db,
                "SELECT id,name,created,dashboard FROM owner_passkeys WHERE owner=?1 AND rp=?2 ORDER BY created,id",
                params![user.user_id, rp],
                |row| {
                    Ok(json!({
                        "id":row.get::<_,String>(0)?, "name":row.get::<_,String>(1)?,
                        "created":row.get::<_,i64>(2)?, "dashboard":row.get::<_,bool>(3)?
                    }))
                },
            )?;
            let first = dashboard::pending(&db, &user.user_id)?;
            db.verify_read()?;
            Ok(Json(json!({"keys":keys,"firstKeyGrantsDashboard":first})).into_response())
        }
        Action::Register { password, name } => {
            let user = owner()?;
            creator_store(state)?.confirm_password(&user.user_id, &password)?;
            let name = name.trim().to_owned();
            ensure!(
                !name.is_empty() && name.chars().count() <= 64,
                "Invalid name"
            );
            let db = database::open(&state.data_root)?;
            let ids = kernel::query_rows(
                &db,
                "SELECT credential FROM owner_passkeys WHERE owner=?1 AND rp=?2",
                params![user.user_id, rp],
                |r| Ok(r.get::<_, Vec<u8>>(0)?.into()),
            )?;
            db.verify_read()?;
            ensure!(ids.len() < MAX_KEYS, "Passkey limit reached");
            let (options, registration) = web.start_passkey_registration(
                Uuid::parse_str(&user.user_id)?,
                &user.name,
                &user.name,
                Some(ids),
            )?;
            let mut options = serde_json::to_value(options.public_key)?;
            options["authenticatorSelection"]["residentKey"] = json!("required");
            options["authenticatorSelection"]["requireResidentKey"] = json!(true);
            state.passkeys.start(
                cookie,
                options,
                Ceremony::Register {
                    session: session.context("No session")?,
                    owner: user.user_id,
                    name,
                    state: registration,
                },
            )
        }
        Action::Save { credential } => {
            let Ceremony::Register {
                session: expected,
                owner,
                name,
                state: registration,
            } = state.passkeys.take(headers, cookie)?
            else {
                anyhow::bail!("Wrong challenge")
            };
            ensure!(session.as_ref() == Some(&expected), "Session changed");
            let key = web.finish_passkey_registration(&credential, &registration)?;
            let mut db = database::open(&state.data_root)?;
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            require_session(&tx, &expected, &owner)?;
            let id = Uuid::new_v4().to_string();
            let credential: &[u8] = key.cred_id().as_ref();
            ensure!(tx.execute("INSERT OR IGNORE INTO owner_passkeys(id,owner,rp,name,credential,passkey,created)
                SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE (SELECT COUNT(*) FROM owner_passkeys WHERE owner=?2 AND rp=?3) < ?8",
                params![id,owner,rp,name,credential,serde_json::to_string(&key)?,auth::now_seconds(),MAX_KEYS])? == 1, "Duplicate or too many keys");
            dashboard::assign_default(&tx, &owner, &id)?;
            tx.commit()?;
            mcp::record_audit(
                &state.data_root,
                &owner,
                "owner_passkey_add",
                Some(&id),
                None,
                true,
            );
            Ok(Json(json!({"id":id})).into_response())
        }
        Action::Remove { password, id } => {
            let user = owner()?;
            creator_store(state)?.confirm_password(&user.user_id, &password)?;
            let mut db = database::open(&state.data_root)?;
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current = session.context("No session")?;
            require_session(&tx, &current, &user.user_id)?;
            ensure!(
                tx.execute(
                    "DELETE FROM owner_passkeys WHERE id=?1 AND owner=?2 AND rp=?3",
                    params![id, user.user_id, rp]
                )? == 1,
                "No such key"
            );
            tx.execute(
                "DELETE FROM app_sessions WHERE user_id=?1 AND token_hash<>?2",
                params![user.user_id, current],
            )?;
            tx.commit()?;
            mcp::record_audit(
                &state.data_root,
                &user.user_id,
                "owner_passkey_remove",
                Some(&id),
                None,
                true,
            );
            Ok(Json(json!({"ok":true})).into_response())
        }
        Action::Dashboard | Action::Login => {
            let (options, challenge) = web.start_discoverable_authentication()?;
            let ceremony = if matches!(action, Action::Dashboard) {
                let user = owner()?;
                let db = database::open(&state.data_root)?;
                ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM owner_passkeys WHERE owner=?1 AND rp=?2 AND dashboard=1)",
                    params![user.user_id,rp], |r| r.get::<_,bool>(0))?, "No grant");
                db.verify_read()?;
                Ceremony::Dashboard {
                    session: session.context("No session")?,
                    owner: user.user_id,
                    state: challenge,
                }
            } else {
                Ceremony::Login(challenge)
            };
            state
                .passkeys
                .start(cookie, serde_json::to_value(options.public_key)?, ceremony)
        }
        Action::Verify { credential } => {
            let ceremony = state.passkeys.take(headers, cookie)?;
            verify(state, session, &web, rp, ceremony, credential)
        }
    }
}

fn require_session(db: &Connection, session: &str, owner: &str) -> Result<()> {
    ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM app_sessions s JOIN app_users u ON u.id=s.user_id
        WHERE s.token_hash=?1 AND u.id=?2 AND s.expires_at>?3 AND s.entered_by IS NULL AND u.state='active')",
        params![session,owner,auth::now_seconds()], |r| r.get::<_,bool>(0))?, "Session expired");
    Ok(())
}

fn verify(
    state: &Konae,
    session: Option<String>,
    web: &Webauthn,
    rp: &str,
    ceremony: Ceremony,
    credential: PublicKeyCredential,
) -> Result<Response> {
    let (handle, id) = web.identify_discoverable_authentication(&credential)?;
    let owner = handle.to_string();
    let (challenge, grant) = match ceremony {
        Ceremony::Login(challenge) => (challenge, None),
        Ceremony::Dashboard {
            session: expected,
            owner: who,
            state: challenge,
        } => {
            ensure!(
                session.as_ref() == Some(&expected) && owner == who,
                "Wrong owner or session"
            );
            (challenge, Some(expected))
        }
        _ => anyhow::bail!("Wrong challenge"),
    };
    let mut db = database::open(&state.data_root)?;
    let stored: String = db
        .query_row(
            "SELECT passkey FROM owner_passkeys WHERE credential=?1 AND owner=?2 AND rp=?3",
            params![id, owner, rp],
            |r| r.get(0),
        )
        .optional()?
        .context("Unknown passkey")?;
    let mut key: Passkey = serde_json::from_str(&stored)?;
    let result = web.finish_discoverable_authentication_v2(&credential, challenge, &key)?;
    ensure!(
        result.user_verified() && key.update_credential(&result).is_some(),
        "Invalid assertion"
    );
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    ensure!(tx.execute("UPDATE owner_passkeys SET passkey=?1 WHERE credential=?2 AND owner=?3 AND rp=?4 AND passkey=?5
        AND (?6=0 OR dashboard=1)", params![serde_json::to_string(&key)?,id,owner,rp,stored,grant.is_some()])?==1, "Credential changed");
    if let Some(session) = grant {
        require_session(&tx, &session, &owner)?;
        tx.commit()?;
        let counts = dashboard::counts(state, &db)?;
        db.verify_read()?;
        mcp::record_audit(
            &state.data_root,
            &owner,
            "installation_counts",
            None,
            None,
            true,
        );
        Ok(Json(counts).into_response())
    } else {
        let signed_in = auth::issue_verified_session(&tx, owner)?;
        tx.commit()?;
        Ok(mcp::owner_session_response(state, signed_in))
    }
}
