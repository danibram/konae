use rusqlite::Connection;
use serde_json::json;

use super::*;
use crate::file_intake::worker;

async fn fixture(directory: &Path) -> Batch {
    let mut command = python();
    command.current_dir(directory).arg(format!(
        r#"
module = {{"__name__": "fixture"}}
exec({helper}, module)
raw = module["sys"].stdin.buffer.read().replace(b"\n", b"\r\n")
message = module["stage_message"](raw, 42, module["Path"].cwd(), 1024, 4096)
print(module["json"].dumps({{"epoch": 101, "messages": [message], "failure": None}}))
"#,
        helper = serde_json::to_string(HELPER).unwrap(),
    ));
    run_helper(command, include_bytes!("mixed.eml")).await.unwrap()
}

#[tokio::test]
async fn retries_after_a_partial_message_and_a_failed_checkpoint_without_duplicate_effects() {
    let root = std::env::temp_dir().join(format!("konae-email-intake-{}", Uuid::new_v4()));
    let (state, _) = crate::tests::login_test_state(&root, "public").await;
    let mut deployment = state.deployments.read().await.values().next().unwrap().clone();
    deployment.modules.insert("file-intake".into(), json!({"on": true}));
    deployment.manifest["fileIntake"] = json!({
        "version": 1, "sources": [{"id": "inbox", "version": 1}],
        "consumers": [{"id": "record", "source": "inbox", "action": "mail.record", "input": {}}] });
    deployment.actions = json!({
        "version": 1,
        "actions": {"mail.record": {
            "kind": "mutation", "access": "anonymous",
            "statement": "INSERT INTO received(version_id) VALUES(?1)",
            "bindings": [{"source": "input", "key": "versionId", "type": "string"}] }} })
    .to_string();
    state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
    let database = crate::layout::database(&root, &deployment.id);
    {
        let connection = Connection::open(&database).unwrap();
        connection.execute_batch("CREATE TABLE received(version_id TEXT NOT NULL);").unwrap();
    }

    let staging = Stage::create(&root).unwrap();
    let binding = Binding { deployment: &deployment, source_id: "inbox", mailbox_key: "test-mailbox".into() };
    let batch = fixture(&staging.0).await;
    assert_eq!(batch.messages[0].attachments.len(), 3);
    assert_eq!(std::fs::read(staging.0.join("42.1")).unwrap(), [0, 1, 2, 3, 255]);
    assert_eq!(std::fs::read(staging.0.join("42.2")).unwrap(), "café".as_bytes());
    std::fs::remove_file(staging.0.join("42.2")).unwrap();
    assert!(accept_batch(&state, &binding, &staging.0, None, batch).await.is_err());
    assert_eq!(checkpoint::read(&state, &binding).await.unwrap(), None);
    let first = crate::modules::blob_references(&root, &deployment.id).unwrap();
    assert_eq!(first.len(), 1);
    drop(staging);

    {
        let connection = Connection::open(&database).unwrap();
        connection.execute_batch(checkpoint::SCHEMA).unwrap();
        connection
            .execute_batch(
                "CREATE TRIGGER reject_email_checkpoint BEFORE INSERT ON __konae_intake_email_checkpoints
             BEGIN SELECT RAISE(ABORT, 'simulated interruption before checkpoint'); END;",
            )
            .unwrap();
    }
    let staging = Stage::create(&root).unwrap();
    let batch = fixture(&staging.0).await;
    assert!(accept_batch(&state, &binding, &staging.0, None, batch).await.is_err());
    assert_eq!(checkpoint::read(&state, &binding).await.unwrap(), None);
    let refs = crate::modules::blob_references(&root, &deployment.id).unwrap();
    assert_eq!(refs.len(), 3);
    assert!(refs.contains(&first[0]));
    drop(staging);

    Connection::open(&database).unwrap().execute_batch("DROP TRIGGER reject_email_checkpoint;").unwrap();
    let staging = Stage::create(&root).unwrap();
    let batch = fixture(&staging.0).await;
    accept_batch(&state, &binding, &staging.0, None, batch).await.unwrap();
    let committed = Some(Cursor { epoch: 101, uid: 42 });
    assert_eq!(checkpoint::read(&state, &binding).await.unwrap(), committed);
    assert_eq!(crate::modules::blob_references(&root, &deployment.id).unwrap(), refs);

    for _ in 0..3 {
        assert!(worker::run_one(&state, &deployment.id).await.unwrap());
    }
    assert!(!worker::run_one(&state, &deployment.id).await.unwrap());
    {
        let connection = Connection::open(&database).unwrap();
        let counts: (u32, u32) = connection
            .query_row("SELECT count(*), count(DISTINCT version_id) FROM received", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(counts, (3, 3));
    }
    drop(staging);
    std::fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn a_message_the_mailbox_cannot_deliver_does_not_stop_the_next_one() {
    let root = std::env::temp_dir().join(format!("konae-email-refused-{}", Uuid::new_v4()));
    let (state, _) = crate::tests::login_test_state(&root, "public").await;
    let mut deployment = state.deployments.read().await.values().next().unwrap().clone();
    deployment.modules.insert("file-intake".into(), json!({"on": true}));
    deployment.manifest["fileIntake"] =
        json!({"version": 1, "sources": [{"id": "inbox", "version": 1}], "consumers": []});
    state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
    let binding = Binding { deployment: &deployment, source_id: "inbox", mailbox_key: "test-mailbox".into() };
    let staging = Stage::create(&root).unwrap();
    let batch = |kind: &str, uid: Option<u32>| {
        serde_json::from_value::<Batch>(json!({"epoch": 101, "messages": [], "failure": {"kind": kind, "uid": uid}}))
            .unwrap()
    };
    let mut cursor = None;
    for (uid, kind) in [(7, "messageLimit"), (8, "mime"), (9, "attachmentLimit")] {
        accept_batch(&state, &binding, &staging.0, cursor, batch(kind, Some(uid))).await.unwrap();
        cursor = checkpoint::read(&state, &binding).await.unwrap();
        assert_eq!(cursor, Some(Cursor { epoch: 101, uid }));
    }
    for (uid, kind) in [(Some(10), "transport"), (None, "transport"), (Some(10), "missing"), (Some(9), "mime")] {
        assert!(accept_batch(&state, &binding, &staging.0, cursor, batch(kind, uid)).await.is_err(), "{kind} {uid:?}");
        assert_eq!(checkpoint::read(&state, &binding).await.unwrap(), cursor);
    }
    drop(staging);
    std::fs::remove_dir_all(root).unwrap();
}
