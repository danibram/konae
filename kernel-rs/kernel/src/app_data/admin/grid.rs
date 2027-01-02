use super::{require_columns, value_to_sql};
use crate::quote_identifier;
use anyhow::{Result, ensure};
use rusqlite::{Connection, types::Value as SqlValue};
use serde_json::Value;

pub(super) fn predicate(filter: Option<&Value>, columns: &[Value]) -> Result<(String, Vec<SqlValue>)> {
    let Some(filter) = filter else {
        return Ok((String::new(), vec![]));
    };
    let column = filter["column"].as_str().ok_or_else(|| anyhow::anyhow!("Choose a filter column."))?;
    require_columns(columns, [column])?;
    let name = quote_identifier(column);
    let mut params = vec![];
    let condition = match filter["operator"].as_str() {
        Some("isNull") => format!("{name} IS NULL"),
        Some("notNull") => format!("{name} IS NOT NULL"),
        Some(op @ ("contains" | "=" | "!=" | "<" | ">" | "<=" | ">=")) => {
            let text = filter["value"].as_str().ok_or_else(|| anyhow::anyhow!("Enter a filter value."))?;
            params.push(SqlValue::Text(text.to_owned()));
            if op == "contains" {
                format!("instr(lower(CAST({name} AS TEXT)), lower(?)) > 0")
            } else {
                format!("{name} {op} ?")
            }
        }
        _ => anyhow::bail!("Unknown filter operator."),
    };
    Ok((format!(" WHERE {condition}"), params))
}

pub(super) fn require_implicit_rowid(columns: &[Value]) -> Result<()> {
    ensure!(
        !columns.iter().any(|c| c["name"].as_str().is_some_and(|name| name.eq_ignore_ascii_case("rowid"))),
        "The table has a column named rowid. Use SQL to edit it."
    );
    Ok(())
}

