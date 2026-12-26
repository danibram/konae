use std::{
    collections::HashMap,
    path::Path,
    sync::{Mutex, RwLock, RwLockReadGuard},
    time::Duration,
};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    Batch, DAY_MS, MAX_ACCOUNT_ROWS, MAX_METRIC_ROWS, MAX_SCHEDULED_RUNS, MAX_SIGNALS,
    MAX_USAGE_ROWS, USAGE_DATABASE, USAGE_DAYS, day, function_latency, parse_day, truncate,
};
use crate::app_db::read_optional;

static OPEN_LOCK: Mutex<()> = Mutex::new(());
static REPLACEMENT: RwLock<()> = RwLock::new(());

pub(crate) fn snapshot_for_export(source: &Path, destination: &Path) -> Result<bool> {
    {
        let _file = REPLACEMENT.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !source.try_exists()? {
            return Ok(false);
        }
        crate::copies::vacuum_into(source, destination)?;
    }
    let mut db = Connection::open_with_flags(destination, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.pragma_update(None, "secure_delete", true)?;
    let transaction = db.transaction()?;
    let cleared = function_latency::clear_legacy_details(&transaction)?;
    transaction.commit()?;
    if cleared > 0 {
        db.execute_batch("VACUUM")?;
    }
    Ok(true)
}

pub(super) struct UsageConnection {
    connection: crate::app_recovery::ProtectedConnection,
    _file: RwLockReadGuard<'static, ()>,
}

impl std::ops::Deref for UsageConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl std::ops::DerefMut for UsageConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
}

pub(super) fn read_only(path: &Path) -> Result<Option<UsageConnection>> {
    let file = REPLACEMENT.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    Ok(read_optional(path)?.map(|connection| UsageConnection {
        connection,
        _file: file,
    }))
}

pub(super) fn read_snapshot<T>(
    path: &Path,
    read: impl FnOnce(Option<&Connection>) -> Result<T>,
) -> Result<T> {
    let Some(mut database) = read_only(path)? else {
        return read(None);
    };
    let snapshot = database.transaction()?;
    let result = read(Some(&snapshot))?;
    snapshot.commit()?;
    database.connection.verified_read(result)
}

pub(crate) fn replace(path: &Path, staged: Option<&Path>) -> Result<()> {
    let _file = REPLACEMENT.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(staged) = staged {
        crate::replace_database_file(staged, path)?;
    } else {
        konae_backup::sqlite_files::remove_database(path)?;
    }
    Ok(())
}

pub(super) fn open(path: &Path) -> Result<UsageConnection> {
    let file = REPLACEMENT.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    let _opening = OPEN_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let connection = crate::app_recovery::open_read_write(path)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    crate::use_wal(&connection);
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS usage_daily(
           day TEXT NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL, count INTEGER NOT NULL,
           PRIMARY KEY(day, kind, name));
         CREATE TABLE IF NOT EXISTS signals(
           id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, at INTEGER NOT NULL, properties TEXT NOT NULL);
         CREATE INDEX IF NOT EXISTS signals_by_name ON signals(name, id);
         CREATE TABLE IF NOT EXISTS scheduled_runs(
           id INTEGER PRIMARY KEY AUTOINCREMENT, action TEXT NOT NULL, at INTEGER NOT NULL,
           outcome TEXT NOT NULL, changes INTEGER NOT NULL, error TEXT);
         CREATE INDEX IF NOT EXISTS scheduled_runs_by_time ON scheduled_runs(at);
         CREATE TABLE IF NOT EXISTS schedule_state(
           action TEXT PRIMARY KEY, schedule TEXT NOT NULL, slot INTEGER NOT NULL,
           completed INTEGER NOT NULL DEFAULT 1);",
    )?;
    let has_completed = {
        let mut columns = connection.prepare("PRAGMA table_info(schedule_state)")?;
        columns.query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .iter().any(|column| column == "completed")
    };
    if !has_completed {
        connection.execute_batch(
            "ALTER TABLE schedule_state ADD COLUMN completed INTEGER NOT NULL DEFAULT 1;
             UPDATE schedule_state SET completed = CASE
               WHEN schedule != 'cron' THEN 1
               WHEN EXISTS (
                 SELECT 1 FROM scheduled_runs
                 WHERE scheduled_runs.action = schedule_state.action
                   AND scheduled_runs.at >= schedule_state.slot * 60000
               ) THEN 1
               ELSE 0
             END;",
        )?;
    }
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS metric_daily(
           day TEXT NOT NULL, feature TEXT NOT NULL, name TEXT NOT NULL, origin TEXT NOT NULL,
           outcome TEXT NOT NULL, count INTEGER NOT NULL, last_at INTEGER NOT NULL,
           PRIMARY KEY(day, feature, name, origin, outcome));
         CREATE TABLE IF NOT EXISTS metric_meta(key TEXT PRIMARY KEY, value INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS account_daily(
           day TEXT NOT NULL, account TEXT NOT NULL, kind TEXT NOT NULL, count INTEGER NOT NULL, last_at INTEGER NOT NULL,
           PRIMARY KEY(day, account, kind));",
    )?;
    connection.execute("INSERT OR IGNORE INTO metric_meta VALUES('started_at', ?1)", [crate::now_ms() as i64])?;
    connection.execute(
        "INSERT OR IGNORE INTO metric_meta VALUES('accounts_started_at', ?1)",
        [crate::now_ms() as i64],
    )?;
    Ok(UsageConnection {
        connection,
        _file: file,
    })
}

