use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_util::FutureExt;
use serde_json::json;
use tower::ServiceExt;

use crate::accounts::tests::{APP_HOST, Fixture, deployment, fixture, host_headers};
use crate::tests::body_text;

async fn published(actions: usize) -> Fixture {
    let app = fixture(crate::auth::Verification::Local, false);
    {
        let mut live = app.state.deployments.write().await;
        let item = live.get_mut(APP_HOST).unwrap();
        let dist = crate::layout::dist(&app.root, &item.id);
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("app.css"), "body{}").unwrap();
        let mut catalog = json!({"version":1,"actions":{}});
        for i in 0..actions {
            catalog["actions"][format!("posts.list{i}")] = json!({
                "kind":"query", "access":"anonymous", "bindings":[],
                "statement":format!("SELECT title FROM posts WHERE category = {i} LIMIT 20")
            });
        }
        item.actions = catalog.to_string();
        item.released_schema = "CREATE TABLE posts(title TEXT, category INTEGER);".into();
    }
    app
}

async fn during_publication(
    app: &Fixture,
    change: impl FnOnce(&mut crate::Deployment),
) -> axum::response::Response {
    let id = app.app(APP_HOST).await.id;
    let guard = crate::AppLock::Serving.acquire(&app.state, &id, true).await;
    let mut headers = host_headers(APP_HOST);
    headers.insert(header::IF_NONE_MATCH, "\"v1\"".parse().unwrap());
    let mut request = std::pin::pin!(super::serve_key_with_routes(
        app.state.clone(),
        headers,
        "app.css".into(),
        true,
    ));
    assert!(request.as_mut().now_or_never().is_none());
    change(
        app.state
            .deployments
            .write()
            .await
            .get_mut(APP_HOST)
            .unwrap(),
    );
    drop(guard);
    request.await
}

#[tokio::test]
async fn waiting_asset_checks_publication_and_access_before_returning_a_cached_response() {
    let app = published(0).await;
    let updated = during_publication(&app, |item| {
        item.artifact_version = "v2".into();
        let dist = crate::layout::dist(&app.root, &item.id);
        std::fs::write(dist.join("app.css"), "p{}").unwrap();
    })
    .await;
    assert_eq!(updated.status(), StatusCode::OK);
    assert_eq!(updated.headers()[header::ETAG], "\"v2\"");
    assert_eq!(body_text(updated).await, "p{}");

    let app = published(0).await;
    let private =
        during_publication(&app, |item| item.manifest["visibility"] = json!("private")).await;
    assert_eq!(private.status(), StatusCode::OK);
    assert!(body_text(private).await.contains("<h1>Sign in</h1>"));
}

#[tokio::test]
async fn waiting_asset_refuses_a_reassigned_host() {
    let app = published(0).await;
    let missing = during_publication(&app, |item| *item = deployment(APP_HOST)).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert!(
        body_text(missing)
            .await
            .contains("Konae deployment not found.")
    );
}

#[tokio::test]
#[ignore = "manual benchmark of CSS requests through the Kernel HTTP stack"]
async fn bench_round4_hostreads() {
    for actions in [0, 100] {
        let app = published(actions).await;
        let stack = crate::stack(app.state.clone(), axum::Router::new());
        for status in [StatusCode::OK, StatusCode::NOT_MODIFIED] {
            let cached = status == StatusCode::NOT_MODIFIED;
            let mut samples = Vec::new();
            for run in 0..56 {
                let mut request = Request::builder()
                    .uri("/app.css")
                    .header(header::HOST, APP_HOST);
                if cached {
                    request = request.header(header::IF_NONE_MATCH, "\"v1\"");
                }
                let pending = stack.clone().oneshot(request.body(Body::empty()).unwrap());
                let start = std::time::Instant::now();
                let response = pending.await.unwrap();
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(response.status(), status);
                assert_eq!(response.headers()[header::ETAG], "\"v1\"");
                assert_eq!(
                    body_text(response).await,
                    if cached { "" } else { "body{}" }
                );
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!(
                "hostreads case=actions{actions}_{} n=51 p50={} p95={} ns",
                status.as_u16(),
                samples[25],
                samples[48]
            );
        }
    }
}