pub(super) fn update(db: &Connection, table: &str, columns: &[Value], edits: &Value) -> Result<usize> {
    let edits = edits
        .as_array()
        .filter(|list| (1..=500).contains(&list.len()))
        .ok_or_else(|| anyhow::anyhow!("Save between 1 and 500 cells at once."))?;
    require_implicit_rowid(columns)?;
    let tx = db.unchecked_transaction()?;
    let mut statements = std::collections::BTreeMap::new();
    for edit in edits {
        let column = edit["columnName"].as_str().ok_or_else(|| anyhow::anyhow!("Unknown column."))?;
        require_columns(columns, [column])?;
        ensure!(
            !columns.iter().any(|c| c["name"] == column && c["primaryKey"] == true),
            "Use SQL to change a primary key."
        );
        ensure!(edit.get("expected").is_some() && edit.get("value").is_some(), "Missing cell value.");
        let id = edit["rowId"].as_i64().ok_or_else(|| anyhow::anyhow!("Invalid row ID."))?;
        let sql = || {
            let name = quote_identifier(column);
            format!("UPDATE {table} SET {name}=?1 WHERE rowid=?2 AND {name} IS ?3 COLLATE BINARY")
        };
        let values = (value_to_sql(edit.get("value"))?, id, value_to_sql(edit.get("expected"))?);
        // More edits than columns guarantees reuse in a valid batch.
        let matches = if edits.len() <= columns.len() {
            tx.execute(&sql(), values)?
        } else {
            use std::collections::btree_map::Entry;
            let statement = match statements.entry(column) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(tx.prepare(&sql())?),
            };
            statement.execute(values)?
        };
        ensure!(matches == 1, "The row changed. Discard edits and refresh the table.");
    }
    drop(statements);
    tx.commit()?;
    Ok(edits.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{browse_table, table_columns, tests::TempRoot};
    use serde_json::json;

    #[test]
    fn owner_query_only_returns_bounded_reads() {
        let root = TempRoot::new("konae-query");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("database.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE notes(title TEXT); INSERT INTO notes VALUES ('one'),('two');").unwrap();
        let query = |sql| super::super::run_admin_query(&path, sql);
        for sql in [
            "UPDATE notes SET title='changed' RETURNING title",
            "SELECT title FROM notes",
            "SELECT title FROM notes LIMIT 1001",
            "SELECT title FROM notes LIMIT 1; DELETE FROM notes",
            "SELECT title FROM notes -- LIMIT 1",
        ] {
            assert!(query(sql).is_err(), "{sql}");
        }
        let result = query("SELECT title FROM notes ORDER BY rowid LIMIT 1 OFFSET 1;").unwrap();
        assert_eq!(result["columns"], json!(["title"]));
        assert_eq!(result["rows"], json!([{"title":"two"}]));
    }

    #[test]
    fn a_mutation_that_starts_with_a_cte_reports_its_changes_and_ignores_the_row_limit() -> Result<()> {
        let root = TempRoot::new("konae-admin-cte");
        std::fs::create_dir_all(&root)?;
        let path = root.join("database.sqlite");
        Connection::open(&path)?.execute_batch("CREATE TABLE notes(title TEXT); INSERT INTO notes VALUES ('keep');
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1500) INSERT INTO notes SELECT 'drop' FROM n;")?;

        let read = crate::run_admin_sql(
            &path,
            "WITH kept AS (SELECT title FROM notes WHERE title='keep') SELECT title FROM kept",
        )?;
        let deleted = crate::run_admin_sql(
            &path,
            "WITH old AS (SELECT 'drop' AS title) DELETE FROM notes WHERE title IN (SELECT title FROM old) RETURNING *",
        )?;

        assert_eq!(read["rows"], json!([{"title":"keep"}]));
        assert_eq!(deleted["changes"], 1500);
        assert_eq!(crate::run_admin_sql(&path, "SELECT title FROM notes")?["rows"], json!([{"title":"keep"}]));
        Ok(())
    }

    #[test]
    fn a_row_edit_that_changes_nothing_or_names_another_row_is_refused() -> Result<()> {
        let root = TempRoot::new("konae-admin-row");
        std::fs::create_dir_all(&root)?;
        let path = root.join("database.sqlite");
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE notes(title TEXT); INSERT INTO notes VALUES ('one');
             CREATE TABLE shadowed(rowid TEXT, title TEXT); INSERT INTO shadowed VALUES ('7','kept');",
        )?;
        let delete =
            |table: &str, id: i64| crate::admin_delete_row(&path, &json!({"tableName":table,"rowId":id})).status();
        let update = |table: &str, id: i64| {
            crate::admin_update_cell(
                &path,
                &json!({"tableName":table,"rowId":id,"columnName":"title","value":"changed"}),
            )
            .status()
        };

        assert_eq!(delete("notes", 9), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(update("notes", 9), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(delete("shadowed", 7), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(update("shadowed", 7), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(update("notes", 1), axum::http::StatusCode::OK);
        assert_eq!(crate::run_admin_sql(&path, "SELECT title FROM shadowed")?["rows"], json!([{"title":"kept"}]));
        Ok(())
    }

    #[test]
    fn a_table_whose_name_starts_with_sqlite_is_listed() -> Result<()> {
        let root = TempRoot::new("konae-admin-sqlite-name");
        std::fs::create_dir_all(&root)?;
        let path = root.join("database.sqlite");
        Connection::open(&path)?.execute_batch("CREATE TABLE sqlitedata(title TEXT)")?;

        assert_eq!(crate::inspect_database(&path)?[0]["name"], "sqlitedata");
        Ok(())
    }

    #[test]
    fn grid_reports_exact_totals_after_page_jumps_and_empty_filters() -> Result<()> {
        let root = TempRoot::new("konae-grid-total");
        std::fs::create_dir_all(&root)?;
        let path = root.join("database.sqlite");
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE notes(title TEXT);
             INSERT INTO notes VALUES ('beta'),('alpha'),(NULL),('beta'),('gamma'),('delta');",
        )?;
        let mut args = json!({
            "tableName":"notes", "pageSize":2, "sortColumn":"title", "sortDirection":"DESC",
            "filter":{"column":"title","operator":"notNull"}
        });
        for (page, ids) in [(2, vec![2_i64]), (0, vec![5, 6]), (9, vec![]), (1, vec![1, 4])] {
            args["page"] = json!(page);
            let result = browse_table(&path, &args)?;
            assert_eq!(result["page"], page);
            assert_eq!(result["totalRows"], 5);
            let rows = result["rows"].as_array().unwrap();
            assert_eq!(rows.iter().map(|r| r["rowId"].as_i64().unwrap()).collect::<Vec<_>>(), ids);
        }
        args["page"] = json!(0);
        args["filter"] = json!({"column":"title","operator":"contains","value":"ETA"});
        assert_eq!(browse_table(&path, &args)?["totalRows"], 2);
        args["page"] = json!(1);
        let past = browse_table(&path, &args)?;
        assert_eq!(past["rows"], json!([]));
        assert_eq!(past["totalRows"], 2);
        args["page"] = json!(0);
        args["filter"]["value"] = json!("absent");
        let empty = browse_table(&path, &args)?;
        assert_eq!(empty["rows"], json!([]));
        assert_eq!(empty["totalRows"], 0);
        Ok(())
    }

    #[test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    fn bench_round3_grid() -> Result<()> {
        use std::time::Instant;

        let root = TempRoot::new("konae-bench-grid");
        std::fs::create_dir_all(&root)?;
        let path = root.join("database.sqlite");
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE notes(title TEXT);
             WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < 20000)
             INSERT INTO notes SELECT CASE WHEN n % 2000 = 0 THEN 'rare note' ELSE 'regular note' END FROM seq;",
        )?;
        for (case, value, page, size, total, len) in [
            ("few", "rare", 0, 50, 10, 10),
            ("none", "absent", 0, 50, 0, 0),
            ("last", "rare", 1, 6, 10, 4),
            ("full", "regular", 0, 50, 19_990, 50),
        ] {
            let args = json!({
                "tableName":"notes", "page":page, "pageSize":size,
                "filter":{"column":"title","operator":"contains","value":value}
            });
            let mut samples = Vec::new();
            for run in 0..35 {
                let start = Instant::now();
                let result = browse_table(&path, &args)?;
                let elapsed = start.elapsed().as_nanos();
                if run >= 4 {
                    samples.push(elapsed);
                }
                assert_eq!(result["totalRows"], total);
                assert_eq!(result["rows"].as_array().unwrap().len(), len);
            }
            samples.sort_unstable();
            eprintln!("grid case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
        Ok(())
    }

    #[test]
    fn grid_filters_before_paging_and_commits_edits_together() {
        let root = TempRoot::new("konae-grid");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("database.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE notes(title TEXT); INSERT INTO notes VALUES ('skip'),('A%'),('b%'),(NULL);")
            .unwrap();
        let mut args = json!({"tableName":"notes","pageSize":1,"page":1,"filter":{"column":"title","operator":"contains","value":"%"}});
        let page = browse_table(&path, &args).unwrap();
        assert_eq!(page["totalRows"], 2);
        assert_eq!(page["rows"][0]["values"]["title"], "b%");
        args["filter"]["operator"] = json!("isNull");
        assert_eq!(browse_table(&path, &args).unwrap()["totalRows"], 1);
        args["filter"]["column"] = json!("missing");
        assert!(browse_table(&path, &args).is_err());
        let columns = table_columns(&db, "notes").unwrap();
        let mut edits = json!([
            {"columnName":"title","rowId":2,"expected":"A%","value":""},
            {"columnName":"title","rowId":3,"expected":"stale","value":null}
        ]);
        assert!(update(&db, "notes", &columns, &edits).is_err());
        edits[1]["expected"] = json!("b%");
        assert_eq!(update(&db, "notes", &columns, &edits).unwrap(), 2);
        let page = browse_table(&path, &json!({"tableName":"notes"})).unwrap();
        assert_eq!(page["rows"][1]["values"]["title"], "");
        assert!(page["rows"][2]["values"]["title"].is_null());
    }
}

#[cfg(test)]
mod edit_batches {
    use super::*;
    use crate::table_columns;
    use serde_json::json;

    #[test]
    fn reusing_a_column_keeps_edit_order_and_rolls_back_a_late_conflict() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE notes(id INTEGER PRIMARY KEY, title TEXT, rank INTEGER);
                          INSERT INTO notes VALUES(1, 'draft', 1), (2, 'next', 2);",
        )?;
        let columns = table_columns(&db, "notes")?;
        let mut edits = json!([
            {"columnName":"title","rowId":1,"expected":"draft","value":"ready"},
            {"columnName":"rank","rowId":2,"expected":2,"value":null},
            {"columnName":"title","rowId":1,"expected":"ready","value":"published"},
            {"columnName":"title","rowId":2,"expected":"stale","value":"done"}
        ]);
        assert_eq!(
            update(&db, "notes", &columns, &edits).unwrap_err().to_string(),
            "The row changed. Discard edits and refresh the table."
        );
        let matches = |sql| db.query_row(sql, [], |row| row.get::<_, bool>(0));
        assert!(matches("SELECT title='draft' FROM notes WHERE id=1")?);
        assert!(matches("SELECT rank=2 FROM notes WHERE id=2")?);
        edits[3]["expected"] = json!("next");
        assert_eq!(update(&db, "notes", &columns, &edits)?, 4);
        assert!(matches("SELECT title='published' FROM notes WHERE id=1")?);
        assert!(matches("SELECT rank IS NULL AND title='done' FROM notes WHERE id=2")?);
        Ok(())
    }

    #[test]
    #[ignore]
    fn bench_round7_gridwrites() -> Result<()> {
        for (case, count, width) in [("single", 1, 1), ("pair", 2, 2), ("mixed", 100, 4), ("batch", 500, 1)] {
            let edits = Value::Array(
                (1..=count)
                    .map(|id| {
                        json!({
                            "columnName": format!("c{}", (id - 1) % width),
                            "rowId": id, "expected": 0, "value": id
                        })
                    })
                    .collect(),
            );
            let mut samples = Vec::new();
            for run in 0..36 {
                let db = Connection::open_in_memory()?;
                db.execute_batch(
                    "CREATE TABLE notes(c0 INTEGER, c1 INTEGER, c2 INTEGER, c3 INTEGER);
                     WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<500)
                     INSERT INTO notes SELECT 0,0,0,0 FROM seq;",
                )?;
                let columns = table_columns(&db, "notes")?;
                let start = std::time::Instant::now();
                let changed = update(&db, "notes", &columns, &edits)?;
                db.flush_prepared_statement_cache();
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(changed, count);
                let sum: usize = db.query_row("SELECT SUM(c0+c1+c2+c3) FROM notes", [], |row| row.get(0))?;
                assert_eq!(sum, count * (count + 1) / 2);
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("gridwrites case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
        Ok(())
    }
}
