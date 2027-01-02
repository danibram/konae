use super::*;
use crate::tests::{login_test_state, response_json, signed_in};

macro_rules! on_both_stores {
    ($name:ident) => {
        mod $name {
            #[tokio::test]
            async fn local_folder() {
                super::$name(false).await
            }
            #[tokio::test]
            async fn s3() {
                super::$name(true).await
            }
        }
    };
}

async fn login_on(root: &std::path::Path, visibility: &str, s3: bool) -> (AppState, HeaderMap) {
    let (mut state, visitor) = login_test_state(root, visibility).await;
    if s3 {
        state.files.store = Arc::new(file_store::tests::test_s3_store().await);
    }
    (state, visitor)
}

on_both_stores!(logical_folders_follow_file_access);

async fn logical_folders_follow_file_access(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-folders-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", s3).await;
    let app = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &app.id, &visitor, "alice@example.test");
    let (bob, _) = signed_in(&state, &app.id, &visitor, "bob@example.test");
    let upload = json!({"name":"notes.txt","dataUrl":encode_base64(b"notes"),"folder":"patients/p-42"});
    let request = Request::new(Body::from(upload.to_string()));
    let saved = response_json(upload_file(State(state.clone()), alice.clone(), request).await).await;
    let file_id = saved["result"]["id"].as_str().unwrap();

    let read = serve_file(State(state.clone()), AxumPath(file_id.to_owned()), alice.clone()).await;
    assert_eq!(axum::body::to_bytes(read.into_body(), 5).await.unwrap().as_ref(), b"notes");
    let listed = response_json(list_files_in(&state, &alice, Some("patients/p-42")).await).await;
    assert_eq!(listed["result"][0]["id"], file_id);
    assert_eq!(listed["result"][0]["folder"], "patients/p-42");
    let other = response_json(list_files_in(&state, &bob, Some("patients/p-42")).await).await;
    assert_eq!(other["result"], json!([]));
    let ungrouped = response_json(list_files_in(&state, &alice, Some("")).await).await;
    assert_eq!(ungrouped["result"], json!([]));
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn app_users_policy_covers_existing_and_new_files() {
    let root = std::env::temp_dir().join(format!("konae-file-policy-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", false).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let (bob, _) = signed_in(&state, &deployment.id, &visitor, "bob@example.test");
    let old_private = upload(&state, &alice, 2, None).await;
    let old_public = upload(&state, &alice, 2, Some("public")).await;
    let mut updated = deployment.clone();
    updated.modules.get_mut("files").unwrap()["fileAccess"] = json!("app-users");
    state.deployments.write().await.insert(updated.hostname.clone(), updated);
    for id in [&old_private, &old_public] {
        assert_eq!(
            serve_file(State(state.clone()), AxumPath(id.clone()), visitor.clone()).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(serve_file(State(state.clone()), AxumPath(id.clone()), bob.clone()).await.status(), StatusCode::OK);
    }
    let listed = response_json(list_files(State(state.clone()), bob.clone()).await).await;
    assert_eq!(listed["result"].as_array().unwrap().len(), 2);
    assert!(listed["result"].as_array().unwrap().iter().all(|f| f["visibility"] == "app-users"));
    assert_eq!(response_json(list_files(State(state.clone()), visitor.clone()).await).await["result"], json!([]));
    assert_eq!(
        status_and_error(update_file(&state, &bob, &old_private, Some("public")).await).await,
        (StatusCode::FORBIDDEN, json!(NOT_UPLOADER))
    );
    assert_eq!(
        status_and_error(update_file(&state, &alice, &old_private, Some("public")).await).await,
        (StatusCode::BAD_REQUEST, json!(FIXED_VISIBILITY))
    );
    assert_eq!(
        response_json(update_file(&state, &alice, &old_private, Some("app-users")).await).await["result"]["visibility"],
        "app-users"
    );
    let created = response_json(upload_file(State(state.clone()), alice.clone(), upload_body(2, None)).await).await;
    assert_eq!(created["result"]["visibility"], "app-users");
    assert_eq!(
        status_and_error(upload_file(State(state.clone()), alice.clone(), upload_body(2, Some("public"))).await).await,
        (StatusCode::BAD_REQUEST, json!(FIXED_VISIBILITY))
    );
    assert_eq!(
        response_json(upload_file(State(state.clone()), alice.clone(), upload_body(2, Some("app-users"))).await).await
            ["result"]["visibility"],
        "app-users"
    );
    assert_eq!(
        status_and_error(upload_file(State(state.clone()), visitor.clone(), upload_body(2, None)).await).await.0,
        StatusCode::UNAUTHORIZED
    );
    let id = created["result"]["id"].as_str().unwrap();
    assert_eq!(serve_file(State(state.clone()), AxumPath(id.to_owned()), bob.clone()).await.status(), StatusCode::OK);
    state.deployments.write().await.insert(deployment.hostname.clone(), deployment);
    assert_eq!(serve_file(State(state.clone()), AxumPath(id.to_owned()), bob).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(serve_file(State(state.clone()), AxumPath(id.to_owned()), alice).await.status(), StatusCode::OK);
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn published_policy_protects_existing_file_routes() {
    use tower::ServiceExt;
    let root = std::env::temp_dir().join(format!("konae-file-publish-{}", Uuid::new_v4()));
    let state = AppState::for_test(&root);
    let release = |project: &str, shared: bool| {
        json!({
            "initialModules": {"auth":{"on":true},"files":{"on":true,"fileAccess":if shared { json!("app-users") } else { Value::Null }}},
            "project": {"id": project, "name": project, "slug": project, "manifest": {},
                "files": {"actions.json": json!({"version":1,"actions":{"items.count":{"kind":"query","access":"anonymous","statement":"SELECT 1 AS n LIMIT 1","bindings":[]}}}).to_string(), "schema.sql":""}},
            "visibility":"public", "artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<main>attachments</main>"}}
        })
    };
    assert_eq!(deploy(&state, release("attachments", false).to_string().as_bytes()).await.status(), StatusCode::OK);
    let app = state.deployments.read().await.values().find(|d| d.project_id == "attachments").unwrap().clone();
    let mut visitor = HeaderMap::new();
    visitor.insert(header::HOST, app.hostname.parse().unwrap());
    visitor.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    let (alice, alice_id) = signed_in(&state, &app.id, &visitor, "alice@example.test");
    let (bob, _) = signed_in(&state, &app.id, &visitor, "bob@example.test");
    let mut stored = Vec::new();
    for (name, ty, bytes, visibility) in [
        ("photo.png", "image/png", &b"synthetic png"[..], "public"),
        ("document.pdf", "application/pdf", &b"%PDF-1.4 synthetic"[..], "private"),
    ] {
        let body = json!({"name":name,"type":ty,"dataUrl":encode_base64(bytes),"visibility":visibility});
        let request = Request::builder().body(Body::from(body.to_string())).unwrap();
        let saved = response_json(upload_file(State(state.clone()), alice.clone(), request).await).await;
        assert_eq!(saved["result"]["ownerId"], alice_id);
        stored.push((saved["result"]["id"].as_str().unwrap().to_owned(), ty, bytes));
    }
    let request = |headers: HeaderMap, id: &str| {
        let mut request =
            Request::builder().method("GET").uri(format!("/_konae/files/{id}")).body(Body::empty()).unwrap();
        *request.headers_mut() = headers;
        request
    };
    let read = |headers: HeaderMap, id: &str| crate::stack(state.clone(), Router::new()).oneshot(request(headers, id));
    let public = read(visitor.clone(), &stored[0].0).await.unwrap();
    assert_eq!(public.status(), StatusCode::OK);
    let key = crate::http::api_keys_call(
        &state,
        &app,
        "api_keys_create",
        &json!({"name":"Public attachment reader","files":["public"]}),
    )
    .await
    .unwrap();
    let mut key_headers = visitor.clone();
    key_headers.insert(header::AUTHORIZATION, format!("Bearer {}", key["key"].as_str().unwrap()).parse().unwrap());
    assert_eq!(read(key_headers.clone(), &stored[1].0).await.unwrap().status(), StatusCode::NOT_FOUND);
    let mut cross_site = alice.clone();
    cross_site.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
    assert_eq!(read(cross_site, &stored[1].0).await.unwrap().status(), StatusCode::NOT_FOUND);
    key_headers.insert(header::IF_NONE_MATCH, public.headers()[header::ETAG].clone());
    assert_eq!(read(key_headers.clone(), &stored[0].0).await.unwrap().status(), StatusCode::NOT_MODIFIED);
    let mut updated = app.clone();
    updated.modules.get_mut("files").unwrap()["fileAccess"] = json!("app-users");
    state.deployments.write().await.insert(updated.hostname.clone(), updated);
    assert_eq!(read(key_headers, &stored[0].0).await.unwrap().status(), StatusCode::NOT_FOUND);
    let updated = state.deployments.read().await.values().find(|d| d.project_id == "attachments").unwrap().clone();
    assert_eq!(updated.id, app.id);
    assert_eq!(updated.modules["files"]["on"], true);
    assert_eq!(deploy(&state, release("other", true).to_string().as_bytes()).await.status(), StatusCode::OK);
    let other = state.deployments.read().await.values().find(|d| d.project_id == "other").unwrap().clone();
    let (foreign, _) = signed_in(&state, &other.id, &visitor, "foreign@example.test");
    let listed = response_json(list_files(State(state.clone()), alice.clone()).await).await;
    assert_eq!(listed["result"].as_array().unwrap().len(), 2);
    for (id, ty, bytes) in &stored {
        let row = listed["result"].as_array().unwrap().iter().find(|f| f["id"] == *id).unwrap();
        assert_eq!(row["ownerId"], alice_id);
        assert_eq!(row["visibility"], "app-users");
        for headers in [&alice, &bob] {
            let response = read(headers.clone(), id).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], *ty);
            assert_eq!(&axum::body::to_bytes(response.into_body(), 1024).await.unwrap()[..], *bytes);
        }
        assert_eq!(read(visitor.clone(), id).await.unwrap().status(), StatusCode::NOT_FOUND);
        assert_ne!(read(foreign.clone(), id).await.unwrap().status(), StatusCode::OK);
        assert_eq!(
            status_and_error(update_file(&state, &alice, id, Some("public")).await).await,
            (StatusCode::BAD_REQUEST, json!(FIXED_VISIBILITY))
        );
        assert_eq!(
            status_and_error(delete_file(&state, &bob, id).await).await,
            (StatusCode::FORBIDDEN, json!(NOT_UPLOADER))
        );
        assert_eq!(read(visitor.clone(), id).await.unwrap().status(), StatusCode::NOT_FOUND);
    }
    AuthService::open(crate::layout::identity(&root, &app.id)).unwrap().suspend("bob@example.test").unwrap();
    assert_ne!(read(bob, &stored[0].0).await.unwrap().status(), StatusCode::OK);
    assert_eq!(read(alice, &stored[0].0).await.unwrap().status(), StatusCode::OK);
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[test]
fn a_type_that_can_run_script_is_served_as_bytes() {
    for stored in [
        "text/javascript",
        "TEXT/JavaScript",
        "application/javascript",
        "application/x-javascript",
        "text/ecmascript",
        "text/jscript",
        "text/livescript",
        "text/html",
        "application/xhtml+xml",
        "image/svg+xml",
        "text/xml",
        "application/xml",
        "",
    ] {
        assert_eq!(served_type(stored), "application/octet-stream", "{stored}");
    }
    for stored in
        ["image/png", "image/jpeg", "application/pdf", "text/plain", "text/csv", "application/json", "audio/mpeg"]
    {
        assert_eq!(served_type(stored), stored);
    }
}

#[tokio::test]
async fn file_route_uses_safe_headers_and_keeps_the_stored_type_in_listing() {
    let root = std::env::temp_dir().join(format!("konae-file-headers-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", false).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    for (stored_type, served, disposition) in [
        ("text/javascript", "application/octet-stream", "attachment"),
        ("image/svg+xml", "application/octet-stream", "attachment"),
        ("image/png", "image/png", "inline"),
    ] {
        let payload = json!({ "name": "sample", "visibility": "public", "type": stored_type, "dataUrl": encode_base64(b"sample"), });
        let request = Request::new(Body::from(payload.to_string()));
        let uploaded = response_json(upload_file(State(state.clone()), alice.clone(), request).await).await;
        let id = uploaded["result"]["id"].as_str().unwrap();
        let listed = response_json(list_files(State(state.clone()), visitor.clone()).await).await;
        assert_eq!(listed["result"][0]["id"], id);
        assert_eq!(listed["result"][0]["type"], stored_type);

        let response = serve_file(State(state.clone()), AxumPath(id.to_owned()), visitor.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], served);
        assert_eq!(response.headers()[header::CONTENT_DISPOSITION], disposition);
        assert_eq!(response.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(response.headers()[header::CONTENT_SECURITY_POLICY], "default-src 'none'; sandbox");
        assert_eq!(axum::body::to_bytes(response.into_body(), 6).await.unwrap().as_ref(), b"sample");
    }
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn concurrent_streams_check_quota_again_before_publishing() {
    use axum::body::Bytes;
    use sha2::Digest;

    let root = std::env::temp_dir().join(format!("konae-file-quota-race-{}", Uuid::new_v4()));
    let (mut state, visitor) = login_on(&root, "public", false).await;
    let bytes = b"one file";
    let size = bytes.len() as u64;
    state.files.limits.quota_bytes = size;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let actor = authenticate_deployment(&state, &deployment, &alice).await.unwrap().unwrap();
    let ready = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let checksum = hex::encode(sha2::Sha256::digest(bytes));
    let send = |id| {
        let ready = ready.clone();
        let body = Body::from_stream(futures_util::stream::once(async move {
            ready.wait().await;
            Ok::<_, std::io::Error>(Bytes::from_static(bytes))
        }));
        let upload = Upload { name: Some("example"), content_type: None, visibility: None, folder: None };
        super::upload::upload_body(&state, &deployment, &actor, upload, body, (id, size, &checksum))
    };
    let first_id = Uuid::new_v4().to_string();
    let second_id = Uuid::new_v4().to_string();
    let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(Box::pin(send(&first_id)), Box::pin(send(&second_id)))
    })
    .await
    .unwrap();
    let (accepted, refused) = match (first, second) {
        (Ok(accepted), Err(refused)) | (Err(refused), Ok(accepted)) => (accepted, refused),
        pair => panic!("Expected one accepted file and one quota refusal, got {pair:?}"),
    };
    assert_eq!(
        status_and_error(refused).await,
        (StatusCode::PAYLOAD_TOO_LARGE, json!(state.files.limits.quota_reached()))
    );
    let files = response_json(list_files(State(state), alice).await).await;
    assert_eq!(files["result"], json!([accepted]));
    tokio::fs::remove_dir_all(root).await.unwrap();
}

fn upload_body(size: usize, visibility: Option<&str>) -> Request {
    let mut value =
        json!({"name": "a.bin", "type": "application/octet-stream", "dataUrl": encode_base64(&vec![7u8; size])});
    if let Some(visibility) = visibility {
        value["visibility"] = json!(visibility);
    }
    Request::builder().body(Body::from(value.to_string())).unwrap()
}

async fn upload(state: &AppState, headers: &HeaderMap, size: usize, visibility: Option<&str>) -> String {
    let response =
        response_json(upload_file(State(state.clone()), headers.clone(), upload_body(size, visibility)).await).await;
    response["result"]["id"].as_str().unwrap().to_owned()
}

async fn status_and_error(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    (status, response_json(response).await["error"].clone())
}

on_both_stores!(the_uploader_publishes_a_private_file_and_takes_it_back);
async fn the_uploader_publishes_a_private_file_and_takes_it_back(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-update-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", s3).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, alice_id) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let (bob, _) = signed_in(&state, &deployment.id, &visitor, "bob@example.test");
    let draft = upload(&state, &alice, 2, None).await;
    assert_eq!(
        serve_file(State(state.clone()), AxumPath(draft.clone()), visitor.clone()).await.status(),
        StatusCode::NOT_FOUND
    );

    let published = response_json(update_file(&state, &alice, &draft, Some("public")).await).await;
    assert_eq!(published["result"]["visibility"], "public");
    assert_eq!(published["result"]["ownerId"], alice_id);
    assert_eq!(
        serve_file(State(state.clone()), AxumPath(draft.clone()), visitor.clone()).await.status(),
        StatusCode::OK
    );
    assert_eq!(serve_file(State(state.clone()), AxumPath(draft.clone()), bob.clone()).await.status(), StatusCode::OK);

    assert_eq!(
        status_and_error(update_file(&state, &bob, &draft, Some("private")).await).await,
        (StatusCode::FORBIDDEN, json!(NOT_UPLOADER))
    );
    assert_eq!(
        status_and_error(delete_file(&state, &bob, &draft).await).await,
        (StatusCode::FORBIDDEN, json!(NOT_UPLOADER))
    );

    let hidden = response_json(update_file(&state, &alice, &draft, Some("private")).await).await;
    assert_eq!(hidden["result"]["visibility"], "private");
    assert_eq!(
        serve_file(State(state.clone()), AxumPath(draft.clone()), visitor.clone()).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status_and_error(update_file(&state, &bob, &draft, Some("public")).await).await,
        (StatusCode::NOT_FOUND, json!("File not found."))
    );
    assert_eq!(
        status_and_error(delete_file(&state, &bob, &draft).await).await,
        (StatusCode::NOT_FOUND, json!("File not found."))
    );

    for value in [None, Some("organizers"), Some("Public")] {
        assert_eq!(
            status_and_error(update_file(&state, &alice, &draft, value).await).await,
            (StatusCode::BAD_REQUEST, json!(BAD_VISIBILITY))
        );
    }
    assert_eq!(
        status_and_error(update_file(&state, &visitor, &draft, Some("public")).await).await,
        (StatusCode::UNAUTHORIZED, json!("authentication-required"))
    );
    assert_eq!(
        status_and_error(delete_file(&state, &visitor, &draft).await).await,
        (StatusCode::UNAUTHORIZED, json!("authentication-required"))
    );
    for missing in [Uuid::new_v4().to_string(), "../index.json".to_owned()] {
        assert_eq!(
            status_and_error(update_file(&state, &alice, &missing, Some("public")).await).await,
            (StatusCode::NOT_FOUND, json!("File not found."))
        );
    }
    let _ = tokio::fs::remove_dir_all(root).await;
}

on_both_stores!(a_deployment_holds_a_bounded_number_of_files_with_bounded_names);
async fn a_deployment_holds_a_bounded_number_of_files_with_bounded_names(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-count-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", s3).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let named = json!({"name": format!("{}a{}", "\u{1}".repeat(500), "\u{7f}"), "type": "text/plain", "dataUrl": encode_base64(b"x")});
    let stored = response_json(
        upload_file(
            State(state.clone()),
            alice.clone(),
            Request::builder().body(Body::from(named.to_string())).unwrap(),
        )
        .await,
    )
    .await;
    assert_eq!(stored["result"]["name"], "a");
    let directory = crate::layout::files(&root, &deployment.id);
    let full: Vec<Value> = (0..MAX_FILES).map(|index| json!({"id": format!("{index:036}"), "name": "f", "type": "text/plain", "size": 1, "visibility": "private", "ownerId": "x"})).collect();
    std::fs::write(directory.join("index.json"), serde_json::to_vec(&full).unwrap()).unwrap();
    let refused = upload_file(State(state.clone()), alice.clone(), upload_body(1, None)).await;
    assert_eq!(status_and_error(refused).await, (StatusCode::PAYLOAD_TOO_LARGE, json!(TOO_MANY_FILES)));
    let mut expanded = state.clone();
    expanded.files.limits.max_count = MAX_FILES + 1;
    let stored = upload_file(State(expanded.clone()), alice.clone(), upload_body(1, None)).await;
    assert!(stored.status().is_success());
    let refused = upload_file(State(expanded), alice, upload_body(1, None)).await;
    assert_eq!(refused.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let _ = tokio::fs::remove_dir_all(root).await;
}

on_both_stores!(a_deleted_file_frees_its_quota_and_reads_as_missing);
async fn a_deleted_file_frees_its_quota_and_reads_as_missing(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-delete-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", s3).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let directory = crate::layout::files(&root, &deployment.id);
    let mut ids = Vec::new();
    for _ in 0..10 {
        ids.push(upload(&state, &alice, 2 * 1024 * 1024, Some("public")).await);
    }
    let full = upload_file(State(state.clone()), alice.clone(), upload_body(1, None)).await;
    assert_eq!(
        status_and_error(full).await,
        (StatusCode::PAYLOAD_TOO_LARGE, json!(state.files.limits.quota_reached()))
    );

    let gone = ids.pop().unwrap();
    let deleted = response_json(delete_file(&state, &alice, &gone).await).await;
    assert_eq!(deleted["result"], json!({"id": gone, "deleted": true}));
    assert!(!directory.join(format!("{gone}.blob")).exists() || s3);
    assert!(!state.files.store.list(&deployment.id).await.unwrap().contains(&gone));
    assert_eq!(
        serve_file(State(state.clone()), AxumPath(gone.clone()), alice.clone()).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        serve_file(State(state.clone()), AxumPath(gone.clone()), visitor.clone()).await.status(),
        StatusCode::NOT_FOUND
    );
    let listed = response_json(list_files(State(state.clone()), alice.clone()).await).await;
    assert!(listed["result"].as_array().unwrap().iter().all(|file| file["id"] != gone.as_str()));
    assert_eq!(
        status_and_error(delete_file(&state, &alice, &gone).await).await,
        (StatusCode::NOT_FOUND, json!("File not found."))
    );

    let again = upload_file(State(state.clone()), alice.clone(), upload_body(2 * 1024 * 1024, None)).await;
    assert_eq!(again.status(), StatusCode::OK);
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn a_file_the_store_cannot_read_is_not_reported_as_missing() {
    let root = crate::tests::TempRoot::new("konae-file-unreadable");
    let (state, visitor) = login_on(&root, "public", false).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let id = upload(&state, &alice, 2, Some("public")).await;
    let folder = crate::layout::files(&root, &deployment.id);
    let set_aside = root.join("files-set-aside");
    let read = || serve_file(State(state.clone()), AxumPath(id.clone()), visitor.clone());

    std::fs::rename(&folder, &set_aside).unwrap();
    std::fs::write(&folder, b"not a folder").unwrap();
    assert_eq!(read().await.status(), StatusCode::SERVICE_UNAVAILABLE);
    std::fs::remove_file(&folder).unwrap();
    std::fs::rename(&set_aside, &folder).unwrap();
    assert_eq!(read().await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_failed_blob_delete_does_not_restore_the_index_entry() {
    let root = std::env::temp_dir().join(format!("konae-file-delete-failure-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", false).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let id = upload(&state, &alice, 2, Some("public")).await;
    let before = serve_file(State(state.clone()), AxumPath(id.clone()), visitor.clone()).await;
    assert_eq!(before.status(), StatusCode::OK);
    let mut cached = visitor;
    cached.insert(header::IF_NONE_MATCH, before.headers()[header::ETAG].clone());

    let blob = crate::layout::files(&root, &deployment.id).join(format!("{id}.blob"));
    let saved = blob.with_extension("saved");
    tokio::fs::rename(&blob, &saved).await.unwrap();
    tokio::fs::create_dir(&blob).await.unwrap();
    assert_eq!(delete_file(&state, &alice, &id).await.status(), StatusCode::OK);
    tokio::fs::remove_dir(&blob).await.unwrap();
    tokio::fs::rename(&saved, &blob).await.unwrap();
    assert_eq!(serve_file(State(state), AxumPath(id), cached).await.status(), StatusCode::NOT_FOUND);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

on_both_stores!(raised_limits_admit_a_file_the_defaults_refuse);
async fn raised_limits_admit_a_file_the_defaults_refuse(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-limits-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", s3).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let three_mib = 3 * 1024 * 1024;
    let refused = upload_file(State(state.clone()), alice.clone(), upload_body(three_mib, None)).await;
    assert_eq!(refused.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let mut raised = state.clone();
    raised.files =
        raised.files.clone().with_limits(file_store::FileLimits::parse(Some("7340032"), Some("4194304")).unwrap());
    let id = upload(&raised, &alice, three_mib, Some("public")).await;
    let read = serve_file(State(raised.clone()), AxumPath(id.clone()), visitor.clone()).await;
    assert_eq!(read.status(), StatusCode::OK);
    assert_eq!(axum::body::to_bytes(read.into_body(), usize::MAX).await.unwrap().len(), three_mib);

    let too_big = upload_file(State(raised.clone()), alice.clone(), upload_body(4 * 1024 * 1024 + 1, None)).await;
    assert_eq!(
        status_and_error(too_big).await,
        (StatusCode::PAYLOAD_TOO_LARGE, json!("Files must be between 1 byte and 4 MiB."))
    );
    let second = upload(&raised, &alice, three_mib, None).await;
    assert!(!second.is_empty());
    let full = upload_file(State(raised.clone()), alice.clone(), upload_body(1024 * 1024 + 1, None)).await;
    assert_eq!(
        status_and_error(full).await,
        (StatusCode::PAYLOAD_TOO_LARGE, json!("This deployment has reached its 7 MiB file quota."))
    );
    let _ = tokio::fs::remove_dir_all(root).await;
}

on_both_stores!(the_file_path_serves_one_byte_range);
async fn the_file_path_serves_one_byte_range(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-range-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", s3).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let id = upload(&state, &alice, 1000, Some("public")).await;
    let ranged = |range: &'static str| {
        let mut headers = visitor.clone();
        headers.insert(header::RANGE, HeaderValue::from_static(range));
        serve_file(State(state.clone()), AxumPath(id.clone()), headers)
    };
    let part = ranged("bytes=10-19").await;
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.headers()[header::CONTENT_RANGE], "bytes 10-19/1000");
    assert_eq!(axum::body::to_bytes(part.into_body(), usize::MAX).await.unwrap().len(), 10);
    let tail = ranged("bytes=-100").await;
    assert_eq!(tail.headers()[header::CONTENT_RANGE], "bytes 900-999/1000");
    assert_eq!(ranged("bytes=1000-").await.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let whole = ranged("items=0-1").await;
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(whole.headers()[header::CONTENT_LENGTH], "1000");
    let _ = tokio::fs::remove_dir_all(root).await;
}

on_both_stores!(a_browser_that_holds_a_file_revalidates_it_without_the_store);
/// A file answers with its tag and `no-cache`; the same tag gets 304 and
/// no bytes, and only while the caller may still read the file.
async fn a_browser_that_holds_a_file_revalidates_it_without_the_store(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-etag-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", s3).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let id = upload(&state, &alice, 1000, Some("public")).await;
    let read = |headers: HeaderMap| serve_file(State(state.clone()), AxumPath(id.clone()), headers);
    let first = read(visitor.clone()).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()[header::CACHE_CONTROL], "private, no-cache");
    let etag = first.headers()[header::ETAG].clone();
    assert_eq!(etag, format!("\"{id}-1000\""));
    let asking = |tag: &str| {
        let mut headers = visitor.clone();
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(tag).unwrap());
        headers
    };
    let tag = etag.to_str().unwrap().to_owned();
    let kept = read(asking(&tag)).await;
    assert_eq!(kept.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(kept.headers()[header::ETAG], etag);
    assert!(axum::body::to_bytes(kept.into_body(), usize::MAX).await.unwrap().is_empty());
    assert_eq!(read(asking(&format!("\"other\", W/{tag}"))).await.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(read(asking("\"other\"")).await.status(), StatusCode::OK);
    // The bytes are gone from the store, yet the tag still answers: the
    // index alone decides, and the store is never asked.
    state.files.store.delete(&deployment.id, &id).await.unwrap();
    assert_eq!(read(asking(&tag)).await.status(), StatusCode::NOT_MODIFIED);
    // A file the caller may no longer read answers 404 whatever the tag.
    update_file(&state, &alice, &id, Some("private")).await;
    assert_eq!(read(asking(&tag)).await.status(), StatusCode::NOT_FOUND);
    let _ = tokio::fs::remove_dir_all(root).await;
}

on_both_stores!(a_file_without_an_uploader_cannot_be_changed_from_the_app);
async fn a_file_without_an_uploader_cannot_be_changed_from_the_app(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-legacy-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", s3).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let directory = crate::layout::files(&root, &deployment.id);
    tokio::fs::create_dir_all(&directory).await.unwrap();
    let private_legacy = Uuid::new_v4().to_string();
    let public_legacy = Uuid::new_v4().to_string();
    let index = json!([
        {"id": private_legacy, "name": "old.txt", "type": "text/plain", "size": 2, "createdAt": 1},
        {"id": public_legacy, "name": "old.png", "type": "image/png", "size": 2, "visibility": "public", "createdAt": 1}
    ]);
    tokio::fs::write(directory.join("index.json"), index.to_string()).await.unwrap();
    assert_eq!(
        status_and_error(delete_file(&state, &alice, &private_legacy).await).await,
        (StatusCode::NOT_FOUND, json!("File not found."))
    );
    assert_eq!(
        status_and_error(update_file(&state, &alice, &public_legacy, Some("private")).await).await,
        (StatusCode::FORBIDDEN, json!(NOT_UPLOADER))
    );
    let _ = tokio::fs::remove_dir_all(root).await;
}

on_both_stores!(the_owner_lists_every_upload_with_its_uploader_and_readers);
async fn the_owner_lists_every_upload_with_its_uploader_and_readers(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-owner-{}", Uuid::new_v4()));
    let (state, visitor) = login_on(&root, "public", s3).await;
    let mut deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let public_file = upload(&state, &alice, 2, Some("public")).await;
    let private_file = upload(&state, &alice, 3, None).await;
    let page = owner_files(&state, &deployment, 1, None, true).await.unwrap();
    let rest = owner_files(&state, &deployment, 1, page["nextCursor"].as_str(), true).await.unwrap();
    assert_eq!(
        (page["total"].clone(), page["totalBytes"].clone(), rest["nextCursor"].clone()),
        (json!(2), json!(5), Value::Null)
    );
    let listed = [&page["files"][0], &rest["files"][0]];
    for (id, visibility) in [(&public_file, "public"), (&private_file, "private")] {
        let file = listed.iter().find(|file| file["id"] == json!(id)).unwrap();
        assert_eq!(
            (file["visibility"].clone(), file["uploadedByEmail"].clone()),
            (json!(visibility), json!("alice@example.test"))
        );
        assert!(file.get("sha256").is_none() && file.get("url").is_none());
    }
    let hidden = owner_files(&state, &deployment, 50, None, false).await.unwrap();
    assert!(
        hidden["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| file["uploadedByEmail"].is_null() && file["uploadedBy"].is_string())
    );
    deployment.modules.insert("files".into(), json!({"on": true, "fileAccess": "app-users"}));
    let shared = owner_files(&state, &deployment, 50, None, false).await.unwrap();
    assert!(shared["files"].as_array().unwrap().iter().all(|file| file["visibility"] == "app-users"));
    assert!(owner_files(&state, &deployment, 50, Some("wrong"), false).await.is_err());
    let _ = tokio::fs::remove_dir_all(root).await;
}

on_both_stores!(a_visitor_is_asked_to_sign_in_on_a_private_app_and_told_not_found_on_a_public_one);
/// A visitor of a private Deployment is asked to sign in before any file is
/// looked up; on a public Deployment a file the visitor may not read
/// answers as a missing one. The same public file shows both.
async fn a_visitor_is_asked_to_sign_in_on_a_private_app_and_told_not_found_on_a_public_one(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-file-visitor-{}", Uuid::new_v4()));
    for (visibility, public_status) in [("private", StatusCode::UNAUTHORIZED), ("public", StatusCode::OK)] {
        let (state, visitor) = login_on(&root.join(visibility), visibility, s3).await;
        let deployment = state.deployments.read().await.values().next().cloned().unwrap();
        let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
        let public_file = upload(&state, &alice, 2, Some("public")).await;
        let private_file = upload(&state, &alice, 2, None).await;
        let read = |id: String| serve_file(State(state.clone()), AxumPath(id), visitor.clone());
        assert_eq!(read(public_file).await.status(), public_status, "{visibility}");
        let (status, message) = status_and_error(read(private_file).await).await;
        if visibility == "private" {
            assert_eq!((status, message), (StatusCode::UNAUTHORIZED, json!("authentication-required")));
        } else {
            assert_eq!((status, message), (StatusCode::NOT_FOUND, json!("File not found.")));
        }
    }
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn ftps_journal_recovers_pending_and_keeps_consumption_after_delete() {
    Box::pin(ftps_journal_recovery(false)).await;
    Box::pin(ftps_journal_recovery(true)).await;
}

async fn ftps_journal_recovery(s3: bool) {
    let root = std::env::temp_dir().join(format!("konae-ftps-journal-{}", Uuid::new_v4()));
    let (mut state, visitor) = login_on(&root, "public", s3).await;
    let deployment = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, _) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
    let (bob, _) = signed_in(&state, &deployment.id, &visitor, "bob@example.test");
    let owner_id = crate::authenticate_deployment(&state, &deployment, &alice).await.unwrap().unwrap().user_id;
    assert_eq!(response_json(list_files(State(state.clone()), visitor.clone()).await).await["result"], json!([]));
    assert!(!crate::layout::database(&root, &deployment.id).exists());
    let upload_id = Uuid::new_v4().to_string();
    let staged = root.join("stage.bin");
    tokio::fs::create_dir_all(&root).await.unwrap();
    tokio::fs::write(&staged, b"journal bytes").await.unwrap();
    let (first, second) = tokio::join!(
        accept_ftps_staged(&state, &deployment, &upload_id, &owner_id, "photos/a.bin", &staged, async { Ok(()) }),
        accept_ftps_staged(&state, &deployment, &upload_id, &owner_id, "photos/a.bin", &staged, async { Ok(()) }),
    );
    let file_id = first.unwrap();
    assert_eq!(second.unwrap(), file_id);
    let database = crate::layout::database(&root, &deployment.id);
    let db = Connection::open(&database).unwrap();
    db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0)).unwrap();
    drop(db);
    let _ = list_files(State(state.clone()), visitor.clone()).await;
    let db = Connection::open(&database).unwrap();
    assert_eq!(
        db.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0)).unwrap().to_ascii_lowercase(),
        "wal"
    );

    let before_rejections = state.files.store.list(&deployment.id).await.unwrap().len();
    assert!(
        accept_ftps_staged(
            &state,
            &deployment,
            &Uuid::new_v4().to_string(),
            &owner_id,
            "photos/rejected.bin",
            &staged,
            async { anyhow::bail!("suspended") }
        )
        .await
        .is_err()
    );
    assert_eq!(state.files.store.list(&deployment.id).await.unwrap().len(), before_rejections);
    let original_limits = state.files.limits;
    state.files.limits.quota_bytes = 0;
    assert!(
        accept_ftps_staged(
            &state,
            &deployment,
            &Uuid::new_v4().to_string(),
            &owner_id,
            "photos/full.bin",
            &staged,
            async { Ok(()) }
        )
        .await
        .is_err()
    );
    state.files.limits = original_limits;
    assert_eq!(state.files.store.list(&deployment.id).await.unwrap().len(), before_rejections);

    let db = Connection::open(crate::layout::database(&root, &deployment.id)).unwrap();
    db.execute("UPDATE __konae_ftps_uploads SET state='pending' WHERE upload_id=?1", [&upload_id]).unwrap();
    let files_dir = crate::layout::files(&root, &deployment.id);
    let mut index: Vec<Value> =
        serde_json::from_slice(&tokio::fs::read(files_dir.join("index.json")).await.unwrap()).unwrap();
    index.retain(|file| file["id"] != file_id);
    tokio::fs::write(files_dir.join("index.json"), serde_json::to_vec(&index).unwrap()).await.unwrap();
    assert_eq!(
        ftps_upload_file_id(&root, &deployment.id, &owner_id, &upload_id).unwrap().as_deref(),
        Some(file_id.as_str())
    );
    let index = crate::modules::blob_references_in_files_dir(&files_dir).unwrap();
    assert!(index.iter().all(|reference| reference.id != file_id));
    let inventory = crate::modules::blob_references(&root, &deployment.id).unwrap();
    assert!(
        inventory.iter().any(|reference| reference.id == file_id && reference.size == b"journal bytes".len() as u64)
    );
    {
        let _guard = database_lock(&state, &deployment.id).await;
        reconcile_ftps_uploads(&state, &deployment).await.unwrap();
    }
    let recovered = find_file_metadata(&state, &deployment.id, &file_id).await.unwrap().unwrap();
    assert_eq!(recovered["ownerOnly"], true);
    let mut shared = deployment.clone();
    shared.modules.get_mut("files").unwrap()["fileAccess"] = json!("app-users");
    assert!(file_readable(&shared, &recovered, Some(&owner_id)));
    assert!(!file_readable(&shared, &recovered, Some("another-user")));
    assert_eq!(serve_file(State(state.clone()), AxumPath(file_id.clone()), bob).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(delete_file(&state, &alice, &file_id).await.status(), StatusCode::OK);
    assert_eq!(
        ftps_upload_file_id(&root, &deployment.id, &owner_id, &upload_id).unwrap().as_deref(),
        Some(file_id.as_str())
    );
    assert_eq!(
        accept_ftps_staged(&state, &deployment, &upload_id, &owner_id, "photos/a.bin", &staged, async {
            anyhow::bail!("receipt already consumed")
        })
        .await
        .unwrap(),
        file_id
    );
    {
        let _guard = database_lock(&state, &deployment.id).await;
        reconcile_ftps_uploads(&state, &deployment).await.unwrap();
    }
    assert!(find_file_metadata(&state, &deployment.id, &file_id).await.unwrap().is_none());
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn assigning_folders_preserves_file_identity_and_access() {
    let root = std::env::temp_dir().join(format!("konae-place-{}", Uuid::new_v4()));
    let (state, _) = login_on(&root, "private", false).await;
    let deployment = state.deployments.read().await.values().next().unwrap().clone();
    let id = Uuid::new_v4().to_string();
    let directory = crate::layout::files(&root, &deployment.id);
    std::fs::create_dir_all(&directory).unwrap();
    let before =
        json!({"id": id, "name":"report.pdf","ownerOnly":true,"ownerId":"author","size":9,"visibility":"private"});
    std::fs::write(directory.join("index.json"), json!([before.clone()]).to_string()).unwrap();
    let paths = [(id, "patient/42/log/7/report.pdf".to_string())].into_iter().collect();
    assert_eq!(apply_placement_folders(&state, &deployment.id, &paths).await.unwrap(), 1);
    assert_eq!(apply_placement_folders(&state, &deployment.id, &paths).await.unwrap(), 0);
    let mut after = index::read_file_index(&directory).await.unwrap().remove(0);
    assert_eq!(after.as_object_mut().unwrap().remove("folder").unwrap(), "patient/42/log/7");
    assert_eq!(after, before);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn file_lists_keep_index_order_and_hide_internal_fields_per_reader() -> anyhow::Result<()> {
    let root = crate::tests::TempRoot::new("konae-file-views");
    let (state, visitor) = login_test_state(&root, "public").await;
    let app = state.deployments.read().await.values().next().cloned().unwrap();
    let (alice, owner) = signed_in(&state, &app.id, &visitor, "alice@example.test");
    let directory = crate::layout::files(&root, &app.id);
    tokio::fs::create_dir_all(&directory).await?;
    let rows = json!([
        {"id":"z","folder":"docs","visibility":"public","ownerId":owner,
         "url":"internal","sha256":"hash","ftpsUploadId":"upload",
         "functionSaveKey":"key","functionSaveFingerprint":"fingerprint"},
        {"id":"y","folder":"docs","visibility":"private","ownerId":owner,"ownerOnly":true},
        {"id":"x","folder":"other","visibility":"public"},
        {"id":"b","folder":"docs","fileDestination":{"id":"inbox"},"visibility":"public"},
        {"id":"a","folder":"docs","visibility":"public","ownerId":"another"}
    ]);
    tokio::fs::write(directory.join("index.json"), rows.to_string()).await?;

    let listed = response_json(list_files_in(&state, &visitor, Some("docs")).await).await;
    assert_eq!(
        listed,
        json!({"result":[
            {"id":"z","folder":"docs","visibility":"public"},
            {"id":"a","folder":"docs","visibility":"public"}
        ]})
    );
    let mine = response_json(list_files_in(&state, &alice, Some("docs")).await).await;
    assert_eq!(
        mine,
        json!({"result":[
            {"id":"z","folder":"docs","visibility":"public","ownerId":owner},
            {"id":"y","folder":"docs","visibility":"private","ownerId":owner,"ownerOnly":true},
            {"id":"a","folder":"docs","visibility":"public"}
        ]})
    );
    let empty = response_json(list_files_in(&state, &visitor, Some("empty")).await).await;
    assert_eq!(empty, json!({"result":[]}));
    Ok(())
}

#[tokio::test]
#[ignore = "manual benchmark, run with --release and --nocapture"]
async fn bench_round6_fileviews() -> anyhow::Result<()> {
    let root = crate::tests::TempRoot::new("konae-bench-file-views");
    let (state, visitor) = login_test_state(&root, "public").await;
    let app = state.deployments.read().await.values().next().cloned().unwrap();
    let directory = crate::layout::files(&root, &app.id);
    tokio::fs::create_dir_all(&directory).await?;
    for (case, count, folder, visibility, expected) in [
        ("small", 1, None, "public", 1),
        ("public", 1000, None, "public", 1000),
        ("folder", 1000, Some("docs"), "public", 250),
        ("hidden", 1000, None, "private", 0),
    ] {
        let rows = (0..count)
            .map(|i| {
                json!({
                    "id":format!("00000000-0000-4000-8000-{i:012x}"),
                    "name":format!("report-{i}.txt"),"type":"text/plain","size":i+1,"createdAt":i,
                    "folder":if i % 4 == 0 { "docs" } else { "archive" },
                    "visibility":visibility,"ownerId":"alice","sha256":"a".repeat(64)
                })
            })
            .collect::<Vec<_>>();
        tokio::fs::write(directory.join("index.json"), serde_json::to_vec_pretty(&rows)?).await?;
        let mut samples = Vec::with_capacity(31);
        for run in 0..36 {
            let start = std::time::Instant::now();
            let response = list_files_in(&state, &visitor, folder).await;
            let elapsed = start.elapsed().as_nanos();
            if run >= 5 {
                samples.push(elapsed);
            }
            assert_eq!(response.status(), StatusCode::OK);
            let page = response_json(response).await;
            let files = page["result"].as_array().unwrap();
            assert_eq!(files.len(), expected);
            for (i, file) in files.iter().enumerate() {
                let position = if folder.is_some() { i * 4 } else { i };
                assert_eq!(file["id"], rows[position]["id"]);
                assert!(file.get("ownerId").is_none() && file.get("sha256").is_none());
            }
        }
        samples.sort_unstable();
        eprintln!("fileviews case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
    }
    Ok(())
}
