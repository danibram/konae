use std::time::Duration;

use crate::*;

use super::{Attempt, Claimed, ExecutionMode, LEASE_MS, OUTBOX_PAGE, StoredResponse, mode_key, now, stored_error};

pub(crate) fn prepare_transfer(state: &AppState, app: &str) -> Result<()> {
    let database = crate::layout::database(&state.data_root, app);
    if !database.is_file() {
        return Ok(());
    }
    let connection = crate::app_recovery::open_read_only(&database)?;
    if !crate::table_exists(&connection, "__konae_calls")? {
        return Ok(());
    }
    let in_flight: Option<String> = connection.query_row(
        "SELECT id FROM __konae_calls WHERE leased_until >= ?1
         AND (state = 'pending' OR then_state = 'processing') ORDER BY leased_until LIMIT 1",
        [now()],
        |row| row.get(0),
    ).optional()?;
    anyhow::ensure!(
        in_flight.is_none(),
        "App transfer is blocked while Call {} has an in-flight attempt. Keep the app in maintenance and retry after the attempt finishes.",
        in_flight.as_deref().unwrap_or_default()
    );
    Ok(())
}

pub(super) fn app_connection(data_root: &Path, app_id: &str) -> Result<crate::app_recovery::ProtectedConnection> {
    let path = crate::layout::database(data_root, app_id);
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    let db = crate::app_recovery::open_read_write(&path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(include_str!("../calls-app.sql"))?;
    Ok(db)
}

pub(crate) fn resume_import(database: &Path, app: &str) -> Result<()> {
    let db = crate::app_recovery::open_read_write(database)?;
    if crate::table_exists(&db, "__konae_calls")? {
        db.execute(
            "UPDATE __konae_calls SET deployment=?1 WHERE deployment<>?1",
            [app],
        )?;
    }
    db.verify_read()
}

pub(crate) fn retire_recovered_outcomes(data_root: &Path, app_id: &str) -> Result<()> {
    let path = crate::layout::database(data_root, app_id);
    let db = crate::app_recovery::open_read_write(&path)?;
    if crate::table_exists(&db, "__konae_calls")? {
        db.execute("UPDATE __konae_calls SET state='failed', error='recovery-outcome-unknown', leased_until=NULL,
            then_state=CASE WHEN then_action IS NULL THEN then_state ELSE 'interrupted' END,
            then_message='The process stopped before the external outcome was confirmed.', updated_at=?1
            WHERE state='pending' AND leased_until IS NOT NULL AND execution_mode='live'", [now()])?;
    }
    db.verify_read()
}

pub(super) fn claim(data_root: &Path, app_id: &str) -> Result<Option<Claimed>> {
    let mut db = app_connection(data_root, app_id)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    let claimed = tx.query_row(
        "UPDATE __konae_calls SET leased_until = ?1, attempts = attempts + 1, updated_at = ?2
         WHERE id = (SELECT id FROM __konae_calls WHERE deployment = ?3 AND state = 'pending'
           AND execution_mode = 'live' AND next_attempt_at <= ?2 AND (leased_until IS NULL OR leased_until < ?2)
           ORDER BY next_attempt_at, created_at, rowid LIMIT 1)
         RETURNING id, deployment, action, release, declaration, continuation, input, attempts, leased_until, traceparent",
        rusqlite::params![at + LEASE_MS, at, app_id],
        claimed_row,
    ).optional()?;
    tx.commit()?;
    Ok(claimed)
}

pub(super) fn claim_recovery(data_root: &Path, app_id: &str, mode: ExecutionMode) -> Result<Option<Claimed>> {
    let mut db = app_connection(data_root, app_id)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    let claimed = tx.query_row(
        "UPDATE __konae_calls SET leased_until=?1, updated_at=?2
         WHERE id=(SELECT id FROM __konae_calls WHERE deployment=?3 AND execution_mode=?4
           AND state IN ('delivered','failed') AND then_state='processing'
           AND (leased_until IS NULL OR leased_until < ?2) ORDER BY updated_at, created_at, rowid LIMIT 1)
         RETURNING id, deployment, action, release, declaration, continuation, input, attempts, leased_until, traceparent,
                   status, error, response_body",
        rusqlite::params![at + LEASE_MS, at, app_id, mode_key(mode)],
        |row| {
            let mut job = claimed_row(row)?;
            job.stored_response = Some(StoredResponse {
                status: row.get::<_, Option<i64>>(10)?.and_then(|value| u16::try_from(value).ok()),
                error: row.get::<_, Option<String>>(11)?.as_deref().and_then(stored_error),
                answer: row.get::<_, Option<Vec<u8>>>(12)?.unwrap_or_default(),
            });
            Ok(job)
        },
    ).optional()?;
    tx.commit()?;
    Ok(claimed)
}

fn claimed_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Claimed> {
    Ok(Claimed {
        id: row.get(0)?,
        deployment: row.get(1)?,
        action: row.get(2)?,
        release: row.get(3)?,
        declaration: serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or(Value::Null),
        continuation: row.get::<_, Option<String>>(5)?.and_then(|value| serde_json::from_str(&value).ok()),
        input: serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or(json!({})),
        attempts: row.get(7)?,
        leased_until: row.get(8)?,
        traceparent: row.get(9)?,
        stored_response: None,
    })
}

pub(super) fn claim_live_work(data_root: &Path, app: &str) -> Result<Option<Claimed>> {
    match claim(data_root, app)? {
        Some(job) => Ok(Some(job)),
        None => claim_recovery(data_root, app, ExecutionMode::Live),
    }
}

pub(super) fn release(data_root: &Path, job: &Claimed, delay_ms: i64, counted: bool, attempt: &Attempt) -> Result<()> {
    let at = now();
    app_connection(data_root, &job.deployment)?.execute(
        "UPDATE __konae_calls SET leased_until = NULL, next_attempt_at = ?1, updated_at = ?2, attempts = attempts - ?3,
           method = COALESCE(?4, method), url = COALESCE(?5, url), status = ?6, error = ?7, answer = ?8
         WHERE id=?9 AND state='pending' AND attempts=?10 AND leased_until=?11 AND leased_until>=?2",
        rusqlite::params![
            at + delay_ms,
            at,
            if counted { 0 } else { 1 },
            attempt.method,
            attempt.url,
            attempt.status,
            attempt.error,
            attempt.excerpt(),
            job.id,
            job.attempts,
            job.leased_until
        ],
    )?;
    Ok(())
}

pub(super) fn finish(data_root: &Path, job: &Claimed, attempt: &Attempt, then: Option<(&str, &str, Option<&str>)>) -> Result<()> {
    let state = if attempt.ok() { "delivered" } else { "failed" };
    let (then_action, then_state, then_message) = match then {
        Some((action, state, message)) => (Some(action), Some(state), message),
        None => (None, None, None),
    };
    app_connection(data_root, &job.deployment)?.execute(
        "UPDATE __konae_calls SET state = ?1, leased_until = NULL, updated_at = ?2, method = COALESCE(?3, method),
           url = COALESCE(?4, url), status = ?5, error = ?6, answer = ?7, then_action = ?8, then_state = ?9, then_message = ?10
         WHERE id=?11 AND state='pending' AND attempts=?12 AND leased_until=?13 AND leased_until>=?2",
        rusqlite::params![
            state,
            now(),
            attempt.method,
            attempt.url,
            attempt.status,
            attempt.error,
            attempt.excerpt(),
            then_action,
            then_state,
            then_message,
            job.id,
            job.attempts,
            job.leased_until
        ],
    )?;
    Ok(())
}

pub(super) fn store_response(data_root: &Path, job: &Claimed, attempt: &Attempt) -> Result<Option<i64>> {
    let at = now();
    let leased_until = at + LEASE_MS;
    let state = if attempt.ok() { "delivered" } else { "failed" };
    let changed = app_connection(data_root, &job.deployment)?.execute(
        "UPDATE __konae_calls SET state=?1, method=?2, url=?3, status=?4, error=?5, answer=?6, response_body=?7,
           then_action=COALESCE(then_action, ?8), then_state='processing', leased_until=?9, updated_at=?10
         WHERE id=?11 AND deployment=?12 AND release=?13 AND state='pending' AND attempts=?14 AND leased_until=?15 AND leased_until>=?10",
        rusqlite::params![state, attempt.method, attempt.url, attempt.status, attempt.error, attempt.excerpt(), attempt.answer,
            job.continuation.as_ref().and_then(|value| value["action"].as_str()), leased_until, at, job.id, job.deployment, job.release, job.attempts, job.leased_until],
    )?;
    Ok((changed == 1).then_some(leased_until))
}

pub(super) fn read_outbox(data_root: &Path, deployment: &str, before: i64) -> Result<Value> {
    let Some(db) = crate::app_db::read_optional(&crate::layout::database(data_root, deployment))? else {
        return Ok(json!({"calls": [], "nextCursor": null}));
    };
    let mut query = db.prepare(
        "SELECT rowid, id, action, state, attempts, method, url, status, error, answer, then_action, then_state, then_message,
                created_at, updated_at, next_attempt_at
         FROM __konae_calls WHERE deployment = ?1 AND rowid < ?2 ORDER BY rowid DESC LIMIT ?3",
    )?;
    let rows = query
        .query_map(rusqlite::params![deployment, before, OUTBOX_PAGE + 1], |row| {
            let state: String = row.get(3)?;
            let then_action: Option<String> = row.get(10)?;
            Ok((
                row.get::<_, i64>(0)?,
                json!({
                    "callId": row.get::<_, String>(1)?,
                    "action": row.get::<_, String>(2)?,
                    "state": state,
                    "attempts": row.get::<_, i64>(4)?,
                    "method": row.get::<_, Option<String>>(5)?,
                    "url": row.get::<_, Option<String>>(6)?,
                    "status": row.get::<_, Option<i64>>(7)?,
                    "error": row.get::<_, Option<String>>(8)?,
                    "answer": row.get::<_, Option<String>>(9)?,
                    "then": then_action.map(|action| json!({"action": action, "state": row.get::<_, Option<String>>(11).ok().flatten(), "message": row.get::<_, Option<String>>(12).ok().flatten()})),
                    "createdAt": row.get::<_, i64>(13)?,
                    "updatedAt": row.get::<_, i64>(14)?,
                    "nextAttemptAt": if state == "pending" { Some(row.get::<_, i64>(15)?) } else { None },
                }),
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() as i64 > OUTBOX_PAGE;
    let page: Vec<_> = rows.into_iter().take(OUTBOX_PAGE as usize).collect();
    let next = if more { page.last().map(|(rowid, _)| rowid.to_string()) } else { None };
    Ok(json!({"calls": page.into_iter().map(|(_, call)| call).collect::<Vec<_>>(), "nextCursor": next}))
}
