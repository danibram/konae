use super::*;

fn candidate(visibility: &str) -> DeployInput {
    serde_json::from_value(json!({
        "visibility":visibility, "project":{"id":"fixture","slug":"fixture","name":"Fixture","manifest":{}},
        "artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"review bytes"}},
        "contactEmail":"live-owner@example.org"
    })).unwrap()
}

fn published(visibility: &str) -> Deployment {
    serde_json::from_value(json!({
        "id":"fixture","projectId":"fixture","projectName":"Fixture","slug":"fixture",
        "url":"https://published.example.org","hostname":"published.example.org","createdAt":1,
        "manifest":{"visibility":visibility},"actions":"{}","artifactVersion":"v1",
        "signupPolicy":{"mode":"allowlist","allowlist":["customer@example.org","signup@example.invalid"]},
        "signInMethods":["password"],"contactEmail":"live-owner@example.org",
        "modules":{"auth":{"on":true,"signupPolicy":{"mode":"allowlist","allowlist":["customer@example.org"]}}}
    })).unwrap()
}

#[test]
fn existing_app_contributes_access_without_its_accounts_or_contact_addresses() {
    let app = published("private");
    let review = payload(candidate("public"), Some(&app));
    assert_eq!(review["visibility"], "private");
    assert_eq!(
        review["initialSignupPolicy"],
        json!({"mode":"allowlist","allowlist":["signup@example.invalid"]})
    );
    assert_eq!(review["initialModules"]["auth"], json!({"on":true}));
    assert_eq!(review["artifact"]["files"]["index.html"], "review bytes");
    assert!(review.get("initialPackage").is_none());
    assert!(!review.to_string().contains("example.org"));
    assert_eq!(
        payload(candidate("private"), Some(&published("public")))["visibility"],
        "private"
    );
}

#[test]
fn making_the_candidate_private_closes_signup_as_it_will_at_publish() {
    let mut existing = published("public");
    existing.signup_policy = kernel::SignupPolicy::initial("public");
    let review = payload(candidate("private"), Some(&existing));
    assert_eq!(review["visibility"], "private");
    assert_eq!(review["initialSignupPolicy"]["mode"], "closed");
}

#[test]
fn a_change_to_access_invalidates_the_running_review() {
    let mut app = published("private");
    let previous = access_digest(Some(&app));
    app.manifest["visibility"] = json!("public");
    assert_ne!(access_digest(Some(&app)), previous);
    app.manifest["visibility"] = json!("private");
    app.signup_policy.mode = kernel::SignupMode::Closed;
    assert_ne!(access_digest(Some(&app)), previous);
    assert_ne!(access_digest(None), previous);
}

#[test]
fn only_dns_labels_under_the_review_domain_are_reserved() {
    for host in ["review.localhost", "id.review.localhost"] {
        assert!(kernel::domain::in_namespace("review.localhost", host));
    }
    for host in [
        "editor.localhost",
        "id.other-review.localhost",
        "review.localhost.example.org",
    ] {
        assert!(!kernel::domain::in_namespace("review.localhost", host));
    }
}

