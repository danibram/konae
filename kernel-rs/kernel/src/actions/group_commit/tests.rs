use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
};

use aws_sdk_s3::{
    Client,
    config::{
        BehaviorVersion, ConfigBag, Credentials, Intercept, Region, RuntimeComponents,
        interceptors::BeforeTransmitInterceptorContextRef, retry::RetryConfig,
    },
    error::BoxError,
};
use futures_util::FutureExt;
use konae_backup::{
    CopyKey,
    database_log::{Database, Repository},
};
use serde_json::json;
use tokio::{sync::Notify, time::timeout};
use tokio_util::sync::CancellationToken;

use super::*;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("konae-action-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn mutation(statement: &str) -> ActionDefinition {
    serde_json::from_value(json!({
        "kind": "mutation", "access": "anonymous", "statement": statement, "bindings": []
    }))
    .unwrap()
}

fn seed(path: &Path) -> Result<()> {
    crate::initialize_database(path)?;
    Connection::open(path)?.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, actor TEXT)")?;
    Ok(())
}

#[test]
fn separate_transactions_preserve_each_result_and_wal_boundary() -> Result<()> {
    let directory = Directory::new();
    let path = directory.0.join("db.sqlite");
    seed(&path)?;
    let mut batch = BatchConnection::open(&path)?;
    let mut frames = Vec::new();

    let ran = batch.transaction(&mut frames, &mutation("INSERT INTO items (id) VALUES (1)"), vec![])??;
    assert_eq!(ran.answer, json!({"changes": 1, "lastInsertId": 1}));
    let failed = mutation("INSERT OR FAIL INTO items (id) VALUES (2), (1)");
    assert!(batch.transaction(&mut frames, &failed, vec![])?.is_err());
    let noop = mutation("UPDATE items SET id = 4 WHERE id = 5");
    let ran = batch.transaction(&mut frames, &noop, vec![])??;
    assert_eq!(ran.answer, json!({"changes": 0, "lastInsertId": 0}));
    let ran = batch.transaction(&mut frames, &mutation("INSERT INTO items (id) VALUES (3)"), vec![])??;
    assert_eq!(ran.answer, json!({"changes": 1, "lastInsertId": 3}));
    assert_eq!(frames.len(), 2);
    assert!(frames[0] < frames[1]);
    let rows = batch
        .connection
        .prepare("SELECT id FROM items ORDER BY id")?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(rows, vec![1, 3]);
    Ok(())
}

fn deployment() -> Deployment {
    let mut modules = crate::modules::auth_enabled_defaults();
    modules.get_mut("actions").unwrap()["on"] = json!(true);
    serde_json::from_value(json!({
        "id": "app", "projectId": "app", "projectName": "App", "slug": "app",
        "url": "http://app.localhost", "createdAt": 0, "hostname": "app.localhost",
        "manifest": {"visibility": "public"}, "artifactVersion": "initial",
        "actions": json!({"version": 1, "actions": {
            "items.add": {"kind": "mutation", "access": "anonymous",
                          "statement": "INSERT INTO items (id) VALUES (99)", "bindings": []},
            "items.bind": {"kind": "mutation", "access": "authenticated",
                           "statement": "INSERT INTO items VALUES (100, ?)",
                           "bindings": [{"source": "actor", "field": "id"}]}
        }}).to_string(),
        "signupPolicy": crate::SignupPolicy::default(),
        "signInMethods": crate::default_sign_in_methods(),
        "modules": modules
    }))
    .unwrap()
}

async fn admit(state: &AppState) -> BatchAdmission {
    BatchAdmission {
        _operation: Arc::new(state.copies.operations.clone().read_owned().await),
        cancellation: CancellationToken::new(),
    }
}

