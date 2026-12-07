use std::{path::PathBuf, sync::Arc};

use axum::{
    Router,
    body::{Bytes, to_bytes},
};
use rusqlite::Connection;
use serde_json::Value;
use tokio::sync::oneshot;
use tower::ServiceExt;

use super::*;
use crate::Deployment;

const TOKEN: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const OTHER: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const THIRD: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
const MAIL: &[u8] = include_bytes!("../mixed.eml");

struct TestApp {
    state: AppState,
    deployment: Deployment,
    root: PathBuf,
}

impl TestApp {
    async fn new(rate: u32) -> Self {
        let root =
            std::env::temp_dir().join(format!("konae-email-webhook-{}", uuid::Uuid::new_v4()));
        let (mut state, _) = crate::tests::login_test_state(&root, "private").await;
        let mut deployment = state
            .deployments
            .read()
            .await
            .values()
            .next()
            .unwrap()
            .clone();
        deployment
            .modules
            .insert("file-intake".into(), json!({"on": true}));
        deployment.manifest["fileIntake"] = json!({
            "version": 1,
            "sources": [
                {"id": "inbox", "version": 1}, {"id": "second", "version": 1},
                {"id": "third", "version": 1}
            ],
            "consumers": [{"id": "record", "source": "inbox", "action": "mail.record", "input": {}}]
        });
        deployment.actions = json!({
            "version": 1,
            "actions": {"mail.record": {
                "kind": "mutation", "access": "anonymous",
                "statement": "INSERT INTO received(version_id) VALUES(?1)",
                "bindings": [{"source": "input", "key": "versionId", "type": "string"}]
            }}
        })
        .to_string();
        state
            .deployments
            .write()
            .await
            .insert(deployment.hostname.clone(), deployment.clone());
        let database = Connection::open(crate::layout::database(&root, &deployment.id)).unwrap();
        database
            .execute_batch("CREATE TABLE received(version_id TEXT NOT NULL);")
            .unwrap();

        let webhooks = [
            ("first", "inbox", TOKEN),
            ("second", "second", OTHER),
            ("third", "third", THIRD),
        ]
        .map(|(id, source, credential)| {
            json!({
                "id": id, "appId": deployment.id, "sourceId": source, "token": credential,
                "maxMessageBytes": 4096, "messagesPerMinute": rate,
            })
        });
        let config = root.join("email-intake.json");
        std::fs::write(
            &config,
            json!({"version": 1, "webhooks": webhooks}).to_string(),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(config, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        crate::file_intake::start_email(&mut state).await.unwrap();
        Self {
            state,
            deployment,
            root,
        }
    }

    fn database(&self) -> Connection {
        Connection::open(crate::layout::database(&self.root, &self.deployment.id)).unwrap()
    }

    async fn post(&self, request: Request) -> Response {
        crate::server::stack(self.state.clone(), Router::new())
            .oneshot(request)
            .await
            .unwrap()
    }
}

impl Drop for TestApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn message(id: &str, token: &str) -> axum::http::request::Builder {
    Request::post(format!("/_konae/email/inbound/{id}"))
        .header(header::HOST, "localhost")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "message/rfc822")
}

fn must_not_read() -> Body {
    Body::from_stream(futures_util::stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<Bytes, std::io::Error>>> {
            panic!("request body was polled before admission");
        },
    ))
}

async fn json_body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 16 * 1024).await.unwrap()).unwrap()
}

