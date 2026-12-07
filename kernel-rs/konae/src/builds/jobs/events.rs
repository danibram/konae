use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, Transaction, params};
use serde_json::{Value, json};

pub(super) const LOG_BYTES: usize = 1024 * 1024;
pub(super) const RESULT_BYTES: usize = 16 * 1024;
pub(super) const PAGE_BYTES: usize = 64 * 1024;
pub(super) const PAGE_FIELDS_BYTES: usize = 256;
pub(super) const SUMMARY_BYTES: usize = 8 * 1024;
const EVENT_BYTES: usize = PAGE_BYTES - PAGE_FIELDS_BYTES - SUMMARY_BYTES - RESULT_BYTES - 16;
const PAGE_EVENTS: usize = 128;
const OUTPUT_BYTES: usize = 8 * 1024;
const DIAGNOSTIC_BYTES: usize = 8 * 1024;
const DIAGNOSTIC_COUNT: usize = 32;

pub(super) fn validate(event: &Value) -> Result<()> {
    match event["kind"].as_str() {
        Some("phase" | "diagnostic") => {}
        Some("output") => {
            ensure!(
                matches!(event["stream"].as_str(), Some("stdout" | "stderr")),
                "Invalid build output stream."
            );
            ensure!(
                event["text"]
                    .as_str()
                    .is_some_and(|text| text.len() <= OUTPUT_BYTES),
                "Build output exceeds the chunk size limit."
            );
        }
        _ => anyhow::bail!("Invalid build event kind."),
    }
    Ok(())
}

pub(super) fn identify(event: &mut Value, build_id: &str, candidate_digest: &str, seq: u64) {
    event["v"] = json!(1);
    event["buildId"] = json!(build_id);
    event["candidateDigest"] = json!(candidate_digest);
    event["seq"] = json!(seq);
}

pub(super) fn insert(
    tx: &Transaction<'_>,
    build_id: &str,
    candidate_digest: &str,
    seq: u64,
    mut event: Value,
) -> Result<()> {
    identify(&mut event, build_id, candidate_digest, seq);
    let json = serde_json::to_string(&event)?;
    ensure!(
        json.len() <= EVENT_BYTES,
        "Build event exceeds the page size limit."
    );
    tx.execute(
        "INSERT INTO build_job_events(build_id, seq, event, bytes) VALUES (?1,?2,?3,?4)",
        params![build_id, seq, json, json.len()],
    )?;
    let mut total: usize = tx.query_row(
        "UPDATE build_jobs SET last_seq=?2, log_bytes=log_bytes+?3 WHERE id=?1 RETURNING log_bytes",
        params![build_id, seq, json.len()],
        |row| row.get(0),
    )?;
    let original = total;
    while total > LOG_BYTES {
        let deleted: usize = tx.query_row(
            "DELETE FROM build_job_events WHERE build_id=?1
             AND seq=(SELECT min(seq) FROM build_job_events WHERE build_id=?1)
             RETURNING bytes",
            [build_id],
            |row| row.get(0),
        )?;
        total -= deleted;
    }
    if total != original {
        tx.execute(
            "UPDATE build_jobs SET log_bytes=?2 WHERE id=?1",
            params![build_id, total],
        )?;
    }
    if event["kind"] == "diagnostic" {
        remember_diagnostic(tx, build_id, event)?;
    }
    Ok(())
}

pub(super) fn append(tx: &Transaction<'_>, job: &super::Job, event: &Value) -> Result<()> {
    let seq = job.last_seq + 1;
    let mut event = event.clone();
    identify(&mut event, &job.id, &job.candidate_digest, seq);
    if event["kind"] == "output" && serde_json::to_vec(&event)?.len() > EVENT_BYTES {
        let text = event["text"]
            .as_str()
            .context("Missing build output text.")?;
        let (start, end) = text.split_at(text.floor_char_boundary(text.len() / 2));
        let start = json!(start);
        let end = json!(end);
        event["text"] = start;
        insert(tx, &job.id, &job.candidate_digest, seq, event.clone())?;
        event["text"] = end;
        insert(tx, &job.id, &job.candidate_digest, seq + 1, event)
    } else {
        insert(tx, &job.id, &job.candidate_digest, seq, event)
    }
}

fn remember_diagnostic(tx: &Transaction<'_>, build_id: &str, event: Value) -> Result<()> {
    let saved: String = tx.query_row(
        "SELECT diagnostics FROM build_jobs WHERE id=?1",
        [build_id],
        |row| row.get(0),
    )?;
    let mut diagnostics: Vec<Value> = serde_json::from_str(&saved)?;
    if serde_json::to_vec(&event)?.len() + 2 <= DIAGNOSTIC_BYTES {
        diagnostics.push(event);
        let mut bytes = 2;
        let mut count = 0;
        for diagnostic in diagnostics.iter().rev().take(DIAGNOSTIC_COUNT) {
            bytes += serde_json::to_vec(diagnostic)?.len() + usize::from(count > 0);
            if bytes > DIAGNOSTIC_BYTES {
                break;
            }
            count += 1;
        }
        diagnostics.drain(..diagnostics.len() - count);
        tx.execute(
            "UPDATE build_jobs SET diagnostics=?2 WHERE id=?1",
            params![build_id, serde_json::to_string(&diagnostics)?],
        )?;
    }
    Ok(())
}

pub(super) fn trim_result_diagnostics(result: &mut Value) -> Result<()> {
    while serde_json::to_vec(result)?.len() > RESULT_BYTES {
        let Some(diagnostics) = result.get_mut("diagnostics").and_then(Value::as_array_mut) else {
            break;
        };
        if diagnostics.is_empty() {
            break;
        }
        diagnostics.remove(0);
    }
    Ok(())
}

pub(super) struct Page {
    pub first_seq: u64,
    pub next_cursor: u64,
    pub lost: Option<(u64, u64)>,
    pub events: Vec<Value>,
}

pub(super) fn page(
    db: &Connection,
    build_id: &str,
    after: u64,
    last_seq: u64,
    budget: usize,
) -> Result<Page> {
    let first_seq = db.query_row(
        "SELECT coalesce(min(seq), ?2) FROM build_job_events WHERE build_id=?1",
        params![build_id, last_seq + 1],
        |row| row.get::<_, u64>(0),
    )?;
    let mut page = Page {
        first_seq,
        next_cursor: after,
        lost: (after.saturating_add(1) < first_seq).then(|| (after + 1, first_seq - 1)),
        events: Vec::new(),
    };
    if after >= last_seq {
        return Ok(page);
    }
    let mut query = db.prepare(
        "SELECT seq, event FROM build_job_events WHERE build_id=?1 AND seq>?2
         ORDER BY seq LIMIT ?3",
    )?;
    let mut rows = query.query(params![build_id, after, PAGE_EVENTS])?;
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let event: String = row.get(1)?;
        bytes += event.len() + usize::from(!page.events.is_empty());
        if bytes > budget {
            break;
        }
        page.next_cursor = row.get(0)?;
        page.events
            .push(serde_json::from_str(&event).context("Invalid stored build event.")?);
    }
    Ok(page)
}
