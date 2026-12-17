use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, params_from_iter, types::Value as SqlValue};
use serde_json::{Value, json};

use crate::{
    ActionDefinition, ActionLock,
    actions::{
        QUERY_RESULT_TOO_LARGE, ResultBudget, bounded_row,
    },
    app_db, notify,
};
use super::results::bounded_object;

pub struct Ran {
    pub answer: Value,
    pub rows: Vec<serde_json::Map<String, Value>>,
    pub notify_intent: Option<String>,
    pub sqlite: std::time::Duration,
    pub(crate) recovered_slot: Option<(u64, i64)>,
}

impl Ran {
    pub fn changed(&self, now: u64) -> notify::Changed<'_> {
        notify::Changed {
            count: self.answer["changes"].as_u64().unwrap_or(0),
            rows: &self.rows,
            now,
        }
    }
}

pub(crate) enum SqlExecution {
    Standard,
    QueryForResponse,
    MutationWithEffects(notify::MutationContext),
    ScheduledMutation {
        slot: crate::schedule::Slot,
        effects: Option<notify::MutationContext>,
    },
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
    pub(crate) async fn run_sql_unmetered(
        &self,
        action: &ActionDefinition,
        params: Vec<SqlValue>,
    ) -> Result<Ran> {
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
        }).await?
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

pub fn run_query(
    path: &Path,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
) -> Result<Vec<Value>> {
    read_query(path, action, params, false).map(|(rows, _)| rows)
}

fn read_query(
    path: &Path, action: &ActionDefinition, params: Vec<SqlValue>, for_response: bool,
) -> Result<(Vec<Value>, std::time::Duration)> {
    if for_response || crate::app_recovery::protects_path(path) {
        let connection = if for_response {
            crate::app_recovery::open_read_for_response(path)?
        } else {
            crate::app_recovery::open_read_only(path)? };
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
            query_rows(connection, action, params) });
    }
    query_rows(connection, action, params)
}

pub fn run_query_on_connection(
    connection: &Connection,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
) -> Result<Vec<Value>> {
    with_query(connection, action, params, query_rows)
}

fn with_query<T>(
    connection: &Connection,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
    run: impl FnOnce(&Connection, &ActionDefinition, Vec<SqlValue>) -> Result<T>,
) -> Result<T> {
    if let Some((search, binding)) = super::search::read(action, "<query>")? {
        return super::search::query(connection, search, binding, params, |connection, params| {
            run(connection, action, params)
        });
    }
    run(connection, action, params)
}

pub(crate) fn function_query(
    connection: &Connection,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
) -> Result<konae_functions_executor::OperationOutput> {
    use konae_functions_executor::{OperationOutput, QueryRows};
    with_query(connection, action, params, |connection, action, params| {
        let mut statement = connection.prepare_cached(&action.statement)?;
        let names = statement.column_names().into_iter().map(str::to_owned).collect::<Vec<_>>();
        let mut rows = statement.query(params_from_iter(params))?;
        // A JSON map sorts keys and keeps the last value for duplicate column names.
        if !QueryRows::supports(&names) {
            return collect_rows(rows, &names).map(|rows| OperationOutput::Json(Value::Array(rows)));
        }
        let mut budget = ResultBudget::default();
        let row_bytes = super::results::object_overhead(&names);
        let mut cells = Vec::new();
        let mut count = 0;
        while let Some(row) = rows.next()? {
            anyhow::ensure!(count < 1000, "{QUERY_RESULT_TOO_LARGE}");
            anyhow::ensure!(budget.begin_row(row_bytes), "{QUERY_RESULT_TOO_LARGE}");
            for index in 0..names.len() {
                let value = row.get_ref(index)?;
                anyhow::ensure!(budget.spend_value(value), "{QUERY_RESULT_TOO_LARGE}");
                cells.push(super::results::sql_json(value));
            }
            count += 1;
        }
        Ok(OperationOutput::Rows(QueryRows::new(names, cells).expect("one value per column")))
    })
}

