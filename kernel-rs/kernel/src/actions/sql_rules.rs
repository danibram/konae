use super::{ActionDefinition, SqlTokKind, sql_policy, sql_tokens};
use crate::refusal::{Refusal, refuse};

pub use sql_policy::refused_schema_statements;

pub fn check_statement(name: &str, action: &ActionDefinition) -> Result<(), Refusal> {
    sql_policy::check_statement(name, &action.kind, &action.statement).map_err(|(code, message)| refuse(code, message))
}

pub fn schema_refusal(schema: &str) -> Option<Refusal> {
    sql_policy::schema_refusal(schema).map(|message| refuse("schema.statement-refused", message))
}

pub fn stored_trigger_or_view(db: &rusqlite::Connection, what: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    db.query_row(
        "SELECT upper(type), name FROM sqlite_master WHERE lower(type) IN ('trigger', 'view') ORDER BY lower(type), name LIMIT 1",
        [],
        |row| Ok(format!("The {what} holds CREATE {} {}, and Konae runs no triggers or views. Drop it before importing.", row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )
    .optional()
}

pub fn stored_virtual_table(db: &rusqlite::Connection, what: &str) -> rusqlite::Result<Option<String>> {
    let mut statement =
        db.prepare("SELECT name, rootpage, sql FROM sqlite_master WHERE lower(type) = 'table' ORDER BY name")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let (name, rootpage, sql): (String, Option<i64>, Option<String>) = (row.get(0)?, row.get(1)?, row.get(2)?);
        let sql = sql.unwrap_or_default();
        let tokens = sql_tokens(&sql);
        let mut words = tokens.iter().filter(|token| token.kind == SqlTokKind::Word);
        let create = words.next().is_some_and(|word| word.is_word("CREATE"));
        let kind = words.next();
        let plain_prefix = sql.get(..12).is_some_and(|prefix| prefix.eq_ignore_ascii_case("create table"))
            && sql[12..].starts_with(|c: char| c.is_ascii_whitespace());
        let is_table = rootpage.is_some_and(|page| page != 0)
            && plain_prefix
            && create
            && kind.is_some_and(|word| word.is_word("TABLE"));
        if is_table {
            continue;
        }
        let virtual_table = rootpage == Some(0)
            || (create
                && kind.is_some_and(|word| word.is_word("VIRTUAL"))
                && words.next().is_some_and(|word| word.is_word("TABLE")));
        return Ok(Some(if virtual_table {
            format!(
                "The {what} holds CREATE VIRTUAL TABLE {name}, and Konae runs no virtual tables. Drop it before importing."
            )
        } else {
            format!(
                "The {what} holds a table {name} that does not read as CREATE TABLE, and Konae runs no virtual tables. Drop it before importing."
            )
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn statements_and_schemas_are_refused_with_the_editors_words() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../sql-rule-cases.json")).unwrap();
        assert!(cases.len() >= 12);
        for case in cases {
            let outcome = if let Some(schema) = case["schema"].as_str() {
                schema_refusal(schema).map_or(Ok(()), Err)
            } else {
                let program: super::super::ActionProgram =
                    serde_json::from_value(serde_json::json!({"version": 1, "actions": case["actions"]})).unwrap();
                let mut names = program.actions.keys().collect::<Vec<_>>();
                names.sort();
                names.into_iter().try_for_each(|name| super::super::validate_action(name, &program.actions[name]))
            };
            crate::refusal::assert_case(&case, outcome);
        }
    }

    fn hand_edited(rows: &str, sql: &str, rootpage: i64) -> rusqlite::Connection {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(&format!("CREATE VIRTUAL TABLE {rows} USING fts5(body)")).unwrap();
        db.execute_batch("PRAGMA writable_schema=ON").unwrap();
        db.execute(
            "UPDATE sqlite_master SET sql = ?1, rootpage = ?2 WHERE name = ?3",
            rusqlite::params![sql, rootpage, rows],
        )
        .unwrap();
        db
    }

    #[test]
    fn a_table_row_is_accepted_only_when_it_reads_as_an_ordinary_table() {
        for sql in [
            "CREATE \u{FEFF}VIRTUAL TABLE notes USING fts5(body)",
            "CREATE /*x*/ VIRTUAL TABLE notes USING fts5(body)",
            "CREATE\u{a0}VIRTUAL TABLE notes USING fts5(body)",
            "\u{FEFF}CREATE VIRTUAL TABLE notes USING fts5(body)",
            "CREATE VIRTUAL TABLE notes USING fts5(body)",
        ] {
            let db = hand_edited("notes", sql, 2);
            let refusal = stored_virtual_table(&db, "accounts component")
                .unwrap()
                .unwrap_or_else(|| panic!("{sql:?} was accepted"));
            assert!(refusal.contains("notes") && refusal.contains("Drop it before importing."), "{refusal}");
        }
        let db = hand_edited("notes", "CREATE TABLE notes(body)", 0);
        assert!(
            stored_virtual_table(&db, "usage component").unwrap().is_some(),
            "a table row with no b-tree of its own is virtual"
        );
    }

    #[test]
    fn the_tables_sqlite_and_the_kernel_write_are_accepted() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS a(id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT);
             INSERT INTO a(v) VALUES('x');
             create table \"b c\"(k TEXT PRIMARY KEY, v) WITHOUT ROWID;
             CREATE TABLE s(k INTEGER PRIMARY KEY, v TEXT) STRICT;
             CREATE TABLE IF NOT EXISTS main.q(k, v);
             CREATE INDEX a_v ON a(v);
             ANALYZE;",
        )
        .unwrap();
        let names: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('sqlite_sequence', 'sqlite_stat1')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(names, 2, "the internal tables are in the file the test checks");
        assert_eq!(stored_virtual_table(&db, "database").unwrap(), None);
    }
}
