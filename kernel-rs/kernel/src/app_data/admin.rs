mod grid;

use std::path::Path;

use anyhow::Result;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use serde_json::{Value, json};

use super::{
    backups::{BackupRestore, create_backup_held},
    locks::lock_admin_database,
};
use crate::{
    AppState, MAX_APP_DATABASE_BYTES, QUERY_RESULT_TOO_LARGE, ResultBudget, ResultTooLarge, SqlTokKind, bounded_row,
    bounded_rows, browse_column_json_cost, database_path, error, limit_database_size, list_backups, modules,
    quote_identifier, refusal_error, restrict_database, schema_transform, sql_json, sql_tokens,
};

pub async fn admin_database(state: &AppState, id: &str, body: &[u8]) -> Response {
    admin_database_with(state, id, body, || Ok(())).await
}

pub async fn admin_database_with(
    state: &AppState,
    id: &str,
    body: &[u8],
    before_sources_change: impl FnOnce() -> anyhow::Result<()> + Send,
) -> Response {
    let Some(deployment) = crate::deployment_by_id(state, id).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if body.len() > 200_000 {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "Database request is too large.");
    }
    let body: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => {
            return error(StatusCode::BAD_REQUEST, "Database request must be valid JSON.");
        }
    };
    let operation = body.get("operation").and_then(Value::as_str).unwrap_or("");
    let admission = if matches!(
        operation,
        "sql" | "update-cell" | "insert-row" | "delete-row" | "create-backup" | "restore-backup"
    ) {
        state.app_recovery.allow_store_change(&deployment.id, "change app rows")
    } else if !matches!(operation, "inspect" | "browse" | "query" | "list-backups") {
        state.app_recovery.reject_cut_change(&deployment.id, "change app data through the Owner database door")
    } else {
        Ok(())
    };
    if let Err(failure) = admission {
        return error(StatusCode::CONFLICT, &failure.to_string());
    }
    if !matches!(operation, "list-backups" | "restore-backup") {
        if let Err(refused) = modules::require_on(&deployment.modules, "actions") {
            return refusal_error(&refused);
        }
    }
    if operation == "restore-backup" {
        let prepared = match BackupRestore::prepare(
            state,
            &deployment.id,
            body.get("backupId").and_then(Value::as_str).unwrap_or(""),
        )
        .await
        {
            Ok(prepared) => prepared,
            Err(failure) => {
                return match crate::refusal::of(&failure) {
                    Some(refused) => refusal_error(refused),
                    None => error(StatusCode::BAD_REQUEST, &failure.to_string()),
                };
            }
        };
        return database_result(prepared.restore(before_sources_change).await, StatusCode::BAD_REQUEST);
    }
    let locks = lock_admin_database(state, &deployment.id, &deployment.project_id).await;
    match operation {
        "list-backups" => {
            return database_result(list_backups(state, &deployment.id).await, StatusCode::INTERNAL_SERVER_ERROR);
        }
        "create-backup" => {
            let label = body.get("label").and_then(Value::as_str).unwrap_or("Manual backup");
            return database_result(
                create_backup_held(state, &deployment.id, label).await,
                StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
        _ => {}
    }
    let path = database_path(state, &deployment.id);
    tokio::task::spawn_blocking(move || {
        let _locks = locks;
        run_operation(&path, &body)
    })
    .await
    .unwrap_or_else(|failure| error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string()))
}

fn run_operation(path: &Path, body: &Value) -> Response {
    match body["operation"].as_str().unwrap_or("") {
        "inspect" => database_result(inspect_database(path), StatusCode::BAD_REQUEST),
        "browse" => database_result(browse_table(path, body), StatusCode::BAD_REQUEST),
        "query" => database_result(run_admin_query(path, body["sql"].as_str().unwrap_or("")), StatusCode::BAD_REQUEST),
        "sql" => database_result(
            run_admin_sql(path, body.get("sql").and_then(Value::as_str).unwrap_or("")),
            StatusCode::BAD_REQUEST,
        ),
        "update-cell" => admin_update_cell(path, body),
        "insert-row" => admin_insert_row(path, body),
        "delete-row" => admin_delete_row(path, body),
        _ => error(StatusCode::BAD_REQUEST, "Unknown database operation."),
    }
}