#[tokio::test]
async fn review_uses_its_own_route_and_call_credentials_and_rows() -> Result<()> {
    let target_dir = Directory::create()?;
    let target = kernel::AppState::for_test(&target_dir.0);
    let review_dir = Directory::create()?;
    let mut review = kernel::AppState::for_test(&review_dir.0);
    review.execution_mode = kernel::execution::ExecutionMode::Test;
    review.host_suffix = "review.localhost".into();
    review.public_origin = "http://kernel.review.localhost".into();

    let mut input = candidate("public");
    input.initial_modules = Some(BTreeMap::from([
        ("actions".into(), json!({"on":true})),
        ("http".into(), json!({"on":true})),
        ("calls".into(), json!({"on":true})),
    ]));
    input.project.files.insert(
        "schema.sql".into(),
        "CREATE TABLE IF NOT EXISTS notes (label TEXT NOT NULL);".into(),
    );
    let mutation = |path, signature: Value| {
        json!({
            "kind":"mutation","access":"anonymous","statement":"INSERT INTO notes VALUES (?1)",
            "bindings":[{"source":"input","key":"label","type":"string","maxLength":80}],
            "http":{"method":"POST","path":path,"callers":["signature"],"signature":signature}
        })
    };
    let call = |secret| {
        json!({
            "kind":"call","access":"anonymous","method":"POST",
            "url":"https://unused.example.invalid/fixture","bindings":[],
            "auth":{"key":secret}
        })
    };
    input.project.files.insert(
        "actions.json".into(),
        json!({"version":1,"actions":{
            "notes.receive":mutation("/hooks/notes", json!({"header":"X-Signature","secret":"notes"})),
            "notes.svix":mutation("/hooks/svix", json!({"provider":"svix","secret":"events"})),
            "notes.shared":mutation("/hooks/shared", json!({"header":"X-Signature","secret":"events"})),
            "notes.send":call("outbound"),
            "notes.sendshared":call("events")
        }})
        .to_string(),
    );
    let project = &input.project.id;
    let review_host = "fixture.review.localhost";
    let review_input = || kernel::functions::parse_deploy_input(payload(input.clone(), None));
    let target_refusal = || async {
        let error = kernel::deployments::validate_release(&target, &input, None)
            .await
            .unwrap_err();
        assert_eq!(
            kernel::refusal::of(&error).unwrap().code,
            "route.signature-secret-unset"
        );
    };
    target_refusal().await;
    assert!(seed_review_secrets(&target, &input).is_err());
    install_candidate(&review, review_input()?, review_host).await?;
    target_refusal().await;
    assert!(!kernel::layout::secrets(&target_dir.0, project).exists());
    assert!(kernel::deployment_by_id(&target, project).await.is_none());

    let production_secret = "disposable-target-route-value";
    let production_svix = format!("whsec_{}", STANDARD.encode(b"disposable-target-svix-value"));
    let production_call = "disposable-target-call-value";
    let target_store = kernel::http::secrets_store(&target_dir.0, project)?;
    for (name, value) in [("notes", production_secret), ("events", &production_svix)] {
        kernel::http::secrets_call(
            &target_store,
            project,
            None,
            "secret_set",
            &json!({"name":name,"value":value,"use":"route"}),
        )?;
    }
    let error = kernel::deployments::validate_release(&target, &input, None)
        .await
        .unwrap_err();
    assert_eq!(
        kernel::refusal::of(&error).unwrap().code,
        "call.secret-unset"
    );
    kernel::http::secrets_call(
        &target_store,
        project,
        None,
        "secret_set",
        &json!({"name":"outbound","value":production_call,"use":"call"}),
    )?;
    kernel::deployments::validate_release(&target, &input, None).await?;
    let response = kernel::deploy_input(&target, input.clone()).await;
    assert!(response.status().is_success());
    let deployed = kernel::deployment_by_id(&target, project).await.unwrap();

    let review_store = kernel::http::read_secrets(&review_dir.0, project)?;
    let listing =
        kernel::http::secrets_call(&review_store, project, None, "secrets_list", &Value::Null)?;
    for (entry, name, usage, svix) in [
        (0, "events", "route", true),
        (1, "notes", "route", false),
        (2, "outbound", "call", false),
    ] {
        assert_eq!(listing["secrets"][entry]["name"], name);
        assert_eq!(listing["secrets"][entry]["use"], usage);
        assert_eq!(listing["secrets"][entry]["svixKey"], svix);
    }
    let signing_secret = kernel::http::project_secret(&review_store, "notes")?.unwrap();
    assert!(signing_secret != production_secret);
    let svix_secret = kernel::http::project_secret(&review_store, "events")?.unwrap();
    assert!(svix_secret != production_svix);
    assert!(svix_secret.starts_with("whsec_"));
    assert!(
        kernel::http::project_secret(&review_store, "outbound")?
            .as_deref()
            .is_some_and(|value| value != production_call)
    );

    let body = r#"{"label":"review only"}"#;
    let timestamp = now_ms() / 1000;
    let sign = |secret, path, nonce| {
        let request = kernel::http::SignedRequest {
            method: "POST",
            path,
            query: "",
            body: body.as_bytes(),
        };
        kernel::http::sign(secret, timestamp, nonce, &request)
    };
    let post = |host, path, headers: &[(&str, &str)]| {
        let mut request = Request::post(path)
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.body(Body::from(body)).unwrap()
    };
    let review_app = kernel::stack(review.clone(), axum::Router::new());
    let path = "/hooks/notes";
    let fixture_signature = sign(&signing_secret, path, "review-notes");
    for (signature, status) in [
        (None, StatusCode::UNAUTHORIZED),
        (
            Some(sign(production_secret, path, "target-notes")),
            StatusCode::UNAUTHORIZED,
        ),
        (Some(fixture_signature.clone()), StatusCode::OK),
    ] {
        let headers = signature.as_deref().map(|value| [("x-signature", value)]);
        let request = post(
            review_host,
            path,
            headers.as_ref().map_or(&[], |pair| &pair[..]),
        );
        assert_eq!(review_app.clone().oneshot(request).await?.status(), status);
    }
    let timestamp_text = timestamp.to_string();
    let delivery = "msg_review_fixture";
    let key = kernel::provider::svix_key(&svix_secret).unwrap();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &key);
    let tag = ring::hmac::sign(&key, format!("{delivery}.{timestamp}.{body}").as_bytes());
    let signature = format!("v1,{}", STANDARD.encode(tag.as_ref()));
    let headers = [
        ("svix-id", delivery),
        ("svix-timestamp", &timestamp_text),
        ("svix-signature", &signature),
    ];
    assert_eq!(
        review_app
            .oneshot(post(review_host, "/hooks/svix", &headers))
            .await?
            .status(),
        StatusCode::OK
    );
    let target_app = kernel::stack(target.clone(), axum::Router::new());
    let fixture_header = [("x-signature", fixture_signature.as_str())];
    assert_eq!(
        target_app
            .oneshot(post(deployed.hostname.as_str(), path, &fixture_header))
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let rows = |state: &kernel::AppState| -> Result<i64> {
        let connection = rusqlite::Connection::open(kernel::database_path(state, project))?;
        Ok(connection.query_row("SELECT COUNT(*) FROM notes", [], |row| row.get(0))?)
    };
    assert_eq!(rows(&review)?, 2);
    assert_eq!(rows(&target)?, 0);
    assert!(
        kernel::http::project_secret(&target_store, "notes")?.as_deref() == Some(production_secret)
    );
    assert!(
        kernel::http::project_secret(&target_store, "events")?.as_deref()
            == Some(production_svix.as_str())
    );
    assert!(
        kernel::http::project_secret(&target_store, "outbound")?.as_deref()
            == Some(production_call)
    );
    Ok(())
}

