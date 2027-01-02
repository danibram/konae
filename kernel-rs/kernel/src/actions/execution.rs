use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, params_from_iter, types::Value as SqlValue};
use serde_json::{Value, json};

use super::results::bounded_object;
use crate::{
    ActionDefinition, ActionLock,
    actions::{QUERY_RESULT_TOO_LARGE, ResultBudget, ResultTooLarge, bounded_row, bounded_rows},
    app_db, notify,
};

pub struct Ran {
    pub answer: Value,
    pub rows: Vec<serde_json::Map<String, Value>>,
    pub notify_intent: Option<String>,
    pub sqlite: std::time::Duration,
    pub(crate) recovered_slot: Option<(u64, i64)>,
}

impl Ran {
    pub fn changed(&self, now: u64) -> notify::Changed<'_> {
        notify::Changed { count: self.answer["changes"].as_u64().unwrap_or(0), rows: &self.rows, now }
    }
}

pub(crate) enum SqlExecution {
    Standard,
    QueryForResponse,
    MutationWithEffects(notify::MutationContext),
    ScheduledMutation { slot: crate::schedule::Slot, effects: Option<notify::MutationContext> },
}

impl ActionLock {
    pub(crate) async fn run_sql(
        &self,
        state: &crate::AppState,
        action: &ActionDefinition,
        params: Vec<SqlValue>,
        permit: crate::limits::StatementPermit,
        execution: SqlExecution,
    ) -> Result<Ran> {
        let effects = match &execution {
            SqlExecution::MutationWithEffects(context) => Some(context),
            SqlExecution::ScheduledMutation { effects, .. } => effects.as_ref(),
            _ => None,
        };
        let wakes = if let Some(context) = effects {
            crate::installation::app_wakes::reserve_mutation(state, &context.app, action).await?
        } else {
            Vec::new()
        };
        self.run_blocking(action, params, Some(permit), execution, wakes).await
    }

    #[cfg(test)]
    pub(crate) async fn run_sql_unmetered(&self, action: &ActionDefinition, params: Vec<SqlValue>) -> Result<Ran> {
        self.run_blocking(action, params, None, SqlExecution::Standard, Vec::new()).await
    }

    async fn run_blocking(
        &self,
        action: &ActionDefinition,
        params: Vec<SqlValue>,
        permit: Option<crate::limits::StatementPermit>,
        execution: SqlExecution,
        wakes: Vec<crate::installation::app_wakes::Reservation>,
    ) -> Result<Ran> {
        let lock = self.clone();
        let action = action.clone();
        tokio::task::spawn_blocking(move || {
            let (_permit, _wakes) = (permit, wakes);
            execute_sql(lock.path(), &action, params, execution)
        })
        .await?
    }
}

fn execute_sql(path: &Path, action: &ActionDefinition, params: Vec<SqlValue>, execution: SqlExecution) -> Result<Ran> {
    match (action.kind.as_str(), execution) {
        ("query", mode) => {
            let (rows, sqlite) = read_query(path, action, params, matches!(mode, SqlExecution::QueryForResponse))?;
            Ok(Ran { answer: rows.into(), rows: Vec::new(), notify_intent: None, sqlite, recovered_slot: None })
        }
        (_, SqlExecution::MutationWithEffects(context)) => run_mutation(path, action, params, Some(context)),
        (_, SqlExecution::ScheduledMutation { slot, effects }) => {
            run_mutation_transaction(path, action, params, effects, Some(slot))
        }
        _ => run_mutation(path, action, params, None),
    }
}

pub fn run_query(path: &Path, action: &ActionDefinition, params: Vec<SqlValue>) -> Result<Vec<Value>> {
    read_query(path, action, params, false).map(|(rows, _)| rows)
}

fn read_query(
    path: &Path,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
    for_response: bool,
) -> Result<(Vec<Value>, std::time::Duration)> {
    if for_response || crate::app_recovery::protects_path(path) {
        let connection = if for_response {
            crate::app_recovery::open_read_for_response(path)?
        } else {
            crate::app_recovery::open_read_only(path)?
        };
        crate::app_data::restrict_app_database(&connection, Default::default())?;
        if for_response {
            crate::app_data::arm_deadline(&connection)?;
        }
        let result = timed_rows(|| query_protected(&connection, action, params))?;
        if !for_response {
            connection.verify_read()?;
        }
        return Ok(result);
    }
    let connection = app_db::open(path)?;
    timed_rows(|| run_query_on_connection(&connection, action, params))
}

fn timed_rows(query: impl FnOnce() -> Result<Vec<Value>>) -> Result<(Vec<Value>, std::time::Duration)> {
    let started = std::time::Instant::now();
    Ok((query()?, started.elapsed()))
}

