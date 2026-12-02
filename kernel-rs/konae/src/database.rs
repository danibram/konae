use std::collections::HashSet;

use anyhow::Result;
use rusqlite::Connection;

use crate::state::Konae;

pub(crate) fn store(state: &Konae) -> Result<kernel::installation::database::ProtectedConnection> {
    Ok(kernel::installation::database::open(&state.data_root)?)
}

pub(crate) fn table_columns(
    db: &Connection,
    table: &str,
) -> Result<HashSet<String>> {
    let mut statement = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    Ok(columns)
}
