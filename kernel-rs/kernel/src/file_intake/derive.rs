use super::accept;
use crate::{
    AppState, Deployment, Operation,
    files::FileSave,
    functions::intake::{IntakeEvent, IntakeResult},
};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    markdown: String,
    fields: serde_json::Map<String, Value>,
}

async fn source(state: &AppState, app: &Deployment, event: &IntakeEvent) -> Result<Value> {
    let current = accept::current_deployment(state, app).await?;
    ensure!(current.artifact_version == event.release_id, "The accepted release changed.");
    let destination = event.source_id.strip_prefix("files:").context("Missing Files destination.")?;
    FileSave::retained_source(state, &current, &event.version_id, destination, &event.sha256).await
}

pub(super) async fn run(
    state: &AppState,
    id: &str,
    operation: Operation,
    event: &IntakeEvent,
) -> Result<(), IntakeResult> {
    let blocked =
        || IntakeResult::Blocked("The source, account, destination or release is no longer available.".into());
    let app = crate::deployment_by_id(state, id).await.ok_or_else(blocked)?;
    let declaration = accept::declaration(&app).map_err(|_| blocked())?;
    let consumer = declaration
        .consumers
        .into_iter()
        .find(|c| {
            c.id == event.consumer_id
                && c.source == event.source_id
                && c.function.as_ref() == Some(&event.function)
                && !c.publish.is_empty()
        })
        .ok_or_else(blocked)?;
    let function = app.server.as_ref().and_then(|s| s.manifest.functions.get(&event.function)).ok_or_else(blocked)?;
    if function.access != "scheduled"
        || !function.actions.is_empty()
        || function.operations.iter().any(|op| op != "ocr.scan")
    {
        return Err(blocked());
    }
    let original = source(state, &app, event).await.map_err(|_| blocked())?;
    let result = crate::functions::intake::run_intake(state, id, operation.clone(), event).await;
    let bytes = match result {
        IntakeResult::Computed(bytes) => bytes,
        IntakeResult::Done(_) => {
            return Err(IntakeResult::Failed(Some(422), "Missing derivative response.".into()));
        }
        other => return Err(other),
    };
    let invalid = || IntakeResult::Failed(Some(422), "Invalid Markdown publication.".into());
    let proposal: Proposal = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if proposal.markdown.is_empty() || proposal.markdown.len() > 200_000 {
        return Err(invalid());
    }
    if source(state, &app, event).await.map_err(|_| blocked())? != original {
        return Err(blocked());
    }
    let saved = FileSave::derive(state, &app, &original, &event.job_id, proposal.markdown.as_bytes())
        .await
        .map_err(|_| IntakeResult::Failed(None, "Cannot save the retained derivative.".into()))?;
    let lock = crate::database_lock(state, id).await;
    let identity = crate::database_lock(state, &format!("identity:{id}")).await;
    if crate::maintenance::pause(&state.data_root, id).is_some()
        || source(state, &app, event).await.map_err(|_| blocked())? != original
    {
        return Err(blocked());
    }
    let mut input = Value::Object(proposal.fields);
    input["versionId"] = json!(event.version_id);
    input["derivedId"] = saved["id"].clone();
    input["ownerId"] = original["ownerId"].clone();
    input["filename"] = original["name"].clone();
    input["path"] = json!(event.path);
    input["sourceId"] = json!(event.source_id);
    input["sha256"] = json!(event.sha256);
    input["size"] = json!(event.size);
    let path = crate::layout::database(&state.data_root, id);
    let event = event.clone();
    tokio::task::spawn_blocking(move || {
        let _guards = (operation, lock, identity);
        commit(&path, &app.actions, &consumer, &event, input)
    })
    .await
    .map_err(|_| invalid())?
    .map_err(|_| IntakeResult::Failed(None, "Cannot confirm the derivative mutations.".into()))
}

fn commit(
    path: &std::path::Path,
    actions: &str,
    consumer: &accept::Consumer,
    event: &IntakeEvent,
    input: Value,
) -> Result<()> {
    let program = crate::action_shape::read(actions)?;
    let connection = crate::app_db::open(path)?;
    let token = connection.kernel_effect_token();
    let tx = connection.unchecked_transaction()?;
    for (position, name) in consumer.publish.iter().enumerate() {
        let action = program.actions.get(name).context("Missing publication mutation.")?;
        ensure!(action.access == "scheduled", "Publication must be scheduled.");
        accept::validate_consumer_action(&consumer.id, name, action)?;
        let mut args = json!({});
        for key in action.input_keys() {
            if let Some(value) = input.get(key) {
                args[key] = value.clone();
            }
        }
        let bindings = crate::resolve_bindings(action, &args, None).map_err(anyhow::Error::msg)?;
        let ran = crate::run_mutation_on_connection(&tx, action, bindings)?;
        ensure!(position != 0 || ran.answer["changes"] == 1, "Publication precondition failed.");
    }
    crate::app_data::with_kernel_effect_access(&token, || -> Result<()> {
        let now = crate::now_ms() as i64;
        let changed=tx.execute("UPDATE __konae_intake_jobs SET state='done',leased_until=NULL WHERE id=?1 AND version_id=?2 AND consumer_id=?3 AND state='leased' AND action=''",
            params![event.job_id,event.version_id,event.consumer_id])?;
        ensure!(changed == 1, "The lease is no longer active.");
        tx.execute(
            "INSERT INTO __konae_intake_effects(version_id,consumer_id,job_id,committed_at) VALUES(?1,?2,?3,?4)",
            params![event.version_id, event.consumer_id, event.job_id, now],
        )?;
        ensure!(tx.execute("UPDATE __konae_intake_function_jobs SET outcome='done',status=200,finished_at=?1 WHERE job_id=?2 AND release_id=?3", params![now,event.job_id,event.release_id])?==1,"Release mismatch.");
        Ok(())
    })?;
    tx.commit()?;
    Ok(())
}
