use super::*;
use sha2::{Digest, Sha256};

fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

#[tokio::test]
async fn app_oauth_revocation_waits_for_the_installation_write() -> anyhow::Result<()> {
    let root = std::env::temp_dir().join(format!("konae-revoke-{}", uuid::Uuid::new_v4()));
    let (state, headers) = crate::tests::login_test_state(&root, "public").await;
    let deployment = deployment_for(&state, &headers).await.unwrap();
    let registration = ClientRegistration {
        client_id: "notes-client".into(),
        app_id: deployment.id.clone(),
        name: "Notes client".into(),
        redirect_uris: vec!["http://127.0.0.1:8765/callback".into()],
    };
    let clients_file = root.join(CLIENTS);
    let registry = serde_json::to_vec(&json!({"version":1,"clients":[registration]}))?;
    let db = open_store(&store_path(&state))?;
    let token = "kma_fixture";
    db.execute(
        "INSERT INTO app_oauth_tokens(token_hash,app_id,client_id,user_id,resource,scope,expires_at) VALUES(?1,?2,?3,'user',?4,'notes.mine',?5)",
        params![hash(token), deployment.id, registration.client_id, resource_url(&state, &headers), now() + 600],
    )?;
    let revoked = || {
        db.query_row("SELECT revoked_at FROM app_oauth_tokens WHERE token_hash=?1", [hash(token)], |row| {
            row.get::<_, Option<i64>>(0)
        })
    };
    let call = |client_id: String| {
        revoke(State(state.clone()), headers.clone(), Form(RevokeForm { client_id, token: token.into() }))
    };
    let revoke_known = || call(registration.client_id.clone());
    assert_eq!(revoke_known().await.status(), StatusCode::OK);
    std::fs::write(&clients_file, "{")?;
    assert_eq!(revoke_known().await.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(revoked()?, None);

    std::fs::write(&clients_file, registry)?;
    assert_eq!(call("unknown-client".into()).await.status(), StatusCode::OK);
    assert_eq!(revoked()?, None);
    db.execute_batch(
        "CREATE TRIGGER reject_revocation BEFORE UPDATE ON app_oauth_tokens BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
    )?;
    assert_eq!(revoke_known().await.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(revoked()?, None);

    db.execute_batch("DROP TRIGGER reject_revocation")?;
    assert_eq!(revoke_known().await.status(), StatusCode::OK);
    let persisted = revoked()?.unwrap();
    assert_eq!(revoke_known().await.status(), StatusCode::OK);
    assert_eq!(revoked()?, Some(persisted));
    drop(db);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn one_client_that_uses_up_its_sign_in_attempts_does_not_block_another() -> anyhow::Result<()> {
    let root = crate::tests::TempRoot::new("konae-oauth-peers");
    let (state, mut headers) = crate::tests::login_test_state(&root, "public").await;
    for app in state.deployments.write().await.values_mut() {
        app.modules.get_mut("mcp").unwrap()["on"] = json!(true);
        app.actions = json!({"version":1,"actions":{"notes.mine":{
            "kind":"query","access":"authenticated","statement":"SELECT 1 AS n LIMIT 1","bindings":[],"mcp":{"description":"List my notes."}
        }}}).to_string();
    }
    let deployment = deployment_for(&state, &headers).await.unwrap();
    let redirect = "http://127.0.0.1:8765/callback";
    let registration = ClientRegistration {
        client_id: "notes-client".into(),
        app_id: deployment.id.clone(),
        name: "Notes client".into(),
        redirect_uris: vec![redirect.into()],
    };
    std::fs::write(root.join(CLIENTS), serde_json::to_vec(&json!({"version":1,"clients":[registration]}))?)?;
    headers.insert(header::ORIGIN, HeaderValue::from_str(&crate::server::http::host_origin(&state, &headers))?);
    let attempt = |address: [u8; 4], email: String| {
        let form = SignInForm {
            request: AuthorizeRequest {
                response_type: "code".into(),
                client_id: "notes-client".into(),
                redirect_uri: redirect.into(),
                state: "state-0123456789".into(),
                code_challenge: "a".repeat(43),
                code_challenge_method: "S256".into(),
                resource: resource_url(&state, &headers),
                scope: "notes.mine".into(),
            },
            email,
            password: "a wrong password".into(),
        };
        let peer = Extension(ConnectInfo(SocketAddr::from((address, 4000))));
        let (state, headers) = (state.clone(), headers.clone());
        async move { sign_in(State(state), Some(peer), headers, Form(form)).await.unwrap_err().status() }
    };

    let mut last = StatusCode::OK;
    for n in 0..200 {
        last = attempt([192, 0, 2, 1], format!("person{n}@example.test")).await;
        if last == StatusCode::TOO_MANY_REQUESTS {
            break;
        }
    }

    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(attempt([198, 51, 100, 1], "person@example.test".into()).await, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[test]
fn registration_requires_exact_safe_redirect_uris() {
    let valid = ClientRegistration {
        client_id: "notes-client".into(),
        app_id: "notes".into(),
        name: "Notes client".into(),
        redirect_uris: vec!["http://127.0.0.1:8765/callback".into()],
    };
    assert!(valid_client(&valid));
    for redirect in ["http://example.com/callback", "javascript:alert(1)", "http://127.0.0.1/cb#fragment"] {
        let mut invalid = valid.clone();
        invalid.redirect_uris = vec![redirect.into()];
        assert!(!valid_client(&invalid));
    }
}

#[test]
fn resource_metadata_uses_the_request_host_and_path_mount() {
    let root = std::env::temp_dir().join(format!("app-oauth-resource-{}", uuid::Uuid::new_v4()));
    let mut state = AppState::for_test(&root);
    state.public_origin = "https://apps.example.com".into();
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, "notes.example.net".parse().unwrap());
    headers.insert(crate::path::PREFIX_HEADER, "/p/notes".parse().unwrap());
    assert_eq!(resource_url(&state, &headers), "https://notes.example.net/p/notes/_konae/mcp");
    assert_eq!(
        protected_resource_url(&state, &headers),
        "https://notes.example.net/p/notes/.well-known/oauth-protected-resource/_konae/mcp"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn app_oauth_store_keeps_only_hashed_codes_and_tokens_and_can_revoke_them() {
    let root = std::env::temp_dir().join(format!("app-oauth-store-{}", uuid::Uuid::new_v4()));
    let path = root.join(STORE);
    let code = "kmc_secret-code";
    let token = "kma_secret-token";
    let db = open_store(&path).unwrap();
    db.execute("INSERT INTO app_oauth_codes(code_hash,app_id,client_id,user_id,redirect_uri,challenge,resource,scope,expires_at) VALUES(?1,'app','client','user','http://127.0.0.1/cb','challenge','http://app/_konae/mcp','notes.mine',?2)", params![hash(code),now()+600]).unwrap();
    db.execute("INSERT INTO app_oauth_tokens(token_hash,app_id,client_id,user_id,resource,scope,expires_at) VALUES(?1,'app','client','user','http://app/_konae/mcp','notes.mine',?2)", params![hash(token),now()+600]).unwrap();
    db.execute("INSERT INTO app_oauth_tokens(token_hash,app_id,client_id,user_id,resource,scope,expires_at) VALUES(?1,'app','client','other-user','http://app/_konae/mcp','notes.mine',?2)", params![hash("kma_other-user"),now()+600]).unwrap();
    let other_app_lookup: Option<String> = db
        .query_row(
            "SELECT user_id FROM app_oauth_tokens WHERE token_hash=?1 AND app_id='other-app'",
            [hash(token)],
            |row| row.get(0),
        )
        .optional()
        .unwrap();
    assert_eq!(other_app_lookup, None);
    drop(db);
    let bytes = std::fs::read(&path).unwrap();
    assert!(!bytes.windows(code.len()).any(|window| window == code.as_bytes()));
    assert!(!bytes.windows(token.len()).any(|window| window == token.as_bytes()));
    revoke_user_tokens_at(&root, "app", "user").unwrap();
    let db = open_store(&path).unwrap();
    let revoked_at: Option<i64> = db
        .query_row("SELECT revoked_at FROM app_oauth_tokens WHERE token_hash=?1", [hash(token)], |row| row.get(0))
        .unwrap();
    assert!(revoked_at.is_some());
    drop(db);
    revoke_app_tokens_at(&root, "app").unwrap();
    let db = open_store(&path).unwrap();
    let app_revoked_at: Option<i64> = db
        .query_row("SELECT revoked_at FROM app_oauth_tokens WHERE token_hash=?1", [hash("kma_other-user")], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(app_revoked_at.is_some());
    drop(db);
    store_signout(&path).unwrap();
    let db = open_store(&path).unwrap();
    let count: i64 = db.query_row("SELECT count(*) FROM app_oauth_tokens", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 0);
    let _ = std::fs::remove_dir_all(root);
}
