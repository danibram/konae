use super::accounts::{ChallengeAnswer, Delivery, RecoveryRequest, issue_and_send, link_sent, mail, read_body};
use super::*;
use auth::{AuthSession, NewPassword, Purpose, Verification};

pub(crate) mod admission;
pub(crate) mod clerk;
pub(crate) mod oauth;
pub(crate) mod owner_page;
pub(crate) mod passkeys;

pub(crate) const CREATOR_SCOPE: &str = "creator";

pub fn routes() -> Router<Konae> {
    Router::new()
        .route("/_konae/owner/account-passkeys", post(passkeys::handle))
        .route("/_konae/owner/verify", post(creator_verify))
        .route("/_konae/owner/reset", post(creator_reset))
        .route("/_konae/owner/recover", post(creator_recover))
}

pub(crate) fn creator_store(state: &Konae) -> Result<AuthService, AuthError> {
    AuthService::open_in(state.data_root.join("konae.sqlite"), CREATOR_SCOPE, state.accounts.verification)
}

fn creator_delivery(email: &str, client: std::net::IpAddr, page: &str) -> Delivery {
    Delivery {
        email: email.to_owned(),
        client: Some(client),
        scope: CREATOR_SCOPE.to_owned(),
        creator: None,
        app_name: "Konae".into(),
        inviter: None,
        page: page.to_owned(),
    }
}

pub(crate) async fn signup_creator(
    state: &Konae,
    email: &str,
    page: &str,
    admission: admission::Admission,
    client: std::net::IpAddr,
) -> Result<Option<String>, AuthError> {
    let email = auth::normalize_email(email)?;
    let mail = mail(state)?;
    let _guard = database_lock(state, "owner-auth").await;
    let auth = creator_store(state)?;
    let delivery = creator_delivery(&email, client, page);
    issue_and_send(mail, delivery, move |outbox| auth.request_signup_with(&email, outbox, admission::admit(admission)))
        .await
}

async fn complete_creator(
    state: &Konae,
    purpose: Purpose,
    token: &str,
    password: &str,
) -> Result<AuthSession, AuthError> {
    let password = password.to_owned();
    let chosen = blocking(move || NewPassword::prepare(&password)).await?;
    let _guard = database_lock(state, "owner-auth").await;
    let auth = creator_store(state)?;
    let token = token.to_owned();
    blocking(move || {
        auth.complete_challenge_with(
            purpose,
            &token,
            chosen,
            |_| true,
            |tx, owner, _| {
                tx.execute("DELETE FROM owner_passkeys WHERE owner=?1", [owner])?;
                Ok(())
            },
        )
    })
    .await
}

async fn creator_verify(State(state): State<Konae>, request: Request) -> Response {
    creator_complete(state, request, Purpose::Verification).await
}

async fn creator_reset(State(state): State<Konae>, request: Request) -> Response {
    creator_complete(state, request, Purpose::Recovery).await
}

async fn creator_complete(state: Konae, request: Request, purpose: Purpose) -> Response {
    if !creator_host(&state, request.headers()).await {
        return error(StatusCode::FORBIDDEN, "Owner authentication is unavailable on this origin.");
    }
    let answer: ChallengeAnswer = match read_body(&state, request, "owner", |_| "account-link".into()).await {
        Ok((answer, _)) => answer,
        Err(response) => return response,
    };
    match complete_creator(&state, purpose, &answer.token, &answer.password).await {
        Ok(session) => super::mcp::owner_session_response(&state, session),
        Err(error_value) => auth_error(error_value),
    }
}

async fn creator_recover(State(state): State<Konae>, request: Request) -> Response {
    if !creator_host(&state, request.headers()).await {
        return error(StatusCode::FORBIDDEN, "Owner authentication is unavailable on this origin.");
    }
    let origin = super::runtime::origin(&state, request.headers());
    let (input, client): (RecoveryRequest, _) =
        match read_body(&state, request, "owner", |input: &RecoveryRequest| input.email.clone()).await {
            Ok(input) => input,
            Err(response) => return response,
        };
    let result = async {
        let mail = mail(&state)?;
        let _guard = database_lock(&state, "owner-auth").await;
        let auth = creator_store(&state)?;
        let email = input.email.clone();
        let delivery = creator_delivery(&email, client, &admission::account_link_page(&origin, None));
        issue_and_send(mail, delivery, move |outbox| auth.request_recovery_with(&email, outbox)).await?;
        Ok::<(), AuthError>(())
    }
    .await;
    match result {
        Ok(()) => link_sent(),
        Err(error_value) => auth_error(error_value),
    }
}

