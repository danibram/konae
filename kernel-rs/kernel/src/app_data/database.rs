use std::{collections::HashSet, path::Path, sync::Arc};

use anyhow::Result;
use rusqlite::{Connection, hooks::{AuthAction, AuthContext, Authorization}};

pub const MAX_LIKE_PATTERN_BYTES: i32 = 500;

pub const MAX_APP_DATABASE_BYTES: u64 = 256 * 1024 * 1024;
pub(super) const MAX_SQLITE_VALUE_BYTES: i32 = 2 * 1024 * 1024;

pub fn query_rows<T>(
    db: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    db.prepare(sql)?.query_map(params, map)?.collect()
}

pub fn table_column_names(db: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    db.prepare("SELECT name FROM pragma_table_info(?1)")?
        .query_map([table], |row| row.get(0))?.collect()
}

pub(crate) fn table_has_column(db: &Connection, table: &str, name: &str) -> rusqlite::Result<bool> {
    db.prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name=?2")?.exists([table, name])
}

pub fn ensure_table_columns(
    db: &Connection, table: &'static str, additions: &[(&'static str, &'static str)],
) -> rusqlite::Result<()> {
    let mut existing = table_column_names(db, table)?;
    for (column, declaration) in additions {
        if existing.insert((*column).to_owned()) {
            db.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {declaration}"), [])?;
        }
    }
    Ok(())
}

pub fn exact_table_exists(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )
}

pub fn limit_database_size(db: &Connection, max_bytes: u64) -> rusqlite::Result<()> {
    let page_size: u64 = db.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    let pages = (max_bytes / page_size.max(1)).max(1);
    db.query_row(&format!("PRAGMA max_page_count = {pages}"), [], |_| Ok(()))?;
    Ok(())
}

pub use crate::actions::sql_policy::{denied_function, DENIED_FUNCTIONS};

pub fn restrict_database(db: &Connection) -> Result<()> {
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    configure_database_limits(db)?;
    arm_deadline(db)?;
    install_database_authorizer(db, None, None, false)?;
    Ok(())
}

pub(crate) fn restrict_app_database(db: &Connection, kernel_effects: Arc<std::sync::atomic::AtomicBool>) -> Result<()> {
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    configure_database_limits(db)?;
    arm_deadline(db)?;
    install_database_authorizer(db, None, Some(kernel_effects), false)?;
    Ok(())
}

pub(crate) fn restrict_function_database(db: &Connection, receipts: Arc<std::sync::atomic::AtomicBool>) -> rusqlite::Result<()> {
    db.busy_timeout(std::time::Duration::ZERO)?;
    db.pragma_update(None, "foreign_keys", true)?;
    configure_database_limits(db)?;
    install_database_authorizer(db, Some(receipts), None, false)
}

fn configure_database_limits(db: &Connection) -> rusqlite::Result<()> {
    crate::app_data::search::configure(db)?;
    db.pragma_update(None, "synchronous", "NORMAL")?;
    use_wal(db);

    limit_database_size(db, MAX_APP_DATABASE_BYTES)?;
    db.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, MAX_SQLITE_VALUE_BYTES)?;
    db.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_SQL_LENGTH, 100_000)?;
    db.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_ATTACHED, 0)?;



    db.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, MAX_LIKE_PATTERN_BYTES)?;
    Ok(())
}

pub(crate) fn restrict_admin_transaction(db: &Connection, restrict: bool) -> rusqlite::Result<()> {
    install_database_authorizer(db, None, None, restrict)
}

fn install_database_authorizer(db: &Connection, receipts: Option<Arc<std::sync::atomic::AtomicBool>>, kernel_effects: Option<Arc<std::sync::atomic::AtomicBool>>, restrict_transaction: bool) -> rusqlite::Result<()> {
    let function_connection = receipts.is_some();
    let reserved = move |name: &str, accessor: Option<&str>| {
        crate::modules::is_reserved_name(name)
            && !(name.eq_ignore_ascii_case("__konae_function_receipts")
                && accessor.is_none()
                && receipts.as_ref().is_some_and(|allowed| allowed.load(std::sync::atomic::Ordering::SeqCst)))
            && !(accessor.is_none()
                && kernel_effects.as_ref().is_some_and(|allowed| allowed.load(std::sync::atomic::Ordering::SeqCst)))
    };
    db.authorizer(Some(move |context: AuthContext<'_>| {
        if function_connection && context.accessor.is_some_and(|name| !super::search::permits_trigger_step(name, context.action)) {
            return Authorization::Deny;
        }
        match context.action {
        AuthAction::Transaction { .. } | AuthAction::Savepoint { .. } if restrict_transaction => Authorization::Deny,
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        AuthAction::CreateTable { table_name, .. } if reserved(table_name, context.accessor) => Authorization::Deny,
        AuthAction::CreateIndex { index_name, table_name } if reserved(index_name, context.accessor) || reserved(table_name, context.accessor) => Authorization::Deny,
        AuthAction::AlterTable { table_name, .. } if reserved(table_name, context.accessor) => Authorization::Deny,
        AuthAction::DropTable { table_name } if reserved(table_name, context.accessor) => Authorization::Deny,
        AuthAction::DropIndex { index_name, table_name } if reserved(index_name, context.accessor) || reserved(table_name, context.accessor) => Authorization::Deny,
        AuthAction::Read { table_name, .. } if reserved(table_name, context.accessor) => Authorization::Deny,
        AuthAction::Insert { table_name } if reserved(table_name, context.accessor) => Authorization::Deny,
        AuthAction::Update { table_name, .. } if reserved(table_name, context.accessor) => Authorization::Deny,
        AuthAction::Delete { table_name } if reserved(table_name, context.accessor) => Authorization::Deny,
        AuthAction::CreateVtable { .. } | AuthAction::DropVtable { .. } => Authorization::Deny,
        AuthAction::CreateTrigger { .. } | AuthAction::CreateTempTrigger { .. } => Authorization::Deny,
        AuthAction::CreateView { .. } | AuthAction::CreateTempView { .. } => Authorization::Deny,
        AuthAction::Pragma { pragma_name, pragma_value: None } if pragma_name.eq_ignore_ascii_case("data_version") => Authorization::Allow,
        AuthAction::Pragma { pragma_name, .. } if !["table_info", "table_xinfo", "index_list", "index_info", "foreign_key_list", "foreign_key_check", "integrity_check", "quick_check"].contains(&pragma_name.to_ascii_lowercase().as_str()) => Authorization::Deny,
        AuthAction::Function { function_name } if denied_function(function_name) => Authorization::Deny,
        _ => Authorization::Allow,
        }
    }))?;
    Ok(())
}

pub fn arm_deadline(db: &Connection) -> rusqlite::Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    db.progress_handler(10_000, Some(move || std::time::Instant::now() > deadline))
}

pub fn initialize_database(path: &Path) -> Result<()> {
    let connection = Connection::open(path)?;
    connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    Ok(())
}

pub fn use_wal(db: &Connection) {
    let mode = db.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0));
    if !mode.is_ok_and(|mode| mode.eq_ignore_ascii_case("wal")) {
        let _ = db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()));
    }
}

pub fn replace_database_file(replacement: &Path, path: &Path) -> std::io::Result<()> {
    super::connection::forget(path);
    for suffix in ["-wal", "-shm"] {
        konae_backup::sqlite_files::remove_if_present(
            &konae_backup::sqlite_files::with_suffix(path, suffix),
        )?;
    }
    std::fs::rename(replacement, path)
}
