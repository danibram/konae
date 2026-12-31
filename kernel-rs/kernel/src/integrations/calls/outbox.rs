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
    let in_flight: Option<String> = connection
        .query_row(
            "SELECT id FROM __konae_calls WHERE leased_until >= ?1
         AND (state = 'pending' OR then_state = 'processing') ORDER BY leased_until LIMIT 1",
            [now()],
            |row| row.get(0),
        )
        .optional()?;
    anyhow::ensure!(
        in_flight.is_none(),
        "App transfer is blocked while Call {} has an in-flight attempt. Keep the app in maintenance and retry after the attempt finishes.",
        in_flight.as_deref().unwrap_or_default()
    );
    Ok(())
}

pub(crate) fn install_outbox(db: &Connection) -> rusqlite::Result<()> {
    let release_columns = "  release TEXT NOT NULL DEFAULT '',
  declaration TEXT NOT NULL DEFAULT '{}',
  continuation TEXT,
";
    db.execute_batch(&format!(include_str!("../calls.sql"), table = "__konae_calls", release_columns = release_columns))
}

pub(super) fn app_connection(data_root: &Path, app_id: &str) -> Result<crate::app_recovery::ProtectedConnection> {
    let path = crate::layout::database(data_root, app_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let db = crate::app_recovery::open_read_write(&path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    install_outbox(&db)?;
    Ok(db)
}

pub(crate) fn resume_import(database: &Path, app: &str) -> Result<()> {
    let db = crate::app_recovery::open_read_write(database)?;
    if crate::table_exists(&db, "__konae_calls")? {
        db.execute("UPDATE __konae_calls SET deployment=?1 WHERE deployment<>?1", [app])?;
    }
    db.verify_read()
}

pub(crate) fn retire_recovered_outcomes(data_root: &Path, app_id: &str) -> Result<()> {
    let path = crate::layout::database(data_root, app_id);
    let incomplete = {
        let db = crate::app_recovery::open_read_only(&path)?;
        let incomplete = crate::table_exists(&db, "__konae_calls")?
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM __konae_calls WHERE state='pending'
                 AND leased_until IS NOT NULL AND execution_mode='live')",
                [],
                |row| row.get::<_, bool>(0),
            )?;
        db.verified_read(incomplete)?
    };
    if !incomplete {
        return Ok(());
    }
    let db = crate::app_recovery::open_read_write(&path)?;
    db.execute(
        "UPDATE __konae_calls SET state='failed', error='recovery-outcome-unknown', leased_until=NULL,
        then_state=CASE WHEN then_action IS NULL THEN then_state ELSE 'interrupted' END,
        then_message='The process stopped before the external outcome was confirmed.', updated_at=?1
        WHERE state='pending' AND leased_until IS NOT NULL AND execution_mode='live'",
        [now()],
    )?;
    db.verify_read()
}

#[cfg(test)]
pub(super) fn claim(data_root: &Path, app_id: &str) -> Result<Option<Claimed>> {
    claim_work(data_root, app_id, None)
}

pub(super) fn claim_recovery(data_root: &Path, app_id: &str, mode: ExecutionMode) -> Result<Option<Claimed>> {
    claim_work(data_root, app_id, Some(mode))
}

fn claim_work(data_root: &Path, app_id: &str, continuation: Option<ExecutionMode>) -> Result<Option<Claimed>> {
    let mut db = app_connection(data_root, app_id)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    let statement = if continuation.is_some() {
        "UPDATE __konae_calls SET leased_until=?1, updated_at=?2
         WHERE id=(SELECT id FROM __konae_calls WHERE deployment=?3 AND execution_mode=?4
           AND state IN ('delivered','failed') AND then_state='processing'
           AND (leased_until IS NULL OR leased_until < ?2) ORDER BY updated_at, created_at, rowid LIMIT 1)
         RETURNING id, deployment, action, release, declaration, continuation, input, attempts, leased_until, traceparent,
                   status, error, response_body"
    } else {
        "UPDATE __konae_calls SET leased_until = ?1, attempts = attempts + 1, updated_at = ?2
         WHERE id = (SELECT id FROM __konae_calls WHERE deployment = ?3 AND state = 'pending'
           AND execution_mode = ?4 AND next_attempt_at <= ?2 AND (leased_until IS NULL OR leased_until < ?2)
           ORDER BY next_attempt_at, created_at, rowid LIMIT 1)
         RETURNING id, deployment, action, release, declaration, continuation, input, attempts, leased_until, traceparent"
    };
    let mode = continuation.unwrap_or(ExecutionMode::Live);
    let claimed = tx
        .query_row(statement, rusqlite::params![at + LEASE_MS, at, app_id, mode_key(mode)], |row| {
            let mut job = claimed_row(row)?;
            if continuation.is_some() {
                job.stored_response = Some(StoredResponse {
                    status: row.get::<_, Option<i64>>(10)?.and_then(|value| u16::try_from(value).ok()),
                    error: row.get::<_, Option<String>>(11)?.as_deref().and_then(stored_error),
                    answer: row.get::<_, Option<Vec<u8>>>(12)?.unwrap_or_default(),
                });
            }
            Ok(job)
        })
        .optional()?;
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
    match claim_work(data_root, app, None)? {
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

pub(super) fn finish(
    data_root: &Path,
    job: &Claimed,
    attempt: &Attempt,
    then: Option<(&str, &str, Option<&str>)>,
) -> Result<()> {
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
            job.leased_until ])?;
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
    if !crate::table_exists(&db, "__konae_calls")? {
        return Ok(json!({"calls": [], "nextCursor": null}));
    }
    Ok(crate::row_page::read(
        &db,
        "SELECT rowid, id, action, state, attempts, method, url, status, error, answer, then_action, then_state, then_message,
                created_at, updated_at, next_attempt_at
         FROM __konae_calls WHERE deployment = ?2 AND rowid < ?1 ORDER BY rowid DESC LIMIT ?3",
        before, deployment, OUTBOX_PAGE, "calls", |row| {
            let state: String = row.get(3)?;
            let then_action: Option<String> = row.get(10)?;
            Ok(json!({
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
            }))
        },
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_that_never_called_a_service_lists_no_calls() {
        let root = std::env::temp_dir().join(format!("konae-outbox-{}", uuid::Uuid::new_v4()));
        let database = crate::layout::database(&root, "app-1");
        std::fs::create_dir_all(database.parent().unwrap()).unwrap();
        Connection::open(&database).unwrap().execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY)").unwrap();
        assert_eq!(read_outbox(&root, "app-1", i64::MAX).unwrap(), json!({"calls": [], "nextCursor": null}));
        std::fs::remove_dir_all(root).unwrap();
    }
}
