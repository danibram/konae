use crate::{app_data::database_path, file_intake::AcceptOutcome};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Case {
    case: String,
    value: Option<Value>,
    raw: Option<String>,
    valid: bool,
    message: Option<String>,
    #[serde(rename = "paddedBytes")]
    padded_bytes: Option<usize>,
}

#[test]
fn declaration_cases_match_shared_file() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("../file-intake-cases.json")).unwrap();
    for case in cases {
        let mut raw = case.raw.unwrap_or_else(|| case.value.unwrap().to_string());
        if let Some(size) = case.padded_bytes {
            raw.extend(std::iter::repeat_n(' ', size - raw.len()));
        }
        let result = super::validate_declaration(&raw);
        assert_eq!(result.is_ok(), case.valid, "{}: {result:?}", case.case);
        if let Some(message) = case.message {
            assert_eq!(result.unwrap_err().to_string(), message);
        }
    }
}

#[test]
fn consumer_actions_refuse_effects_the_worker_does_not_run() {
    let declaration = super::validate_declaration(
        r#"{"version":1,"sources":[{"id":"camera","version":1}],"consumers":[{"id":"index","source":"camera","action":"files.record"}]}"#,
    ).unwrap();
    let program = crate::action_shape::read(
        r#"{"version":1,"actions":{"files.record":{"kind":"mutation","access":"anonymous","statement":"DELETE FROM received WHERE id = ?1","bindings":[{"source":"input","key":"versionId","type":"string"}],"guard":"No file received."}}}"#,
    ).unwrap();
    let error = super::validate_consumers(&declaration, &program).unwrap_err();
    assert_eq!(error.to_string(), "File intake consumer index action cannot declare guard, issue, notify or signal.");
}

