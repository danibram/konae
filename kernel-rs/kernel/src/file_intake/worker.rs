use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::functions::intake::{IntakeBody, IntakeEvent, IntakeResult};
use crate::{
    AppState, Operation,
    execution::{AppTimers, NextTurn, TimerOnWake, WorkResource, serve_serial_work},
    installation::app_wakes,
};

const LEASE_MS: i64 = 60_000;
const FIRST_RETRY_MS: i64 = 5_000;
const LAST_RETRY_MS: i64 = 60 * 60_000;
const MAX_UNSTARTED_ATTEMPTS: i64 = 20;

fn retry_after(attempts: i64) -> i64 {
    let doublings = (attempts - 1).clamp(0, 10);
    (FIRST_RETRY_MS << doublings).min(LAST_RETRY_MS)
}

pub(crate) fn spawn_worker(state: AppState) {
    tokio::spawn(async move {
        let resource = WorkResource::FileIntake;
        let mut timers = AppTimers::default();
        let migrated_index = app_wakes::migrated(&state, resource).await.unwrap_or(false);
        if migrated_index {
            match app_wakes::deadlines(&state, resource).await {
                Ok(entries) => {
                    for (id, at) in entries {
                        timers.schedule(id, app_wakes::instant(at));
                    }
                }
                Err(error) => eprintln!("Could not read File intake deadlines: {error:#}"),
            }
        } else {
            match app_wakes::deadlines(&state, resource).await {
                Ok(entries) => {
                    for (id, at) in entries {
                        timers.schedule(id, app_wakes::instant(at));
                    }
                }
                Err(error) => eprintln!("Could not restore pending File intake timers: {error:#}"),
            }
            if let Err(error) = recover_legacy_wakes(&state, &mut timers).await {
                eprintln!("Could not backfill File intake deadlines: {error:#}");
                for app in crate::deployments::deployment_ids(&state).await {
                    state.dispatcher.wake(resource, app);
                }
            }
        }
        if !state.app_recovery.protects(crate::app_recovery::storage::INSTALLATION_ID) {
            for id in crate::deployments::deployment_ids(&state).await {
                if let Some(app) = crate::deployments::deployment_by_id(&state, &id).await
                    && super::retained::enabled(&app)
                {
                    state.dispatcher.wake(resource, id);
                }
            }
        }
        serve_serial_work(&state, resource, TimerOnWake::Keep, timers, async |state, app| {
            if !crate::deployments::deployment_exists(state, app).await {
                return NextTurn::Disabled;
            }
            let _app_handle = match state.open_app(app).await {
                Ok(handle) => handle,
                Err(error) => {
                    eprintln!("File intake worker could not open app {app}: {error:#}");
                    return NextTurn::Retry;
                }
            };
            match drain_or_reconcile(state, app).await {
                Ok(true) => NextTurn::Rescan,
                Ok(false) if crate::maintenance::pause(&state.data_root, app).is_some() => NextTurn::Retry,
                Ok(false) => match intake_deadline_held(state, app).await {
                    Ok(Some(at)) => NextTurn::CheckAt(app_wakes::instant(at)),
                    Ok(None) => NextTurn::Idle,
                    Err(error) => {
                        eprintln!("Could not reconcile File intake deadline for {app}: {error:#}");
                        NextTurn::Retry
                    }
                },
                Err(error) => {
                    eprintln!("File intake consumer pass failed for {app}: {error:#}");
                    if let Err(error) = defer_retry(state, app).await {
                        eprintln!("Could not schedule the next File intake attempt for {app}: {error:#}");
                    }
                    NextTurn::RetryAt(std::time::Instant::now() + std::time::Duration::from_secs(5))
                }
            }
        })
        .await;
    });
}

async fn drain_or_reconcile(state: &AppState, app: &str) -> Result<bool> {
    if run_one_held(state, app).await? {
        return Ok(true);
    }
    super::retained::reconcile(state, app).await
}

