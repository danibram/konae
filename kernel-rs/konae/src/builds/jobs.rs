use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{digest, now_ms};

mod events;
mod leases;

pub(crate) use leases::{
    Lease, LeaseLost, append, claim, finish, finish_verified, recover, recover_except, renew,
};

#[cfg(test)]
mod tests;

const NOT_FOUND: &str = "Build not found or expired.";
const RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
const QUEUED_INSTALLATION: u64 = 8;
const QUEUED_OWNER: u64 = 4;
const QUEUED_PROJECT: u64 = 2;
const MAX_DIFF_BYTES: usize = kernel::transfers::MAX_TRANSFER;
const MIB: u64 = 1024 * 1024;
const RETAINED: [(u64, u64); 3] = [(128, 512 * MIB), (32, 256 * MIB), (16, 128 * MIB)];

pub(crate) struct Admission<'a> {
    pub owner: &'a str,
    pub project: &'a str,
    pub request_id: &'a str,
    pub signature: &'a str,
    pub base_revision: u64,
    pub candidate_digest: &'a str,
    pub input_digest: &'a str,
    pub snapshot: &'a Value,
    pub modules: &'a Value,
    pub operation: &'a Value,
}

struct Job {
    id: String,
    project: String,
    candidate_digest: String,
    input_digest: String,
    state: String,
    base_revision: u64,
    operation: String,
    cancel_requested: bool,
    last_seq: u64,
    result: Option<String>,
}

impl Job {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            project: row.get("project")?,
            candidate_digest: row.get("candidate_digest")?,
            input_digest: row.get("input_digest")?,
            state: row.get("state")?,
            base_revision: row.get("base_revision")?,
            operation: row.get("operation")?,
            cancel_requested: row.get("cancel_requested")?,
            last_seq: row.get("last_seq")?,
            result: row.get("result")?,
        })
    }

    fn summary(&self) -> Result<Value> {
        let operation: Value = serde_json::from_str(&self.operation)?;
        let mut summary = json!({
            "projectId": self.project,
            "buildId": self.id,
            "candidateDigest": self.candidate_digest,
            "inputDigest": self.input_digest,
            "state": self.state,
            "baseRevision": self.base_revision,
            "operation": operation,
            "cancelRequested": self.cancel_requested,
        });
        if operation["kind"] == "dependencies" {
            summary["dependencyRoot"] = operation["root"].clone();
        }
        Ok(summary)
    }

    fn summary_with_result(&self) -> Result<Value> {
        let mut response = self.summary()?;
        if let Some(result) = &self.result {
            response["result"] = serde_json::from_str(result)?;
        }
        Ok(response)
    }

    fn admission(&self) -> Result<Value> {
        let mut response = self.summary()?;
        response["cursor"] = json!(0);
        Ok(response)
    }
}

pub(crate) fn initialize(db: &Connection) -> Result<()> {
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS build_jobs (
            id TEXT PRIMARY KEY NOT NULL,
            owner TEXT NOT NULL,
            project TEXT NOT NULL,
            request_id TEXT NOT NULL,
            signature TEXT NOT NULL,
            base_revision INTEGER NOT NULL,
            candidate_digest TEXT NOT NULL,
            input_digest TEXT NOT NULL,
            snapshot TEXT NOT NULL,
            modules TEXT NOT NULL,
            operation TEXT NOT NULL,
            retained_bytes INTEGER NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('queued','running','succeeded','failed','cancelled')),
            cancel_requested INTEGER NOT NULL DEFAULT 0,
            forgotten INTEGER NOT NULL DEFAULT 0,
            generation INTEGER NOT NULL DEFAULT 0,
            lease_until INTEGER,
            recovery INTEGER NOT NULL DEFAULT 0,
            last_seq INTEGER NOT NULL DEFAULT 0,
            log_bytes INTEGER NOT NULL DEFAULT 0,
            result TEXT,
            diagnostics TEXT NOT NULL DEFAULT '[]',
            dependency_diff BLOB,
            expires_at INTEGER,
            UNIQUE(owner, project, request_id)
        );
        CREATE INDEX IF NOT EXISTS build_jobs_active ON build_jobs(state, owner, project)
            WHERE state IN ('queued','running');
        CREATE INDEX IF NOT EXISTS build_jobs_expiry ON build_jobs(expires_at)
            WHERE expires_at IS NOT NULL;
        CREATE TABLE IF NOT EXISTS build_job_events (
            build_id TEXT NOT NULL REFERENCES build_jobs(id) ON DELETE CASCADE,
            seq INTEGER NOT NULL,
            event TEXT NOT NULL,
            bytes INTEGER NOT NULL,
            PRIMARY KEY(build_id, seq)
        ) WITHOUT ROWID;",
    )?;
    Ok(())
}

