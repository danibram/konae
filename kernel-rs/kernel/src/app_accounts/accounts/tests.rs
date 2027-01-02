use super::*;

pub const APP_HOST: &str = "accounts-test.localhost";
pub const OTHER_HOST: &str = "other-app.localhost";
pub const PASSWORD: &str = "correct horse battery";

pub fn deployment(host: &str) -> Deployment {
    let app_id = Uuid::new_v4().to_string();
    Deployment {
        id: app_id.clone(),
        project_id: app_id,
        project_name: "Accounts test".into(),
        slug: "app".into(),
        url: format!("http://{host}"),
        created_at: now_ms(),
        released_at: 0,
        source_digest: None,
        manifest: json!({"visibility": "public"}),
        hostname: host.into(),
        actions: "{}".into(),
        artifact_version: "v1".into(),
        signup_policy: SignupPolicy::default(),
        sign_in_methods: default_sign_in_methods(),
        contact_email: None,
        modules: crate::modules::auth_enabled_defaults(),
        released_schema: String::new(),
        server: None,
    }
}

pub struct Fixture {
    pub state: AppState,
    pub mailbox: Arc<MemoryMailbox>,
    pub root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub fn fixture(verification: Verification, with_mail: bool) -> Fixture {
    let root = std::env::temp_dir().join(format!("konae-accounts-{}", Uuid::new_v4()));
    let mut deployments = crate::deployments::LiveDeployments::default();
    for host in [APP_HOST, OTHER_HOST] {
        let item = deployment(host);
        std::fs::create_dir_all(crate::layout::data(&root, &item.id)).unwrap();
        deployments.insert(host.to_owned(), item);
    }
    let mailbox = Arc::new(MemoryMailbox::default());
    let state = AppState {
        deployments: Arc::new(RwLock::new(deployments)),
        accounts: AccountSettings {
            verification,
            mail: with_mail.then(|| mailbox.clone() as Arc<dyn AccountMail>),
            queue: None,
            google: Arc::new(google::Google::real()),
        },
        ..AppState::for_test(&root)
    };
    Fixture { state, mailbox, root }
}

impl Fixture {
    pub async fn app(&self, host: &str) -> Deployment {
        self.state.deployments.read().await.get(host).cloned().unwrap()
    }

    /// The token of the newest message, and its purpose.
    pub fn last_link(&self) -> (Purpose, String) {
        let messages = self.mailbox.0.lock().unwrap();
        let message = messages.last().expect("a message was sent");
        let token = message.link.split_once('=').unwrap().1.to_owned();
        (message.purpose, token)
    }

    /// The whole link of the last message, page and fragment.
    pub fn last_url(&self) -> String {
        self.mailbox.0.lock().unwrap().last().expect("a message was sent").link.clone()
    }

    pub fn sent(&self) -> usize {
        self.mailbox.0.lock().unwrap().len()
    }

    pub async fn app_state_of(&self, host: &str, email: &str) -> String {
        let app = self.app(host).await;
        Connection::open(crate::layout::identity(&self.root, &app.id))
            .unwrap()
            .query_row("SELECT state FROM app_users WHERE email = ?1", [email], |row| row.get(0))
            .unwrap()
    }