#[tokio::test]
async fn queue_refuses_overflow_and_drops_cancelled_and_stale_jobs() {
    let directory = Directory::new();
    let state = AppState::for_test(&directory.0);
    let observed = deployment();
    let mut replacement = observed.clone();
    replacement.artifact_version = "replacement".into();
    state.deployments.write().await.insert(replacement.hostname.clone(), replacement);
    let action = mutation("INSERT INTO items (id) VALUES (1)");

    let lock = action_lock(&state, &observed.id, "mutation").await;
    let mut replies = Vec::new();
    for _ in 0..MAX_QUEUED {
        let mut response = Box::pin(submit(&state, &observed, &action, vec![], None, admit(&state).await));
        assert!((&mut response).now_or_never().is_none());
        replies.push(response);
    }
    let busy = submit(&state, &observed, &action, vec![], None, admit(&state).await).await.err().unwrap();
    assert!(matches!(busy, ActionFailure::Busy(_)));

    drop(replies.pop());
    let cancelled = admit(&state).await;
    let cancellation = cancelled.cancellation.clone();
    let mut response = Box::pin(submit(&state, &observed, &action, vec![], None, cancelled));
    assert!((&mut response).now_or_never().is_none());
    cancellation.cancel();
    drop(lock);

    for response in replies {
        assert!(matches!(response.await, Err(ActionFailure::Conflict(_))));
    }
    assert!(matches!(response.await, Err(ActionFailure::Unavailable(_))));
    timeout(Duration::from_secs(2), async {
        while !state.guards.action_commits.lock().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(state.copies.operations.try_write().is_ok());
}

#[tokio::test]
async fn an_account_finds_its_latest_save_until_the_save_settles() {
    let directory = Directory::new();
    let state = AppState::for_test(&directory.0);
    let app = deployment();
    let action = mutation("INSERT INTO items (id) VALUES (1)");
    let commits = &state.guards.action_commits;
    let lock = action_lock(&state, &app.id, "mutation").await;
    let mut saves = Vec::new();
    for account in [Some("ana"), None, Some("ana")] {
        let mut save = Box::pin(submit(&state, &app, &action, vec![], account, admit(&state).await));
        assert!((&mut save).now_or_never().is_none());
        saves.push(save);
    }
    assert!(commits.latest_save(&app.id, Some("bea")).is_none());
    assert!(commits.latest_save("another-app", Some("ana")).is_none());
    assert!(commits.latest_save(&app.id, None).is_some());
    let mut settled = commits.latest_save(&app.id, Some("ana")).unwrap();
    assert!(settled.changed().now_or_never().is_none());

    drop(lock);
    assert!(timeout(Duration::from_secs(2), settled.changed()).await.unwrap().is_err());
    for save in saves {
        assert!(matches!(save.now_or_never(), Some(Err(ActionFailure::Conflict(_)))));
    }
}

#[derive(Debug, Default)]
struct Publication {
    segments: AtomicUsize,
    awaiting_head: AtomicBool,
    pause: Mutex<Option<mpsc::Receiver<bool>>>,
    entered: Notify,
}

#[derive(Debug)]
struct ObservePublication(Arc<Publication>);

impl Intercept for ObservePublication {
    fn name(&self) -> &'static str {
        "grouped action publication test"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        let path = request.uri().split('?').next().unwrap();
        if request.method() != "PUT" {
            return Ok(());
        }
        if path.contains("/segments/") {
            self.0.segments.fetch_add(1, Ordering::Relaxed);
            self.0.awaiting_head.store(true, Ordering::Relaxed);
        } else if path.ends_with("/head")
            && self.0.awaiting_head.swap(false, Ordering::Relaxed)
            && let Some(resume) = self.0.pause.lock().unwrap().take()
        {
            self.0.entered.notify_one();
            if !resume.recv_timeout(Duration::from_secs(10))? {
                return Err(std::io::Error::other("The test refused the head update.").into());
            }
        }
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn protected_actions_reply_after_publication_and_fence_reads_on_failure() -> Result<()> {
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    let directory = Directory::new();
    let mut state = AppState::for_test(&directory.0);
    let deployment = deployment();
    let path = crate::layout::database(&state.data_root, &deployment.id);
    std::fs::create_dir_all(path.parent().unwrap())?;
    let image = state.data_root.join("seed.sqlite");
    seed(&image)?;

    let publication = Arc::new(Publication::default());
    let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
    ensure!(endpoint.starts_with("http://127.0.0.1:"), "The test needs a loopback S3 endpoint.");
    let client = Client::from_conf(
        aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new(
                std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
                None,
                None,
                "grouped-action-test",
            ))
            .endpoint_url(endpoint)
            .force_path_style(true)
            .retry_config(RetryConfig::disabled())
            .interceptor(ObservePublication(publication.clone()))
            .build(),
    );
    let repository = Repository::new(
        client,
        std::env::var("KONAE_TEST_S3_BUCKET")?,
        &uuid::Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("grouped action test key")),
        Duration::from_secs(30),
    )?;
    let database = Database::create(repository.clone(), image, path).await?;
    state.app_recovery.install(&state.data_root, deployment.id.clone(), repository, database.clone())?;
    state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
    state.guards = Arc::new(crate::limits::Guards::new(vec![]).with_statement_wait(Duration::from_millis(25)));

    let stack = crate::server::stack(state.clone(), Router::new());
    let call = |name: &str, session: Option<&str>| {
        let request = Request::post("/_konae/mcp")
            .header("host", &deployment.hostname)
            .header("content-type", "application/json");
        let request = match session {
            Some(token) => request.header("authorization", format!("Bearer {token}")),
            None => request,
        };
        request
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"name": "actions_invoke", "arguments": {"name": name, "input": {}}}
                })
                .to_string(),
            ))
            .unwrap()
    };
    let mut held = Vec::new();
    for _ in 0..crate::limits::STATEMENTS_PER_DEPLOYMENT {
        held.push(state.guards.statement_permit(&deployment.id).await.unwrap());
    }
    let busy = timeout(Duration::from_secs(5), stack.clone().oneshot(call("items.add", None))).await??;
    assert!(busy.headers().contains_key("retry-after"));
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(busy.into_body(), 4096).await?)?;
    assert_eq!(body["result"]["content"][0]["text"], "rate-limited");
    drop(held);

    let session =
        crate::accounts::app_store(&state, &deployment)?.signup("member@example.test", "correct horse battery")?;
    let solo = timeout(Duration::from_secs(5), stack.oneshot(call("items.bind", Some(&session.token)))).await??;
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(solo.into_body(), 4096).await?)?;
    assert_eq!(body["result"]["structuredContent"]["result"]["lastInsertId"], 100, "{body}");
    assert_eq!(publication.segments.load(Ordering::Relaxed), 1);
    let path = crate::layout::database(&state.data_root, &deployment.id);
    let actor: String = tokio::task::spawn_blocking(move || -> Result<_> {
        Ok(crate::app_recovery::open_read_only(&path)?.query_row(
            "SELECT actor FROM items WHERE id = 100",
            [],
            |row| row.get(0),
        )?)
    })
    .await??;
    assert_eq!(actor, session.user.user_id);

    let lock = action_lock(&state, &deployment.id, "mutation").await;
    let first = mutation("INSERT INTO items (id) VALUES (1)");
    let second = mutation("INSERT INTO items (id) VALUES (2)");
    let failed = mutation("INSERT INTO items (id) VALUES (1)");
    let cancelled = mutation("INSERT INTO items (id) VALUES (3)");
    let mut replies = Vec::new();
    for action in [&first, &failed, &second] {
        let mut response = Box::pin(submit(&state, &deployment, action, vec![], None, admit(&state).await));
        assert!((&mut response).now_or_never().is_none());
        replies.push(response);
    }
    let request = admit(&state).await;
    request.cancellation.cancel();
    let mut cancelled = Box::pin(submit(&state, &deployment, &cancelled, vec![], None, request));
    assert!((&mut cancelled).now_or_never().is_none());

    let (resume, wait) = mpsc::channel();
    *publication.pause.lock().unwrap() = Some(wait);
    drop(lock);
    timeout(Duration::from_secs(5), publication.entered.notified()).await?;
    assert!(database.try_local_read().is_none());
    assert!(state.copies.operations.try_write().is_err());
    assert!(timeout(Duration::from_millis(25), action_lock(&state, &deployment.id, "query")).await.is_err());
    for response in &mut replies {
        assert!(response.now_or_never().is_none());
    }
    resume.send(true)?;
    let [first, failed, second]: [_; 3] = replies.try_into().ok().unwrap();
    assert_eq!(first.await.ok().unwrap()?.answer["lastInsertId"], 1);
    assert!(failed.await.ok().unwrap().is_err());
    assert_eq!(second.await.ok().unwrap()?.answer["lastInsertId"], 2);
    assert!(cancelled.await.is_err());
    assert_eq!(publication.segments.load(Ordering::Relaxed), 2);
    assert_eq!(database.sequence().await?, 3);

    let action = mutation("INSERT INTO items (id) VALUES (4)");
    let (resume, wait) = mpsc::channel();
    *publication.pause.lock().unwrap() = Some(wait);
    let mut response = Box::pin(submit(&state, &deployment, &action, vec![], None, admit(&state).await));
    assert!((&mut response).now_or_never().is_none());
    timeout(Duration::from_secs(5), publication.entered.notified()).await?;
    resume.send(false)?;
    assert!(matches!(response.await, Err(ActionFailure::Unavailable(_))));
    assert!(state.app_recovery.ensure_available(&deployment.id).is_err());
    assert!(crate::app_recovery::open_read_only(&crate::layout::database(&state.data_root, &deployment.id)).is_err());
    Ok(())
}