pub struct Run<'a> {
    pub action: &'a str,
    pub at: u64,
    pub changes: Option<u64>,
    pub error: Option<String>,
}

pub(crate) fn reset_restored_schedule_baseline(path: &Path) -> Result<()> {
    if path.try_exists()? {
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        if crate::table_exists(&db, "schedule_state")? {
            db.execute("DELETE FROM schedule_state", [])?;
        }
    }
    Ok(())
}

pub fn schedule_slots(folder: &Path) -> Result<HashMap<String, (String, i64)>> {
    let db = open(&folder.join(USAGE_DATABASE))?;
    let mut query = db.prepare("SELECT action, schedule, slot FROM schedule_state")?;
    let rows = query.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, (row.get::<_, String>(1)?, row.get::<_, i64>(2)?))) })?;
    Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
}

pub fn schedule_baseline(folder: &Path, action: &str, schedule: &str, slot: i64) -> Result<()> {
    let db = open(&folder.join(USAGE_DATABASE))?;
    write_schedule_slot(&db, action, schedule, slot)
}

pub(crate) fn prepare_schedule_slot(
    folder: &Path,
    action: &str,
    schedule: &str,
    slot: i64,
) -> Result<Option<i64>> {
    let db = open(&folder.join(USAGE_DATABASE))?;
    let previous: Option<(String, i64)> = db
        .query_row(
            "SELECT schedule, slot FROM schedule_state WHERE action=?1",
            [action],
            |row| Ok((row.get(0)?, row.get(1)?)),
).optional()?;
    if let Some((stored_schedule, stored_slot)) = previous
        && stored_schedule == schedule { return Ok((stored_slot < slot).then_some(stored_slot));
    }
    write_schedule_slot(&db, action, schedule, slot)?;
    Ok(None)
}

fn write_schedule_slot(db: &Connection, action: &str, schedule: &str, slot: i64) -> Result<()> {
    db.execute(
        "INSERT INTO schedule_state(action, schedule, slot, completed) VALUES(?1, ?2, ?3, 1)
         ON CONFLICT(action) DO UPDATE SET schedule = excluded.schedule, slot = excluded.slot, completed = 1",
        params![action, schedule, slot],
    )?;
    Ok(())
}

pub fn record_run(folder: &Path, run: &Run, schedule: &str, slot: i64) -> Result<()> {
    record_scheduled_run(folder, run, RunKind::Timer { schedule, slot })
}

pub(crate) fn record_manual_schedule_run(folder: &Path, run: &Run) -> Result<()> {
    record_scheduled_run(folder, run, RunKind::Manual)
}