    async fn set_policy(&self, mode: SignupMode) {
        for item in self.state.deployments.write().await.values_mut() {
            item.signup_policy = SignupPolicy::from_input(mode, &[]).unwrap();
        }
    }
}

pub fn request(method: &str, host: &str, path: &str, body: Value) -> Request {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

pub fn host_headers(host: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_str(host).unwrap());
    headers
}

pub fn cookie_of(response: &Response) -> Option<String> {
    response
        .headers()
        .get(header::SET_COOKIE)
        .map(|value| value.to_str().unwrap().split(';').next().unwrap().to_owned())
}

pub async fn app_signup(fixture: &Fixture, host: &str, email: &str) -> Response {
    let body = json!({"email": email, "password": PASSWORD});
    crate::signup(State(fixture.state.clone()), host_headers(host), request("POST", host, "/_konae/auth/signup", body))
        .await
}

async fn app_login(fixture: &Fixture, host: &str, email: &str, password: &str) -> Response {
    let body = json!({"email": email, "password": password});
    crate::login(State(fixture.state.clone()), host_headers(host), request("POST", host, "/_konae/auth/login", body))
        .await
}

pub async fn app_answer(fixture: &Fixture, host: &str, path: &str, token: &str, password: &str) -> Response {
    let body = json!({"token": token, "password": password});
    let request = request("POST", host, path, body);
    if path.ends_with("/verify") {
        app_verify(State(fixture.state.clone()), request).await
    } else {
        app_reset(State(fixture.state.clone()), request).await
    }
}

async fn session_user(fixture: &Fixture, host: &str, cookie: &str) -> Option<AuthUser> {
    let app = fixture.app(host).await;
    let mut headers = host_headers(host);
    headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
    authenticate_deployment(&fixture.state, &app, &headers).await.ok().flatten()
}

#[tokio::test]
async fn app_signup_waits_for_verification_and_a_get_changes_nothing() {
    let fixture = fixture(Verification::Required, true);
    let login = crate::login_page(
        State(fixture.state.clone()),
        axum::extract::Query(Default::default()),
        host_headers(APP_HOST),
    )
    .await;
    let login = String::from_utf8(axum::body::to_bytes(login.into_body(), 1 << 16).await.unwrap().to_vec()).unwrap();
    assert!(login.contains("formnovalidate") && login.contains("a link to choose your password"));
    let response = app_signup(&fixture, APP_HOST, "person@example.test").await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(
        cookie_of(&response).is_some_and(|cookie| cookie.starts_with("konae_signup=")),
        "a pending account gets no session, only the signup hint"
    );
    let (purpose, token) = fixture.last_link();
    assert_eq!(purpose, Purpose::Verification);
    let link = fixture.mailbox.0.lock().unwrap()[0].link.clone();
    assert!(link.starts_with(&format!("http://{APP_HOST}/_konae/account#verification=")));
    assert_eq!(fixture.app_state_of(APP_HOST, "person@example.test").await, "pending");
    assert_eq!(app_login(&fixture, APP_HOST, "person@example.test", PASSWORD).await.status(), StatusCode::UNAUTHORIZED);

    let page = app_account_page(State(fixture.state.clone()), host_headers(APP_HOST)).await;
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(page.headers()["x-robots-tag"], "noindex");
    assert!(page.headers().get(header::SET_COOKIE).is_none());
    let body = String::from_utf8(axum::body::to_bytes(page.into_body(), 1 << 16).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("method:'POST'") && !body.contains(&token));
    assert_eq!(fixture.app_state_of(APP_HOST, "person@example.test").await, "pending");

    let verified = app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, "the chosen password").await;
    assert_eq!(verified.status(), StatusCode::OK);
    let cookie = cookie_of(&verified).unwrap();
    assert_eq!(session_user(&fixture, APP_HOST, &cookie).await.unwrap().name, "person@example.test");
    assert_eq!(fixture.app_state_of(APP_HOST, "person@example.test").await, "active");
    let again = app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, "another password").await;
    assert_eq!(again.status(), StatusCode::GONE, "a link works once");
    assert_eq!(
        app_login(&fixture, APP_HOST, "person@example.test", "the chosen password").await.status(),
        StatusCode::OK
    );

    let repeated = app_signup(&fixture, APP_HOST, "person@example.test").await;
    assert_eq!(repeated.status(), StatusCode::ACCEPTED);
    assert_eq!(fixture.sent(), 1);
}

async fn app_login_with(
    fixture: &Fixture,
    host: &str,
    cookie: &str,
    email: &str,
    password: &str,
) -> (StatusCode, String) {
    let mut headers = host_headers(host);
    headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
    let body = json!({"email": email, "password": password});
    let response =
        crate::login(State(fixture.state.clone()), headers, request("POST", host, "/_konae/auth/login", body)).await;
    let status = response.status();
    let body: Value =
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap()).unwrap();
    (status, body["error"].as_str().unwrap_or_default().to_owned())
}