fn database_result(result: Result<impl serde::Serialize>, failure: StatusCode) -> Response {
    match result {
        Ok(result) => Json(json!({"result": result})).into_response(),
        Err(cause) => error(failure, &cause.to_string()),
    }
}

pub fn inspect_database(path: &Path) -> Result<Vec<Value>> {
    let db = crate::app_recovery::open_read_only(path)?;
    let sql = format!(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT GLOB 'sqlite_*' AND lower(name) NOT IN ({}) AND lower(name) NOT GLOB '__konae_fts_*' ORDER BY name",
        crate::modules::reserved_sql_names()
    );
    let names = crate::query_rows(&db, &sql, [], |row| row.get::<_, String>(0))?;
    names
        .into_iter()
        .map(|name| {
            anyhow::ensure!(!schema_transform::is_internal_table(&name), "Reserved Kernel table.");
            let table = quote_identifier(&name);
            let columns =
                crate::query_rows(&db, &format!("PRAGMA table_info({table})"), [], |row| row.get::<_, String>(1))?;
            let count_sql = format!("SELECT COUNT(*) FROM {table}");
            let count: i64 = db.query_row(&count_sql, [], |row| row.get(0))?;
            Ok(json!({"name": name, "columns": columns, "totalRows": count}))
        })
        .collect()
}

pub fn table_columns(db: &Connection, table: &str) -> Result<Vec<Value>> {
    anyhow::ensure!(!schema_transform::is_internal_table(table), "Reserved Kernel table.");
    if !table_exists(db, table)? {
        anyhow::bail!("Table not found: {table}");
    }
    let sql = format!("PRAGMA table_info({})", quote_identifier(table));
    Ok(crate::query_rows(db, &sql, [], |row| {
        Ok(json!({
            "name": row.get::<_, String>(1)?, "type": row.get::<_, String>(2)?,
            "notNull": row.get::<_, i64>(3)? != 0, "defaultValue": row.get::<_, Option<String>>(4)?,
            "primaryKey": row.get::<_, i64>(5)? != 0,
        }))
    })?)
}

pub fn table_exists(db: &Connection, table: &str) -> Result<bool> {
    Ok(db
        .query_row("SELECT 1 FROM sqlite_master WHERE lower(type)='table' AND lower(name)=lower(?1)", [table], |_| {
            Ok(())
        })
        .optional()?
        .is_some())
}

pub fn clear_existing_tables(db: &Connection, tables: &[&str]) -> Result<usize> {
    delete_existing_rows(db, tables, "", [])
}

pub(crate) fn clear_existing_app_rows(db: &Connection, tables: &[&str], app: &str) -> Result<()> {
    delete_existing_rows(db, tables, " WHERE app_id=?1", [app]).map(|_| ())
}

fn delete_existing_rows(
    db: &Connection,
    tables: &[&str],
    predicate: &str,
    params: impl rusqlite::Params + Copy,
) -> Result<usize> {
    let mut removed = 0;
    for table in tables {
        if table_exists(db, table)? {
            let name = quote_identifier(table);
            // SQLite can write a full set of root pages when truncating an empty
            // table. Only skip the DELETE when both statements share a transaction.
            if predicate.is_empty()
                && !db.is_autocommit()
                && !db.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {name})"), [], |r| r.get::<_, bool>(0))?
            {
                continue;
            }
            let sql = format!("DELETE FROM {name}{predicate}");
            removed += db.execute(&sql, params)?;
        }
    }
    Ok(removed)
}