#[tokio::test]
async fn authenticated_webhook_handles_a_partial_commit_and_exact_replay() {
    let app = TestApp::new(6).await;
    let database = app.database();
    crate::file_intake::accept::ensure_schema(&database).unwrap();
    database
        .execute_batch(
            "CREATE TRIGGER reject_second BEFORE INSERT ON __konae_intake_versions
         WHEN NEW.path LIKE '%/2-%' BEGIN SELECT RAISE(ABORT, 'fixture interruption'); END;",
        )
        .unwrap();

    let send = || app.post(message("first", TOKEN).body(Body::from(MAIL)).unwrap());
    assert_eq!(send().await.status(), StatusCode::SERVICE_UNAVAILABLE);
    let first: String = database
        .query_row("SELECT id FROM __konae_intake_versions", [], |row| {
            row.get(0)
        })
        .unwrap();
    database
        .execute_batch("DROP TRIGGER reject_second;")
        .unwrap();

    let response = send().await;
    assert_eq!(response.status(), StatusCode::OK);
    let result = json_body(response).await;
    let parts = result["attachments"].as_array().unwrap();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0], json!({"versionId": first, "created": false}));
    assert!(parts[1..].iter().all(|part| part["created"] == true));

    let repeat = json_body(send().await).await;
    for (part, original) in repeat["attachments"].as_array().unwrap().iter().zip(parts) {
        assert_eq!(
            part,
            &json!({"versionId": original["versionId"], "created": false})
        );
    }

    for _ in 0..3 {
        assert!(
            crate::file_intake::worker::run_one(&app.state, &app.deployment.id)
                .await
                .unwrap()
        );
    }
    assert!(
        !crate::file_intake::worker::run_one(&app.state, &app.deployment.id)
            .await
            .unwrap()
    );
    let stored: i64 = database
        .query_row(
            "SELECT count(DISTINCT version_id) FROM received",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, 3);
    let blobs = crate::modules::blob_references(&app.root, &app.deployment.id).unwrap();
    assert_eq!(blobs.len(), 3);
}