async fn creator_host(state: &Konae, headers: &HeaderMap) -> bool {
    oauth::valid_owner_host(state, headers).await && matches!(clerk::ClerkConfig::from_env(), Ok(None))
}

pub fn operator_command() -> Result<bool> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let suspend = match args.first().map(String::as_str) {
        Some("owner-account-suspend") => true,
        Some("owner-account-resume") => false,
        _ => return Ok(false),
    };
    anyhow::ensure!(args.len() == 2, "Usage: konae owner-account-suspend <email> | owner-account-resume <email>");
    let root = PathBuf::from(env("KONAE_DATA_DIR", "/data"));
    let _operation = suspension_lock(&root)?;
    finish_pending_suspensions(&root)?;
    println!("{}", run_operator_command(&root, suspend, &args[1])?);
    Ok(true)
}

fn run_operator_command(root: &Path, suspend: bool, email: &str) -> Result<String> {
    let owners = root.join("konae.sqlite");
    anyhow::ensure!(owners.exists(), "No owner accounts exist in {}.", root.display());
    let verification = Verification::from_env().map_err(anyhow::Error::msg)?;
    let auth = AuthService::open_in(&owners, CREATOR_SCOPE, verification)?;
    let not_found = || anyhow::anyhow!("No {}owner account has that email.", if suspend { "" } else { "suspended " });
    if !suspend {
        let (id, state) = auth.resume(email).map_err(|_| not_found())?;
        return Ok(format!("Resumed owner {id}. The account is {state}; it signs in again to get a session."));
    }
    let id = auth.suspend_with(email, |tx, id| {
        if crate::exact_table_exists(tx, "owner_passkeys")? {
            tx.execute("UPDATE owner_passkeys SET dashboard=0 WHERE owner=?1", [id])?;
        }
        let entry = super::recovery::Entry::new("creator", None, id, "suspended");
        tx.execute_batch("CREATE TABLE IF NOT EXISTS pending_owner_suspensions(owner TEXT PRIMARY KEY, entry_id TEXT NOT NULL, at INTEGER NOT NULL)")?;
        tx.execute("INSERT INTO pending_owner_suspensions VALUES (?1,?2,?3)", rusqlite::params![id, entry.id, entry.at])?;
        Ok(()) })?;
    finish_pending_suspensions(root)?;
    Ok(format!("Suspended owner {id}. Projects and app accounts remain available to the installation operator."))
}

fn suspension_lock(root: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(root)?;
    let volume = std::fs::File::open(root)?;
    volume.lock()?;
    Ok(volume)
}

fn pending_suspensions(root: &Path) -> Result<Vec<super::recovery::Entry>> {
    let path = root.join("konae.sqlite");
    if !path.try_exists()? {
        return Ok(vec![]);
    }
    let db = kernel::installation::database::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='pending_owner_suspensions')", [], |r| {
        r.get::<_, bool>(0)
    })? {
        return Ok(vec![]);
    }
    Ok(kernel::query_rows(&db, "SELECT owner, entry_id, at FROM pending_owner_suspensions", [], |r| {
        Ok(super::recovery::Entry {
            subject: r.get(0)?,
            id: r.get(1)?,
            at: r.get(2)?,
            kind: "creator".into(),
            state: "suspended".into(),
            deployment_id: None,
        })
    })?)
}

pub(super) fn check_suspensions(root: &Path) -> Result<()> {
    anyhow::ensure!(
        pending_suspensions(root)?.is_empty(),
        "Unfinished owner suspension. Restart Konae to finish revoking access."
    );
    Ok(())
}

pub(super) fn recover_suspensions(root: &Path) -> Result<()> {
    let _volume = suspension_lock(root)?;
    finish_pending_suspensions(root)
}

fn finish_pending_suspensions(root: &Path) -> Result<()> {
    for entry in pending_suspensions(root)? {
        finish_suspension(root, entry)?;
    }
    Ok(())
}