pub(super) fn query_protected(
    connection: &crate::app_recovery::ProtectedConnection,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
) -> Result<Vec<Value>> {
    if let Some((search, binding)) = super::search::read(action, "<query>")? {
        return super::search::query_protected(connection, search, binding, params, |connection, params| {
            query_rows(connection, action, params)
        });
    }
    query_rows(connection, action, params)
}

pub fn run_query_on_connection(
    connection: &Connection,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
) -> Result<Vec<Value>> {
    if let Some((search, binding)) = super::search::read(action, "<query>")? {
        return super::search::query(connection, search, binding, params, |connection, params| {
            query_rows(connection, action, params)
        });
    }
    query_rows(connection, action, params)
}

pub(super) fn query_snapshot(connection: &Connection, action: &ActionDefinition, params: Vec<SqlValue>) -> Result<Ran> {
    let (rows, sqlite) = timed_rows(|| query_rows(connection, action, params))?;
    Ok(Ran { answer: rows.into(), rows: Vec::new(), notify_intent: None, sqlite, recovered_slot: None })
}

fn query_rows(connection: &Connection, action: &ActionDefinition, params: Vec<SqlValue>) -> Result<Vec<Value>> {
    let mut statement = connection.prepare_cached(&action.statement)?;
    let names = statement.column_names().into_iter().map(str::to_owned).collect::<Vec<_>>();
    let mut budget = ResultBudget::default();
    bounded_rows(statement.query_map(params_from_iter(params), |row| {
        bounded_row(row, &names, &mut budget)?
            .ok_or_else(|| rusqlite::Error::ToSqlConversionFailure(Box::new(ResultTooLarge)))
    })?)
}

pub fn run_mutation(
    path: &Path,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
    notify_context: Option<notify::MutationContext>,
) -> Result<Ran> {
    run_mutation_transaction(path, action, params, notify_context, None)
}

fn run_mutation_transaction(
    path: &Path,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
    notify_context: Option<notify::MutationContext>,
    slot: Option<crate::schedule::Slot>,
) -> Result<Ran> {
    use crate::app_data::with_kernel_effect_access;

    let mut connection = app_db::open(path)?;
    let internal_access = connection.kernel_effect_token();
    let transaction = connection.transaction()?;
    if let Some(slot) = &slot
        && let Some(receipt) = with_kernel_effect_access(&internal_access, || slot.previous_receipt(&transaction))?
    {
        return Ok(Ran {
            answer: json!({"changes": receipt.changes}),
            rows: Vec::new(),
            notify_intent: receipt.notify_intent,
            sqlite: std::time::Duration::ZERO,
            recovered_slot: Some((receipt.at, receipt.number)),
        });
    }
    #[cfg(all(feature = "testing", target_os = "linux"))]
    let cut = std::env::var("KONAE_TEST_POWER_CUT").ok().filter(|phase| {
        matches!(phase.as_str(), "before" | "after")
            && params.first() == Some(&SqlValue::Text(format!("power-cut-{phase}")))
    });
    let ran = run_mutation_effects_on_connection(&transaction, &internal_access, action, params, notify_context)?;
    if let Some(slot) = slot {
        with_kernel_effect_access(&internal_access, || slot.record(&transaction, &ran))?;
    }
    #[cfg(all(feature = "testing", target_os = "linux"))]
    if cut.as_deref() == Some("before") {
        transaction.cache_flush()?;
        pause_for_power_cut("before")?;
    }
    transaction.commit()?;
    #[cfg(all(feature = "testing", target_os = "linux"))]
    if cut.as_deref() == Some("after") {
        pause_for_power_cut("after")?;
    }
    Ok(ran)
}

#[cfg(all(feature = "testing", target_os = "linux"))]
fn pause_for_power_cut(phase: &str) -> Result<()> {
    eprintln!("KONAE_POWER_CUT {phase} commit");
    std::thread::sleep(std::time::Duration::from_secs(30));
    anyhow::bail!("Power test controller did not stop the VM.")
}

