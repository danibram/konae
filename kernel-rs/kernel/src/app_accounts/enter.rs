use crate::*;
use rusqlite::{OptionalExtension, params};

pub const ENTRY_TTL_SECONDS: i64 = 120;
const MAX_LINKS: i64 = 100;

pub const NO_ACCOUNT: &str = "This app has no account with that ID.";
pub const NOT_ACTIVE: &str = "Only an active account can be entered. Resume a suspended account first; a pending one has not finished signing up.";
pub const LABEL_INVALID: &str = "Say who enters, in at most 200 characters.";

pub fn routes() -> Router<AppState> {
    Router::new().route("/_konae/enter", get(entry_page).post(enter))
}

pub fn entered(actor: Option<&AuthUser>) -> bool {
    actor.is_some_and(|user| user.entered_by.is_some())
}

pub async fn entered_request(state: &AppState, deployment: &Deployment, headers: &HeaderMap) -> bool {
    matches!(authenticate_deployment(state, deployment, headers).await, Ok(Some(user)) if user.entered_by.is_some())
}

pub async fn issue(state: &AppState, deployment: &Deployment, user_id: &str, entered_by: &str) -> Result<Value> {
    anyhow::ensure!(!super::policy::passkeys_only(deployment), super::policy::PASSKEY_POLICY);
    crate::modules::require_on(&deployment.modules, "auth")?;
    anyhow::ensure!(!entered_by.trim().is_empty() && entered_by.len() <= 200, LABEL_INVALID);
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let expires_at = auth::now_seconds() + ENTRY_TTL_SECONDS;
    let email = {
        let identity = database_lock(state, &format!("identity:{}", deployment.id)).await;
        let auth =
            accounts::app_store(state, deployment).map_err(|error_value| anyhow::anyhow!(error_value.to_string()))?;
        let (user_id, entered_by, hash) = (user_id.to_owned(), entered_by.to_owned(), auth::hash_token(&token));
        tokio::task::spawn_blocking(move || {
            let _identity = identity;
            auth.transaction(|tx| {
                let account: Option<(String, String)> = tx
                    .query_row("SELECT email, state FROM app_users WHERE id = ?1 AND email IS NOT NULL", [&user_id], |row| Ok((row.get(0)?, row.get(1)?)))
                    .optional()?;
                let Some((email, account_state)) = account else { return Ok(Err(NO_ACCOUNT)) };
                if account_state != "active" {
                    return Ok(Err(NOT_ACTIVE));
                }
                let now = auth::now_seconds();
                tx.execute("DELETE FROM entry_links WHERE expires_at <= ?1", [now])?;
                tx.execute(
                    "DELETE FROM entry_links WHERE rowid NOT IN (SELECT rowid FROM entry_links ORDER BY expires_at DESC LIMIT ?1)",
                    [MAX_LINKS - 1],
                )?;
                tx.execute(
                    "INSERT INTO entry_links (token_hash, user_id, entered_by, expires_at) VALUES (?1, ?2, ?3, ?4)",
                    params![hash, user_id, entered_by, expires_at],
                )?;
                Ok(Ok(email))
            })
        })
        .await
        .map_err(|_| anyhow::anyhow!("The request did not complete."))?
.map_err(|error_value| anyhow::anyhow!(error_value.to_string()))?.map_err(anyhow::Error::msg)?
    };
    Ok(json!({
        "userId": user_id,
        "email": email,
        "url": format!("{}/_konae/enter#entry={token}", deployment.url),
        "expiresAt": expires_at,
    }))
}

#[derive(serde::Deserialize)]
struct EntryAnswer {
    token: String,
}

async fn enter(State(state): State<AppState>, headers: HeaderMap, request: Request) -> Response {
    if !same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "Cross-origin auth request rejected.");
    }
    let Some(deployment) = deployment_for(&state, &headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if super::policy::passkeys_only(&deployment) {
        return error(StatusCode::FORBIDDEN, super::policy::PASSKEY_POLICY);
    }
    let cookie_name = app_cookie_name(&state, &deployment.id, &headers);
    let Ok(bytes) = axum::body::to_bytes(request.into_body(), 1024).await else {
        return error(StatusCode::BAD_REQUEST, "The request is too large.");
    };
    let invalid = || error(StatusCode::GONE, &AuthError::InvalidChallenge.to_string());
    let Ok(answer) = serde_json::from_slice::<EntryAnswer>(&bytes) else { return invalid() };
    let session =
        super::identity::write_identity(&state, &deployment.id, move |auth| auth.redeem_entry(&answer.token)).await;
    match session {
        Ok(session) => {
            println!(
                "{} entered app {} as {}.",
                session.user.entered_by.as_deref().unwrap_or_default(),
                deployment.id,
                session.user.name
            );
            accounts::app_session_response(&cookie_name, session)
        }
        Err(error_value) => auth_error(error_value),
    }
}