fn write(db: &Connection) -> Result<Transaction<'_>> {
    Ok(Transaction::new_unchecked(
        db,
        TransactionBehavior::Immediate,
    )?)
}

pub(crate) fn expire(db: &Connection) -> Result<usize> {
    Ok(db.execute("DELETE FROM build_jobs WHERE expires_at <= ?1", [now_ms()])?)
}

pub(crate) fn forget_project(tx: &Transaction<'_>, owner: &str, project: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM build_jobs WHERE owner=?1 AND project=?2 AND state<>'running'",
        params![owner, project],
    )?;
    tx.execute(
        "UPDATE build_jobs SET forgotten=1, cancel_requested=1
         WHERE owner=?1 AND project=?2 AND state='running'",
        params![owner, project],
    )?;
    Ok(())
}

fn lookup(db: &Connection, owner: &str, project: &str, id: &str) -> Result<Job> {
    db.query_row(
        "SELECT id, project, candidate_digest, input_digest, state, base_revision,
                operation, cancel_requested, last_seq, result
         FROM build_jobs WHERE owner=?1 AND project=?2 AND id=?3 AND forgotten=0
           AND (expires_at IS NULL OR expires_at>?4)",
        params![owner, project, id, now_ms()],
        Job::from_row,
    )
    .optional()?
    .context(NOT_FOUND)
}

pub(crate) fn replay(
    db: &Connection,
    owner: &str,
    project: &str,
    request_id: &str,
    signature: &str,
) -> Result<Option<Value>> {
    let previous = db
        .query_row(
            "SELECT id, project, candidate_digest, input_digest, state, base_revision,
                    operation, cancel_requested, last_seq, result, signature, expires_at
             FROM build_jobs WHERE owner=?1 AND project=?2 AND request_id=?3 AND forgotten=0",
            params![owner, project, request_id],
            |row| {
                Ok((
                    Job::from_row(row)?,
                    row.get::<_, String>("signature")?,
                    row.get::<_, Option<u64>>("expires_at")?,
                ))
            },
        )
        .optional()?;
    let Some((job, saved_signature, expires_at)) = previous else {
        return Ok(None);
    };
    if expires_at.is_some_and(|expires_at| expires_at <= now_ms()) {
        return Ok(None);
    }
    ensure!(
        saved_signature == signature,
        "Request ID already belongs to different build inputs."
    );
    Ok(Some(job.admission()?))
}

pub(crate) fn admit(db: &Connection, input: &Admission<'_>) -> Result<Value> {
    admit_with_budget(db, input, RETAINED)
}