async fn recover_legacy_wakes(state: &AppState, timers: &mut AppTimers) -> Result<()> {
    let resource = WorkResource::FileIntake;
    let mut apps = crate::deployments::deployment_ids(state).await;
    let after = app_wakes::backfill_after(state, resource).await?;
    for batch in app_wakes::backfill_batches(&mut apps, after.as_deref()) {
        for id in batch {
            let _app_handle = state.open_app(id).await?;
            state.app_recovery.allow_store_change(id, "backfill File intake deadlines")?;
            reset_expired_action_leases(state, id).await?;
            let deadline = intake_deadline_held(state, id).await?;
            // The probe already persisted its result. A new upload can reserve a wake before the cursor advances.
            app_wakes::advance_reconciled_backfill(state, resource, id).await?;
            if let Some(at) = deadline {
                timers.schedule(id.clone(), app_wakes::instant(at));
            }
        }
        tokio::task::yield_now().await;
    }
    app_wakes::finish_migration(state, resource).await
}

async fn reset_expired_action_leases(state: &AppState, app: &str) -> Result<()> {
    let operation = state.copies.operations.clone().read_owned().await;
    let lock = crate::database_lock(state, app).await;
    let root = state.data_root.clone();
    let app = app.to_owned();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let (_operation, _lock) = (operation, lock);
        let path = crate::layout::database(&root, &app);
        let Some(reader) = crate::app_db::read_optional(&path)? else { return Ok(()) };
        if !crate::exact_table_exists(&reader, "__konae_intake_jobs")? {
            reader.verify_read()?;
            return Ok(());
        }
        let action_jobs: bool = reader.query_row(
            "SELECT EXISTS(SELECT 1 FROM __konae_intake_jobs
             WHERE action<>'' AND state IN ('leased','pending'))",
            [],
            |row| row.get(0),
        )?;
        reader.verify_read()?;
        drop(reader);
        if action_jobs {
            let connection = crate::app_recovery::open_read_write(&path)?;
            connection.execute(
                "UPDATE __konae_intake_jobs SET state='pending',leased_until=NULL,next_attempt_at=?1
                 WHERE action<>'' AND state IN ('leased','pending')",
                [crate::now_ms() as i64],
            )?;
        }
        Ok(())
    })
    .await??;
    Ok(())
}

async fn intake_deadline_held(state: &AppState, app: &str) -> Result<Option<i64>> {
    let _operation = state.copies.operations.read().await;
    app_wakes::reconcile(state, WorkResource::FileIntake, app, async || {
        let retained =
            crate::deployments::deployment_by_id(state, app).await.as_ref().is_some_and(super::retained::enabled);
        let path = crate::layout::database(&state.data_root, app);
        let index = retained.then(|| crate::layout::files(&state.data_root, app).join("index.json"));
        tokio::task::spawn_blocking(move || intake_deadline(&path, index.as_deref())).await?
    })
    .await
}

fn intake_deadline(path: &std::path::Path, index: Option<&std::path::Path>) -> Result<Option<i64>> {
    let db = crate::app_db::read_optional(path)?;
    let mut due: Option<i64> = None;
    if let Some(db) = &db
        && crate::exact_table_exists(db, "__konae_intake_jobs")?
    {
        due = db.query_row(
            "SELECT MIN(CASE WHEN action='' AND state='leased' THEN 0
                ELSE MAX(next_attempt_at,COALESCE(leased_until+1,0)) END)
             FROM __konae_intake_jobs WHERE state IN ('pending','leased')",
            [],
            |row| row.get(0),
        )?;
    }
    if let Some(index) = index
        && super::retained::needs_registration(db.as_deref(), index)?
    {
        let retry = crate::now_ms() as i64 + FIRST_RETRY_MS;
        due = Some(due.map_or(retry, |at| at.min(retry)));
    }
    if let Some(db) = db {
        db.verify_read()?;
    }
    Ok(due)
}

