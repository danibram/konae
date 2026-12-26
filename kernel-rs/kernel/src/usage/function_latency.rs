use std::{collections::BTreeMap, time::Duration};

use super::FunctionActionTiming;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub const MAX_SAMPLES: i64 = 10_000;
const MAX_SERIES: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FunctionOutcome {
    Ok,
    Refused,
    Failed,
    DeadlineExceeded,
    MutationOutcomeUnknown,
    Replayed,
}

impl FunctionOutcome {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::MutationOutcomeUnknown => "mutation_outcome_unknown",
            Self::Replayed => "replayed",
        }
    }
}

pub struct FunctionTiming {
    pub name: String,
    pub version: String,
    pub budget: Duration,
    pub total: Duration,
    pub queue: Duration,
    pub initialization: Duration,
    pub execution: Duration,
    pub cold: bool,
    pub timed_out: bool,
    pub outcome: FunctionOutcome,
    pub error_code: Option<String>,
    pub error_detail: Option<String>,
}

impl FunctionTiming {
    pub(super) fn valid(&self) -> bool {
        !self.name.is_empty()
            && self.name.len() <= 64
            && !self.version.is_empty()
            && self.version.len() <= 128
            && self
                .error_code
                .as_ref()
                .is_none_or(|value| !value.is_empty() && value.len() <= 64)
            && self
                .error_detail
                .as_ref()
                .is_none_or(|value| value.len() <= 4096)
            && self.budget >= Duration::from_millis(1)
            && [
                self.budget,
                self.total,
                self.queue,
                self.initialization,
                self.execution,
            ]
            .iter()
            .all(|duration| *duration <= Duration::from_secs(86_400))
    }
}

pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS function_latency (
            id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL,
            name TEXT NOT NULL, version TEXT NOT NULL, budget_us INTEGER NOT NULL,
            total_us INTEGER NOT NULL, queue_us INTEGER NOT NULL,
            initialization_us INTEGER NOT NULL, execution_us INTEGER NOT NULL,
            cold INTEGER NOT NULL, timed_out INTEGER NOT NULL, outcome TEXT NOT NULL,
            error_code TEXT, error_detail TEXT);
        CREATE INDEX IF NOT EXISTS function_latency_by_time ON function_latency(at);",
    )?;
    crate::ensure_table_columns(db, "function_latency", &[("error_code", "TEXT"), ("error_detail", "TEXT")])?;
    Ok(())
}

pub(super) fn clear_legacy_details(db: &Connection) -> Result<usize> {
    if !Samples::Function.exists(db)? {
        return Ok(0);
    }
    if !crate::table_has_column(db, "function_latency", "error_detail")? {
        return Ok(0);
    }
    Ok(db.execute(
        "UPDATE function_latency SET error_detail=NULL WHERE error_detail IS NOT NULL",
        [],
    )?)
}

pub(super) fn initialize_actions(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS function_action_latency (
        id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, action TEXT NOT NULL,
        version TEXT NOT NULL, origin TEXT NOT NULL, duration_us INTEGER NOT NULL,
        sqlite_us INTEGER NOT NULL, rows_read INTEGER, rows_written INTEGER,
        reply_bytes INTEGER, error_code TEXT
    ); CREATE INDEX IF NOT EXISTS function_action_latency_by_time ON function_action_latency(at);",
    )?;
    Ok(())
}

pub(super) fn write_actions(db: &Connection, samples: &[(u64, FunctionActionTiming)]) -> Result<()> {
    let mut insert = db.prepare_cached(
        "INSERT INTO function_action_latency(at,action,version,origin,duration_us,sqlite_us,
          rows_read,rows_written,reply_bytes,error_code)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
    )?;
    for (at, sample) in samples {
        insert.execute(params![
            *at as i64,
            super::truncate(&sample.action, 64),
            super::truncate(&sample.version, 128),
            sample.origin,
            sample.duration.as_micros() as i64,
            sample.sqlite.as_micros() as i64,
            sample.rows_read.map(i64::from),
            sample.rows_written.map(i64::from),
            sample.reply_bytes.map(i64::from),
            sample.error_code.as_deref().map(|code| super::truncate(code, 64)),
        ])?;
    }
    Ok(())
}