pub fn browse_table(path: &Path, body: &Value) -> Result<Value> {
    let db = crate::app_recovery::open_read_write(path)?;
    restrict_database(&db)?;
    let table = body.get("tableName").and_then(Value::as_str).unwrap_or("");
    let columns = table_columns(&db, table)?;
    let names = columns.iter().filter_map(|v| v["name"].as_str()).collect::<Vec<_>>();
    let page_size = body.get("pageSize").and_then(Value::as_u64).unwrap_or(50).clamp(1, 100) as i64;
    let page = body.get("page").and_then(Value::as_u64).unwrap_or(0).min(i64::MAX as u64) as i64;
    let sort = body
        .get("sortColumn")
        .and_then(Value::as_str)
        .filter(|s| names.contains(s))
        .map(quote_identifier)
        .unwrap_or_else(|| "rowid".into());
    let direction = if body.get("sortDirection").and_then(Value::as_str) == Some("DESC") { "DESC" } else { "ASC" };
    let (predicate, params) = grid::predicate(body.get("filter"), &columns)?;
    let sql = format!(
        "SELECT rowid AS __konae_rowid, * FROM {}{predicate} ORDER BY {sort} {direction}, rowid LIMIT ? OFFSET ?",
        quote_identifier(table)
    );
    let mut statement = db.prepare(&sql)?;
    let col_names = statement.column_names().iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut budget = ResultBudget::default();
    let metadata_bytes =
        columns.iter().fold(128usize, |bytes, column| bytes.saturating_add(browse_column_json_cost(column)));
    anyhow::ensure!(budget.reserve(metadata_bytes), "{QUERY_RESULT_TOO_LARGE}");
    let offset = page.saturating_mul(page_size);
    let paging = [SqlValue::Integer(page_size), SqlValue::Integer(offset)];
    let bindings = params_from_iter(params.iter().chain(&paging));
    let rows = bounded_rows(statement.query_map(bindings, |row| {
        let mut values = serde_json::Map::new();
        let mut row_id = Value::Null;
        let mut first_value = true;
        if !budget.begin_row(22) {
            return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(ResultTooLarge)));
        }
        for (i, name) in col_names.iter().enumerate() {
            if name == "__konae_rowid" {
                let value = row.get_ref(i)?;
                if !budget.spend_value(value) {
                    return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(ResultTooLarge)));
                }
                row_id = sql_json(value);
            } else {
                let value = row.get_ref(i)?;
                if !budget.spend_column(name, value, first_value) {
                    return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(ResultTooLarge)));
                }
                first_value = false;
                values.insert(name.clone(), sql_json(value));
            }
        }
        Ok(json!({"rowId": row_id, "values": values}))
    })?)?;
    let returned = rows.len() as i64;
    // An empty page beyond the first can start past the last matching row.
    let total = if returned < page_size && (offset == 0 || returned > 0) {
        offset + returned
    } else {
        let count_sql = format!("SELECT COUNT(*) FROM {}{predicate}", quote_identifier(table));
        db.query_row(&count_sql, params_from_iter(params), |row| row.get(0))?
    };
    Ok(json!({"columns": columns, "rows": rows, "totalRows": total, "page": page, "pageSize": page_size}))
}

fn run_admin_query(path: &Path, sql: &str) -> Result<Value> {
    anyhow::ensure!(sql.len() <= 100_000, "SQL script is too large.");
    anyhow::ensure!(crate::agent_sql_is_bounded_read(sql), "Use one SELECT with a numeric LIMIT from 1 to 1000.");
    anyhow::ensure!(super::search::references(sql).is_empty(), "Search indexes are managed through app/search.json.");
    let db = crate::app_recovery::open_read_only(path)?;
    restrict_database(&db)?;
    let started = std::time::Instant::now();
    let statement = db.prepare(sql)?;
    anyhow::ensure!(statement.readonly(), "Only a read-only SELECT is allowed.");
    query_result(statement, "SELECT", started)
}

fn query_result(mut statement: rusqlite::Statement<'_>, first: &str, started: std::time::Instant) -> Result<Value> {
    let names = statement.column_names().iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut rows = statement.query([])?;
    let mut values = Vec::new();
    let mut result_bytes = 0;
    let mut budget = ResultBudget::default();
    while let Some(row) = rows.next()? {
        let Some(record) = bounded_row(row, &names, &mut budget)? else {
            anyhow::bail!("SQL result exceeds 2 MiB.");
        };
        values.push(record);
        result_bytes += serde_json::to_vec(values.last().unwrap())?.len();
        if result_bytes > 2 * 1024 * 1024 {
            anyhow::bail!("SQL result exceeds 2 MiB.");
        }
        if values.len() > 1000 {
            anyhow::bail!("SQL returned more than 1000 rows.");
        }
    }
    let mut result = json!({
        "columns": names, "rows": null, "changes": 0,
        "elapsedMs": started.elapsed().as_millis(), "statement": first
    });
    result["rows"] = Value::Array(values);
    Ok(result)
}