#[tokio::test]
async fn namespace_collision_leaves_a_published_host_with_the_app_router() -> Result<()> {
    let dir = Directory::create()?;
    let mut kernel = kernel::AppState::for_test(&dir.0);
    let suffix = "review.localhost";
    let mut app = published("public");
    app.hostname = suffix.to_owned();
    kernel
        .deployments
        .write()
        .await
        .insert(suffix.to_owned(), app);
    let error = kernel::domain::reserve_host_namespace(&mut kernel, suffix.to_owned())
        .await
        .unwrap_err();
    assert!(error.to_string().contains(suffix));
    let next = axum::Router::new().fallback(|| async { StatusCode::IM_A_TEAPOT });
    let request = Request::builder()
        .uri("/")
        .header(header::HOST, suffix)
        .body(Body::empty())?;
    let response = route(Konae::for_test(kernel), Stack::new(next))
        .oneshot(request)
        .await?;
    assert_eq!(response.status(), StatusCode::IM_A_TEAPOT);
    Ok(())
}

#[tokio::test]
async fn expired_and_missing_hosts_never_reach_the_owner_router() -> Result<()> {
    let dir = Directory::create()?;
    let mut kernel = kernel::AppState::for_test(&dir.0);
    let suffix = "review.localhost".to_owned();
    kernel::domain::reserve_host_namespace(&mut kernel, suffix.clone()).await?;
    let planned = kernel::hostname::planned(&kernel, "review", "fixture")
        .await
        .unwrap();
    assert!(!kernel::domain::in_namespace(&suffix, &planned));
    let state = Konae::for_test(kernel);
    let expired = format!("expired.{suffix}");
    state.reviews.by_host.lock().unwrap().insert(
        expired.clone(),
        Target {
            owner: "owner".into(),
            project: "fixture".into(),
            published_access: access_digest(None),
            receipt: Value::Null,
            expires: 0,
            client: reqwest::Client::builder().no_proxy().build()?,
        },
    );
    let next = axum::Router::new().fallback(|| async { StatusCode::IM_A_TEAPOT });
    let service = route(state, Stack::new(next));
    for (host, status) in [
        (expired, StatusCode::GONE),
        (format!("unknown.{suffix}"), StatusCode::GONE),
        ("editor.localhost".into(), StatusCode::IM_A_TEAPOT),
    ] {
        let request = Request::builder()
            .uri("/_konae/owner/login")
            .header(header::HOST, host)
            .body(Body::empty())?;
        let response = service.clone().oneshot(request).await?;
        assert_eq!(response.status(), status);
    }
    Ok(())
}