#[test]
fn an_intent_saved_after_the_last_scan_keeps_a_deadline_and_blocks_transfer() {
    let root = crate::tests::TempRoot::new("konae-intent-wake");
    std::fs::create_dir_all(&root.0).unwrap();
    let index = root.0.join("index.json");
    let database = root.0.join("database.sqlite");
    assert_eq!(intake_deadline(&database, Some(&index)).unwrap(), None);
    let files = [serde_json::json!({"id":"original", "intakePlan":"pinned"})];
    std::fs::write(&index, serde_json::to_vec(&files).unwrap()).unwrap();
    assert!(intake_deadline(&database, Some(&index)).unwrap().is_some());
    assert!(super::retained::check_transfer(Some(&database), &files).is_err());
    let db = Connection::open(&database).unwrap();
    super::accept::ensure_schema(&db).unwrap();
    assert!(intake_deadline(&database, Some(&index)).unwrap().is_some());
    db.execute(
        "INSERT INTO __konae_intake_versions(id,source_id,source_version,path,sha256,size,created_at)
        VALUES('original','files:nas',1,'a.pdf','hash',12,0)",
        [],
    )
    .unwrap();
    assert_eq!(intake_deadline(&database, Some(&index)).unwrap(), None);
    super::retained::check_transfer(Some(&database), &files).unwrap();
}

#[cfg(test)]
pub(super) async fn run_one(state: &AppState, app: &str) -> Result<bool> {
    let _app_handle = state.open_app(app).await?;
    run_one_held(state, app).await
}

async fn run_one_held(state: &AppState, app: &str) -> Result<bool> {
    state.app_recovery.ensure_available(app)?;
    let operation = Operation(std::sync::Arc::new(state.copies.operations.clone().read_owned().await));
    if crate::maintenance::pause(&state.data_root, app).is_some() {
        return Ok(false);
    }
    if let Some(job) = claim_function(state, app).await? {
        let result = if job.source_id.starts_with("files:") {
            match super::derive::run(state, app, operation.clone(), &job).await {
                Ok(()) => return Ok(true),
                Err(result) => result,
            }
        } else {
            crate::functions::intake::run_intake(state, app, operation.clone(), &job).await
        };
        finish_function(state, app, job.job_id, result).await?;
        return Ok(true);
    }
    let _write = crate::database_lock(state, app).await;
    if crate::maintenance::pause(&state.data_root, app).is_some() {
        return Ok(false);
    }
    let state = state.clone();
    let app = app.to_owned();
    tokio::task::spawn_blocking(move || {
        let (_operation, _write) = (operation, _write);
        run_one_blocking(&state, &app)
    })
    .await?
}

pub(super) async fn claim_function(state: &AppState, app: &str) -> Result<Option<IntakeEvent>> {
    let _write = crate::database_lock(state, app).await;
    if crate::maintenance::pause(&state.data_root, app).is_some() {
        return Ok(None);
    }
    let path = crate::layout::database(&state.data_root, app);
    let needs_work = tokio::task::spawn_blocking(move || -> Result<bool> {
        let Some(connection) = crate::app_db::read_optional(&path)? else { return Ok(false) };
        if !has_function_jobs(&connection)? {
            return Ok(false);
        }
        Ok(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM __konae_intake_jobs WHERE action='' AND state IN ('pending','leased'))",
            [],
            |row| row.get(0),
        )?)
    })
    .await??;
    if !needs_work {
        return Ok(None);
    }
    write_intake(state, app, (), claim_in_transaction).await
}