#[cfg(test)]
mod query_result_tests {
    use super::*;
    use std::time::Instant;

    fn select(db: &Connection, sql: &str) -> Result<Value> {
        query_result(db.prepare(sql)?, "SELECT", Instant::now())
    }

    #[test]
    fn query_result_preserves_names_rows_and_metadata() {
        let db = Connection::open_in_memory().unwrap();
        let mut result = select(&db, "SELECT 1 AS n, 'first' AS s, NULL AS x UNION ALL SELECT 2, 'second', 3").unwrap();
        assert!(result["elapsedMs"].is_u64());
        result["elapsedMs"] = json!(0);
        assert_eq!(
            result,
            json!({
                "columns": ["n", "s", "x"],
                "rows": [{"n": 1, "s": "first", "x": null}, {"n": 2, "s": "second", "x": 3}],
                "changes": 0, "elapsedMs": 0, "statement": "SELECT"
            })
        );
        let duplicate = select(&db, "SELECT 1 AS n, 2 AS n").unwrap();
        assert_eq!(duplicate["columns"], json!(["n", "n"]));
        assert_eq!(duplicate["rows"], json!([{"n": 2}]));
        assert_eq!(select(&db, "SELECT 1 WHERE 0").unwrap()["rows"], json!([]));
    }

    #[test]
    fn query_result_retains_row_and_byte_limits() {
        let db = Connection::open_in_memory().unwrap();
        let many = "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<1001) SELECT n FROM seq";
        assert_eq!(select(&db, many).unwrap_err().to_string(), "SQL returned more than 1000 rows.");
        assert_eq!(
            select(&db, "SELECT printf('%2097152s', 'x')").unwrap_err().to_string(),
            "SQL result exceeds 2 MiB."
        );
    }

