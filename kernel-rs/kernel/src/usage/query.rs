use std::sync::atomic::Ordering;
use std::{collections::BTreeMap, path::Path};

use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::{
    ACCOUNTS_PAGE, DROPPED, MAX_USAGE_DATABASE_BYTES, SCHEDULED_PAGE, SIGNALS_PAGE, USAGE_DAYS, WRITE_ERRORS, day,
    flush_status, function_latency, parse_day, store::read_snapshot,
};
use crate::{Deployment, app_db::read_optional, query_rows, table_exists};

pub async fn admin_call(data_root: &Path, deployment: &Deployment, name: &str, a: &Value) -> Result<Value> {
    let arguments = a.clone();
    let deployment = deployment.clone();
    let data_root = data_root.to_path_buf();
    let name = name.to_owned();
    tokio::task::spawn_blocking(move || {
        let flushed = flush_status();
        match name.as_str() {
            "usage_summary" => read_summary(
                &data_root,
                &deployment,
                arguments["from"].as_str().unwrap_or(""),
                arguments["to"].as_str().unwrap_or(""),
                flushed,
            ),
            _ => read_signals(
                &crate::layout::usage(&data_root, &deployment.id),
                arguments["name"].as_str(),
                arguments["cursor"].as_str(),
            ),
        }
    })
    .await?
}

pub fn validate_range(from: &str, to: &str) -> Result<(i64, i64)> {
    let (Some(start), Some(end)) = (parse_day(from), parse_day(to)) else {
        anyhow::bail!("from and to must be dates written YYYY-MM-DD.");
    };
    anyhow::ensure!(start <= end, "from must not be after to.");
    anyhow::ensure!(end - start < USAGE_DAYS, "Usage covers at most 400 days at a time.");
    Ok((start, end))
}

struct DateWindow<'a> {
    from: &'a str,
    to: &'a str,
    start: i64,
    end: i64,
}

impl<'a> DateWindow<'a> {
    fn new(from: &'a str, to: &'a str) -> Result<Self> {
        let (start, end) = validate_range(from, to)?;
        let milliseconds = super::DAY_MS as i64;
        Ok(Self { from, to, start: start * milliseconds, end: (end + 1) * milliseconds })
    }
}

pub fn read_usage(path: &Path, from: &str, to: &str) -> Result<Value> {
    let range = DateWindow::new(from, to)?;
    read_snapshot(path, |snapshot| read_usage_in(snapshot, &range))
}

fn read_usage_in(snapshot: Option<&Connection>, range: &DateWindow<'_>) -> Result<Value> {
    let DateWindow { from, to, start, end } = *range;
    let mut days = Vec::new();
    let mut totals: Vec<Value> = Vec::new();
    let mut scheduled: Vec<Value> = Vec::new();
    if let Some(db) = snapshot
        && table_exists(db, "scheduled_runs")?
    {
        scheduled = query_rows(
            db,
            "SELECT action, at, outcome, changes, error FROM scheduled_runs WHERE at >= ?1 AND at < ?2 ORDER BY id DESC LIMIT ?3",
            params![start, end, SCHEDULED_PAGE],
            |row| {
                let error: Option<String> = row.get(4)?;
                let action: String = row.get(0)?;
                let mut run =
                    json!({"action": action, "at": row.get::<_, i64>(1)?, "outcome": row.get::<_, String>(2)?});
                if !action.starts_with("cron:") {
                    run["changes"] = json!(row.get::<_, i64>(3)?);
                }
                if let Some(error) = error {
                    run["error"] = Value::String(error);
                }
                Ok(run)
            },
        )?;
    }
    if let Some(db) = snapshot
        && table_exists(db, "usage_daily")?
    {
        let mut query = db.prepare(
            "SELECT day, kind, name, count FROM usage_daily WHERE day BETWEEN ?1 AND ?2 ORDER BY day, kind, name",
        )?;
        let rows = query.query_map(params![from, to], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?))
        })?;
        let mut sums = BTreeMap::<(String, String), i64>::new();
        for row in rows {
            let (day, kind, name, count) = row?;
            let total = sums.entry((kind.clone(), name.clone())).or_default();
            *total =
                total.checked_add(count).ok_or_else(|| anyhow::anyhow!("A Usage total exceeds its integer range."))?;
            days.push(json!({"day": day, "kind": kind, "name": name, "count": count}));
        }
        totals =
            sums.into_iter().map(|((kind, name), count)| json!({"kind": kind, "name": name, "count": count})).collect();
    }
    Ok(json!({"from": from, "to": to, "days": days, "totals": totals, "scheduled": scheduled}))
}