pub(super) fn prune_actions(db: &Connection, now: u64) -> Result<()> {
    prune_samples(db, now, Samples::Action)
}

pub(super) fn read_actions(snapshot: Option<&Connection>, from: i64, to: i64) -> Result<Value> {
    let empty = json!({"series": [], "maxSamples": MAX_SAMPLES, "seriesLimit": MAX_SERIES, "seriesTruncated": false, "retainedOnly": true});
    let Some(db) = snapshot else {
        return Ok(empty);
    };
    if !Samples::Action.exists(db)? {
        return Ok(empty);
    }
    let (pruned, retained_from) = Samples::Action.retention_bounds(db)?;
    let mut query = db.prepare("SELECT action,version,origin,duration_us,sqlite_us,rows_read,rows_written,reply_bytes,error_code,at FROM function_action_latency WHERE at >= ?1 AND at < ?2 ORDER BY id DESC LIMIT ?3")?;
    let mut rows = query.query(params![from, to, MAX_SAMPLES])?;
    let mut groups: BTreeMap<
        (String, String, String),
        (
            Vec<i64>,
            Vec<i64>,
            u64,
            u64,
            u64,
            BTreeMap<String, u64>,
            i64,
        ),
    > = BTreeMap::new();
    let mut sample_count = 0u64;
    while let Some(row) = rows.next()? {
        sample_count += 1;
        let key = (row.get(0)?, row.get(1)?, row.get(2)?);
        let group = groups.entry(key).or_default();
        group.0.push(row.get(3)?);
        group.1.push(row.get(4)?);
        group.2 += row.get::<_, Option<i64>>(5)?.unwrap_or(0).max(0) as u64;
        group.3 += row.get::<_, Option<i64>>(6)?.unwrap_or(0).max(0) as u64;
        group.4 += row.get::<_, Option<i64>>(7)?.unwrap_or(0).max(0) as u64;
        if let Some(code) = row.get::<_, Option<String>>(8)? {
            *group.5.entry(code).or_default() += 1;
        }
        group.6 = group.6.max(row.get(9)?);
    }
    let mut series: Vec<Value> = groups.into_iter().map(|((action,version,origin),(mut duration,mut sqlite,rows_read,rows_written,reply_bytes,errors,last_at))|
        json!({"action":action,"version":version,"origin":origin,"samples":duration.len(),"duration":percentiles(&mut duration),"sqlite":percentiles(&mut sqlite),"rowsRead":rows_read,"rowsWritten":rows_written,"replyBytes":reply_bytes,"errors":errors,"lastAt":last_at})).collect();
    series.sort_by_key(|value| std::cmp::Reverse(value["lastAt"].as_i64().unwrap_or_default()));
    let truncated = series.len() > MAX_SERIES;
    series.truncate(MAX_SERIES);
    Ok(
        json!({"series":series,"maxSamples":MAX_SAMPLES,"seriesLimit":MAX_SERIES,"seriesTruncated":truncated,"retainedOnly":true,"samples":sample_count,"queueDrops":super::dropped(),"prunedThrough":pruned,"retainedFrom":retained_from}),
    )
}