    #[test]
    #[ignore]
    fn bench_round6_sqlrows() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE tasks AS WITH RECURSIVE seq(n) AS (
                VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<1000
             ) SELECT n AS id, 'task ' || n AS title, printf('%0512d', n) AS body FROM seq;",
        )
        .unwrap();
        for (case, columns, count) in [
            ("empty", "id, title", 0),
            ("one", "id, title", 1),
            ("narrow", "id, title", 1000),
            ("wide", "id, title, body", 1000),
        ] {
            let sql = format!("SELECT {columns} FROM tasks LIMIT {count}");
            let mut samples = Vec::new();
            for run in 0..36 {
                let statement = db.prepare(&sql).unwrap();
                let start = Instant::now();
                let result = query_result(statement, "SELECT", start).unwrap();
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(result["rows"].as_array().unwrap().len(), count);
                if count > 0 {
                    assert_eq!(result["rows"][count - 1]["id"], count);
                }
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("sqlrows case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
    }
}

pub fn run_admin_sql(path: &Path, sql: &str) -> Result<Value> {
    if sql.trim().is_empty() {
        anyhow::bail!("Write a SQL statement first.");
    }
    if sql.len() > 100_000 {
        anyhow::bail!("SQL script is too large.");
    }
    anyhow::ensure!(super::search::references(sql).is_empty(), "Search indexes are managed through app/search.json.");
    let tokens = sql_tokens(sql);
    if tokens.windows(3).any(|tokens| {
        tokens[0].is_word("RENAME")
            && tokens[1].is_word("TO")
            && matches!(tokens[2].kind, SqlTokKind::Word | SqlTokKind::Ident)
            && schema_transform::is_internal_table(&tokens[2].text)
    }) {
        anyhow::bail!("SQL cannot rename a table to a reserved Kernel table.");
    }
    let db = crate::app_recovery::open_read_write(path)?;
    restrict_database(&db)?;
    let started = std::time::Instant::now();
    let first = sql.split_whitespace().next().unwrap_or("SQL").to_ascii_uppercase();
    let reads = match first.as_str() {
        "SELECT" | "PRAGMA" | "EXPLAIN" => true,
        "WITH" => db.prepare(sql)?.readonly(),
        _ => false,
    };
    if reads {
        query_result(db.prepare(sql)?, &first, started)
    } else {
        let mut db = db;
        let tx = db.transaction()?;
        let protected_schema = if crate::app_recovery::protects_path(path) {
            Some(crate::schema_transform::fingerprint(&tx)?)
        } else {
            None
        };
        if let Some(before) = protected_schema {
            super::database::restrict_admin_transaction(&tx, true)?;
            let result = tx.execute_batch(sql);
            super::database::restrict_admin_transaction(&tx, false)?;
            result?;
            anyhow::ensure!(
                crate::schema_transform::fingerprint(&tx)? == before,
                "Publish schema changes with the app release so its rules and database remain recoverable together."
            );
        } else {
            tx.execute_batch(sql)?;
        }
        let changes = tx.changes();
        tx.commit()?;
        Ok(
            json!({"columns": [], "rows": [], "changes": changes, "elapsedMs": started.elapsed().as_millis(), "statement": first}),
        )
    }
}

pub fn admin_update_cell(path: &Path, body: &Value) -> Response {
    mutate_row(path, body, |db, table, columns| {
        if let Some(edits) = body.get("edits") {
            return grid::update(db, table, columns, edits);
        }
        grid::require_implicit_rowid(columns)?;
        let column = body.get("columnName").and_then(Value::as_str).unwrap_or("");
        require_columns(columns, [column])?;
        let sql = format!("UPDATE {table} SET {}=?1 WHERE rowid=?2", quote_identifier(column));
        let value = value_to_sql(body.get("value"))?;
        let row_id = value_to_sql(body.get("rowId"))?;
        Ok(db.execute(&sql, (value, row_id))?)
    })
}

pub fn admin_insert_row(path: &Path, body: &Value) -> Response {
    mutate_row(path, body, |db, table, columns| {
        let Some(values) = body.get("values").and_then(Value::as_object).filter(|values| !values.is_empty()) else {
            return Ok(db.execute(&format!("INSERT INTO {table} DEFAULT VALUES"), [])?);
        };
        require_columns(columns, values.keys().map(String::as_str))?;
        let names = values.keys().map(|name| quote_identifier(name)).collect::<Vec<_>>().join(",");
        let bindings = (1..=values.len()).map(|index| format!("?{index}")).collect::<Vec<_>>().join(",");
        let sql = format!("INSERT INTO {table} ({names}) VALUES ({bindings})");
        let params = values.values().map(|value| value_to_sql(Some(value))).collect::<Result<Vec<_>>>()?;
        Ok(db.execute(&sql, params_from_iter(params))?)
    })
}

pub fn admin_delete_row(path: &Path, body: &Value) -> Response {
    mutate_row(path, body, |db, table, columns| {
        grid::require_implicit_rowid(columns)?;
        let row_id = value_to_sql(body.get("rowId"))?;
        Ok(db.execute(&format!("DELETE FROM {table} WHERE rowid=?1"), [row_id])?)
    })
}

fn require_columns<'a>(columns: &[Value], names: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let known = |name| columns.iter().any(|column| column["name"].as_str() == Some(name));
    anyhow::ensure!(names.into_iter().all(known), "Unknown column.");
    Ok(())
}

fn mutate_row(path: &Path, body: &Value, write: impl FnOnce(&Connection, &str, &[Value]) -> Result<usize>) -> Response {
    let result = (|| -> Result<Value> {
        let db = crate::app_recovery::open_read_write(path)?;
        limit_database_size(&db, MAX_APP_DATABASE_BYTES)?;
        let table = body.get("tableName").and_then(Value::as_str).unwrap_or("");
        let columns = table_columns(&db, table)?;
        let changed = write(&db, &quote_identifier(table), &columns)?;
        anyhow::ensure!(changed > 0, "The row no longer exists. Reload the table.");
        Ok(json!({"ok": true}))
    })();
    database_result(result, StatusCode::BAD_REQUEST)
}

