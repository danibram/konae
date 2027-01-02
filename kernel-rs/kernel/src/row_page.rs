use rusqlite::{Connection, Row, ToSql, params};
use serde_json::{Map, Value};

pub(crate) fn before(cursor: Option<&str>) -> anyhow::Result<i64> {
    match cursor {
        None => Ok(i64::MAX),
        Some(text) => text
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| anyhow::anyhow!("Invalid cursor. Pass back the nextCursor of an earlier page.")),
    }
}

pub(crate) fn read(
    db: &Connection,
    sql: &str,
    before: i64,
    scope: impl ToSql,
    size: i64,
    field: &str,
    mut decode: impl FnMut(&Row<'_>) -> rusqlite::Result<Value>,
) -> rusqlite::Result<Value> {
    let mut rows =
        crate::query_rows(db, sql, params![before, scope, size + 1], |row| Ok((row.get::<_, i64>(0)?, decode(row)?)))?;
    let size = size as usize;
    let next = if rows.len() > size {
        rows.truncate(size);
        rows.last().map(|(id, _)| id.to_string())
    } else {
        None
    };
    let mut page = Map::new();
    page.insert(field.into(), Value::Array(rows.into_iter().map(|(_, value)| value).collect()));
    page.insert("nextCursor".into(), next.map_or(Value::Null, Value::String));
    Ok(Value::Object(page))
}

#[cfg(test)]
mod tests {
    use super::{before, read};
    use rusqlite::Connection;
    use serde_json::json;

    const QUERY: &str = "SELECT id, label FROM entries WHERE id < ?1 AND scope = ?2 ORDER BY id DESC LIMIT ?3";

    #[test]
    fn cursor_uses_the_last_visible_row_and_keeps_each_callers_field() -> anyhow::Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE entries(id INTEGER PRIMARY KEY, label TEXT, scope TEXT);
             INSERT INTO entries VALUES (2,'old','a'),(4,'middle','a'),(5,'hidden','b'),(8,'new','a');",
        )?;
        let page = |field: &str, cursor, size| {
            read(&db, QUERY, cursor, "a", size, field, |row| Ok(json!({"label": row.get::<_, String>(1)?})))
        };
        let first = page("calls", before(None)?, 2)?;
        assert_eq!(first, json!({"calls": [{"label":"new"},{"label":"middle"}], "nextCursor":"4"}));
        let last = page("notices", before(first["nextCursor"].as_str())?, 1)?;
        assert_eq!(last, json!({"notices": [{"label":"old"}], "nextCursor":null}));
        assert_eq!(page("signals", 2, 2)?, json!({"signals": [], "nextCursor":null}));
        Ok(())
    }

    #[test]
    fn a_decode_error_in_the_extra_row_fails_the_page() -> rusqlite::Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE entries(id INTEGER PRIMARY KEY, label TEXT, scope TEXT);
             INSERT INTO entries VALUES (1,NULL,'a'),(2,'new','a');",
        )?;
        let page = read(&db, QUERY, i64::MAX, "a", 1, "calls", |row| Ok(json!(row.get::<_, String>(1)?)));
        assert!(matches!(page, Err(rusqlite::Error::InvalidColumnType(1, _, _))));
        Ok(())
    }
}