pub(crate) fn claim_cron(folder: &Path, name: &str, slot: i64) -> Result<bool> {
    let mut db = open(&folder.join(USAGE_DATABASE))?;
    let transaction = db.transaction()?;
    let current: Option<(String, i64, bool)> = transaction.query_row(
        "SELECT schedule, slot, completed FROM schedule_state WHERE action=?1",
        [name],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    if let Some((schedule, current_slot, completed)) = current {
        if current_slot > slot {
            transaction.commit()?;
            return Ok(false);
        }
        if current_slot == slot {
            transaction.commit()?;
            return Ok(schedule == "cron" && !completed);
        }
    }
    transaction.execute(
        "INSERT INTO schedule_state(action, schedule, slot, completed) VALUES(?1, 'cron', ?2, 0)
         ON CONFLICT(action) DO UPDATE SET schedule = 'cron', slot = excluded.slot, completed = 0
         WHERE schedule_state.slot < excluded.slot",
        params![name, slot],
    )?;
    transaction.commit()?;
    Ok(true)
}

pub(crate) fn record_cron(folder: &Path, run: &Run, slot: Option<i64>) -> Result<()> {
    record_scheduled_run(folder, run, RunKind::Cron { slot })
}

#[derive(Clone, Copy)]
enum RunKind<'a> {
    Timer { schedule: &'a str, slot: i64 },
    Manual,
    Cron { slot: Option<i64> },
}

fn record_scheduled_run(folder: &Path, run: &Run, kind: RunKind<'_>) -> Result<()> {
    let mut db = open(&folder.join(USAGE_DATABASE))?;
    let transaction = db.transaction()?;
    let outcome = if run.changes.is_some() {
        "ok" } else { "failed" };
    transaction.execute(
        "INSERT INTO scheduled_runs(action, at, outcome, changes, error) VALUES(?1, ?2, ?3, ?4, ?5)",
        params![run.action, run.at as i64, outcome, run.changes.unwrap_or(0) as i64, run.error.as_deref().map(|text| truncate(text, 500))],
    )?;
    transaction.execute(
        "INSERT INTO usage_daily(day, kind, name, count) VALUES(?1, 'scheduled', ?2, 1)
         ON CONFLICT(day, kind, name) DO UPDATE SET count = count + 1",
        params![day(run.at), run.action],
    )?;
    if let RunKind::Cron { slot: Some(slot) } = kind {
        let finalized = transaction.execute(
            "UPDATE schedule_state SET completed=1 WHERE action=?1 AND schedule='cron' AND slot=?2",
            params![run.action, slot],
        )?;
        anyhow::ensure!(finalized == 1, "Cron slot claim could not be finalized.");
    }
    metric(
        &transaction,
        run.at,
        "execution",
        run.action,
        "schedule",
        if !matches!(kind, RunKind::Cron { .. }) && run.changes == Some(0) {
            "unchanged" } else { outcome }, 1)?;
    if let RunKind::Timer { schedule, slot } = kind
        && run.changes.is_some() { write_schedule_slot(&transaction, run.action, schedule, slot)?;
    }
    prune(&transaction, run.at)?;
    transaction.commit()?;
    Ok(())
}

pub(super) enum BatchWrite {
    Committed,
    MissingFolder,
}

pub(super) fn write(folder: &Path, batch: &Batch, now: u64) -> Result<BatchWrite> {
    match folder.metadata() {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => anyhow::bail!("Usage path is not a folder."),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BatchWrite::MissingFolder);
        }
        Err(failure) => return Err(failure.into()),
    }
    let mut connection = open(&folder.join(USAGE_DATABASE))?;
    let transaction = connection.transaction()?;
    function_latency::clear_legacy_details(&transaction)?;
    for ((utc_day, kind, name), count) in &batch.counts {
        transaction
            .prepare_cached(
                "INSERT INTO usage_daily(day, kind, name, count) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(day, kind, name) DO UPDATE SET count = count + excluded.count",
)?.execute(params![day(utc_day * DAY_MS), kind, name, count])?;
    }
    for (key, (count, last_at)) in &batch.executions {
        metric(
            &transaction,
            *last_at,
            "execution",
            &key.name,
            &key.origin,
            &key.outcome,
            *count,
        )?;
    }
    if !batch.function_timings.is_empty() {
        function_latency::initialize(&transaction)?;
        function_latency::write_timings(&transaction, &batch.function_timings)?;
    }
    if !batch.function_action_timings.is_empty() {
        function_latency::initialize_actions(&transaction)?;
        function_latency::write_actions(&transaction, &batch.function_action_timings)?;
    }
    for ((day, account, kind), (count, at)) in &batch.accounts {
        transaction.execute(
            "INSERT INTO account_daily(day, account, kind, count, last_at) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(day, account, kind) DO UPDATE SET count = count + excluded.count, last_at = max(last_at, excluded.last_at)",
            params![day, account, kind.name(), count, *at as i64],
        )?;
    }
    for (at, name, properties) in &batch.signals {
        metric(&transaction, *at, "signal", name, "kernel", "recorded", 1)?;
        transaction.execute(
            "INSERT INTO signals(name, at, properties) VALUES(?1, ?2, ?3)",
            params![name, *at as i64, properties],
        )?;
    }
    prune(&transaction, now)?;
    transaction.commit()?;
    Ok(BatchWrite::Committed)
}