fn admit_with_budget(
    db: &Connection,
    input: &Admission<'_>,
    retained: [(u64, u64); 3],
) -> Result<Value> {
    let tx = write(db)?;
    expire(&tx)?;
    if let Some(previous) = replay(
        &tx,
        input.owner,
        input.project,
        input.request_id,
        input.signature,
    )? {
        tx.commit()?;
        return Ok(previous);
    }

    let (total, owner, project): (u64, u64, u64) = tx.query_row(
        "SELECT count(*), count(*) FILTER(WHERE owner=?1),
                         count(*) FILTER(WHERE owner=?1 AND project=?2)
         FROM build_jobs WHERE state='queued'",
        params![input.owner, input.project],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    ensure!(
        total < QUEUED_INSTALLATION,
        "Build queue is full for this installation. Retry in 10 seconds."
    );
    ensure!(
        owner < QUEUED_OWNER,
        "Build queue is full for this owner. Retry in 10 seconds."
    );
    ensure!(
        project < QUEUED_PROJECT,
        "Build queue is full for this project. Retry in 10 seconds."
    );

    let snapshot = input.snapshot.to_string();
    let modules = input.modules.to_string();
    let operation = input.operation.to_string();
    let mut retained_bytes = snapshot.len()
        + modules.len()
        + operation.len()
        + events::LOG_BYTES
        + 2 * events::RESULT_BYTES;
    if input.operation["kind"] == "dependencies" {
        retained_bytes += MAX_DIFF_BYTES;
    }
    check_retained(&tx, input, retained, retained_bytes as u64)?;
    let id = Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO build_jobs (
            id, owner, project, request_id, signature, base_revision, candidate_digest,
            input_digest, snapshot, modules, operation, retained_bytes, state
        ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'queued')",
        params![
            id,
            input.owner,
            input.project,
            input.request_id,
            input.signature,
            input.base_revision,
            input.candidate_digest,
            input.input_digest,
            snapshot,
            modules,
            operation,
            retained_bytes,
        ],
    )?;
    let job = lookup(&tx, input.owner, input.project, &id)?;
    let response = job.admission()?;
    ensure!(
        serde_json::to_vec(&response)?.len() <= events::SUMMARY_BYTES,
        "Build metadata exceeds the size limit."
    );
    events::insert(
        &tx,
        &job.id,
        &job.candidate_digest,
        1,
        json!({"kind":"phase", "phase":"queued"}),
    )?;
    tx.commit()?;
    Ok(response)
}

fn check_retained(
    db: &Connection,
    input: &Admission<'_>,
    limits: [(u64, u64); 3],
    required: u64,
) -> Result<()> {
    let usage: [(u64, u64); 3] = db.query_row(
        "SELECT count(*), coalesce(sum(retained_bytes), 0),
                count(*) FILTER(WHERE owner=?1),
                coalesce(sum(retained_bytes) FILTER(WHERE owner=?1), 0),
                count(*) FILTER(WHERE owner=?1 AND project=?2),
                coalesce(sum(retained_bytes) FILTER(WHERE owner=?1 AND project=?2), 0)
         FROM build_jobs",
        params![input.owner, input.project],
        |row| {
            Ok([
                (row.get(0)?, row.get(1)?),
                (row.get(2)?, row.get(3)?),
                (row.get(4)?, row.get(5)?),
            ])
        },
    )?;
    for (((count, bytes), (max_count, max_bytes)), scope) in
        usage
            .into_iter()
            .zip(limits)
            .zip(["installation", "owner", "project"])
    {
        ensure!(
            count < max_count && bytes + required <= max_bytes,
            "Build retention is full for this {scope}. Retry after retained builds expire."
        );
    }
    Ok(())
}

pub(crate) fn find_by_request(
    db: &Connection,
    owner: &str,
    project: &str,
    request_id: &str,
) -> Result<String> {
    db.query_row(
        "SELECT id FROM build_jobs WHERE owner=?1 AND project=?2 AND request_id=?3 AND forgotten=0
           AND (expires_at IS NULL OR expires_at>?4)",
        params![owner, project, request_id, now_ms()],
        |row| row.get(0),
    )
    .optional()?
    .context(NOT_FOUND)
}

pub(crate) fn snapshot(db: &Connection, owner: &str, project: &str, id: &str) -> Result<Value> {
    let snapshot: String = db
        .query_row(
            "SELECT snapshot FROM build_jobs WHERE owner=?1 AND project=?2 AND id=?3 AND forgotten=0
               AND (expires_at IS NULL OR expires_at>?4)",
            params![owner, project, id, now_ms()],
            |row| row.get(0),
        )
        .optional()?
        .context(NOT_FOUND)?;
    Ok(serde_json::from_str(&snapshot)?)
}