fn claim_in_transaction(transaction: &rusqlite::Transaction<'_>) -> Result<Option<IntakeEvent>> {
    let now = crate::now_ms() as i64;
    transaction.execute(
        "UPDATE __konae_intake_jobs SET state='pending',leased_until=NULL
         WHERE action='' AND state='leased' AND attempts<3 AND version_id IN
           (SELECT id FROM __konae_intake_versions WHERE source_id GLOB 'files:*')",
        [],
    )?;
    transaction.execute(
        "UPDATE __konae_intake_function_jobs SET outcome='uncertain',reason='The Kernel stopped before recording the Function outcome.',finished_at=?1
         WHERE job_id IN (SELECT id FROM __konae_intake_jobs WHERE action='' AND state='leased')",
        [now],
    )?;
    transaction.execute(
        "UPDATE __konae_intake_jobs SET state='failed',leased_until=NULL WHERE action='' AND state='leased'",
        [],
    )?;
    let job = transaction.query_row(
        "SELECT j.id,f.function_name,f.release_id,v.id,v.source_id,v.source_version,v.path,v.sha256,v.size,v.created_at,j.input,j.consumer_id
         FROM __konae_intake_jobs j JOIN __konae_intake_function_jobs f ON f.job_id=j.id JOIN __konae_intake_versions v ON v.id=j.version_id
         WHERE j.id=(
           SELECT id FROM __konae_intake_jobs
           WHERE action='' AND state IN ('pending','leased') AND next_attempt_at<=?1
             AND (leased_until IS NULL OR leased_until<?1)
           ORDER BY next_attempt_at,created_at,id LIMIT 1
         )",
        [now],
        |row| Ok(IntakeEvent {
            job_id: row.get(0)?,
            consumer_id: row.get(11)?,
            function: row.get(1)?,
            release_id: row.get(2)?,
            version_id: row.get(3)?,
            source_id: row.get(4)?,
            source_version: row.get(5)?,
            path: row.get(6)?,
            sha256: row.get(7)?,
            size: row.get(8)?,
            accepted_at: row.get(9)?,
            body: match row.get::<_, String>(10)?.as_str() {
                "{}" => IntakeBody::File,
                r#"{"event":"email"}"# => IntakeBody::Email,
                _ => return Err(rusqlite::Error::FromSqlConversionFailure(
                    10, rusqlite::types::Type::Text,
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "Unknown Intake event type.").into(),
                )),
            },
        }),
    ).optional()?;
    if let Some(job) = &job {
        transaction
            .execute("UPDATE __konae_intake_jobs SET state='leased',attempts=attempts+1 WHERE id=?1", [&job.job_id])?;
        transaction.execute(
            "UPDATE __konae_intake_function_jobs SET started_at=?1 WHERE job_id=?2",
            params![now, job.job_id],
        )?;
    }
    Ok(job)
}

fn requeue_unstarted(transaction: &rusqlite::Transaction<'_>, job: &str, reason: &str) -> Result<bool> {
    let attempts: i64 = transaction
        .query_row(
            "SELECT attempts FROM __konae_intake_jobs WHERE id=?1 AND action='' AND state='leased'",
            [job],
            |row| row.get(0),
        )
        .optional()?
        .context("The file intake Function attempt is no longer active.")?;
    if attempts >= MAX_UNSTARTED_ATTEMPTS {
        return Ok(false);
    }
    transaction.execute(
        "UPDATE __konae_intake_jobs SET state='pending',leased_until=NULL,next_attempt_at=?1 WHERE id=?2",
        params![crate::now_ms() as i64 + retry_after(attempts), job],
    )?;
    transaction.execute(
        "UPDATE __konae_intake_function_jobs SET started_at=NULL,reason=?1 WHERE job_id=?2",
        params![reason, job],
    )?;
    Ok(true)
}

fn retry_computation(tx: &rusqlite::Transaction<'_>, job: &str, now: i64) -> Result<bool> {
    Ok(tx.execute(
        "UPDATE __konae_intake_jobs SET state='pending',leased_until=NULL,
           next_attempt_at=?2+CASE attempts WHEN 1 THEN 1500 ELSE 5000 END
         WHERE id=?1 AND action='' AND state='leased' AND attempts<3 AND version_id IN
           (SELECT id FROM __konae_intake_versions WHERE source_id GLOB 'files:*')",
        params![job, now],
    )? == 1)
}