pub fn read_summary(data_root: &Path, deployment: &Deployment, from: &str, to: &str, flushed: bool) -> Result<Value> {
    let path = crate::layout::usage(data_root, &deployment.id);
    let range = DateWindow::new(from, to)?;
    let (usage, metrics, accounts, latency, action_latency) = read_snapshot(&path, |db| {
        Ok((
            read_usage_in(db, &range)?,
            read_metrics(db, from, to)?,
            read_accounts_in(db, from, to)?,
            function_latency::read(db, range.start, range.end)?,
            function_latency::read_actions(db, range.start, range.end)?,
        ))
    })?;
    let program: crate::ActionProgram = serde_json::from_str(&deployment.actions)?;
    let mut actions: Vec<Value> = program
        .actions
        .iter()
        .map(|(name, a)| {
            json!({"name": name, "kind": a.kind,
        "http": a.http, "signal": a.signal, "schedule": a.schedule, "notify": a.notify})
        })
        .collect();
    actions.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let DateWindow { start, end, .. } = range;
    Ok(
        json!({"deploymentId": deployment.id, "projectId": deployment.project_id, "projectName": deployment.project_name, "url": deployment.url,
        "usage": usage, "metrics": metrics.rows, "actions": actions,
        "functionLatency": latency,
        "functionActionLatency": action_latency,
        "accounts": accounts.with_emails(&crate::layout::identity(data_root, &deployment.id))?,
        "storage": storage(data_root, &deployment.id),
        "calls": retained_states(&crate::layout::database(data_root, &deployment.id), "__konae_calls", "deployment", &deployment.id, start, end)?,
        "mail": retained_states(&data_root.join(crate::installation::database::FILE), "jobs", "scope", &format!("deployment:{}", deployment.id), start, end)?,
        "coverage": {"startedAt": metrics.started_at, "earliestMetricDay": metrics.earliest_day, "prunedThrough": metrics.pruned_through, "retentionDays": USAGE_DAYS,
            "approximate": true, "previewIncluded": false, "queueFlushed": flushed,
            "installationDroppedSinceRestart": DROPPED.load(Ordering::Relaxed),
            "installationWriteErrorsSinceRestart": WRITE_ERRORS.load(Ordering::Relaxed)}, "updatedAt": crate::now_ms()}),
    )
}

struct Metrics {
    rows: Vec<Value>,
    started_at: Option<i64>,
    earliest_day: Option<String>,
    pruned_through: Option<i64>,
}

fn read_metrics(snapshot: Option<&Connection>, from: &str, to: &str) -> Result<Metrics> {
    let mut metrics = Vec::new();
    let mut started_at: Option<i64> = None;
    let mut earliest_day: Option<String> = None;
    let mut pruned_through: Option<i64> = None;
    if let Some(db) = snapshot {
        let exists: bool =
            db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'metric_daily')", [], |r| r.get(0))?;
        if exists {
            started_at = db.query_row("SELECT value FROM metric_meta WHERE key = 'started_at'", [], |r| r.get(0)).ok();
            pruned_through = db.query_row("SELECT MAX(value) FROM metric_meta WHERE key IN ('usage_daily_pruned_through', 'metric_daily_pruned_through', 'account_daily_pruned_through')", [], |r| r.get(0))?;
            earliest_day = db.query_row("SELECT MIN(day) FROM metric_daily", [], |r| r.get(0))?;
            metrics = query_rows(
                db,
                "SELECT day, feature, name, origin, outcome, count, last_at FROM metric_daily WHERE day BETWEEN ?1 AND ?2 ORDER BY day, feature, name, origin, outcome",
                params![from, to],
                |r| {
                    Ok(json!({"day": r.get::<_, String>(0)?, "feature": r.get::<_, String>(1)?,
                    "name": r.get::<_, String>(2)?, "origin": r.get::<_, String>(3)?, "outcome": r.get::<_, String>(4)?,
                    "count": r.get::<_, i64>(5)?, "lastAt": r.get::<_, i64>(6)?}))
                },
            )?;
        }
    }
    Ok(Metrics { rows: metrics, started_at, earliest_day, pruned_through })
}

