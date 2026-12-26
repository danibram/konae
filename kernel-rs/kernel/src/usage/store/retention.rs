use super::*;
use std::time::Instant;

fn fixture() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE usage_daily(
           day TEXT NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL, count INTEGER NOT NULL,
           PRIMARY KEY(day, kind, name));
         CREATE TABLE metric_meta(key TEXT PRIMARY KEY, value INTEGER NOT NULL);",
    )?;
    Ok(db)
}

#[test]
fn daily_retention_respects_both_limits_and_the_last_pruned_day() -> Result<()> {
    let mut db = fixture()?;
    let tx = db.transaction()?;
    let check = |expected: &[&str], last: Option<&str>| -> Result<()> {
        prune_daily(&tx, "usage_daily", 2, "2026-01-03")?;
        let days = tx
            .prepare("SELECT day FROM usage_daily ORDER BY day")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(days, expected);
        let marker = tx
            .query_row(
                "SELECT value FROM metric_meta WHERE key='usage_daily_pruned_through'",
                [],
                |row| row.get::<_, u64>(0),
            )
            .optional()?;
        assert_eq!(marker.map(day).as_deref(), last);
        Ok(())
    };
    let add = |date| tx.execute("INSERT INTO usage_daily VALUES(?1,'view','',1)", [date]);
    check(&[], None)?;
    add("2026-01-02")?;
    check(&[], Some("2026-01-02"))?;
    add("2026-01-03")?;
    add("2026-01-04")?;
    check(&["2026-01-03", "2026-01-04"], Some("2026-01-02"))?;
    add("2026-01-05")?;
    check(&["2026-01-04", "2026-01-05"], Some("2026-01-03"))?;
    add("2026-01-01")?;
    check(&["2026-01-04", "2026-01-05"], Some("2026-01-03"))?;
    Ok(())
}

#[test]
#[ignore = "manual benchmark, run with --release and --nocapture"]
fn bench_daily_retention() -> Result<()> {
    let root = std::env::temp_dir().join(format!("konae-retention-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    for (rows, extra) in [
        (10, None),
        (MAX_USAGE_ROWS, None),
        (MAX_USAGE_ROWS, Some("2026-01-03")),
        (MAX_USAGE_ROWS, Some("2026-01-01")),
    ] {
        let path = root.join(format!("{rows}-{}.sqlite", extra.unwrap_or("none")));
        let mut db = open(&path)?;
        db.execute(
            "WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<?1)
             INSERT INTO usage_daily SELECT '2026-01-03','view',i,1 FROM seq",
            [rows],
        )?;
        let mut times = [Vec::new(), Vec::new()];
        for i in 0..22 {
            for j in [i % 2, 1 - i % 2] {
                let prune = [prune_expired_or_excess, prune_daily][j];
                let tx = db.transaction()?;
                if let Some(date) = extra {
                    tx.execute(
                        "INSERT INTO usage_daily VALUES(?1,'view','extra',1)",
                        [date],
                    )?;
                } else {
                    tx.execute("UPDATE usage_daily SET count=count+1 WHERE day='2026-01-03' AND kind='view' AND name='1'", [])?;
                }
                let start = Instant::now();
                prune(&tx, "usage_daily", MAX_USAGE_ROWS, "2026-01-03")?;
                if i > 0 {
                    times[j].push(start.elapsed().as_nanos());
                }
                assert_eq!(
                    tx.query_row("SELECT COUNT(*) FROM usage_daily", [], |r| r
                        .get::<_, i64>(0))?,
                    rows
                );
                tx.rollback()?;
            }
        }
        for ns in &mut times {
            ns.sort_unstable();
        }
        eprintln!(
            "{rows} rows, extra={extra:?}, median ns before={} after={}",
            times[0][10], times[1][10]
        );
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}