pub(super) fn function_release(id: &str, bundle: &str, ocr: bool) -> Value {
    use serde_json::json;
    let mut payload = crate::functions::tests::release(id, bundle);
    let mut function = json!({ "entry": "functions/orders.ts", "access": "scheduled", "actions": ["received.add"] });
    if ocr {
        function["operations"] = json!(["ocr.scan"]);
    }
    let files = &mut payload["project"]["files"];
    files["functions.json"] = json!(json!({"version":1,"functions":{"orders":function}}).to_string());
    files["schema.sql"] =
        json!("CREATE TABLE IF NOT EXISTS received(version_id TEXT PRIMARY KEY, content TEXT NOT NULL);");
    files["actions.json"] = json!(json!({"version":1,"actions":{
        "received.add": {
            "kind":"mutation", "access":"scheduled", "statement":"INSERT INTO received VALUES(?1,?2)",
            "bindings":[{"source":"input","key":"versionId","type":"string"},{"source":"input","key":"content","type":"string"}]
        }
    }}).to_string());
    files["file-intake.json"] = json!(
        json!({
            "version":1,"sources":[{"id":"mailbox","version":1}],"consumers":[
                {"id":"record-mail","source":"mailbox","function":"orders"},
                {"id":"record-ftps","source":"ftps:scanner","function":"orders"}
            ] })
        .to_string()
    );
    files["ftp.json"] =
        json!(r#"{"version":1,"destinations":{"scanner":{"kind":"device"},"archive":{"kind":"device"}}}"#);
    function["mount"] = json!("/");
    function["methods"] = json!(["POST"]);
    payload["serverArtifact"]["manifest"] = json!({"version":1,"functions":{"orders":function}});
    payload["initialModules"] = json!({
        "actions":{"on":true}, "functions":{"on":true}, "file-intake":{"on":true},
        "ocr":{"on":ocr}, "files":{"on":ocr}, "auth":{"on":ocr}
    });
    payload
}

#[tokio::test]
async fn intake_function_keeps_its_version_and_pauses_work_after_interruption_or_transfer() {
    use rusqlite::Connection;

    let root = std::env::temp_dir().join(format!("konae-intake-work-{}", uuid::Uuid::new_v4()));
    let state = crate::AppState::for_test(&root);
    let mut payload = function_release("intake-work", "export const handle = () => new Response();", false);
    let deployment = crate::functions::tests::publish(&state, &payload).await;
    let input = root.join("input.txt");
    tokio::fs::write(&input, b"accepted bytes").await.unwrap();
    let accept = |key| {
        super::accept_declared_staged(
            &state,
            &deployment,
            "mailbox",
            &input,
            "incoming/message.txt",
            Some(key),
            async { Ok(()) },
        )
    };
    let refused = super::accept_declared_staged(
        &state,
        &deployment,
        "mailbox",
        &input,
        "incoming/message.txt",
        Some("denied"),
        async { anyhow::bail!("The binding was revoked.") },
    )
    .await
    .unwrap_err();
    assert_eq!(refused.to_string(), "The binding was revoked.");

    let first = accept("first").await.unwrap();
    let replay = accept("first").await.unwrap();
    assert!(!replay.created);
    assert_eq!(first.version_id, replay.version_id);
    let claim = super::worker::claim_function(&state, &deployment.id).await.unwrap().unwrap();
    assert_eq!(claim.version_id, first.version_id);
    assert_eq!(claim.release_id, deployment.artifact_version);
    assert!(super::prepare_transfer(&state, &deployment.id).is_err());
    drop(claim);

    let database = crate::layout::database(&root, &deployment.id);
    let outcome = |path: &std::path::Path, version: &str| {
        Connection::open(path).unwrap().query_row(
            "SELECT j.attempts,f.outcome,f.reason FROM __konae_intake_jobs j JOIN __konae_intake_function_jobs f ON f.job_id=j.id WHERE j.version_id=?1",
            [version], |row| Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
).unwrap()
    };
    let restarted = crate::AppState::for_test(&root);
    let active = crate::folder::open(&restarted, &deployment.id, None).await.unwrap();
    assert!(!super::worker::run_one(&restarted, &active.id).await.unwrap());
    assert_eq!(
        outcome(&database, &first.version_id),
        (1, "uncertain".into(), "The Kernel stopped before recording the Function outcome.".into())
    );

    Connection::open(&database)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_job BEFORE INSERT ON __konae_intake_function_jobs
         BEGIN SELECT RAISE(ABORT,'simulated enqueue failure'); END;",
        )
        .unwrap();
    assert!(accept("second").await.is_err());
    let db = Connection::open(&database).unwrap();
    for table in ["__konae_intake_versions", "__konae_intake_jobs", "__konae_intake_deliveries"] {
        assert_eq!(db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get::<_, u64>(0)).unwrap(), 1);
    }
    db.execute_batch("DROP TRIGGER refuse_job").unwrap();
    drop(db);
    let second = accept("second").await.unwrap();
    assert!(second.created);
    let exported = root.join("export.sqlite");
    Connection::open(&database).unwrap().execute("VACUUM INTO ?1", [exported.to_str().unwrap()]).unwrap();
    super::pause_export(&exported).unwrap();
    super::resume_import(&exported).unwrap();
    assert_eq!(
        outcome(&exported, &second.version_id),
        (0, "paused".into(), "The accepted release is unavailable after transfer.".into())
    );
    assert_eq!(outcome(&exported, &first.version_id), outcome(&database, &first.version_id));

    payload.as_object_mut().unwrap().remove("initialModules");
    let replacement = crate::functions::tests::publish(&state, &payload).await;
    assert_ne!(replacement.artifact_version, deployment.artifact_version);
    assert!(super::worker::run_one(&state, &replacement.id).await.unwrap());
    let (attempts, result, reason) = outcome(&database, &second.version_id);
    assert_eq!((attempts, result.as_str()), (1, "blocked"));
    assert!(reason.contains(&deployment.artifact_version));
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires KONAE_TEST_FUNCTION_WORKER, Typst and the Poppler executables"]
async fn ftps_intake_function_scans_only_its_version_and_calls_an_action() {
    ftps_intake_ocr(false).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Functions runner, Typst and Poppler"]
async fn ftps_intake_function_scans_through_the_ocr_sidecar() {
    ftps_intake_ocr(true).await;
}

async fn ftps_intake_ocr(use_sidecar: bool) {
    use serde_json::json;
    use std::{path::PathBuf, sync::Arc, time::Duration};

    let root = std::path::Path::new("/tmp").join(format!("konae-intake-runner-{}", uuid::Uuid::new_v4()));
    let mut state = crate::AppState::for_test(&root);
    state.functions = Arc::new(crate::functions::runtime::Runtime::configured(
        PathBuf::from(std::env::var_os("KONAE_TEST_FUNCTION_WORKER").unwrap()),
        konae_functions_executor::MemoryPolicy::DevelopmentPolling,
        Duration::from_secs(10),
        Duration::from_secs(1),
    ));
    let handler = r#"
        export async function handle(request, ctx) {
            const event = new URL(request.url).searchParams;
            const versionId = event.get("versionId");
            if (ctx.actor.userId !== null || event.get("sourceId") !== "ftps:scanner") return new Response(null, {status: 400});
            const otherVersion = event.get("path").split("/")[1];
            if (await ctx.ocr.scan(otherVersion) !== null) return new Response(null, {status: 403});
            const content = await ctx.ocr.scan(versionId);
            await ctx.actions.call("received.add", { versionId, content });
            if ((await request.arrayBuffer()).byteLength !== Number(event.get("size"))) return new Response(null, {status: 400});
            return new Response(null, {status: 204});
        }
    "#;
    let mut payload = function_release("intake-runner", handler, true);
    let sidecar = if use_sidecar {
        use konae_processing::sidecar::{UnixOcr, listen, serve};
        tokio::fs::create_dir(&root).await.unwrap();
        let socket = root.join("ocr.sock");
        state.ocr = Arc::new(UnixOcr::new(socket.clone(), "eng".into()));

        let refused = crate::deploy(&state, payload.to_string().as_bytes()).await;
        assert_eq!(refused.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        let reason = axum::body::to_bytes(refused.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&reason).contains("ocr.scan/1"));
        assert!(state.deployments.read().await.is_empty());

        let listener = listen(&socket).await.unwrap();
        Some(tokio::spawn(serve(listener, root.join("worker"), vec!["eng".into()])))
    } else {
        None
    };
    let previous = crate::functions::tests::publish(&state, &payload).await;
    payload.as_object_mut().unwrap().remove("initialModules");
    let deployment = crate::functions::tests::publish(&state, &payload).await;
    assert_ne!(previous.artifact_version, deployment.artifact_version);
    let pdf = state
        .documents
        .execute(
            crate::documents::RenderInput {
                template: "Konae Intake fixture.".into(),
                resources: Default::default(),
                snapshot: json!({}),
                typst_version: crate::documents::DEFAULT_TYPST_VERSION.into(),
            },
            tokio::time::Instant::now() + crate::documents::RENDER_TIMEOUT,
        )
        .await
        .unwrap();
    let foreign = super::accept_ftps_staged(
        &state,
        &deployment,
        "archive",
        pdf.path(),
        "incoming/archive.pdf",
        "archive-upload-1",
        async { Ok(()) },
    )
    .await
    .unwrap();
    let path = format!("incoming/{}/fixture.pdf", foreign.version_id);
    let accepted =
        super::accept_ftps_staged(&state, &deployment, "scanner", pdf.path(), &path, "device-upload-1", async {
            Ok(())
        })
        .await
        .unwrap();
    let replay =
        super::accept_ftps_staged(&state, &deployment, "scanner", pdf.path(), &path, "device-upload-1", async {
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(replay.version_id, accepted.version_id);
    assert!(!replay.created);
    assert!(super::worker::run_one(&state, &previous.id).await.unwrap());
    assert!(!super::worker::run_one(&state, &deployment.id).await.unwrap());
    let database = rusqlite::Connection::open(crate::layout::database(&root, &deployment.id)).unwrap();
    let received: (String, String) = database
        .query_row("SELECT version_id,content FROM received", [], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    assert_eq!(received, (accepted.version_id, "Konae Intake fixture.".into()));
    assert_eq!(
        database
            .query_row("SELECT status FROM __konae_intake_function_jobs WHERE outcome='done'", [], |row| row
                .get::<_, u16>(0))
            .unwrap(),
        204
    );
    drop(database);
    if let Some(worker) = sidecar {
        worker.abort();
        let _ = worker.await;
    }
    crate::usage::flush();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn path_normalization_refuses_escape_and_empty_parts() {
    for path in ["/absolute", "../up", "a/../b", "a//b", "a\\b", "a/./b"] {
        assert!(super::accept::normalize_relative_path(path).is_err(), "{path}");
    }
    assert_eq!(super::accept::normalize_relative_path("camera/2026-11-27.jpg").unwrap(), "camera/2026-11-27.jpg");
}

#[tokio::test]
async fn a_device_destination_accepts_distinct_deliveries_without_actions_or_intake() {
    let root = std::env::temp_dir().join(format!("konae-device-{}", uuid::Uuid::new_v4()));
    let (state, _) = crate::tests::login_test_state(&root, "public").await;
    let mut deployment = state.deployments.read().await.values().next().unwrap().clone();
    deployment.modules.remove("file-intake");
    deployment.modules.remove("actions");
    deployment.actions.clear();
    deployment.manifest["ftps"] = serde_json::json!({
        "version": 1,
        "destinations": {"meter": {"kind": "device", "folder": "incoming"}}
    });
    state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
    let staged = root.join("test.csv");
    tokio::fs::write(&staged, b"meter,102").await.unwrap();

    let accept = |upload_id, authorized| {
        super::accept_ftps_staged(&state, &deployment, "meter", &staged, "incoming/test.csv", upload_id, async move {
            anyhow::ensure!(authorized, "The credential was revoked.");
            Ok(())
        })
    };
    let denied = accept("revoked", false).await.unwrap_err();
    assert!(format!("{denied:#}").contains("The credential was revoked."));
    assert!(crate::modules::blob_references(&root, &deployment.id).unwrap().is_empty());

    let first = accept("first", true).await.unwrap();
    let revoked_replay = accept("first", false).await.unwrap_err();
    assert_eq!(revoked_replay.to_string(), "The credential was revoked.");
    let replay = accept("first", true).await.unwrap();
    let second = accept("second", true).await.unwrap();
    assert!(first.created && second.created);
    assert!(!replay.created);
    assert_eq!(first.version_id, replay.version_id);
    assert_ne!(first.version_id, second.version_id);
    assert_eq!(crate::modules::blob_references(&root, &deployment.id).unwrap().len(), 2);

    {
        let mut deployments = state.deployments.write().await;
        let active = deployments.get_mut(&deployment.hostname).unwrap();
        active.manifest["ftps"]["destinations"]["meter"]["folder"] = serde_json::json!("elsewhere");
    }
    let stale = accept("stale", true).await.unwrap_err();
    assert_eq!(stale.to_string(), "The published FTPS destination changed.");
    tokio::fs::remove_dir_all(&root).await.unwrap();
}

#[tokio::test]
async fn accept_replays_replacements_and_commits_one_action_effect_per_version() {
    use rusqlite::Connection;
    use std::io::Write;

    let root = std::env::temp_dir().join(format!("konae-intake-{}", uuid::Uuid::new_v4()));
    let (mut state, _) = crate::tests::login_test_state(&root, "public").await;
    let mut deployment = state.deployments.read().await.values().next().unwrap().clone();
    deployment.modules.insert("file-intake".into(), serde_json::json!({"on": true}));
    deployment.actions = serde_json::json!({"version":1,"actions":{"records.accept":{"kind":"mutation","access":"anonymous","statement":"INSERT INTO received(version_id) VALUES(?1)","bindings":[{"source":"input","key":"versionId","type":"string"}]}}}).to_string();
    deployment.manifest["fileIntake"] = serde_json::json!({
        "version":1,
        "sources":[{"id":"camera","version":1,"replay":"delivery-key-or-current-path-sha256"}],
        "consumers":[{"id":"record","source":"camera","action":"records.accept","input":{}}] });
    let draft_sources = crate::layout::sources(&root, &deployment.id);
    tokio::fs::create_dir_all(&draft_sources).await.unwrap();
    tokio::fs::write(
        draft_sources.join("file-intake.json"),
        r#"{"version":1,"sources":[{"id":"draft-only","version":1}],"consumers":[]}"#,
    )
    .await
    .unwrap();
    state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
    let database = database_path(&state, &deployment.id);
    let connection = Connection::open(&database).unwrap();
    connection.execute_batch("CREATE TABLE received(version_id TEXT NOT NULL);").unwrap();
    drop(connection);
    let scratch = root.join("staged");
    let mut staged = std::fs::File::create(&scratch).unwrap();
    staged.write_all(b"first bytes").unwrap();
    drop(staged);

    let live_refusal =
        super::accept_staged(&state, &deployment, "camera", &scratch, "incoming/photo.jpg", None).await.unwrap_err();
    assert_eq!(live_refusal.to_string(), "Kernel test controls require KONAE_EXECUTION_MODE=test.");
    assert!(crate::modules::blob_references(&root, &deployment.id).unwrap().is_empty());
    state.execution_mode = crate::execution::ExecutionMode::Test;

    let mut foreign = deployment.clone();
    foreign.id = "another-app".into();
    assert!(
        super::accept::accept_staged(&state, &foreign, "camera", &scratch, "incoming/photo.jpg", None).await.is_err()
    );

    crate::maintenance::pause_for_test(&root, &deployment.id, true);
    let paused =
        super::accept_staged(&state, &deployment, "camera", &scratch, "incoming/photo.jpg", None).await.unwrap_err();
    assert!(paused.to_string().contains("maintenance"));
    crate::maintenance::pause_for_test(&root, &deployment.id, false);

    let connection = Connection::open(&database).unwrap();
    super::accept::ensure_schema(&connection).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER refuse_intake BEFORE INSERT ON __konae_intake_jobs
         BEGIN SELECT RAISE(ABORT, 'forced refusal'); END;",
        )
        .unwrap();
    let refused =
        super::accept_staged(&state, &deployment, "camera", &scratch, "incoming/photo.jpg", None).await.unwrap_err();
    assert!(refused.to_string().contains("could not be committed"));
    assert!(state.files.store.list(&deployment.id).await.unwrap().is_empty());
    connection.execute_batch("DROP TRIGGER refuse_intake;").unwrap();
    drop(connection);

    let first =
        super::accept::accept_staged(&state, &deployment, "camera", &scratch, "incoming/photo.jpg", Some("transfer-1"))
            .await
            .unwrap();
    let replay =
        super::accept::accept_staged(&state, &deployment, "camera", &scratch, "incoming/photo.jpg", Some("transfer-1"))
            .await
            .unwrap();
    assert_eq!(replay, AcceptOutcome { version_id: first.version_id.clone(), created: false });
    std::fs::write(&scratch, b"replacement bytes").unwrap();
    assert!(
        super::accept::accept_staged(&state, &deployment, "camera", &scratch, "incoming/photo.jpg", Some("transfer-1"))
            .await
            .is_err()
    );
    let replacement =
        super::accept::accept_staged(&state, &deployment, "camera", &scratch, "incoming/photo.jpg", Some("transfer-2"))
            .await
            .unwrap();
    assert_ne!(replacement.version_id, first.version_id);

    std::fs::write(&scratch, b"fallback current").unwrap();
    let fallback_first =
        super::accept::accept_staged(&state, &deployment, "camera", &scratch, "incoming/fallback.jpg", None)
            .await
            .unwrap();
    let fallback_retry =
        super::accept::accept_staged(&state, &deployment, "camera", &scratch, "incoming/fallback.jpg", None)
            .await
            .unwrap();
    assert_eq!(fallback_retry.version_id, fallback_first.version_id);
    std::fs::write(&scratch, b"fallback replacement").unwrap();
    let fallback_replacement =
        super::accept::accept_staged(&state, &deployment, "camera", &scratch, "incoming/fallback.jpg", None)
            .await
            .unwrap();
    std::fs::write(&scratch, b"fallback current").unwrap();
    let old_content_again =
        super::accept::accept_staged(&state, &deployment, "camera", &scratch, "incoming/fallback.jpg", None)
            .await
            .unwrap();
    assert_ne!(fallback_first.version_id, fallback_replacement.version_id);
    assert_ne!(fallback_replacement.version_id, old_content_again.version_id);

    let connection = Connection::open(&database).unwrap();
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM __konae_intake_versions", [], |row| { row.get::<_, i64>(0) })
            .unwrap(),
        5
    );
    assert_eq!(
        connection.query_row("SELECT count(*) FROM __konae_intake_deliveries", [], |row| row.get::<_, i64>(0)).unwrap(),
        2
    );
    assert_eq!(
        connection.query_row("SELECT count(*) FROM __konae_intake_jobs", [], |row| row.get::<_, i64>(0)).unwrap(),
        5
    );
    assert!(crate::files::valid_file_id(&first.version_id));
    connection
        .execute(
            "UPDATE __konae_intake_jobs SET state='leased',leased_until=9223372036854775807 WHERE version_id=?1",
            [&first.version_id],
        )
        .unwrap();
    connection.execute_batch("CREATE TRIGGER fail_intake_effect BEFORE INSERT ON __konae_intake_effects BEGIN SELECT RAISE(ABORT,'simulated interrupted consumer'); END;").unwrap();
    drop(connection);
    super::worker::resume_import(&database).unwrap();
    assert!(super::worker::run_one(&state, &deployment.id).await.is_err());
    let connection = Connection::open(&database).unwrap();
    assert_eq!(connection.query_row("SELECT count(*) FROM received", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
    connection.execute_batch("DROP TRIGGER fail_intake_effect;").unwrap();
    drop(connection);
    super::worker::resume_import(&database).unwrap();
    for _ in 0..2 {
        assert!(super::worker::run_one(&state, &deployment.id).await.unwrap());
    }
    let connection = Connection::open(&database).unwrap();
    assert_eq!(connection.query_row("SELECT count(*) FROM received", [], |row| row.get::<_, i64>(0)).unwrap(), 2);
    assert_eq!(
        connection.query_row("SELECT count(*) FROM __konae_intake_effects", [], |row| row.get::<_, i64>(0)).unwrap(),
        2
    );
    drop(connection);
    let references = crate::modules::blob_references(&root, &deployment.id).unwrap();
    assert_eq!(references.len(), 5);
    assert!(references.iter().all(|reference| reference.module == "file-intake"));

    let package_root = root.join("package");
    let source_store = state.files.store.clone();
    let moved_root = root.join("moved");
    let moved_root_for_worker = moved_root.clone();
    let package_data_root = root.clone();
    let app_id = deployment.id.clone();
    let modules = deployment.modules.clone();
    let limits = state.files.limits;
    let (imported_refs, moved_store, moved_database) = tokio::task::spawn_blocking(move || {
        let components = crate::package::snapshot(
            &crate::layout::data(&package_data_root, &app_id),
            &package_root,
            &crate::file_store::BlockingFiles::new(source_store, &app_id),
            &modules,
        )
        .unwrap();
        assert!(components.iter().any(|(name, _)| *name == "database"));
        let archive = components.iter().find(|(name, _)| *name == "files").unwrap().1.clone();
        let exported_database = components.iter().find(|(name, _)| *name == "database").unwrap().1.clone();
        let moved_database = moved_root.join("apps/moved-app/data/database.sqlite");
        std::fs::create_dir_all(moved_database.parent().unwrap()).unwrap();
        std::fs::copy(&exported_database, &moved_database).unwrap();
        let imported_refs = crate::package::references_for_archive(
            &archive,
            Some(&exported_database),
            &package_data_root.join("import-stage"),
        )
        .unwrap();
        let moved_store: std::sync::Arc<dyn crate::file_store::FileStore> =
            std::sync::Arc::new(crate::file_store::LocalFolder::new(&moved_root));
        let moved_blobs = crate::file_store::BlockingFiles::new(moved_store.clone(), "moved-app");
        crate::package::unpack_files_with_references(
            &archive,
            None,
            Some((&moved_root.join("apps/moved-app/data/files"), &moved_blobs)),
            &limits,
            &imported_refs,
        )
        .unwrap();
        (imported_refs, moved_store, moved_database)
    })
    .await
    .unwrap();
    assert_eq!(imported_refs.len(), 5);
    for reference in &imported_refs {
        let old = crate::file_store::read_all(state.files.store.as_ref(), &deployment.id, &reference.id).await.unwrap();
        let new = crate::file_store::read_all(moved_store.as_ref(), "moved-app", &reference.id).await.unwrap();
        assert_eq!(old, new);
    }
    crate::file_intake::resume_import(&moved_database).unwrap();
    let mut moved_state = state.clone();
    moved_state.data_root = moved_root_for_worker;
    let mut moved_deployment = deployment.clone();
    moved_deployment.id = "moved-app".into();
    moved_deployment.project_id = "moved-project".into();
    for _ in 0..3 {
        assert!(super::worker::run_one(&moved_state, &moved_deployment.id).await.unwrap());
    }
    assert!(!super::worker::run_one(&moved_state, &moved_deployment.id).await.unwrap());
    let moved_connection = Connection::open(&moved_database).unwrap();
    assert_eq!(
        moved_connection
            .query_row("SELECT count(*) FROM __konae_intake_versions", [], |row| { row.get::<_, i64>(0) })
            .unwrap(),
        5
    );
    assert_eq!(moved_connection.query_row("SELECT count(*) FROM received", [], |row| row.get::<_, i64>(0)).unwrap(), 5);
    assert_eq!(
        moved_connection
            .query_row("SELECT count(*) FROM __konae_intake_effects", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        5
    );
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn a_failing_action_job_waits_longer_each_time_and_lets_the_next_job_run() {
    use rusqlite::Connection;

    let root = crate::tests::TempRoot::new("konae-intake-retry");
    let (mut state, _) = crate::tests::login_test_state(&root, "public").await;
    state.execution_mode = crate::execution::ExecutionMode::Test;
    let mut deployment = state.deployments.read().await.values().next().unwrap().clone();
    deployment.modules.insert("file-intake".into(), serde_json::json!({"on": true}));
    deployment.actions = serde_json::json!({"version":1,"actions":{"records.accept":{"kind":"mutation","access":"anonymous","statement":"INSERT INTO received(path) VALUES(?1)","bindings":[{"source":"input","key":"path","type":"string"}]}}}).to_string();
    deployment.manifest["fileIntake"] = serde_json::json!({
        "version":1,
        "sources":[{"id":"camera","version":1,"replay":"delivery-key-or-current-path-sha256"}],
        "consumers":[{"id":"record","source":"camera","action":"records.accept","input":{}}] });
    state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
    let database = Connection::open(database_path(&state, &deployment.id)).unwrap();
    database.execute_batch("CREATE TABLE received(path TEXT NOT NULL CHECK(path <> 'bad.jpg'));").unwrap();
    let staged = root.join("staged");
    for path in ["bad.jpg", "good.jpg"] {
        std::fs::write(&staged, path).unwrap();
        super::accept_staged(&state, &deployment, "camera", &staged, path, Some(path)).await.unwrap();
    }
    database.execute("UPDATE __konae_intake_jobs SET created_at=CASE WHEN version_id=(SELECT id FROM __konae_intake_versions WHERE path='bad.jpg') THEN 1 ELSE 2 END, next_attempt_at=0", []).unwrap();
    let bad_job = || {
        database.query_row(
        "SELECT j.state,j.attempts,j.next_attempt_at FROM __konae_intake_jobs j JOIN __konae_intake_versions v ON v.id=j.version_id WHERE v.path='bad.jpg'",
        [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
    ).unwrap()
    };

    let mut waits = Vec::new();
    for attempt in 1..=3 {
        let before = crate::now_ms() as i64;
        assert!(super::worker::run_one(&state, &deployment.id).await.is_err());
        super::worker::defer_retry(&state, &deployment.id).await.unwrap();
        let (job, attempts, next) = bad_job();
        assert_eq!((job.as_str(), attempts), ("pending", attempt));
        waits.push(next - before);
        if attempt == 1 {
            assert!(super::worker::run_one(&state, &deployment.id).await.unwrap());
        }
        database.execute("UPDATE __konae_intake_jobs SET next_attempt_at=0 WHERE state='pending'", []).unwrap();
    }

    assert!(waits[0] >= 5_000 && waits[1] >= 10_000 && waits[2] >= 20_000, "{waits:?}");
    assert_eq!(
        database.query_row("SELECT group_concat(path) FROM received", [], |row| row.get::<_, String>(0)).unwrap(),
        "good.jpg"
    );
}

#[tokio::test]
async fn a_function_job_that_could_not_start_waits_and_then_fails() {
    use rusqlite::Connection;

    let root = crate::tests::TempRoot::new("konae-intake-unstarted");
    let state = crate::AppState::for_test(&root);
    let payload = function_release("intake-unstarted", "export const handle = () => new Response();", false);
    let deployment = crate::functions::tests::publish(&state, &payload).await;
    let input = root.join("input.txt");
    tokio::fs::write(&input, b"accepted bytes").await.unwrap();
    let accepted =
        super::accept_declared_staged(&state, &deployment, "mailbox", &input, "incoming/message.txt", None, async {
            Ok(())
        })
        .await
        .unwrap();
    state.files.store.delete(&deployment.id, &accepted.version_id).await.unwrap();
    let database = Connection::open(database_path(&state, &deployment.id)).unwrap();
    let job = || {
        database.query_row(
        "SELECT j.state,j.attempts,j.next_attempt_at,f.outcome FROM __konae_intake_jobs j JOIN __konae_intake_function_jobs f ON f.job_id=j.id",
        [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, Option<String>>(3)?)),
    ).unwrap()
    };

    assert!(super::worker::run_one(&state, &deployment.id).await.unwrap());
    let (waiting, attempts, next, _) = job();
    assert_eq!((waiting.as_str(), attempts), ("pending", 1));
    assert!(next > crate::now_ms() as i64);
    assert!(!super::worker::run_one(&state, &deployment.id).await.unwrap());
    database.execute("UPDATE __konae_intake_jobs SET attempts=19,next_attempt_at=0", []).unwrap();
    assert!(super::worker::run_one(&state, &deployment.id).await.unwrap());

    let (finished, attempts, _, outcome) = job();
    assert_eq!((finished.as_str(), attempts, outcome.as_deref()), ("failed", 20, Some("failed")));
}