#[tokio::test]
async fn a_sign_in_before_the_link_hints_only_in_the_browser_that_asked_and_never_by_account_state() {
    let mut fixture = fixture(Verification::Required, true);
    let plain = (StatusCode::UNAUTHORIZED, "Email or password is incorrect.".to_owned());
    let hinted = (StatusCode::UNAUTHORIZED, SIGNUP_HINT.to_owned());

    let started = app_signup(&fixture, APP_HOST, "ana@example.test").await;
    assert_eq!(started.status(), StatusCode::ACCEPTED);
    let set = started.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().to_owned();
    assert!(
        set.contains("HttpOnly")
            && set.contains("SameSite=Lax")
            && set.contains(&format!("Max-Age={}", auth::VERIFICATION_TTL_SECONDS))
    );
    assert!(!set.contains("ana@example.test"), "the cookie holds a hash, never the email");
    let hint = cookie_of(&started).unwrap();
    assert_eq!(app_login_with(&fixture, APP_HOST, &hint, "ana@example.test", PASSWORD).await, hinted);
    assert_eq!(
        app_login_with(&fixture, APP_HOST, &hint, "ANA@example.test", PASSWORD).await,
        hinted,
        "the email matches as typed in any case"
    );
    assert_eq!(app_login(&fixture, APP_HOST, "ana@example.test", PASSWORD).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(app_login_with(&fixture, APP_HOST, "other=1", "ana@example.test", PASSWORD).await, plain);
    assert_eq!(app_login_with(&fixture, APP_HOST, &hint, "ben@example.test", PASSWORD).await, plain);
    assert_eq!(app_login_with(&fixture, OTHER_HOST, &hint, "ana@example.test", PASSWORD).await, plain);

    fixture.state.guards = Arc::new(Guards::new(Vec::new()));
    let first = app_signup(&fixture, APP_HOST, "dora@example.test").await;
    let token = fixture.last_link().1;
    assert_eq!(
        app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, "dora's real password").await.status(),
        StatusCode::OK
    );
    let probe = app_signup(&fixture, APP_HOST, "dora@example.test").await;
    assert_eq!(probe.status(), StatusCode::ACCEPTED);
    let probe_cookie = cookie_of(&probe).unwrap();
    assert_eq!(
        probe_cookie,
        cookie_of(&first).unwrap(),
        "the cookie depends on the app and the email, not on the account"
    );
    assert_eq!(
        app_login_with(&fixture, APP_HOST, &probe_cookie, "dora@example.test", "a guessed password").await,
        hinted
    );
    let fresh = app_signup(&fixture, APP_HOST, "nobody@example.test").await;
    assert_eq!(
        app_login_with(&fixture, APP_HOST, &cookie_of(&fresh).unwrap(), "nobody@example.test", "a guessed password")
            .await,
        hinted
    );
    assert_eq!(
        app_login_with(&fixture, APP_HOST, &probe_cookie, "dora@example.test", "dora's real password").await.0,
        StatusCode::OK
    );

    fixture.state.guards = Arc::new(Guards::new(Vec::new()));
    let over_mcp = rpc(
        &fixture,
        APP_HOST,
        None,
        "tools/call",
        json!({"name": "auth_signup", "arguments": {"email": "cara@example.test"}}),
    )
    .await;
    let cara = cookie_of(&over_mcp).unwrap();
    assert!(cara.starts_with("konae_signup="));
    assert_eq!(app_login_with(&fixture, APP_HOST, &cara, "cara@example.test", PASSWORD).await, hinted);
}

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

/// A pending account that proved its password hears why it waits. With
/// the development transport nothing was sent, so the answer never says
/// "the link we sent", and a waiting invitation is named.
#[tokio::test]
async fn a_pending_sign_in_says_where_the_link_went() {
    let mut fixture = fixture(Verification::Local, true);
    assert_eq!(app_signup(&fixture, APP_HOST, "ana@example.test").await.status(), StatusCode::OK);
    let app = fixture.app(APP_HOST).await;
    let db = Connection::open(crate::layout::identity(&fixture.root, &app.id)).unwrap();
    // As the switch to required verification leaves an unverified account.
    db.execute("UPDATE app_users SET state = 'pending' WHERE email = 'ana@example.test'", []).unwrap();
    async fn refused(fixture: &Fixture) -> (StatusCode, String) {
        app_login_with(fixture, APP_HOST, "other=1", "ana@example.test", PASSWORD).await
    }
    assert_eq!(refused(&fixture).await, (StatusCode::FORBIDDEN, AuthError::AccountPending.to_string()));

    let queue = mail::MailQueue::open(
        &fixture.root,
        Arc::new(Development),
        "Konae <konae@localhost>",
        "a mail secret that is long enough for tests",
        mail::Limits::default(),
        std::time::Duration::from_millis(50),
    )
    .unwrap();
    fixture.state.accounts.queue = Some(Arc::new(queue));
    let (status, local) = refused(&fixture).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(local.starts_with("Confirm your email before signing in. This installation sends no email"), "{local}");
    assert!(local.contains("mailbox.jsonl") && !local.contains("we sent"), "{local}");

    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS app_invitations (email TEXT NOT NULL COLLATE NOCASE, state TEXT NOT NULL);
        INSERT INTO app_invitations (email, state) VALUES ('Ana@Example.test', 'pending');",
    )
    .unwrap();
    let (_, invited) = refused(&fixture).await;
    assert!(invited.starts_with("An invitation to this app is waiting for this email."), "{invited}");
    assert!(invited.contains("mailbox.jsonl"), "{invited}");
}