async fn finish_function(state: &AppState, app: &str, job: String, result: IntakeResult) -> Result<()> {
    let _write = crate::database_lock(state, app).await;
    write_intake(state, app, (), move |transaction| {
        if matches!(&result, IntakeResult::Failed(None | Some(429 | 500..=599), _) | IntakeResult::Uncertain(_, _))
            && retry_computation(transaction, &job, crate::now_ms() as i64)?
        {
            return Ok(());
        }
        let (job_state, outcome, status, reason) = match result {
            IntakeResult::Computed(_) => anyhow::bail!("Unexpected derivative result."),
            IntakeResult::NotStarted(reason) if requeue_unstarted(transaction, &job, &reason)? => return Ok(()),
            IntakeResult::NotStarted(reason) => ("failed", "failed", None, Some(reason)),
            IntakeResult::Done(status) => ("done", "done", Some(status), None),
            IntakeResult::Blocked(reason) => ("failed", "blocked", None, Some(reason)),
            IntakeResult::Uncertain(status, reason) => ("failed", "uncertain", status, Some(reason)),
            IntakeResult::Failed(status, reason) => ("failed", "failed", status, Some(reason)),
        };
        let changed = transaction.execute(
            "UPDATE __konae_intake_jobs SET state=?1,leased_until=NULL WHERE id=?2 AND action='' AND state='leased'",
            params![job_state, job],
        )?;
        anyhow::ensure!(changed == 1, "The file intake Function attempt is no longer active.");
        transaction.execute(
            "UPDATE __konae_intake_function_jobs SET outcome=?1,status=?2,reason=?3,finished_at=?4 WHERE job_id=?5",
            params![outcome, status, reason, crate::now_ms() as i64, job],
        )?;
        Ok(())
    })
    .await
}

pub(super) async fn write_intake<T: Send + 'static>(
    state: &AppState,
    app: &str,
    local_guards: impl Send + 'static,
    write: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T> + Send + 'static,
) -> Result<T> {
    if let Some(database) = state.app_recovery.database(app) {
        return database.write(write).await;
    }
    let path = crate::layout::database(&state.data_root, app);
    tokio::task::spawn_blocking(move || {
        let _guards = local_guards;
        let mut connection = crate::app_recovery::open_read_write(&path)?;
        let transaction = connection.transaction()?;
        let result = write(&transaction)?;
        transaction.commit()?;
        Ok(result)
    })
    .await?
}

fn has_function_jobs(connection: &Connection) -> rusqlite::Result<bool> {
    crate::exact_table_exists(connection, "__konae_intake_function_jobs")
}