pub(super) fn metric(
    db: &Connection,
    at: u64,
    feature: &str,
    name: &str,
    origin: &str,
    outcome: &str,
    count: i64,
) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO metric_daily VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(day, feature, name, origin, outcome) DO UPDATE SET
           count = count + excluded.count, last_at = max(last_at, excluded.last_at)",
    )?
    .execute(params![
        day(at),
        feature,
        name,
        origin,
        outcome,
        count,
        at as i64 ])?;
    Ok(())
}

pub(super) fn prune(db: &Connection, now: u64) -> Result<()> {
    function_latency::prune(db, now)?;
    function_latency::prune_actions(db, now)?;
    let cutoff = day(now.saturating_sub((USAGE_DAYS as u64 - 1) * 86_400_000));
    prune_daily(db, "usage_daily", MAX_USAGE_ROWS, &cutoff)?;
    prune_daily(db, "metric_daily", MAX_METRIC_ROWS, &cutoff)?;
    prune_daily(db, "account_daily", MAX_ACCOUNT_ROWS, &cutoff)?;
    db.execute("DELETE FROM signals WHERE id <= (SELECT MAX(id) FROM signals) - ?1", [MAX_SIGNALS])?;
    db.execute(
        "DELETE FROM scheduled_runs WHERE id <= (SELECT MAX(id) FROM scheduled_runs) - ?1",
        [MAX_SCHEDULED_RUNS],
    )?;
    Ok(())
}

fn prune_daily(db: &Connection, table: &str, limit: i64, cutoff: &str) -> Result<()> {
    let needed: bool = db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE day < ?1) OR (SELECT COUNT(*) FROM {table}) > ?2"),
        params![cutoff, limit],
        |row| row.get(0),
    )?;
    if !needed {
        return Ok(());
    }

    prune_expired_or_excess(db, table, limit, cutoff)
}

fn prune_expired_or_excess(db: &Connection, table: &str, limit: i64, cutoff: &str) -> Result<()> {
    let predicate = format!(
        "day < ?1 OR rowid IN (SELECT rowid FROM {table} ORDER BY day LIMIT max(0, (SELECT COUNT(*) FROM {table}) - ?2))"
    );
    let latest: Option<String> = db.query_row(
        &format!("SELECT MAX(day) FROM {table} WHERE {predicate}"),
        params![cutoff, limit],
        |r| r.get(0),
    )?;
    if let Some(latest) = latest {
        db.execute("INSERT INTO metric_meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = max(value, excluded.value)",
            params![format!("{table}_pruned_through"), parse_day(&latest).unwrap_or(0) * 86_400_000])?;
        db.execute(&format!("DELETE FROM {table} WHERE {predicate}"), params![cutoff, limit])?;
    }
    Ok(())
}

#[cfg(test)]
mod cron_claim_tests {
    use super::*;

    fn scratch() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("konae-cron-claim-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn cron_claim_retries_without_a_final_run_and_deduplicates_a_completed_slot() {
        let root = scratch();
        let action = "cron:tick";
        let slot = 31_000;

        assert!(claim_cron(&root, action, slot).unwrap());
        assert!(claim_cron(&root, action, slot).unwrap(), "an unfinished claim is recoverable");
        record_cron(
            &root,
            &Run { action, at: slot as u64 * 60_000 + 1, changes: Some(0), error: None },
            Some(slot),
        ).unwrap();
        assert!(!claim_cron(&root, action, slot).unwrap(), "a completed slot is deduplicated");
        assert!(claim_cron(&root, action, slot + 1).unwrap(), "the next slot remains claimable");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn old_cron_claims_are_reconciled_from_their_final_run_rows() {
        let root = scratch();
        let path = root.join(USAGE_DATABASE);
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE scheduled_runs(
               id INTEGER PRIMARY KEY AUTOINCREMENT, action TEXT NOT NULL, at INTEGER NOT NULL,
               outcome TEXT NOT NULL, changes INTEGER NOT NULL, error TEXT);
             CREATE TABLE schedule_state(action TEXT PRIMARY KEY, schedule TEXT NOT NULL, slot INTEGER NOT NULL);
             INSERT INTO schedule_state VALUES('cron:done','cron',10);
             INSERT INTO schedule_state VALUES('cron:pending','cron',11);
             INSERT INTO scheduled_runs(action,at,outcome,changes) VALUES('cron:done',600123,'ok',0);",
        ).unwrap();
        drop(db);

        let _ = open(&path).unwrap();
        assert!(!claim_cron(&root, "cron:done", 10).unwrap());
        assert!(claim_cron(&root, "cron:pending", 11).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod retention;