fn query_rows(
    connection: &Connection,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
) -> Result<Vec<Value>> {
    let mut statement = connection.prepare_cached(&action.statement)?;
    let names = statement.column_names().into_iter().map(str::to_owned).collect::<Vec<_>>();
    let rows = statement.query(params_from_iter(params))?;
    collect_rows(rows, &names)
}

fn collect_rows(mut rows: rusqlite::Rows<'_>, names: &[String]) -> Result<Vec<Value>> {
    let mut budget = ResultBudget::default();
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        anyhow::ensure!(values.len() < 1000, "{QUERY_RESULT_TOO_LARGE}");
        // bounded_row charges the JSON bytes, including separators, before converting each column.
        let value = bounded_row(row, names, &mut budget)?
            .ok_or_else(|| anyhow::anyhow!("{QUERY_RESULT_TOO_LARGE}"))?;
        values.push(value);
    }
    Ok(values)
}

pub fn run_mutation(path: &Path, action: &ActionDefinition, params: Vec<SqlValue>, notify_context: Option<notify::MutationContext>) -> Result<Ran> {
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
    let ran = run_mutation_effects_on_connection(&transaction, &internal_access, action, params, notify_context)?;
    if let Some(slot) = slot {
        with_kernel_effect_access(&internal_access, || slot.record(&transaction, &ran))?;
    }
    transaction.commit()?;
    Ok(ran)
}

