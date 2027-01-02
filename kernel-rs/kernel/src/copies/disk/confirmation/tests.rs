use super::*;
use crate::{
    AppState, Deployment,
    functions::{
        runtime::Runtime,
        tests::{publish, release},
    },
    tests::{TempRoot, body_json},
};
use axum::{body::Body, extract::Request, http::StatusCode};
use futures_util::FutureExt;
use konae_functions_executor::Output;
use serde_json::json;
use std::sync::Arc;
use tower::ServiceExt;

#[test]
fn durable_actions_require_full_disk_replication_and_exact_names() {
    let names = "app_knowledge_base_example/notes.save,app_knowledge_base_example/notes.list,shop/order.add";
    let replica = Replica::parse(names, true, "all").unwrap();
    assert!(replica.requires("app_knowledge_base_example", "notes.save"));
    assert!(replica.requires("app_knowledge_base_example", "notes.list"));
    assert!(replica.requires("shop", "order.add"));
    assert!(!replica.requires("knowledge-base", "notes.save"));
    assert!(!replica.requires("app_knowledge_base_example", "notes.saved"));
    assert!(Replica::parse(names, false, "all").is_err());
    for scope in ["assets", "databases"] {
        assert!(Replica::parse(names, true, scope).is_err());
    }
    for invalid in [
        "",
        "*",
        "*/notes.save",
        "/notes.save",
        "a/",
        "a/save",
        "a/x..y",
        "A/x.y",
        "a/x.y,",
        "a/x.y/z",
        "a/x.y,a/x.y",
        "a/x.y, b/x.y",
        "domains/a.b",
    ] {
        assert!(Replica::parse(invalid, true, "all").is_err(), "{invalid:?}");
    }
}

#[tokio::test]
async fn each_attempt_confirms_only_its_own_waiters() {
    let replica = Replica::default();
    let mut first = std::pin::pin!(replica.confirm());
    let mut same = std::pin::pin!(replica.confirm());
    let mut later = std::pin::pin!(replica.confirm());
    assert!(first.as_mut().now_or_never().is_none());
    assert!(same.as_mut().now_or_never().is_none());
    replica
        .attempt(async {
            assert!(later.as_mut().now_or_never().is_none());
            assert!(first.as_mut().now_or_never().is_none());
            Ok(())
        })
        .await
        .unwrap();
    first.await.unwrap();
    same.await.unwrap();
    assert!(later.as_mut().now_or_never().is_none());
    let failed: Result<()> = replica.attempt(async { anyhow::bail!("unavailable") }).await;
    assert!(failed.is_err());
    assert!(later.await.is_err());
    assert!(replica.confirm_within(Duration::ZERO).await.is_err());
    let mut retry = std::pin::pin!(replica.confirm());
    assert!(retry.as_mut().now_or_never().is_none());
    replica.attempt(async { Ok(()) }).await.unwrap();
    retry.await.unwrap();
}

const APP: &str = "orders";
const PATH: &str = "/api/orders";

fn request(deployment: &Deployment, name: &str) -> Request {
    Request::post("/_konae/mcp")
        .header("host", &deployment.hostname)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"actions_invoke","arguments":{"name":name,"input":{}}
            }})
            .to_string(),
        ))
        .unwrap()
}

async fn fixture(root: &TempRoot, replica: Replica) -> (AppState, Deployment) {
    std::fs::create_dir_all(root).unwrap();
    let mut state = AppState::for_test(root);
    Arc::get_mut(&mut state.copies).unwrap().replica = replica;
    let mut payload = release(APP, "export function handle() {}");
    payload["initialModules"]["actions"] = json!({"on":true});
    payload["project"]["files"]["schema.sql"] = json!("CREATE TABLE IF NOT EXISTS orders(id INTEGER PRIMARY KEY);");
    let insert = json!({
        "kind": "mutation", "access": "anonymous",
        "statement": "INSERT INTO orders(id) VALUES(NULL)", "bindings": []
    });
    let actions = json!({"version": 1, "actions": {
        "orders.save": insert, "orders.add": insert,
        "order.placed": {"kind": "signal", "access": "anonymous", "bindings": [], "signal": {"name": "order.placed"}}
    }});
    payload["project"]["files"]["actions.json"] = actions.to_string().into();
    payload["serverArtifact"]["manifest"]["functions"][APP]["actions"] = json!(["orders.add", "orders.save"]);
    payload["project"]["files"]["functions.json"] = json!(payload["serverArtifact"]["manifest"].to_string());
    let deployment = publish(&state, &payload).await;
    (state, deployment)
}