fn finish_suspension(root: &Path, entry: super::recovery::Entry) -> Result<()> {
    let id = entry.subject.clone();
    let mcp_path = root.join("konae.sqlite");
    if mcp_path.try_exists()? {
        let mut mcp =
            kernel::installation::database::open_with_flags(mcp_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let transaction = mcp.transaction()?;
        if crate::table_exists(&transaction, "credentials")? {
            transaction.execute("DELETE FROM credentials WHERE owner = ?1", [&id])?;
        }
        let has_codes: bool = kernel::exact_table_exists(&transaction, "oauth_codes")?;
        if has_codes {
            transaction.execute("DELETE FROM oauth_codes WHERE json_extract(body, '$.owner') = ?1", [&id])?;
        }
        transaction.commit()?;
    }
    super::recovery::record_offline(root, entry)?;
    kernel::installation::database::open_with_flags(
        root.join("konae.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?
    .execute("DELETE FROM pending_owner_suspensions WHERE owner=?1", [&id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::accounts::tests::{
        APP_HOST, Fixture, PASSWORD, app_answer, app_signup, cookie_of, fixture, host_headers, request, rpc_json,
    };
    use super::*;

    #[tokio::test]
    async fn an_app_link_does_nothing_as_an_owner_link() {
        let fixture = fixture(Verification::Required, true);
        app_signup(&fixture, APP_HOST, "person@example.test").await;
        let (_, token) = fixture.last_link();
        let creator = creator_verify(
            State(Konae::for_test(fixture.state.clone())),
            request("POST", "localhost", "/_konae/owner/verify", json!({"token": token, "password": PASSWORD})),
        )
        .await;
        assert_eq!(creator.status(), StatusCode::GONE);
        assert_eq!(fixture.app_state_of(APP_HOST, "person@example.test").await, "pending");
    }

    async fn owner(fixture: &Fixture, path: &str, body: Value) -> Response {
        let request = request("POST", "localhost", path, body);
        match path {
            "/_konae/owner/signup" => mcp::owner_signup(State(Konae::for_test(fixture.state.clone())), request).await,
            "/_konae/owner/login" => mcp::owner_login(State(Konae::for_test(fixture.state.clone())), request).await,
            "/_konae/owner/verify" => creator_verify(State(Konae::for_test(fixture.state.clone())), request).await,
            "/_konae/owner/reset" => creator_reset(State(Konae::for_test(fixture.state.clone())), request).await,
            "/_konae/owner/recover" => creator_recover(State(Konae::for_test(fixture.state.clone())), request).await,
            _ => unreachable!(),
        }
    }

    fn owner_headers(cookie: Option<&str>, bearer: Option<&str>) -> HeaderMap {
        let mut headers = host_headers("localhost");
        if let Some(cookie) = cookie {
            headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
        }
        if let Some(bearer) = bearer {
            headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {bearer}")).unwrap());
        }
        headers
    }

    #[tokio::test]
    async fn a_creator_signs_up_verifies_enters_and_a_suspended_one_cannot() {
        let mut fixture = fixture(Verification::Required, true);
        let login = json!({"email": "creator@example.test", "password": PASSWORD});
        let refused =
            owner(&fixture, "/_konae/owner/signup", json!({"email": "creator@example.test", "setupKey": "wrong"}))
                .await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let signup =
            owner(&fixture, "/_konae/owner/signup", json!({"email": "creator@example.test", "setupKey": "test-admin"}))
                .await;
        assert_eq!(signup.status(), StatusCode::ACCEPTED);
        assert!(cookie_of(&signup).is_none());
        let link = fixture.mailbox.0.lock().unwrap()[0].clone();
        assert_eq!(link.scope, CREATOR_SCOPE);
        assert!(link.link.starts_with("http://localhost/_konae/owner/login#verification="));
        assert_eq!(owner(&fixture, "/_konae/owner/login", login.clone()).await.status(), StatusCode::UNAUTHORIZED);
        let (_, token) = fixture.last_link();
        assert_eq!(
            app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, PASSWORD).await.status(),
            StatusCode::GONE
        );
        let verified = owner(&fixture, "/_konae/owner/verify", json!({"token": token, "password": PASSWORD})).await;
        assert_eq!(verified.status(), StatusCode::OK);
        let cookie = cookie_of(&verified).unwrap();
        let session =
            mcp::authenticate_owner(&Konae::for_test(fixture.state.clone()), &owner_headers(Some(&cookie), None))
                .unwrap()
                .unwrap();
        let signed_out =
            mcp::owner_session(State(Konae::for_test(fixture.state.clone())), owner_headers(None, None)).await;
        assert_eq!(signed_out.status(), StatusCode::OK);
        assert_eq!(rpc_json(signed_out).await, json!({"signedIn": false}));
        let signed_in =
            mcp::owner_session(State(Konae::for_test(fixture.state.clone())), owner_headers(Some(&cookie), None)).await;
        assert_eq!(signed_in.status(), StatusCode::OK);
        assert_eq!(
            rpc_json(signed_in).await,
            json!({"signedIn": true, "ownerId": session.id, "displayName": "creator@example.test"})
        );
        assert_eq!(owner(&fixture, "/_konae/owner/login", login.clone()).await.status(), StatusCode::OK);

        let bearer = "creator-bearer-token";
        crate::database::store(&Konae::for_test(fixture.state.clone())).unwrap().execute(
            "INSERT INTO credentials(hash, owner, scopes, projects, expires) VALUES (?1, ?2, '[\"read\"]', '[]', ?3)",
            rusqlite::params![crate::digest(bearer.as_bytes()), session.id, now_ms() + 60_000],
        ).unwrap();
        assert!(
            mcp::authenticate_owner(&Konae::for_test(fixture.state.clone()), &owner_headers(None, Some(bearer)))
                .unwrap()
                .is_some()
        );

        creator_store(&Konae::for_test(fixture.state.clone())).unwrap().suspend("creator@example.test").unwrap();
        assert!(
            mcp::authenticate_owner(&Konae::for_test(fixture.state.clone()), &owner_headers(None, Some(bearer)))
                .unwrap()
                .is_none()
        );
        creator_store(&Konae::for_test(fixture.state.clone())).unwrap().resume("creator@example.test").unwrap();
        assert!(
            mcp::authenticate_owner(&Konae::for_test(fixture.state.clone()), &owner_headers(None, Some(bearer)))
                .unwrap()
                .is_some()
        );

        let message = run_operator_command(&fixture.root, true, "Creator@Example.test").unwrap();
        assert!(message.contains(&session.id));
        assert!(
            mcp::authenticate_owner(&Konae::for_test(fixture.state.clone()), &owner_headers(Some(&cookie), None))
                .unwrap()
                .is_none()
        );
        assert!(
            mcp::authenticate_owner(&Konae::for_test(fixture.state.clone()), &owner_headers(None, Some(bearer)))
                .unwrap()
                .is_none()
        );
        let credentials: i64 = crate::database::store(&Konae::for_test(fixture.state.clone()))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM credentials WHERE owner = ?1", [&session.id], |row| row.get(0))
            .unwrap();
        assert_eq!(credentials, 0);
        assert_eq!(owner(&fixture, "/_konae/owner/login", login.clone()).await.status(), StatusCode::FORBIDDEN);
        let sent = fixture.sent();
        owner(&fixture, "/_konae/owner/recover", json!({"email": "creator@example.test"})).await;
        assert_eq!(fixture.sent(), sent, "a suspended creator gets no recovery link");

        assert!(run_operator_command(&fixture.root, false, "nobody@example.test").is_err());
        run_operator_command(&fixture.root, false, "creator@example.test").unwrap();
        fixture.state.guards = Arc::new(Guards::new(Vec::new()));
        assert_eq!(owner(&fixture, "/_konae/owner/login", login).await.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn creator_recovery_resets_the_password_and_ends_earlier_sessions() {
        let fixture = fixture(Verification::Required, true);
        owner(&fixture, "/_konae/owner/signup", json!({"email": "creator@example.test", "setupKey": "test-admin"}))
            .await;
        let (_, token) = fixture.last_link();
        let first =
            cookie_of(&owner(&fixture, "/_konae/owner/verify", json!({"token": token, "password": PASSWORD})).await)
                .unwrap();
        let unknown = owner(&fixture, "/_konae/owner/recover", json!({"email": "nobody@example.test"})).await.status();
        let known = owner(&fixture, "/_konae/owner/recover", json!({"email": "creator@example.test"})).await.status();
        assert_eq!((unknown, known), (StatusCode::ACCEPTED, StatusCode::ACCEPTED));
        let (purpose, token) = fixture.last_link();
        assert_eq!(purpose, Purpose::Recovery);
        let link = fixture.mailbox.0.lock().unwrap().last().unwrap().link.clone();
        assert!(link.starts_with("http://localhost/_konae/owner/login#recovery="), "{link}");
        assert_eq!(
            owner(&fixture, "/_konae/owner/verify", json!({"token": token, "password": PASSWORD})).await.status(),
            StatusCode::GONE
        );
        assert_eq!(
            owner(&fixture, "/_konae/owner/reset", json!({"token": token, "password": "a new password"}))
                .await
                .status(),
            StatusCode::OK
        );
        assert!(
            mcp::authenticate_owner(&Konae::for_test(fixture.state.clone()), &owner_headers(Some(&first), None))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            owner(&fixture, "/_konae/owner/reset", json!({"token": token, "password": "third password"}))
                .await
                .status(),
            StatusCode::GONE
        );
    }
}