#[tokio::test]
async fn authorization_sizes_and_rate_are_enforced_before_mime_processing() {
    let app = TestApp::new(3).await;
    for (id, token) in [("first", OTHER), ("unknown", TOKEN)] {
        let result = app
            .post(message(id, token).body(must_not_read()).unwrap())
            .await;
        assert_eq!(result.status(), StatusCode::UNAUTHORIZED);
    }
    let result = app
        .post(
            message("first", TOKEN)
                .header(header::CONTENT_LENGTH, "4097")
                .body(must_not_read())
                .unwrap(),
        )
        .await;
    assert_eq!(result.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body = Body::from_stream(futures_util::stream::iter([
        Ok::<_, std::io::Error>(vec![b'a'; 2048]),
        Ok(vec![b'b'; 2049]),
    ]));
    assert_eq!(
        app.post(message("first", TOKEN).body(body).unwrap())
            .await
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let too_many = format!(
        "Content-Type: multipart/mixed; boundary=test\r\n\r\n{}--test--\r\n",
        "--test\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=a\r\n\r\nx\r\n".repeat(9)
    );
    for invalid in [
        Body::from(too_many),
        Body::from("Content-Type: multipart/mixed\r\n\r\nno boundary"),
    ] {
        let result = app
            .post(message("first", TOKEN).body(invalid).unwrap())
            .await;
        assert_eq!(result.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    let result = app
        .post(message("first", TOKEN).body(must_not_read()).unwrap())
        .await;
    assert_eq!(result.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(result.headers().contains_key(header::RETRY_AFTER));
    assert_eq!(
        std::fs::read_dir(app.root.join("transfers"))
            .unwrap()
            .count(),
        0
    );
    assert!(
        crate::modules::blob_references(&app.root, &app.deployment.id)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn active_uploads_are_bounded_per_endpoint_and_installation() {
    let app = Arc::new(TestApp::new(6).await);
    let mut active = Vec::new();
    for (id, token) in [("first", TOKEN), ("second", OTHER)] {
        let (admitted, ready) = oneshot::channel();
        let (release, proceed) = oneshot::channel();
        let stream = futures_util::stream::once(async move {
            admitted.send(()).unwrap();
            proceed.await.unwrap();
            Ok::<_, std::io::Error>(Bytes::from_static(b"Subject: plain\r\n\r\nNo attachments."))
        });
        let worker = app.clone();
        let task = tokio::spawn(async move {
            worker
                .post(message(id, token).body(Body::from_stream(stream)).unwrap())
                .await
        });
        tokio::time::timeout(Duration::from_secs(3), ready)
            .await
            .unwrap()
            .unwrap();
        active.push((release, task));
        let duplicate = app
            .post(message(id, token).body(must_not_read()).unwrap())
            .await;
        assert_eq!(duplicate.status(), StatusCode::TOO_MANY_REQUESTS);
    }
    for (id, token) in [("first", TOKEN), ("third", THIRD)] {
        let result = app
            .post(message(id, token).body(must_not_read()).unwrap())
            .await;
        assert_eq!(result.status(), StatusCode::TOO_MANY_REQUESTS);
    }
    for (release, task) in active {
        release.send(()).unwrap();
        let result = task.await.unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        assert_eq!(json_body(result).await, json!({"attachments": []}));
    }
}

#[tokio::test]
#[ignore = "requires a real Functions runner, Typst and the PDF text tools"]
async fn webhook_runs_the_published_function_with_ocr_over_http() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let root = std::env::temp_dir().join(format!("konae-email-function-{}", uuid::Uuid::new_v4()));
    let mut state = AppState::for_test(&root);
    state.functions = Arc::new(crate::functions::runtime::Runtime::configured(
        PathBuf::from(std::env::var_os("KONAE_TEST_FUNCTION_WORKER").unwrap()),
        konae_functions_executor::MemoryPolicy::DevelopmentPolling,
        Duration::from_secs(10),
        Duration::from_secs(1),
    ));
    let handler = r#"
        export async function handle(request, ctx) {
            const event = new URL(request.url).searchParams;
            if (event.get("sourceId") !== "mailbox" || ctx.actor.userId !== null) {
                return new Response(null, {status: 400});
            }
            const bytes = await request.arrayBuffer();
            if (bytes.byteLength !== Number(event.get("size"))) {
                return new Response(null, {status: 400});
            }
            const versionId = event.get("versionId");
            const content = await ctx.ocr.scan(versionId);
            await ctx.actions.call("received.add", { versionId, content });
            return new Response(null, {status: 204});
        }
    "#;
    let payload = crate::file_intake::tests::function_release("email-runner", handler, true);
    let deployment = crate::functions::tests::publish(&state, &payload).await;
    let pdf = state
        .documents
        .execute(
            crate::documents::RenderInput {
                template: "Konae email fixture.".into(),
                resources: Default::default(),
                snapshot: json!({}),
                typst_version: crate::documents::DEFAULT_TYPST_VERSION.into(),
            },
            tokio::time::Instant::now() + crate::documents::RENDER_TIMEOUT,
        )
        .await
        .unwrap();
    let mail = format!(
        "From: fixture@example.invalid\r\nSubject: PDF\r\nMIME-Version: 1.0\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=fixture.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
        STANDARD.encode(tokio::fs::read(pdf.path()).await.unwrap()),
    );
    let mut config: config::Config = serde_json::from_value(json!({
        "version": 1,
        "webhooks": [{"id": "test", "appId": deployment.id, "sourceId": "mailbox", "token": TOKEN}]
    }))
    .unwrap();
    config.validate().unwrap();
    state.email_webhooks = Arc::new(Webhooks::new(config.webhooks));
    tokio::fs::create_dir_all(root.join("transfers"))
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = TestApp {
        state,
        deployment,
        root,
    };
    let server = tokio::spawn(crate::server::serve(
        listener,
        app.state.clone(),
        Router::new(),
    ));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let send = || {
        client
            .post(format!("http://{address}/_konae/email/inbound/test"))
            .bearer_auth(TOKEN)
            .header(header::CONTENT_TYPE, "message/rfc822")
            .body(mail.clone())
            .send()
    };

    let result = send().await.unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    let body: Value = result.json().await.unwrap();
    let version = body["attachments"][0]["versionId"].as_str().unwrap();
    assert_eq!(body["attachments"][0]["created"], true);
    let replay: Value = send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        replay,
        json!({"attachments": [{"versionId": version, "created": false}]})
    );

    assert!(
        crate::file_intake::worker::run_one(&app.state, &app.deployment.id)
            .await
            .unwrap()
    );
    assert!(
        !crate::file_intake::worker::run_one(&app.state, &app.deployment.id)
            .await
            .unwrap()
    );
    let saved: (String, String) = app
        .database()
        .query_row("SELECT version_id,content FROM received", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(saved, (version.to_owned(), "Konae email fixture.".into()));
    server.abort();
    let _ = server.await;
    crate::usage::flush();
}