pub(super) fn write_timings(db: &Connection, samples: &[(u64, FunctionTiming)]) -> Result<()> {
    let mut insert = db.prepare_cached(
        "INSERT INTO function_latency(at,name,version,budget_us,total_us,queue_us,
          initialization_us,execution_us,cold,timed_out,outcome,error_code,error_detail)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
    )?;
    for (at, sample) in samples {
        insert.execute(params![
            *at as i64,
            sample.name,
            sample.version,
            sample.budget.as_micros() as i64,
            sample.total.as_micros() as i64,
            sample.queue.as_micros() as i64,
            sample.initialization.as_micros() as i64,
            sample.execution.as_micros() as i64,
            sample.cold,
            sample.timed_out,
            sample.outcome.name(),
            sample.error_code.as_deref().map(|value| super::truncate(value, 64)),
            None::<&str>,
        ])?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Samples {
    Function,
    Action,
}

impl Samples {
    fn retention_bounds(self, db: &Connection) -> Result<(Option<i64>, Option<i64>)> {
        let table = self.table();
        let pruned = db.query_row(
            "SELECT value FROM metric_meta WHERE key=?1",
            [format!("{table}_pruned_through")],
            |row| row.get(0),
        ).ok();
        let retained_from = db.query_row(&format!("SELECT MIN(at) FROM {table}"), [], |row| row.get(0))?;
        Ok((pruned, retained_from))
    }

    fn table(self) -> &'static str {
        match self {
            Self::Function => "function_latency",
            Self::Action => "function_action_latency",
        }
    }

    fn exists(self, db: &Connection) -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?1)",
            [self.table()],
            |row| row.get(0),
        )?)
    }
}

pub(super) fn prune(db: &Connection, now: u64) -> Result<()> {
    prune_samples(db, now, Samples::Function)
}

fn prune_samples(db: &Connection, now: u64, samples: Samples) -> Result<()> {
    if !samples.exists(db)? {
        return Ok(());
    }
    let table = samples.table();
    let cutoff = now.saturating_sub(super::USAGE_DAYS as u64 * 86_400_000) as i64;
    // Apply the count limit to the original rows, even when newer IDs have expired.
    let overflow: Option<i64> = db
        .query_row(
            &format!("SELECT id FROM {table} ORDER BY id DESC LIMIT 1 OFFSET ?1"),
            [MAX_SAMPLES],
            |row| row.get(0),
        )
        .optional()?;
    let expired: Option<i64> = db.query_row(
        &format!("SELECT MAX(at) FROM {table} WHERE at < ?1"),
        [cutoff],
        |row| row.get(0),
    )?;
    let mut removed = expired;
    if let Some(id) = overflow {
        // Scan only the excess rows instead of searching the time index for an older ID.
        let latest: i64 = db.query_row(
            &format!("SELECT MAX(at) FROM {table} NOT INDEXED WHERE id <= ?1"),
            [id],
            |row| row.get(0),
        )?;
        removed = removed.max(Some(latest));
        db.execute(&format!("DELETE FROM {table} WHERE id <= ?1"), [id])?;
    }
    if expired.is_some() {
        db.execute(&format!("DELETE FROM {table} WHERE at < ?1"), [cutoff])?;
    }
    if let Some(at) = removed {
        db.execute(
            "INSERT INTO metric_meta(key,value) VALUES(?1,?2)
            ON CONFLICT(key) DO UPDATE SET value=max(value,excluded.value)",
            params![format!("{table}_pruned_through"), at],
        )?;
    }
    Ok(())
}

#[derive(Default)]
struct Group {
    total: Vec<i64>,
    queue: Vec<i64>,
    initialization: Vec<i64>,
    execution: Vec<i64>,
    cold: u64,
    timeouts: u64,
    failures: u64,
    unknown: u64,
    replays: u64,
    last_at: i64,
    errors: BTreeMap<String, u64>,
}

fn percentiles(values: &mut [i64]) -> Value {
    values.sort_unstable();
    let at = |percent: usize| values[(values.len() * percent).div_ceil(100) - 1] as f64 / 1000.0;
    json!({"p50Ms": at(50), "p95Ms": at(95), "p99Ms": at(99),
        "maxMs": values.last().copied().unwrap_or(0) as f64 / 1000.0})
}