fn run_one_blocking(state: &AppState, app: &str) -> Result<bool> {
    let path = crate::layout::database(&state.data_root, app);
    if !path.is_file() {
        return Ok(false);
    }
    let connection = crate::app_db::open(&path)?;
    let internal = connection.kernel_effect_token();
    let transaction = connection.unchecked_transaction()?;
    crate::app_data::with_kernel_effect_access(&internal, || super::accept::ensure_schema(&transaction))?;
    let now = crate::now_ms() as i64;
    type JobRow = (String, String, String, String, String, String);
    let job: Option<JobRow> = crate::app_data::with_kernel_effect_access(
        &internal,
        || -> rusqlite::Result<Option<JobRow>> {
            transaction.query_row(
            "SELECT j.id,j.version_id,j.consumer_id,j.action,j.input,j.action_json FROM __konae_intake_jobs j WHERE j.action<>'' AND j.state IN ('pending','leased') AND j.next_attempt_at<=?1 AND (j.leased_until IS NULL OR j.leased_until<?1) ORDER BY j.next_attempt_at,j.created_at,j.id LIMIT 1",
            [now], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
).optional()
        },
    )?;
    let Some((job_id, version_id, consumer_id, action_name, saved_input, saved_action)) = job else {
        return Ok(false);
    };
    crate::app_data::with_kernel_effect_access(&internal, || {
        transaction.execute(
            "UPDATE __konae_intake_jobs SET state='leased',leased_until=?1,attempts=attempts+1 WHERE id=?2",
            params![now + LEASE_MS, job_id],
        )
    })?;
    transaction.commit()?;

    let transaction = connection.unchecked_transaction()?;
    let details: (String, String, i64, String) = crate::app_data::with_kernel_effect_access(&internal, || {
        transaction.query_row(
            "SELECT path,sha256,size,source_id FROM __konae_intake_versions WHERE id=?1",
            [&version_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
    })?;
    let mut input: Value = serde_json::from_str(&saved_input)?;
    let object = input.as_object_mut().context("File intake consumer input must be an object.")?;
    object.insert("versionId".into(), json!(version_id));
    object.insert("sourceId".into(), json!(details.3));
    object.insert("path".into(), json!(details.0));
    object.insert("sha256".into(), json!(details.1));
    object.insert("size".into(), json!(details.2));
    let action: crate::actions::ActionDefinition =
        serde_json::from_str(&saved_action).context("The accepted file intake action cannot be read.")?;
    super::accept::validate_consumer_action(&consumer_id, &action_name, &action)?;
    let accepted = action.input_keys().collect::<std::collections::HashSet<_>>();
    input.as_object_mut().expect("validated object").retain(|key, _| accepted.contains(key.as_str()));
    let bindings = crate::resolve_bindings(&action, &input, None).map_err(anyhow::Error::msg)?;
    crate::run_mutation_on_connection(&transaction, &action, bindings)?;
    crate::app_data::with_kernel_effect_access(&internal, || -> rusqlite::Result<()> {
        transaction.execute(
            "INSERT INTO __konae_intake_effects(version_id,consumer_id,job_id,committed_at) VALUES(?1,?2,?3,?4) ON CONFLICT(version_id,consumer_id) DO NOTHING",
            params![version_id,consumer_id,job_id,now],
        )?;
        transaction.execute("UPDATE __konae_intake_jobs SET state='done',leased_until=NULL WHERE id=?1", [&job_id])?;
        Ok(())
    })?;
    transaction.commit()?;
    Ok(true)
}

pub(super) async fn defer_retry(state: &AppState, app: &str) -> Result<()> {
    let _operation = state.copies.operations.read().await;
    let _write = crate::database_lock(state, app).await;
    write_intake(state, app, (), |transaction| {
        let leased = crate::query_rows(
            transaction,
            "SELECT id,attempts FROM __konae_intake_jobs WHERE action<>'' AND state='leased'",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )?;
        for (job, attempts) in leased {
            transaction.execute(
                "UPDATE __konae_intake_jobs SET state='pending',leased_until=NULL,next_attempt_at=?1 WHERE id=?2",
                params![crate::now_ms() as i64 + retry_after(attempts), job],
            )?;
        }
        Ok(())
    })
    .await
}

pub(crate) fn check_pending(connection: &Connection) -> Result<()> {
    let exists: bool = crate::exact_table_exists(connection, "__konae_intake_jobs")?;
    if !exists {
        return Ok(());
    }
    let mut statement = connection.prepare(
        "SELECT consumer_id,action_json FROM __konae_intake_jobs WHERE action<>'' AND state IN ('pending','leased')",
    )?;
    let jobs = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    for job in jobs {
        let (consumer, raw) = job?;
        let action: crate::actions::ActionDefinition = serde_json::from_str(&raw)?;
        connection.prepare(&action.statement).with_context(|| {
            format!("Pending file intake consumer {consumer} no longer prepares against schema.sql.")
        })?;
    }
    Ok(())
}

pub(crate) fn prepare_transfer(state: &AppState, app: &str) -> Result<()> {
    let path = crate::layout::database(&state.data_root, app);
    if !path.is_file() {
        return Ok(());
    }
    let connection = crate::app_recovery::open_read_write(&path)?;
    let exists: bool = crate::exact_table_exists(&connection, "__konae_intake_jobs")?;
    if exists {
        let active: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM __konae_intake_jobs WHERE state='leased' AND (action='' OR leased_until>?1))",
            [crate::now_ms() as i64],
            |row| row.get(0),
        )?;
        anyhow::ensure!(!active, "File intake has an active consumer lease; try the transfer again after it finishes.");
    }
    Ok(())
}

