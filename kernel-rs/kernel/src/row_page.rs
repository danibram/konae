use rusqlite::{Connection, Row, ToSql, params};
use serde_json::{Value, json};

pub(crate) fn before(cursor: Option<&str>) -> anyhow::Result<i64> {
    match cursor {
        None => Ok(i64::MAX),
        Some(text) => text.parse::<i64>().ok().filter(|id| *id > 0)
            .ok_or_else(|| anyhow::anyhow!("Invalid cursor. Pass back the nextCursor of an earlier page.")),
    }
}

pub(crate) fn read(
    db: &Connection, sql: &str, before: i64, scope: impl ToSql, size: i64, field: &str,
    mut decode: impl FnMut(&Row<'_>) -> rusqlite::Result<Value>,
) -> rusqlite::Result<Value> {
    let mut query = db.prepare(sql)?;
    let mut rows = query.query_map(params![before, scope, size + 1], |row| Ok((row.get::<_, i64>(0)?, decode(row)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let size = size as usize;
    let next = if rows.len() > size {
        rows.truncate(size);
        rows.last().map(|(id, _)| id.to_string())
    } else { None };
    Ok(json!({ field: rows.into_iter().map(|(_, value)| value).collect::<Vec<_>>(), "nextCursor": next }))
}