pub(super) fn read(snapshot: Option<&Connection>, from: i64, to: i64) -> Result<Value> {
    let empty = json!({"series": [], "maxSamples": MAX_SAMPLES, "seriesLimit": MAX_SERIES,
        "seriesTruncated": false, "retainedOnly": true,
        "prunedThrough": null, "retainedFrom": null});
    let Some(db) = snapshot else {
        return Ok(empty);
    };
    if !Samples::Function.exists(db)? {
        return Ok(empty);
    }
    let (pruned, retained_from) = Samples::Function.retention_bounds(db)?;
    let columns = crate::table_column_names(db, "function_latency")?;
    let error_fields = if columns.contains("error_code") {
        "substr(error_code,1,64),NULL" } else { "NULL,NULL" };
    let mut groups: BTreeMap<(String, String, i64), Group> = BTreeMap::new();
    let mut query = db.prepare(&format!(
        "SELECT substr(name,1,64),substr(version,1,128),budget_us,total_us,
        queue_us,initialization_us,execution_us,cold,timed_out,substr(outcome,1,32),at,
        {error_fields} FROM function_latency WHERE at >= ?1 AND at < ?2 ORDER BY id DESC LIMIT ?3"
    ))?;
    let mut rows = query.query(params![from, to, MAX_SAMPLES])?;
    while let Some(row) = rows.next()? {
        let budget: i64 = row.get(2)?;
        anyhow::ensure!(budget > 0, "Invalid function timing budget.");
        let group = groups.entry((row.get(0)?, row.get(1)?, budget)).or_default();
        group.total.push(row.get(3)?);
        group.queue.push(row.get(4)?);
        group.initialization.push(row.get(5)?);
        group.execution.push(row.get(6)?);
        group.cold += u64::from(row.get::<_, bool>(7)?);
        group.timeouts += u64::from(row.get::<_, bool>(8)?);
        let outcome: String = row.get(9)?;
        group.failures += u64::from(!matches!(outcome.as_str(), "ok" | "replayed"));
        group.unknown += u64::from(outcome == "mutation_outcome_unknown");
        group.replays += u64::from(outcome == "replayed");
        group.last_at = group.last_at.max(row.get(10)?);
        if let Some(code) = row.get::<_, Option<String>>(11)? {
            *group.errors.entry(code).or_default() += 1;
        }
    }
    let mut recent: Vec<_> = groups.iter_mut().collect();
    recent.sort_by_key(|(_, group)| std::cmp::Reverse(group.last_at));
    let truncated = recent.len() > MAX_SERIES;
    recent.truncate(MAX_SERIES);
    let series: Vec<Value> = recent.into_iter()
        .map(|((name, version, budget), group)| {
            let total = percentiles(&mut group.total);
            json!({"name": name, "version": version, "limitMs": *budget as f64 / 1000.0,
            "samples": group.total.len(), "coldStarts": group.cold, "timeouts": group.timeouts,
            "failures": group.failures, "uncertain": group.unknown, "replays": group.replays,
            "budgetP95Percent": total["p95Ms"].as_f64().unwrap() * 100_000.0 / *budget as f64,
            "total": total, "queue": percentiles(&mut group.queue),
            "initialization": percentiles(&mut group.initialization),
            "execution": percentiles(&mut group.execution), "lastAt": group.last_at,
            "errorCounts": group.errors})
        }).collect();
    Ok(
        json!({"series": series, "maxSamples": MAX_SAMPLES, "seriesLimit": MAX_SERIES,
        "seriesTruncated": truncated, "retainedOnly": true,
        "prunedThrough": pruned, "retainedFrom": retained_from}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{Batch, DAY_MS, Event, Message, day, read_usage, writer};
    use std::sync::mpsc::sync_channel;

    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Self {
            let folder = std::env::temp_dir().join(format!("konae-function-latency-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }
        fn path(&self) -> std::path::PathBuf {
            self.0.join(crate::usage::USAGE_DATABASE)
        }
        fn database(&self) -> Connection {
            Connection::open(self.path()).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn timing(milliseconds: u64) -> FunctionTiming {
        FunctionTiming {
            name: "orders".into(),
            version: "version-a".into(),
            budget: Duration::from_millis(100),
            total: Duration::from_millis(milliseconds),
            queue: Duration::from_millis(2),
            initialization: Duration::ZERO,
            execution: Duration::from_millis(milliseconds.saturating_sub(2)),
            cold: false,
            timed_out: false,
            outcome: FunctionOutcome::Ok,
            error_code: None,
            error_detail: None,
        }
    }

    #[test]
    fn function_series_keep_the_newest_groups_and_break_ties_by_key() -> Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        let mut tied = timing(30);
        tied.version = "version-b".into();
        let mut lower = timing(20);
        lower.budget = Duration::from_millis(50);
        write_timings(&db, &[(1, lower), (1, timing(10)), (1, tied)])?;
        for i in 0..MAX_SERIES - 3 {
            let mut sample = timing(40);
            sample.name = format!("report{i}");
            write_timings(&db, &[(2 + i as u64, sample)])?;
        }
        let full = read(Some(&db), 0, i64::MAX)?;
        assert_eq!(full["seriesTruncated"], false);
        let all = full["series"].as_array().unwrap();
        assert_eq!(all.len(), MAX_SERIES);
        assert_eq!(all[MAX_SERIES - 3]["limitMs"], 50.0);
        assert_eq!(all[MAX_SERIES - 2]["limitMs"], 100.0);
        assert_eq!(all[MAX_SERIES - 1]["version"], "version-b");

        let mut newest = timing(50);
        newest.name = "summary".into();
        write_timings(&db, &[(500, newest)])?;
        let capped = read(Some(&db), 0, i64::MAX)?;
        assert_eq!(capped["seriesTruncated"], true);
        let kept = capped["series"].as_array().unwrap();
        assert_eq!(kept[0]["name"], "summary");
        assert_eq!(&kept[1..], &all[..MAX_SERIES - 1]);

        db.execute("UPDATE function_latency SET budget_us=0 WHERE version='version-b'", [])?;
        assert_eq!(read(Some(&db), 0, i64::MAX).unwrap_err().to_string(), "Invalid function timing budget.");
        Ok(())
    }

    #[test]
    #[ignore]
    fn bench_round7_latencyseries() -> Result<()> {
        for (case, groups) in [
            ("single", 1), ("limit", MAX_SERIES), ("over", MAX_SERIES + 1), ("many", 1000),
        ] {
            let db = Connection::open_in_memory()?;
            initialize(&db)?;
            let timings = (0..groups * 10).map(|i| {
                let key = i % groups;
                let mut sample = timing(5 + (i / groups) as u64);
                sample.name = format!("orders{:02}", key % 20);
                sample.version = format!("v{:02}", key / 20);
                (i as u64 + 1, sample)
            }).collect::<Vec<_>>();
            write_timings(&db, &timings)?;
            let mut samples = Vec::with_capacity(31);
            for run in 0..36 {
                let start = std::time::Instant::now();
                let summary = read(Some(&db), 0, i64::MAX)?;
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(summary["seriesTruncated"], groups > MAX_SERIES);
                let series = summary["series"].as_array().unwrap();
                assert_eq!(series.len(), groups.min(MAX_SERIES));
                for (i, group) in series.iter().enumerate() {
                    assert_eq!(group["lastAt"], timings.len() - i);
                    assert_eq!(group["samples"], 10);
                    assert_eq!(group["total"]["p95Ms"], 14.0);
                }
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("latencyseries case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
        Ok(())
    }

    #[test]
    fn failed_batches_leave_no_rows_or_parameters_for_the_next_batch() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        initialize(&db)?;
        initialize_actions(&db)?;
        db.execute_batch(
            "CREATE UNIQUE INDEX one_timing ON function_latency(at);
             CREATE UNIQUE INDEX one_action ON function_action_latency(at);",
        )?;
        let mut function = timing(10);
        let mut action = FunctionActionTiming {
            action: "inventory.read".into(),
            version: "v1".into(),
            origin: "function".into(),
            duration: Duration::from_micros(120),
            sqlite: Duration::from_micros(30),
            rows_read: Some(2),
            rows_written: Some(1),
            reply_bytes: Some(64),
            error_code: Some("failed".into()),
        };
        function.error_code = action.error_code.clone();
        let tx = db.transaction()?;
        assert!(write_timings(&tx, &[(1, timing(10)), (1, function)]).is_err());
        tx.rollback()?;
        let tx = db.transaction()?;
        assert!(write_actions(&tx, &[(1, action.clone()), (1, action.clone())]).is_err());
        tx.rollback()?;

        action.rows_read = None;
        action.rows_written = None;
        action.reply_bytes = None;
        action.error_code = None;
        let tx = db.transaction()?;
        write_timings(&tx, &[(2, timing(20))])?;
        write_actions(&tx, &[(2, action)])?;
        tx.commit()?;
        for table in ["function_latency", "function_action_latency"] {
            let counts: (i64, i64, i64) = db.query_row(
                &format!("SELECT COUNT(*), MIN(at), COUNT(error_code) FROM {table}"),
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(counts, (1, 2, 0));
        }
        let empty: bool = db.query_row(
            "SELECT rows_read IS NULL AND rows_written IS NULL AND reply_bytes IS NULL
             FROM function_action_latency",
            [],
            |row| row.get(0),
        )?;
        assert!(empty);
        Ok(())
    }

    #[test]
    fn retention_counts_sparse_ids_before_expiring_out_of_order_samples() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute("CREATE TABLE metric_meta(key TEXT PRIMARY KEY, value INTEGER)", [])?;
        let now = crate::usage::USAGE_DAYS as u64 * DAY_MS + 100;
        for samples in [Samples::Function, Samples::Action] {
            let table = samples.table();
            db.execute_batch(&format!(
                "CREATE TABLE {table}(id INTEGER PRIMARY KEY, at INTEGER NOT NULL);
                 CREATE INDEX {table}_by_time ON {table}(at);
                 WITH RECURSIVE seq(n) AS (
                    VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < {MAX_SAMPLES}
                 ) INSERT INTO {table} SELECT n*3, 100 FROM seq;"
            ))?;
            db.execute(&format!("INSERT INTO {table} VALUES(-10, 95)"), [])?;
            prune_samples(&db, now, samples)?;
            assert_eq!(samples.retention_bounds(&db)?, (Some(95), Some(100)));
            prune_samples(&db, now, samples)?;
            assert_eq!(samples.retention_bounds(&db)?, (Some(95), Some(100)));

            db.execute(&format!("INSERT INTO {table} VALUES(-8, 99), (-1, 200)"), [])?;
            db.execute(&format!("UPDATE {table} SET at=98 WHERE id=6"), [])?;
            prune_samples(&db, now, samples)?;
            let retained: (i64, i64, i64) = db.query_row(
                &format!("SELECT COUNT(*), MIN(id), MAX(id) FROM {table}"),
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(retained, (MAX_SAMPLES - 1, 3, MAX_SAMPLES * 3));
            assert_eq!(samples.retention_bounds(&db)?, (Some(200), Some(100)));

            prune_samples(&db, now + 1, samples)?;
            assert_eq!(samples.retention_bounds(&db)?, (Some(200), None));
        }
        Ok(())
    }

    #[test]
    fn exact_percentiles_and_budget_ratio_come_from_retained_samples() {
        let fixture = Fixture::new();
        let now = 1_800_000_000_000;
        let batch = Batch { function_timings: (1..=100).map(|n| (now + n, timing(n))).collect(),..Batch::default() };
        crate::usage::write(&fixture.0, &batch, now + 100).unwrap();
        let summary = read(Some(&fixture.database()), now as i64, now as i64 + 101).unwrap();
        let group = &summary["series"][0];
        assert_eq!(group["samples"], 100);
        assert_eq!(group["total"], json!({"p50Ms":50.0,"p95Ms":95.0,"p99Ms":99.0,"maxMs":100.0}));
        assert_eq!(group["budgetP95Percent"], 95.0);
        assert_eq!(group["queue"]["p95Ms"], 2.0);
        assert_eq!(group["initialization"]["maxMs"], 0.0);
    }

    #[test]
    fn versions_and_limits_do_not_mix_and_timeouts_are_kept() {
        let fixture = Fixture::new();
        let now = 1_800_000_000_000;
        let mut cold = timing(110);
        cold.cold = true;
        cold.initialization = Duration::from_millis(90);
        cold.timed_out = true;
        cold.outcome = FunctionOutcome::DeadlineExceeded;
        cold.error_code = Some("deadline_exceeded".into());
        cold.error_detail = Some("request exceeded its deadline".into());
        let mut next = timing(20);
        next.version = "version-b".into();
        let mut new_limit = timing(30);
        new_limit.budget = Duration::from_millis(50);
        new_limit.outcome = FunctionOutcome::MutationOutcomeUnknown;
        let batch = Batch { function_timings: vec![(now, cold), (now + 1, next), (now + 2, new_limit)],..Batch::default() };
        crate::usage::write(&fixture.0, &batch, now + 2).unwrap();
        let summary = read(Some(&fixture.database()), now as i64, now as i64 + 3).unwrap();
        let groups = summary["series"].as_array().unwrap();
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0]["uncertain"], 1);
        assert_eq!(groups[0]["budgetP95Percent"], 60.0);
        assert_eq!(groups[1]["version"], "version-b");
        assert_eq!(groups[2]["timeouts"], 1);
        assert_eq!(groups[2]["coldStarts"], 1);
        assert_eq!(groups[2]["budgetP95Percent"], 110.0);
        assert_eq!(groups[2]["errorCounts"]["deadline_exceeded"], 1);
        assert!(groups[2].get("errors").is_none());
        let db = fixture.database();
        let details = || {
            db.query_row("SELECT COUNT(error_detail) FROM function_latency", [], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(details(), 0);
        for next in [batch, Batch::default()] {
            db.execute("UPDATE function_latency SET error_detail='private fixture input'", []).unwrap();
            assert!(details() > 0);
            crate::usage::write(&fixture.0, &next, now + 3).unwrap();
            assert_eq!(details(), 0);
        }
        drop(db);
        let safe = read(Some(&fixture.database()), now as i64, now as i64 + 3).unwrap().to_string();
        assert!(!safe.contains("private fixture input"));
    }

    #[test]
    fn action_latency_groups_function_and_sqlite_samples() {
        let fixture = Fixture::new();
        let now = 1_800_000_000_000;
        let first = FunctionActionTiming {
            action: "inventory.read".into(),
            version: "v1".into(),
            origin: "function".into(),
            duration: Duration::from_micros(120),
            sqlite: Duration::from_micros(30),
            rows_read: Some(2),
            rows_written: None,
            reply_bytes: Some(64),
            error_code: None,
        };
        let mut second = first.clone();
        second.duration = Duration::from_micros(240);
        second.sqlite = Duration::from_micros(60);
        second.rows_read = Some(3);
        second.error_code = Some("function.action-failed".into());
        let mut batch = Batch::default();
        batch.function_action_timings = vec![(now, first), (now + 1, second)];
        crate::usage::write(&fixture.0, &batch, now + 1).unwrap();
        let summary = read_actions(Some(&fixture.database()), now as i64, now as i64 + 2).unwrap();
        assert_eq!(summary["series"][0]["samples"], 2);
        assert_eq!(summary["series"][0]["duration"]["p50Ms"], 0.12);
        assert_eq!(summary["series"][0]["sqlite"]["p95Ms"], 0.06);
        assert_eq!(summary["series"][0]["rowsRead"], 5);
        assert_eq!(summary["series"][0]["errors"]["function.action-failed"], 1);
    }

    #[test]
    fn action_latency_retention_is_capped_at_ten_thousand_samples() {
        let fixture = Fixture::new();
        let now = 1_800_000_000_000;
        let timing = FunctionActionTiming {
            action: "inventory.read".into(),
            version: "v1".into(),
            origin: "function".into(),
            duration: Duration::from_micros(50),
            sqlite: Duration::from_micros(20),
            rows_read: Some(1),
            rows_written: None,
            reply_bytes: Some(32),
            error_code: None,
        };
        let mut batch = Batch::default();
        batch.function_action_timings = (0..MAX_SAMPLES + 5).map(|n| (now + n as u64, timing.clone())).collect();
        crate::usage::write(&fixture.0, &batch, now + MAX_SAMPLES as u64 + 5).unwrap();
        let summary = read_actions(Some(&fixture.database()), now as i64, now as i64 + MAX_SAMPLES + 6).unwrap();
        assert_eq!(summary["series"][0]["samples"], MAX_SAMPLES);
        assert_eq!(summary["samples"], MAX_SAMPLES);
        assert_eq!(summary["retainedFrom"], now as i64 + 5);
        assert!(summary["queueDrops"].as_u64().is_some());
    }

    #[test]
    fn retention_is_bounded_and_declared_to_the_reader() {
        let fixture = Fixture::new();
        let midnight = crate::now_ms() / DAY_MS * DAY_MS;
        let now = midnight - 5;
        let (send, receive) = sync_channel((MAX_SAMPLES + 5) as usize);
        for n in 0..MAX_SAMPLES + 5 {
            send.send(Message::Record {
                folder: fixture.0.clone(),
                generation: None,
                at: now + n as u64,
                event: Event::FunctionLatency(timing(10)),
            }).unwrap();
        }
        drop(send);
        writer(receive);
        let summary = read(Some(&fixture.database()), now as i64, now as i64 + 20_000).unwrap();
        assert_eq!(summary["series"][0]["samples"], MAX_SAMPLES);
        assert_eq!(summary["prunedThrough"], now + 4);
        assert_eq!(summary["retainedFrom"], now + 5);
        assert_eq!(summary["retainedOnly"], true);
        let yesterday = day(now);
        let today = day(midnight);
        let usage = read_usage(&fixture.path(), &yesterday, &today).unwrap();
        assert_eq!(
            usage["days"],
            json!([
                {"day": yesterday, "kind": "function", "name": "orders", "count": 5},
                {"day": today, "kind": "function", "name": "orders", "count": MAX_SAMPLES},
            ]));
        assert_eq!(usage["totals"], json!([ {"kind": "function", "name": "orders", "count": MAX_SAMPLES + 5}, ]));
        let db = Connection::open(fixture.path()).unwrap();
        assert_eq!(db.query_row("SELECT COUNT(*) FROM function_latency", [], |r| r.get::<_, i64>(0)).unwrap(), MAX_SAMPLES);
    }

    #[test]
    fn ordinary_usage_does_not_create_function_history() {
        let fixture = Fixture::new();
        crate::usage::write(&fixture.0, &Batch::default(), 1_800_000_000_000).unwrap();
        let summary = read(Some(&fixture.database()), 0, i64::MAX).unwrap();
        assert_eq!(summary["series"], json!([]));
        assert!(!Samples::Function.exists(&Connection::open(fixture.path()).unwrap()).unwrap());
    }

    #[test]
    fn oversized_or_zero_budget_samples_are_not_admitted() {
        let mut sample = timing(10);
        assert!(sample.valid());
        sample.budget = Duration::ZERO;
        assert!(!sample.valid());
        sample.budget = Duration::from_secs(1);
        sample.name = "x".repeat(65);
        assert!(!sample.valid());
    }
}