struct ActiveAccount {
    id: String,
    opens: i64,
    actions: i64,
    days: i64,
    last_at: i64,
}

struct AccountSummary {
    totals: Value,
    most_active: Vec<ActiveAccount>,
}

impl AccountSummary {
    fn empty() -> Self {
        Self {
            totals: json!({"active": 0, "opens": 0, "actions": 0, "days": [], "top": [], "limit": ACCOUNTS_PAGE, "startedAt": null}),
            most_active: Vec::new(),
        }
    }

    fn with_emails(mut self, identity: &Path) -> Result<Value> {
        if self.most_active.is_empty() {
            return Ok(self.totals);
        }
        let identity = read_optional(identity)?;
        let mut profiles = BTreeMap::new();
        if let Some(db) = identity.as_ref() {
            let slots = vec!["?"; self.most_active.len()].join(",");
            let select = |columns: &str| {
                query_rows(
                    db,
                    &format!("SELECT id, {columns} FROM app_users WHERE id IN ({slots})"),
                    rusqlite::params_from_iter(self.most_active.iter().map(|a| &a.id)),
                    |row| Ok((row.get::<_, String>(0)?, (row.get::<_, String>(1).ok(), row.get::<_, String>(2).ok()))),
                )
            };
            // Earlier identity stores have email but no display name.
            if let Ok(rows) = select("email, display_name").or_else(|_| select("email, NULL")) {
                profiles.extend(rows);
            }
        }
        self.totals["top"] = Value::Array(
            self.most_active
                .into_iter()
                .map(|account| {
                    let (email, display_name) = profiles.remove(&account.id).unwrap_or_default();
                    json!({
                        "account": account.id, "email": email, "displayName": display_name,
                        "opens": account.opens, "actions": account.actions,
                        "activeDays": account.days, "lastAt": account.last_at,
                    })
                })
                .collect(),
        );
        Ok(self.totals)
    }
}

#[cfg(test)]
pub(super) fn read_accounts(usage: &Path, identity: &Path, from: &str, to: &str) -> Result<Value> {
    read_snapshot(usage, |db| read_accounts_in(db, from, to))?.with_emails(identity)
}