pub(crate) fn dependency_diff(
    db: &Connection,
    owner: &str,
    project: &str,
    id: &str,
) -> Result<Vec<u8>> {
    let diff: Option<Vec<u8>> = db
        .query_row(
            "SELECT dependency_diff FROM build_jobs
             WHERE owner=?1 AND project=?2 AND id=?3 AND forgotten=0
               AND (expires_at IS NULL OR expires_at>?4)",
            params![owner, project, id, now_ms()],
            |row| row.get(0),
        )
        .optional()?
        .context(NOT_FOUND)?;
    diff.context("This job has no dependency diff.")
}

pub(crate) fn read(
    db: &Connection,
    owner: &str,
    project: &str,
    id: &str,
    after: u64,
) -> Result<Value> {
    let tx = db.unchecked_transaction()?;
    let job = lookup(&tx, owner, project, id)?;
    let mut response = job.summary_with_result()?;
    let budget =
        events::PAGE_BYTES - events::PAGE_FIELDS_BYTES - serde_json::to_vec(&response)?.len();
    let page = events::page(&tx, id, after, job.last_seq, budget)?;
    response["firstSeq"] = json!(page.first_seq);
    response["nextCursor"] = json!(page.next_cursor);
    response["events"] = json!(page.events);
    response["truncated"] = json!(page.lost.is_some());
    if let Some((from, to)) = page.lost {
        response["lost"] = json!({"from": from, "to": to});
    }
    tx.commit()?;
    Ok(response)
}

pub(crate) fn cancel(db: &Connection, owner: &str, project: &str, id: &str) -> Result<Value> {
    let tx = write(db)?;
    let job = lookup(&tx, owner, project, id)?;
    match job.state.as_str() {
        "queued" => terminal(&tx, &job, "cancelled", "cancelled", json!({}), None)?,
        "running" => {
            tx.execute("UPDATE build_jobs SET cancel_requested=1 WHERE id=?1", [id])?;
        }
        _ => {}
    }
    let job = lookup(&tx, owner, project, id)?;
    let response = job.summary_with_result()?;
    tx.commit()?;
    Ok(response)
}

fn terminal(
    tx: &Transaction<'_>,
    job: &Job,
    status: &str,
    cause: &str,
    mut result: Value,
    dependency_diff: Option<Vec<u8>>,
) -> Result<()> {
    let seq = job.last_seq + 1;
    result["kind"] = json!("result");
    result["status"] = json!(status);
    result["cause"] = json!(cause);
    result["inputDigest"] = json!(job.input_digest);
    result["lastSeq"] = json!(seq);
    events::identify(&mut result, &job.id, &job.candidate_digest, seq);
    if serde_json::to_vec(&result)?.len() > events::RESULT_BYTES {
        if let Some(diff) = &dependency_diff {
            let fields = result
                .as_object_mut()
                .context("Expected a dependency result.")?;
            fields.remove("dependencyDiff");
            fields.insert("dependencyDiffDigest".into(), json!(digest(diff)));
        }
        events::trim_result_diagnostics(&mut result)?;
    }
    let result_json = serde_json::to_string(&result)?;
    ensure!(
        result_json.len() <= events::RESULT_BYTES,
        "Build result exceeds the inline size limit."
    );
    events::insert(tx, &job.id, &job.candidate_digest, seq, result)?;
    tx.execute(
        "UPDATE build_jobs SET state=?2, result=?3, dependency_diff=?4,
                              expires_at=?5, lease_until=NULL
         WHERE id=?1",
        params![
            job.id,
            status,
            result_json,
            dependency_diff,
            now_ms() + RETENTION_MS
        ],
    )?;
    Ok(())
}