pub fn run_mutation_on_connection(
    connection: &Connection,
    action: &ActionDefinition,
    params: Vec<SqlValue>,
) -> Result<Ran> {
    let sqlite_started = std::time::Instant::now();
    let mut columns = action.notify.as_ref().map(|_| notify::returning("", action)).unwrap_or_default();
    if let Some(issue) = &action.issue {
        for column in &issue.snapshot { if !columns.contains(column) { columns.push(column.clone()); } }
    }
    let mut rows = Vec::new();
    let mut budget = ResultBudget::default();
    let changes = if columns.is_empty() {
        connection
            .prepare_cached(&action.statement)?
            .execute(params_from_iter(params))? as u64
    } else {
        let mut statement = connection.prepare_cached(&notify::with_returning(&action.statement, &columns))?;
        let mut cursor = statement.query(params_from_iter(params))?;
        let mut serialized_bytes = 2usize;

        while let Some(row) = cursor.next()? {
            if rows.len() < notify::MAX_RETURNED_ROWS {
                let object = bounded_object(row, &columns, &mut budget)?
                    .ok_or_else(|| anyhow::anyhow!("{QUERY_RESULT_TOO_LARGE}"))?;
                serialized_bytes = serialized_bytes
.saturating_add(usize::from(!rows.is_empty())).saturating_add(serde_json::to_vec(&object)?.len());
                if serialized_bytes > 2 * 1024 * 1024 {
                    anyhow::bail!("{QUERY_RESULT_TOO_LARGE}");
                }
                rows.push(object);
            }
        }
        drop(cursor);
        drop(statement);
        connection.changes() };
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
        let context = context.clone().ok_or_else(|| anyhow::anyhow!("A notify mutation requires its app execution context."))?;
        let id = uuid::Uuid::new_v4().to_string();
        let effect = notify::IntentEffect::new(id.clone(), action, context, &ran)?;
        crate::app_data::with_kernel_effect_access(internal_access, || {
            crate::execution::prepare_effect(connection, &effect) })?;
        ran.notify_intent = Some(id);
    }
    if action.issue.is_some() && ran.answer["changes"].as_u64().unwrap_or(0) > 0 {
        let context = context.ok_or_else(|| anyhow::anyhow!("A Documents issue requires its app execution context."))?;
        if let Some(effect) = crate::documents::IssueEffect::from_mutation(action, crate::documents::MutationContext {
            app: context.app, release: context.release, action: context.action, input: context.input,
            at: context.at, read_rule: context.documents_rule.ok_or_else(|| anyhow::anyhow!("The Documents download rule is unavailable."))?,
        }, &ran)? {
            crate::app_data::with_kernel_effect_access(internal_access, || {
                crate::execution::prepare_effect(connection, &effect) })?;
        }
    }
    Ok(ran)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::{Future, poll_fn}, task::Poll, time::Duration};
    use tokio::sync::oneshot;

    fn query(statement: &str) -> ActionDefinition {
        serde_json::from_value(json!({
            "kind": "query", "access": "anonymous", "statement": statement, "bindings": []
        })).unwrap()
    }

    #[test]
    fn function_query_preserves_sql_values_and_column_order() {
        let db = Connection::open_in_memory().unwrap();
        for sql in [
            "SELECT -42 AS a, 3.5 AS b, NULL AS c, x'00af' AS d, 'café 🦊' AS e LIMIT 1",
            "SELECT CAST(x'ff00' AS TEXT) AS a, char(10,9,92,34) AS b LIMIT 1",
            "SELECT 2 AS z, 1 AS a LIMIT 1",
            "SELECT 1 AS a, 2 AS a LIMIT 1",
            "SELECT 1 AS id, 'x' AS value WHERE 0 LIMIT 1",
            "SELECT 1 AS id, 'first' AS value UNION ALL SELECT 2, 'second' LIMIT 2",
        ] {
            let action = query(sql);
            let expected = run_query_on_connection(&db, &action, vec![]).unwrap();
            let reply = function_query(&db, &action, vec![]).unwrap();
            assert_eq!(serde_json::to_vec(&reply).unwrap(), serde_json::to_vec(&expected).unwrap(), "{sql}");
            assert_eq!(reply.into_value(), Value::Array(expected), "{sql}");
        }
    }

    #[test]
    fn function_query_enforces_the_row_and_encoded_byte_limits() {
        let db = Connection::open_in_memory().unwrap();
        for (sql, amount, allowed) in [
            ("WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < ?1) SELECT n FROM seq LIMIT 1001", 1000, true),
            ("WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < ?1) SELECT n FROM seq LIMIT 1001", 1001, false),
            ("SELECT zeroblob(?1) AS a LIMIT 1", 1048571, true),
            ("SELECT zeroblob(?1) AS a LIMIT 1", 1048572, false),
            ("SELECT zeroblob(?1) AS a, 0 AS a LIMIT 1", 1048572, false),
        ] {
            let action = query(sql);
            let result = function_query(&db, &action, vec![SqlValue::Integer(amount)]);
            if allowed {
                assert!(result.is_ok(), "{sql}");
            } else {
                assert_eq!(result.unwrap_err().to_string(), QUERY_RESULT_TOO_LARGE);
            }
        }
    }

    #[test]
    fn cancelled_request_keeps_the_database_locked_until_sql_finishes() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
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
                "statement": "INSERT INTO notes VALUES ('wrote')" })).unwrap();
            let (started, running) = oneshot::channel();
            let (release, queued) = oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || { started.send(()).unwrap(); queued.blocking_recv().unwrap(); });
            running.await.unwrap();
            {
                let lock = crate::action_lock(&state, app, &action.kind).await;
                let permit = state.guards.statement_permit(app).await.unwrap();
                let run = lock.run_sql(&state, &action, Vec::new(), permit, SqlExecution::Standard);
                tokio::pin!(run);
                poll_fn(|cx| {
                    assert!(run.as_mut().poll(cx).is_pending());
                    Poll::Ready(()) }).await;
            }
            let waiting = tokio::time::timeout(Duration::from_millis(30), crate::database_lock(&state, app)).await;
            release.send(()).unwrap();
            blocker.await.unwrap();
            assert!(waiting.is_err());
            let _database = crate::database_lock(&state, app).await;
            let rows: i64 = Connection::open(&path).unwrap().query_row("SELECT count(*) FROM notes", [], |row| row.get(0)).unwrap();
            assert_eq!(rows, 1);
            std::fs::remove_dir_all(root).unwrap();
        });
    }
}