fn read_accounts_in(snapshot: Option<&Connection>, from: &str, to: &str) -> Result<AccountSummary> {
    let Some(db) = snapshot else {
        return Ok(AccountSummary::empty());
    };
    let exists: bool =
        db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'account_daily')", [], |r| r.get(0))?;
    if !exists {
        return Ok(AccountSummary::empty());
    }
    let started_at: Option<i64> =
        db.query_row("SELECT value FROM metric_meta WHERE key = 'accounts_started_at'", [], |r| r.get(0)).ok();
    let (active, opens, actions): (i64, i64, i64) = db.query_row(
        "SELECT COUNT(DISTINCT account), COALESCE(SUM(CASE kind WHEN 'open' THEN count END), 0), COALESCE(SUM(CASE kind WHEN 'action' THEN count END), 0)
         FROM account_daily WHERE day BETWEEN ?1 AND ?2",
        params![from, to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let days = query_rows(
        db,
        "SELECT day, COUNT(DISTINCT account) FROM account_daily WHERE day BETWEEN ?1 AND ?2 GROUP BY day ORDER BY day",
        params![from, to],
        |r| Ok(json!({"day": r.get::<_, String>(0)?, "active": r.get::<_, i64>(1)?})),
    )?;
    let rows = query_rows(
        db,
        "SELECT account, COALESCE(SUM(CASE kind WHEN 'open' THEN count END), 0) AS opens,
                COALESCE(SUM(CASE kind WHEN 'action' THEN count END), 0) AS actions,
                COUNT(DISTINCT day), MAX(last_at)
         FROM account_daily WHERE day BETWEEN ?1 AND ?2 GROUP BY account
         ORDER BY actions + opens DESC, MAX(last_at) DESC, account LIMIT ?3",
        params![from, to, ACCOUNTS_PAGE],
        |r| {
            Ok(ActiveAccount {
                id: r.get(0)?,
                opens: r.get(1)?,
                actions: r.get(2)?,
                days: r.get(3)?,
                last_at: r.get(4)?,
            })
        },
    )?;
    Ok(AccountSummary {
        totals: json!({"active": active, "opens": opens, "actions": actions, "days": days, "top": [], "limit": ACCOUNTS_PAGE, "startedAt": started_at}),
        most_active: rows,
    })
}

fn bytes_on_disk(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    std::fs::read_dir(path)
        .map(|entries| entries.flatten().map(|entry| bytes_on_disk(&entry.path())).sum())
        .unwrap_or(0)
}

fn sqlite_bytes(path: &Path) -> u64 {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    ["", "-wal", "-shm"].iter().map(|suffix| bytes_on_disk(&path.with_file_name(format!("{name}{suffix}")))).sum()
}

pub fn storage(data_root: &Path, id: &str) -> Value {
    use crate::layout;
    let index = layout::files(data_root, id).join("index.json");
    let files: Vec<Value> =
        std::fs::read(&index).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let file_bytes: u64 = crate::file_store::file_references_with_pending_uploads(
        &layout::files(data_root, id),
        &layout::database(data_root, id),
    )
    .map(|references| references.iter().map(|(_, size)| *size).sum::<u64>())
    .unwrap_or_else(|_| files.iter().filter_map(|file| file["size"].as_u64()).sum::<u64>())
        + bytes_on_disk(&index);
    let limits = crate::file_store::FileLimits::from_env().unwrap_or_default();
    let database_exists = layout::database(data_root, id).is_file();
    let parts = [
        (
            "database",
            sqlite_bytes(&layout::database(data_root, id)),
            Some(crate::MAX_APP_DATABASE_BYTES),
            database_exists,
        ),
        ("files", file_bytes, Some(limits.quota_bytes), true),
        (
            "accounts",
            sqlite_bytes(&layout::identity(data_root, id)),
            Some(crate::auth::MAX_IDENTITY_DATABASE_BYTES),
            true,
        ),
        ("usage", sqlite_bytes(&layout::usage(data_root, id)), Some(MAX_USAGE_DATABASE_BYTES), true),
        ("published", bytes_on_disk(&layout::dist(data_root, id)), None, true),
        ("sources", bytes_on_disk(&layout::sources(data_root, id)), None, true),
        ("backups", bytes_on_disk(&layout::backups(data_root, id)), None, false),
    ];
    let total: u64 = parts.iter().filter(|part| part.3).map(|part| part.1).sum();
    json!({
        "total": total,
        "files": files.len(),
        "parts": parts.iter().map(|(name, bytes, limit, exported)| json!({"part": name, "bytes": bytes, "limit": limit, "exported": exported})).collect::<Vec<_>>(),
    })
}

pub fn compact_overview(mut summary: Value) -> Value {
    if let Some(object) = summary.as_object_mut() {
        object.remove("functionLatency");
        object.remove("functionActionLatency");
    }
    let latest = summary["usage"]["days"].as_array().and_then(|days| days.last()).cloned();
    summary["usage"]["days"] = json!(latest.into_iter().collect::<Vec<_>>());
    summary["usage"]["scheduled"] = json!([]);
    summary["accounts"]["days"] = json!([]);
    summary["accounts"]["top"] = json!([]);
    let mut totals: std::collections::BTreeMap<(String, String), i64> = std::collections::BTreeMap::new();
    for row in summary["usage"]["totals"].as_array().into_iter().flatten() {
        let kind = row["kind"].as_str().unwrap_or("").to_owned();
        let name = match (kind.as_str(), row["name"].as_str().and_then(|name| name.rsplit_once(": "))) {
            ("notify", Some((_, reason))) => format!("*: {reason}"),
            _ => String::new(),
        };
        *totals.entry((kind, name)).or_default() += row["count"].as_i64().unwrap_or(0);
    }
    summary["usage"]["totals"] = json!(
        totals
            .into_iter()
            .map(|((kind, name), count)| json!({"kind": kind, "name": name, "count": count}))
            .collect::<Vec<_>>()
    );
    let mut outcomes: std::collections::BTreeMap<(String, String, String), (i64, i64)> =
        std::collections::BTreeMap::new();
    for row in summary["metrics"].as_array().into_iter().flatten() {
        let key = (
            row["feature"].as_str().unwrap_or("").to_owned(),
            row["origin"].as_str().unwrap_or("").to_owned(),
            row["outcome"].as_str().unwrap_or("").to_owned(),
        );
        let entry = outcomes.entry(key).or_default();
        entry.0 += row["count"].as_i64().unwrap_or(0);
        entry.1 = entry.1.max(row["lastAt"].as_i64().unwrap_or(0));
    }
    summary["metrics"] = json!(outcomes.into_iter().map(|((feature, origin, outcome), (count, at))|
        json!({"feature": feature, "name": "", "origin": origin, "outcome": outcome, "count": count, "lastAt": at, "day": day(at as u64)})).collect::<Vec<_>>());
    summary
}

pub(super) fn retained_states(
    path: &Path,
    table: &str,
    column: &str,
    scope: &str,
    from: i64,
    to: i64,
) -> Result<Value> {
    let Some(db) = read_optional(path)? else {
        return Ok(json!({"states": [], "retainedOnly": true}));
    };
    let exists: bool =
        db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)", [table], |r| r.get(0))?;
    if !exists {
        return Ok(json!({"states": [], "retainedOnly": true}));
    }
    let sql = format!(
        "SELECT state, COUNT(*) FROM {table} WHERE {column} = ?1 AND created_at >= ?2 AND created_at < ?3{} GROUP BY state ORDER BY state",
        if table == "jobs" { " AND purpose = 'notify'" } else { "" }
    );
    let states = query_rows(&db, &sql, params![scope, from, to], |r| {
        Ok(json!({"state": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?}))
    })?;
    Ok(json!({"states": states, "retainedOnly": true}))
}