pub fn value_to_sql(value: Option<&Value>) -> Result<SqlValue> {
    let Some(value) = value else {
        return Ok(SqlValue::Null);
    };
    match value {
        Value::Null => Ok(SqlValue::Null),
        Value::String(v) => Ok(SqlValue::Text(v.clone())),
        Value::Bool(v) => Ok(SqlValue::Integer(*v as i64)),
        Value::Number(v) => v
            .as_i64()
            .map(SqlValue::Integer)
            .or_else(|| v.as_f64().map(SqlValue::Real))
            .ok_or_else(|| anyhow::anyhow!("Invalid number.")),
        _ => anyhow::bail!("Unsupported SQLite value."),
    }
}

#[cfg(test)]
mod inspect_tests {
    use super::*;

    #[tokio::test]
    async fn an_owner_query_leaves_the_server_free_for_other_requests() {
        let root = std::env::temp_dir().join(format!("konae-owner-query-{}", uuid::Uuid::new_v4()));
        let (state, _) = crate::tests::login_test_state(&root, "private").await;
        let id = state.deployments.read().await.values().next().unwrap().id.clone();
        crate::initialize_database(&database_path(&state, &id)).unwrap();
        let sql = "SELECT count(*) AS n FROM (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000000) SELECT i FROM n) LIMIT 1";
        let request = json!({"operation":"query","sql":sql}).to_string();
        let query = async {
            let answer = admin_database(&state, &id, request.as_bytes()).await;
            (answer.status(), std::time::Instant::now())
        };
        let other = async {
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            std::time::Instant::now()
        };
        let ((status, answered), served) = tokio::join!(query, other);
        assert_eq!(status, StatusCode::OK);
        assert!(served < answered);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inspect_database_preserves_column_order_counts_and_reserved_names() -> Result<()> {
        let path = std::env::temp_dir().join(format!("inspect-{}.sqlite", uuid::Uuid::new_v4()));
        Connection::open(&path)?.execute_batch(
            r#"CREATE TABLE "a""b" (z INTEGER, "title text" TEXT, g AS (z + 1));
               CREATE TABLE empty (x TEXT);
               CREATE TABLE __konae_documents (secret TEXT);
               CREATE TABLE __konae_fts_notes (secret TEXT);
               CREATE VIEW names AS SELECT z FROM "a""b";
               INSERT INTO "a""b" VALUES (1,'one'), (2,'two');"#,
        )?;
        let report = inspect_database(&path)?;
        assert_eq!(
            report,
            vec![
                json!({"name":"a\"b","columns":["z","title text"],"totalRows":2}),
                json!({"name":"empty","columns":["x"],"totalRows":0}),
            ]
        );
        std::fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    #[ignore = "measures the owner database inventory"]
    fn bench_round5_inspect() -> Result<()> {
        for (case, tables) in [("single", 1), ("many", 100)] {
            let path = std::env::temp_dir().join(format!("inspect-{}.sqlite", uuid::Uuid::new_v4()));
            let db = Connection::open(&path)?;
            let tx = db.unchecked_transaction()?;
            for i in 0..tables {
                tx.execute_batch(&format!(
                    "CREATE TABLE t{i:03}(id INTEGER PRIMARY KEY, title TEXT, done INTEGER DEFAULT 0, note TEXT);
                     INSERT INTO t{i:03}(title) VALUES ('one'),('two');"
                ))?;
            }
            tx.commit()?;
            drop(db);
            let mut samples = Vec::new();
            for run in 0..36 {
                let start = std::time::Instant::now();
                let result = inspect_database(&path)?;
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(result.len(), tables);
                for (i, row) in result.iter().enumerate() {
                    assert_eq!(row["name"], format!("t{i:03}"));
                    assert_eq!(row["columns"], json!(["id", "title", "done", "note"]));
                    assert_eq!(row["totalRows"], 2);
                }
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("inspect case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
}