pub(crate) fn pause_export(path: &std::path::Path) -> Result<()> {
    let mut connection = crate::app_recovery::open_read_write(path)?;
    let exists: bool = crate::exact_table_exists(&connection, "__konae_intake_jobs")?;
    if exists {
        let transaction = connection.transaction()?;
        if has_function_jobs(&transaction)? {
            transaction.execute(
                "UPDATE __konae_intake_function_jobs SET
                    outcome=CASE WHEN started_at IS NULL THEN 'paused' ELSE 'uncertain' END,
                    reason=CASE WHEN started_at IS NULL THEN 'The accepted release is unavailable after transfer.' ELSE 'The Function outcome is unconfirmed at transfer.' END,
                    finished_at=?1
                 WHERE job_id IN (SELECT id FROM __konae_intake_jobs WHERE action='' AND state IN ('pending','leased'))",
                [crate::now_ms() as i64],
            )?;
            transaction.execute(
                "UPDATE __konae_intake_jobs SET state='failed',leased_until=NULL WHERE action='' AND state IN ('pending','leased')",
                [],
            )?;
        }
        transaction.execute(
            "UPDATE __konae_intake_jobs SET state='pending',leased_until=NULL WHERE action<>'' AND state='leased'",
            [],
        )?;
        transaction.commit()?;
    }
    Ok(())
}

pub(crate) fn resume_import(path: &std::path::Path) -> Result<()> {
    pause_export(path)
}

#[test]
fn retry_only_pure_files_jobs_with_a_bounded_delay() {
    let mut db = Connection::open_in_memory().unwrap();
    let tx = db.transaction().unwrap();
    super::accept::ensure_schema(&tx).unwrap();
    tx.execute_batch(super::accept::FUNCTION_JOBS_SCHEMA).unwrap();
    for (id, source) in [("photo", "files:inbox"), ("device", "ftps:scanner")] {
        tx.execute("INSERT INTO __konae_intake_versions VALUES (?1,?2,1,'test.pdf','hash',12,0)", params![id, source])
            .unwrap();
        tx.execute("INSERT INTO __konae_intake_jobs VALUES (?1,?1,'consume','','{}','{}','leased',1,0,NULL,0)", [id])
            .unwrap();
        tx.execute(
            "INSERT INTO __konae_intake_function_jobs(job_id,function_name,release_id) VALUES (?1,'read','release')",
            [id],
        )
        .unwrap();
    }
    assert!(!retry_computation(&tx, "device", 100).unwrap());
    assert!(retry_computation(&tx, "photo", 100).unwrap());
    let due = || {
        tx.query_row("SELECT next_attempt_at FROM __konae_intake_jobs WHERE id='photo'", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(due(), 1600);
    tx.execute("UPDATE __konae_intake_jobs SET state='leased', attempts=2 WHERE id='photo'", []).unwrap();
    assert!(retry_computation(&tx, "photo", 200).unwrap());
    assert_eq!(due(), 5200);
    tx.execute("UPDATE __konae_intake_jobs SET state='leased', attempts=3 WHERE id='photo'", []).unwrap();
    assert!(!retry_computation(&tx, "photo", 300).unwrap());
}