#[cfg(test)]
#[test]
#[ignore]
fn bench_round7_rowpage() -> Result<()> {
    for (case, count) in [("empty", 0), ("one", 1), ("full", 100), ("more", 101)] {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE signals(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL,
                                  at INTEGER NOT NULL, properties TEXT NOT NULL);
             CREATE INDEX signals_by_name ON signals(name, id);",
        )?;
        for id in 1..=count {
            let properties = json!({"id": id, "sku": "sku-217", "quantity": 3, "paid": true});
            db.execute(
                "INSERT INTO signals(name, at, properties) VALUES ('order.placed', ?1, ?2)",
                params![id, properties.to_string()],
            )?;
        }
        let mut samples = Vec::with_capacity(31);
        for run in 0..36 {
            let start = std::time::Instant::now();
            let page = read_signals_in(Some(&db), Some("order.placed"), i64::MAX)?;
            let elapsed = start.elapsed().as_nanos();
            let rows = page["signals"].as_array().unwrap();
            assert_eq!(rows.len(), count.min(100) as usize);
            if count > 0 {
                assert_eq!(rows[0]["properties"]["id"], count);
            }
            assert_eq!(page["nextCursor"], if count > 100 { json!("2") } else { Value::Null });
            if run >= 5 {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        eprintln!("rowpage case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
    }
    Ok(())
}

pub fn read_signals(path: &Path, name: Option<&str>, cursor: Option<&str>) -> Result<Value> {
    let before = crate::row_page::before(cursor)?;
    read_snapshot(path, |snapshot| read_signals_in(snapshot, name, before))
}

fn read_signals_in(snapshot: Option<&Connection>, name: Option<&str>, before: i64) -> Result<Value> {
    let db = match snapshot {
        Some(db) if table_exists(db, "signals")? => db,
        _ => return Ok(json!({"signals": [], "nextCursor": null})),
    };
    Ok(crate::row_page::read(
        db,
        "SELECT id, name, at, properties FROM signals WHERE id < ?1 AND (?2 IS NULL OR name = ?2) ORDER BY id DESC LIMIT ?3",
        before,
        name,
        SIGNALS_PAGE,
        "signals",
        |row| {
            let name: String = row.get(1)?;
            let at: i64 = row.get(2)?;
            let properties: String = row.get(3)?;
            Ok(
                json!({"name": name, "at": at, "properties": serde_json::from_str::<Value>(&properties).unwrap_or(json!({}))}),
            )
        },
    )?)
}

#[cfg(test)]
mod activity_lookup {
    use super::*;

    fn summary(count: i64) -> AccountSummary {
        let mut page = AccountSummary::empty();
        page.most_active = (0..count)
            .rev()
            .map(|i| ActiveAccount { id: format!("u{i}"), opens: i, actions: i + 1, days: 1, last_at: 20 + i })
            .collect();
        page
    }

    #[test]
    fn activity_names_follow_the_ranked_ids_and_support_older_databases() -> Result<()> {
        let root = crate::tests::TempRoot::new("activity-names");
        std::fs::create_dir_all(&root)?;
        let path = root.join("identity.sqlite");
        let absent = summary(3).with_emails(&path)?;
        assert_eq!(absent["top"][0]["account"], "u2");
        assert!(absent["top"][0]["email"].is_null());
        assert!(!path.exists());
        let db = Connection::open(&path)?;
        db.execute_batch(
            "CREATE TABLE app_users(id TEXT PRIMARY KEY, email TEXT);
            INSERT INTO app_users VALUES('u0','a@example.test'), ('u2',NULL);",
        )?;
        let old = summary(3).with_emails(&path)?;
        assert_eq!(old["top"][2]["email"], "a@example.test");
        assert!(old["top"][2]["displayName"].is_null());
        db.execute_batch(
            "ALTER TABLE app_users ADD COLUMN display_name TEXT;
            UPDATE app_users SET display_name = 'Bo' WHERE id = 'u2';",
        )?;
        let page = summary(3).with_emails(&path)?;
        assert_eq!(
            page["top"][0],
            json!({"account":"u2","email":null,"displayName":"Bo",
            "opens":2,"actions":3,"activeDays":1,"lastAt":22})
        );
        assert_eq!(page["top"][1]["account"], "u1");
        assert!(page["top"][1]["displayName"].is_null());
        assert_eq!(page["top"][2]["email"], "a@example.test");
        assert_eq!(summary(0).with_emails(&path)?["top"], json!([]));
        Ok(())
    }

    #[test]
    #[ignore = "manual benchmark of identity lookup and response assembly"]
    fn bench_round2_activity() -> Result<()> {
        let root = crate::tests::TempRoot::new("activity-page");
        std::fs::create_dir_all(&root)?;
        let path = root.join("identity.sqlite");
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE app_users(id TEXT PRIMARY KEY, email TEXT, display_name TEXT);
            WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<9999)
            INSERT INTO app_users SELECT 'u'||i, i||'@example.test', 'Name '||i FROM n;",
        )?;
        for count in [1, ACCOUNTS_PAGE] {
            let mut samples = Vec::new();
            for run in 0..220 {
                let page = summary(count);
                let start = std::time::Instant::now();
                let result = page.with_emails(&path)?;
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(result["top"][0]["displayName"], format!("Name {}", count - 1));
                if run >= 20 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("activity accounts={count} n=200 p50={} p95={} ns", samples[99], samples[189]);
        }
        Ok(())
    }
}