fn count(root: &std::path::Path) -> i64 {
    rusqlite::Connection::open(crate::layout::database(root, APP))
        .unwrap()
        .query_row("SELECT count(*) FROM orders", [], |row| row.get(0))
        .unwrap()
}

async fn waiting(state: &AppState, request: Request) -> tokio::task::JoinHandle<axum::response::Response> {
    let service = crate::stack(state.clone(), axum::Router::new());
    let mut reply = tokio::spawn(async move { service.oneshot(request).await.unwrap() });
    tokio::select! {
        result = &mut reply => panic!("Answered before publication: {:?}", result.unwrap().status()),
        _ = state.copies.replica.wait(Duration::from_secs(60)) => {}
    }
    assert!(state.copies.operations.try_write().is_ok());
    assert!(state.copies.generations.try_write().is_ok());
    drop(crate::AppLock::Publication.acquire(state, APP, true).await);
    reply
}

#[tokio::test]
async fn sdk_waits_after_commit_and_ordinary_writes_continue_during_upload() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let root = TempRoot::new("konae-durable-sdk");
        let (state, deployment) = fixture(&root, Replica::parse("orders/orders.save", true, "all")?).await;
        let reply = waiting(&state, request(&deployment, "orders.save")).await;
        assert_eq!(count(&root), 1);
        state
            .copies
            .replica
            .attempt(async {
                let stage = TempRoot::new("konae-durable-stage");
                crate::copies::cut::stage_with_storage(
                    &state,
                    &stage,
                    &HashMap::new(),
                    &mut *state.copies.worker.lock().await,
                    None,
                    true,
                )
                .await?;
                assert_eq!(count(&stage), 1);
                let local = crate::stack(state.clone(), axum::Router::new())
                    .oneshot(request(&deployment, "orders.add"))
                    .await?;
                assert_eq!(local.status(), StatusCode::OK);
                assert_eq!(body_json(local).await["result"]["structuredContent"]["result"]["changes"], 1);
                assert_eq!(count(&root), 2);
                assert_eq!(count(&stage), 1);
                assert!(!reply.is_finished());
                Ok(())
            })
            .await?;
        let answer = body_json(reply.await?).await;
        assert_eq!(answer["result"]["structuredContent"]["result"]["changes"], 1);
        let failed = waiting(&state, request(&deployment, "orders.save")).await;
        let publication: Result<()> = state.copies.replica.attempt(async { anyhow::bail!("offline") }).await;
        assert!(publication.is_err());
        assert_eq!(failed.await?.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(count(&root), 3);
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn critical_signal_waits_for_usage_before_requesting_a_cut() -> Result<()> {
    let root = TempRoot::new("konae-durable-signal");
    let (state, deployment) = fixture(&root, Replica::parse("orders/order.placed", true, "all")?).await;
    let path = crate::layout::usage(&root, APP);
    crate::usage::count(&root, APP, crate::usage::Operation::Session);
    assert!(crate::usage::flush_status());
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        "CREATE TRIGGER reject_signal BEFORE INSERT ON signals
        BEGIN SELECT RAISE(ABORT, 'reject signal'); END;",
    )?;

    let service = crate::stack(state.clone(), axum::Router::new());
    let failed = service.oneshot(request(&deployment, "order.placed"));
    let response = tokio::select! {
        result = failed => result?,
        _ = state.copies.replica.wait(Duration::from_secs(10)) => panic!("Requested a cut for a failed Signal"),
    };
    let answer = body_json(response).await;
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert_eq!(answer["result"]["content"][0]["text"], "Could not confirm the Signal in Usage.");

    db.execute_batch("DROP TRIGGER reject_signal")?;
    let reply = waiting(&state, request(&deployment, "order.placed")).await;
    let events = crate::usage::read_signals(&path, Some("order.placed"), None)?;
    assert_eq!(events["signals"].as_array().unwrap().len(), 1);
    state.copies.replica.attempt(async { Ok(()) }).await?;
    assert_eq!(body_json(reply.await?).await["result"]["structuredContent"]["result"]["recorded"], true);
    Ok(())
}