async fn entry_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if deployment_for(&state, &headers).await.is_none() {
        return error(StatusCode::NOT_FOUND, "Konae deployment not found.");
    }
    accounts::account_link_page(ENTRY_PAGE)
}

const ENTRY_PAGE: &str = crate::own_page::inline_stylesheet!(
    r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><title>Opening the app</title>"#,
    r#"<link rel="icon" href="data:,">
<main><h1>Opening the app</h1><p id="error" role="alert"></p></main>
<script>
const match=/^\/p\/([^\/]+)(\/|$)/.exec(location.pathname);const prefix=match?'/p/'+match[1]:'';const token=new URLSearchParams(location.hash.slice(1)).get('entry');history.replaceState(null,'',location.pathname);const fail=(text)=>{document.querySelector('#error').textContent=text+' Ask for a new link.'};if(!token){fail('This link has no entry token.')}else{fetch(prefix+'/_konae/enter',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({token})}).then(async(response)=>{if(response.ok){location.replace(prefix+'/');return}const body=await response.json().catch(()=>({}));fail(body.error||'The app did not open.')},()=>fail('The app did not answer.'))}
</script></html>"#
);
#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (PathBuf, AuthService) {
        let root = std::env::temp_dir().join(format!("konae-enter-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let auth =
            AuthService::open_in(root.join("identity.sqlite"), "deployment:app", auth::Verification::Local).unwrap();
        (root, auth)
    }

    fn link(auth: &AuthService, user_id: &str, expires_at: i64) -> String {
        let token = Uuid::new_v4().simple().to_string();
        auth.transaction(|tx| {
            tx.execute(
                "INSERT INTO entry_links (token_hash, user_id, entered_by, expires_at) VALUES (?1, ?2, 'owner:olga', ?3)",
                params![auth::hash_token(&token), user_id, expires_at],
            )?;
            Ok(()) }).unwrap();
        token
    }

    #[test]
    fn a_link_opens_once_and_marks_the_session() {
        let (root, auth) = store();
        let ana = auth.signup("ana@example.test", "ana's password").unwrap().user;
        let token = link(&auth, &ana.user_id, auth::now_seconds() + 60);
        let session = auth.redeem_entry(&token).unwrap();
        assert_eq!(session.user.user_id, ana.user_id);
        let signed_in = auth.authenticate(Some(&session.token)).unwrap().unwrap();
        assert_eq!(signed_in.entered_by.as_deref(), Some("owner:olga"));
        assert!(entered(Some(&signed_in)));
        assert!(matches!(auth.redeem_entry(&token), Err(AuthError::InvalidChallenge)), "a link opens once");
        let own = auth.login("ana@example.test", "ana's password").unwrap();
        assert!(!entered(auth.authenticate(Some(&own.token)).unwrap().as_ref()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_expired_link_opens_nothing_and_is_removed() {
        let (root, auth) = store();
        let ana = auth.signup("ana@example.test", "ana's password").unwrap().user;
        let token = link(&auth, &ana.user_id, auth::now_seconds() - 1);
        assert!(matches!(auth.redeem_entry(&token), Err(AuthError::InvalidChallenge)));
        let left: i64 = auth
            .read(|db| {
                db.query_row("SELECT COUNT(*) FROM entry_links", [], |row| row.get(0)).map_err(AuthError::Storage)
            })
            .unwrap();
        assert_eq!(left, 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failed_session_write_leaves_the_entry_link_available() {
        let (root, auth) = store();
        let user = auth.signup("ana@example.test", "ana's password").unwrap().user;
        let token = link(&auth, &user.user_id, auth::now_seconds() + 60);
        auth.transaction(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER refuse_session BEFORE INSERT ON app_sessions
                BEGIN SELECT RAISE(ABORT, 'fixture refuses session'); END",
            )?;
            Ok(())
        })
        .unwrap();
        assert!(matches!(auth.redeem_entry(&token), Err(AuthError::Storage(_))));
        auth.transaction(|tx| {
            tx.execute_batch("DROP TRIGGER refuse_session")?;
            Ok(())
        })
        .unwrap();
        assert!(auth.redeem_entry(&token).is_ok());
        assert!(matches!(auth.redeem_entry(&token), Err(AuthError::InvalidChallenge)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_page_reads_its_token_from_the_fragment() {
        assert!(ENTRY_PAGE.contains("location.hash"));
        assert!(ENTRY_PAGE.contains("/_konae/enter"));
        assert!(!ENTRY_PAGE.contains("owner"));
    }
}