pub fn run_mutation_on_connection(
    connection: &Connection,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
) -> Result<Ran> {
    let sqlite_started = std::time::Instant::now();
    let mut columns = action.notify.as_ref().map(|_| notify::returning("", action)).unwrap_or_default();
    if let Some(issue) = &action.issue {
        for column in &issue.snapshot {
            if !columns.contains(column) {
                columns.push(column.clone());
            }
        }
    }
    let mut rows = Vec::new();
    let mut budget = ResultBudget::default();
    let changes = if columns.is_empty() {
        connection.prepare_cached(&action.statement)?.execute(params_from_iter(params))? as u64
    } else {
        let mut statement = connection.prepare_cached(&notify::with_returning(&action.statement, &columns))?;
        let mut cursor = statement.query(params_from_iter(params))?;
        let mut serialized_bytes = 2usize;

        while let Some(row) = cursor.next()? {
            if rows.len() < notify::MAX_RETURNED_ROWS {
                let object = bounded_object(row, &columns, &mut budget)?
                    .ok_or_else(|| anyhow::anyhow!("{QUERY_RESULT_TOO_LARGE}"))?;
                serialized_bytes = serialized_bytes
                    .saturating_add(usize::from(!rows.is_empty()))
                    .saturating_add(serde_json::to_vec(&object)?.len());
                if serialized_bytes > 2 * 1024 * 1024 {
                    anyhow::bail!("{QUERY_RESULT_TOO_LARGE}");
                }
                rows.push(object);
            }
        }
        drop(cursor);
        drop(statement);
        connection.changes()
    };
    let last_insert_id = connection.last_insert_rowid();
    Ok(Ran {
        answer: json!({"changes": changes, "lastInsertId": last_insert_id}),
        rows,
        notify_intent: None,
        sqlite: sqlite_started.elapsed(),
        recovered_slot: None,
    })
}

pub(crate) fn run_mutation_effects_on_connection(
    connection: &rusqlite::Transaction<'_>,
    internal_access: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
    notify_context: Option<notify::MutationContext>,
) -> Result<Ran> {
    let mut ran = run_mutation_on_connection(connection, action, params)?;
    let context = notify_context;
    if action.notify.is_some() && ran.answer["changes"].as_u64().unwrap_or(0) > 0 {
        let context =
            context.clone().ok_or_else(|| anyhow::anyhow!("A notify mutation requires its app execution context."))?;
        let id = uuid::Uuid::new_v4().to_string();
        let effect = notify::IntentEffect::new(id.clone(), action, context, &ran)?;
        crate::app_data::with_kernel_effect_access(internal_access, || {
            crate::execution::prepare_effect(connection, &effect)
        })?;
        ran.notify_intent = Some(id);
    }
    if action.issue.is_some() && ran.answer["changes"].as_u64().unwrap_or(0) > 0 {
        let context =
            context.ok_or_else(|| anyhow::anyhow!("A Documents issue requires its app execution context."))?;
        if let Some(effect) = crate::documents::IssueEffect::from_mutation(
            action,
            crate::documents::MutationContext {
                app: context.app,
                release: context.release,
                action: context.action,
                input: context.input,
                at: context.at,
                read_rule: context
                    .documents_rule
                    .ok_or_else(|| anyhow::anyhow!("The Documents download rule is unavailable."))?,
            },
            &ran,
        )? {
            crate::app_data::with_kernel_effect_access(internal_access, || {
                crate::execution::prepare_effect(connection, &effect)
            })?;
        }
    }
    Ok(ran)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::{Future, poll_fn},
        task::Poll,
        time::Duration,
    };
    use tokio::sync::oneshot;

    #[test]
    fn cancelled_request_keeps_the_database_locked_until_sql_finishes() {
        let runtime =
            tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
        runtime.block_on(async {
            let root = std::env::temp_dir().join(format!("konae-action-cancel-{}", uuid::Uuid::new_v4()));
            let state = crate::AppState::for_test(&root);
            let app = "waiting";
            let path = crate::database_path(&state, app);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            crate::initialize_database(&path).unwrap();
            Connection::open(&path).unwrap().execute_batch("CREATE TABLE notes(body TEXT)").unwrap();
            let action: ActionDefinition = serde_json::from_value(json!({
                "kind": "mutation", "access": "anonymous", "bindings": [],
                "statement": "INSERT INTO notes VALUES ('wrote')" }))
            .unwrap();
            let (started, running) = oneshot::channel();
            let (release, queued) = oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                queued.blocking_recv().unwrap();
            });
            running.await.unwrap();
            {
                let lock = crate::action_lock(&state, app, &action.kind).await;
                let permit = state.guards.statement_permit(app).await.unwrap();
                let run = lock.run_sql(&state, &action, Vec::new(), permit, SqlExecution::Standard);
                tokio::pin!(run);
                poll_fn(|cx| {
                    assert!(run.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
            }
            let waiting = tokio::time::timeout(Duration::from_millis(30), crate::database_lock(&state, app)).await;
            release.send(()).unwrap();
            blocker.await.unwrap();
            assert!(waiting.is_err());
            let _database = crate::database_lock(&state, app).await;
            let rows: i64 =
                Connection::open(&path).unwrap().query_row("SELECT count(*) FROM notes", [], |row| row.get(0)).unwrap();
            assert_eq!(rows, 1);
            std::fs::remove_dir_all(root).unwrap();
        });
    }
}