#[tokio::test]
async fn http_function_post_and_replay_wait_for_new_cuts_without_repeating_sql() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let root = TempRoot::new("konae-durable-function");
        let (mut state, deployment) = fixture(&root, Replica::parse("orders/orders.save", true, "all")?).await;
        state.functions = Arc::new(Runtime::with_test_handler(|body, call| {
            assert!(body.read_chunk(1024).unwrap().done);
            call("action", json!({"name": "orders.save", "input": {}})).unwrap();
            Output { status: 204, headers: vec![], body: String::new() }
        }));
        let post = || {
            Request::post(PATH)
                .header("host", &deployment.hostname)
                .header("idempotency-key", "once")
                .body(Body::empty())
                .unwrap()
        };
        for _ in 0..2 {
            let reply = waiting(&state, post()).await;
            assert_eq!(count(&root), 1);
            let failure: Result<()> = state.copies.replica.attempt(async { anyhow::bail!("offline") }).await;
            assert!(failure.is_err());
            assert_eq!(reply.await?.status(), StatusCode::SERVICE_UNAVAILABLE);
        }
        let retry = waiting(&state, post()).await;
        state.copies.replica.attempt(async { Ok(()) }).await?;
        let response = retry.await?;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(body_json(response).await["code"], "idempotency_replay");
        assert_eq!(count(&root), 1);
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn disk_worker_publishes_and_restores_the_acknowledged_row() -> Result<()> {
    use crate::copies::disk;

    const CHILD: &str = "KONAE_TEST_DISK_WORKER";
    if std::env::var_os(CHILD).is_none() {
        let authority = TempRoot::new("konae-authority");
        std::fs::create_dir_all(&authority)?;
        let (endpoint, metrics) = crate::file_store::tests::fake_s3_with_metrics().await;
        let mut child = tokio::process::Command::new(std::env::current_exe()?);
        child
            .kill_on_drop(true)
            .arg("--exact")
            .arg(std::thread::current().name().unwrap())
            .env_clear()
            .env(CHILD, "1")
            .env("KONAE_STORAGE_MODE", "disk-async")
            .env("KONAE_STORAGE_AUTHORITY_DIR", authority.canonicalize()?)
            .env(SELECTOR, "orders/orders.save")
            .env("KONAE_STORAGE_SECRET", "isolated disk replication test secret")
            .env("KONAE_STORAGE_S3_ENDPOINT", endpoint)
            .env("KONAE_STORAGE_S3_BUCKET", "data")
            .env("KONAE_STORAGE_S3_ACCESS_KEY", "test")
            .env("KONAE_STORAGE_S3_SECRET_KEY", "test");
        let status = tokio::time::timeout(Duration::from_secs(15), child.status()).await??;
        ensure!(status.success(), "Disk worker test failed.");
        assert!(metrics.snapshot().iter().any(|r| r.method == "GET" && r.key.contains("/points/")));
        return Ok(());
    }

    let root = TempRoot::new("konae-disk-worker");
    let _lock = crate::file_store::hold_kernel_lock(&root)?;
    let config = disk::Config::read()?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    disk::authority::initialize(&root, &config, &id)?;
    config.enroll(&root, &root, &id).await?;
    let (state, deployment) = fixture(&root, Replica::from_env()?).await;
    for function in [false, true] {
        let db = rusqlite::Connection::open(crate::layout::database(&root, APP))?;
        if function {
            crate::restrict_function_database(&db, Default::default())?;
        } else {
            crate::restrict_database(&db)?;
        }
        assert!(db.pragma_update(None, "synchronous", "OFF").is_err());
        db.authorizer(None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>)?;
        assert_eq!(db.pragma_query_value(None, "synchronous", |row| row.get::<_, i64>(0))?, 2);
    }
    disk::spawn(state.clone());
    let service = crate::stack(state.clone(), axum::Router::new());
    let response = service.oneshot(request(&deployment, "orders.save")).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let status = disk::health(&root);
    assert_eq!(status["state"], "confirmed");
    assert!(status["lastCutAgeSeconds"].is_number());
    let restored = TempRoot::new("konae-disk-restore");
    let source = config.source(&id)?;
    let repo = disk::Repository::new(&source, &id, &config.remote.key)?;
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join(disk::STATUS))?)?;
    let confirmed = report["point"]["id"].as_str().context("Missing confirmed point")?;
    let point = repo.open(confirmed, &disk::Scope(&state.installation, "all")).await?;
    repo.restore(&point, &restored).await?;
    point.close().await?;
    assert_eq!(count(&restored), 1);
    Ok(())
}