/// The signup hint says "we emailed" only when the installation sends email.
#[tokio::test]
async fn the_signup_hint_never_says_we_emailed_when_nothing_was_sent() {
    let mut fixture = fixture(Verification::Required, true);
    assert_eq!(signup_hint(&fixture.state), SIGNUP_HINT);
    let queue = mail::MailQueue::open(
        &fixture.root,
        Arc::new(Development),
        "Konae <konae@localhost>",
        "a mail secret that is long enough for tests",
        mail::Limits::default(),
        std::time::Duration::from_millis(50),
    )
    .unwrap();
    fixture.state.accounts.queue = Some(Arc::new(queue));
    assert_eq!(signup_hint(&fixture.state), SIGNUP_HINT_LOCAL);
    assert!(
        !SIGNUP_HINT_LOCAL.contains("we emailed") && SIGNUP_HINT_LOCAL.starts_with("Email or password is incorrect.")
    );
}

#[tokio::test]
async fn verification_rechecks_the_policy_and_a_refusal_keeps_the_link() {
    let fixture = fixture(Verification::Required, true);
    assert_eq!(app_signup(&fixture, APP_HOST, "person@example.test").await.status(), StatusCode::ACCEPTED);
    let (_, token) = fixture.last_link();
    fixture.set_policy(SignupMode::Invitation).await;
    let closed = app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, PASSWORD).await;
    assert_eq!(closed.status(), StatusCode::FORBIDDEN);
    assert!(cookie_of(&closed).is_none());
    assert_eq!(app_signup(&fixture, APP_HOST, "late@example.test").await.status(), StatusCode::FORBIDDEN);
    fixture.set_policy(SignupMode::Open).await;
    assert_eq!(app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, PASSWORD).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_link_does_nothing_on_another_app_or_for_another_purpose() {
    let fixture = fixture(Verification::Required, true);
    app_signup(&fixture, APP_HOST, "person@example.test").await;
    let (_, token) = fixture.last_link();
    assert_eq!(
        app_answer(&fixture, OTHER_HOST, "/_konae/auth/verify", &token, PASSWORD).await.status(),
        StatusCode::GONE
    );
    assert_eq!(app_answer(&fixture, APP_HOST, "/_konae/auth/reset", &token, PASSWORD).await.status(), StatusCode::GONE);
    assert_eq!(fixture.app_state_of(APP_HOST, "person@example.test").await, "pending");
    // A weak password is refused before the token is touched.
    assert_eq!(
        app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, "short").await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, PASSWORD).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn recovery_answers_the_same_for_everyone_and_ends_earlier_sessions() {
    let fixture = fixture(Verification::Required, true);
    app_signup(&fixture, APP_HOST, "person@example.test").await;
    let (_, token) = fixture.last_link();
    let first = cookie_of(&app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, PASSWORD).await).unwrap();
    let recover = |email: &'static str| {
        let state = fixture.state.clone();
        async move {
            let response =
                app_recover(State(state), request("POST", APP_HOST, "/_konae/auth/recover", json!({"email": email})))
                    .await;
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
            (status, body)
        }
    };
    let unknown = recover("nobody@example.test").await;
    assert_eq!(fixture.sent(), 1, "an unknown email gets no message");
    let known = recover("person@example.test").await;
    assert_eq!(unknown, known, "the answer does not reveal whether the account exists");
    assert_eq!(known.0, StatusCode::ACCEPTED);
    let (purpose, token) = fixture.last_link();
    assert_eq!(purpose, Purpose::Recovery);
    let reset = app_answer(&fixture, APP_HOST, "/_konae/auth/reset", &token, "a new password").await;
    assert_eq!(reset.status(), StatusCode::OK);
    let fresh = cookie_of(&reset).unwrap();
    assert!(session_user(&fixture, APP_HOST, &first).await.is_none());
    assert!(session_user(&fixture, APP_HOST, &fresh).await.is_some());
    assert_eq!(
        app_answer(&fixture, APP_HOST, "/_konae/auth/reset", &token, "third password").await.status(),
        StatusCode::GONE
    );
    assert_eq!(app_login(&fixture, APP_HOST, "person@example.test", PASSWORD).await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_suspended_app_user_loses_every_session_and_gets_no_new_one() {
    let fixture = fixture(Verification::Required, true);
    app_signup(&fixture, APP_HOST, "person@example.test").await;
    let (_, token) = fixture.last_link();
    let cookie = cookie_of(&app_answer(&fixture, APP_HOST, "/_konae/auth/verify", &token, PASSWORD).await).unwrap();
    let app = fixture.app(APP_HOST).await;
    app_store(&fixture.state, &app).unwrap().suspend("person@example.test").unwrap();
    assert!(session_user(&fixture, APP_HOST, &cookie).await.is_none());
    assert_eq!(app_login(&fixture, APP_HOST, "person@example.test", PASSWORD).await.status(), StatusCode::FORBIDDEN);
    let sent = fixture.sent();
    app_recover(
        State(fixture.state.clone()),
        request("POST", APP_HOST, "/_konae/auth/recover", json!({"email": "person@example.test"})),
    )
    .await;
    assert_eq!(fixture.sent(), sent, "a suspended account gets no recovery link");
}

#[tokio::test]
async fn without_mail_signup_and_recovery_explain_why_and_existing_accounts_still_sign_in() {
    let local = fixture(Verification::Local, false);
    let session = app_signup(&local, APP_HOST, "person@example.test").await;
    assert_eq!(session.status(), StatusCode::OK, "local mode keeps unverified signup");
    let app = local.app(APP_HOST).await;
    let mut state = local.state.clone();
    state.accounts = AccountSettings {
        verification: Verification::Required,
        mail: None,
        queue: None,
        google: Arc::new(google::Google::real()),
    };
    let required =
        Fixture { state, mailbox: local.mailbox.clone(), root: std::env::temp_dir().join("konae-accounts-unused") };
    assert_eq!(app_signup(&required, APP_HOST, "new@example.test").await.status(), StatusCode::SERVICE_UNAVAILABLE);
    let recover = app_recover(
        State(required.state.clone()),
        request("POST", APP_HOST, "/_konae/auth/recover", json!({"email": "person@example.test"})),
    )
    .await;
    assert_eq!(recover.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(app_login(&required, APP_HOST, "person@example.test", PASSWORD).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(local.app_state_of(APP_HOST, "person@example.test").await, "pending");
    let _ = app;
}

async fn rpc(fixture: &Fixture, host: &str, cookie: Option<&str>, method: &str, params: Value) -> Response {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/_konae/mcp")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    crate::runtime::runtime(State(fixture.state.clone()), builder.body(Body::from(body.to_string())).unwrap()).await
}

pub async fn rpc_json(response: Response) -> Value {
    serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap()
}

#[tokio::test]
async fn runtime_mcp_account_tools_work_before_sign_in_on_a_private_app() {
    let fixture = fixture(Verification::Required, true);
    for item in fixture.state.deployments.write().await.values_mut() {
        item.manifest = json!({"visibility": "private"});
    }
    assert_eq!(rpc(&fixture, APP_HOST, None, "tools/list", json!({})).await.status(), StatusCode::UNAUTHORIZED);
    let refused =
        rpc(&fixture, APP_HOST, None, "tools/call", json!({"name": "actions_invoke", "arguments": {"name": "x"}}))
            .await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

    let signup = rpc(
        &fixture,
        APP_HOST,
        None,
        "tools/call",
        json!({"name": "auth_signup", "arguments": {"email": "person@example.test"}}),
    )
    .await;
    assert!(
        cookie_of(&signup).is_some_and(|cookie| cookie.starts_with("konae_signup=")),
        "no session, only the signup hint"
    );
    let body = rpc_json(signup).await;
    assert_eq!(body["result"]["structuredContent"]["result"]["status"], "link-sent", "{body}");
    assert!(!body.to_string().contains(&fixture.last_link().1), "no tool returns a token");
    let (_, token) = fixture.last_link();
    let verify = rpc(
        &fixture,
        APP_HOST,
        None,
        "tools/call",
        json!({"name": "auth_verify", "arguments": {"token": token, "password": PASSWORD}}),
    )
    .await;
    let cookie = cookie_of(&verify).unwrap();
    let body = rpc_json(verify).await;
    assert_eq!(body["result"]["isError"], false, "{body}");
    assert!(!body.to_string().contains(cookie.split('=').nth(1).unwrap()), "the session token stays in the cookie");
    let again = rpc_json(
        rpc(
            &fixture,
            APP_HOST,
            None,
            "tools/call",
            json!({"name": "auth_verify", "arguments": {"token": token, "password": PASSWORD}}),
        )
        .await,
    )
    .await;
    assert_eq!(again["result"]["isError"], true);
    let session = rpc_json(
        rpc(&fixture, APP_HOST, Some(&cookie), "tools/call", json!({"name": "auth_session", "arguments": {}})).await,
    )
    .await;
    assert_eq!(session["result"]["structuredContent"]["result"]["name"], "person@example.test");

    rpc(
        &fixture,
        APP_HOST,
        None,
        "tools/call",
        json!({"name": "auth_recover", "arguments": {"email": "person@example.test"}}),
    )
    .await;
    let (purpose, token) = fixture.last_link();
    assert_eq!(purpose, Purpose::Recovery);
    let reset = rpc(
        &fixture,
        APP_HOST,
        None,
        "tools/call",
        json!({"name": "auth_reset", "arguments": {"token": token, "password": "a new password"}}),
    )
    .await;
    assert!(cookie_of(&reset).is_some());
    assert!(session_user(&fixture, APP_HOST, &cookie).await.is_none(), "reset ends the earlier session");
}

#[test]
fn the_development_mailbox_appends_one_line_per_message() {
    let path = std::env::temp_dir().join(format!("konae-mailbox-{}.jsonl", Uuid::new_v4()));
    let mailbox = DevelopmentMailbox::new(path.clone());
    let message = AccountMessage {
        to: "person@example.test".into(),
        purpose: Purpose::Recovery,
        scope: "deployment:app".into(),
        link: "http://app.localhost/_konae/account#recovery=abc".into(),
        expires_at: 1,
    };
    mailbox.deliver(&message).unwrap();
    mailbox.deliver(&message).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["purpose"], "recovery");
    assert_eq!(lines[0]["link"], message.link);
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn the_mcp_signup_tool_follows_the_auth_module_and_the_sign_in_methods() {
    for verification in [Verification::Required, Verification::Local] {
        let fixture = fixture(verification, true);
        let signup = || {
            rpc(
                &fixture,
                APP_HOST,
                None,
                "tools/call",
                json!({"name": "auth_signup", "arguments": {"email": "person@example.test", "password": PASSWORD}}),
            )
        };
        let change = async |edit: &dyn Fn(&mut Deployment)| {
            for item in fixture.state.deployments.write().await.values_mut() {
                edit(item);
            }
        };

        change(&|app| app.sign_in_methods = vec![crate::app_accounts::policy::SignInMethod::Passkey]).await;
        assert_eq!(rpc_json(signup().await).await["result"]["isError"], true);
        change(&|app| {
            app.sign_in_methods = default_sign_in_methods();
            app.modules.get_mut("auth").unwrap()["on"] = json!(false);
        })
        .await;
        assert_eq!(rpc_json(signup().await).await["result"]["isError"], true);
        change(&|app| app.modules.get_mut("auth").unwrap()["on"] = json!(true)).await;
        assert_eq!(rpc_json(signup().await).await["result"]["isError"], false);
    }
}
