use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::fmt;

use crate::now_ms;

use super::{Job, MAX_DIFF_BYTES, events, expire, terminal, write};

const LEASE_MS: u64 = 30_000;
const RUNNING_INSTALLATION: usize = 2;
#[derive(Debug)]
pub(crate) struct LeaseLost;

impl fmt::Display for LeaseLost {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Build worker lease was lost.")
    }
}

impl std::error::Error for LeaseLost {}

pub(crate) struct Lease {
    pub build_id: String,
    pub owner: String,
    pub project: String,
    pub candidate_digest: String,
    pub input_digest: String,
    pub generation: u64,
    pub base_revision: u64,
    pub snapshot: Value,
    pub modules: Value,
    pub operation: Value,
    pub recovery: bool,
}

impl Lease {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        fn document(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Value> {
            let text: String = row.get(column)?;
            serde_json::from_str(&text).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    column,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        }
        Ok(Self {
            build_id: row.get(0)?,
            owner: row.get(1)?,
            project: row.get(2)?,
            candidate_digest: row.get(3)?,
            input_digest: row.get(4)?,
            generation: row.get(5)?,
            base_revision: row.get(6)?,
            snapshot: document(row, 7)?,
            modules: document(row, 8)?,
            operation: document(row, 9)?,
            recovery: row.get(10)?,
        })
    }
}

pub(crate) fn claim(db: &Connection) -> Result<Option<Lease>> {
    let tx = write(db)?;
    expire(&tx)?;
    let lease = tx
        .query_row(
            "UPDATE build_jobs
             SET state='running', generation=generation+1, lease_until=?1
             WHERE id=(
                SELECT queued.id FROM build_jobs AS queued
                WHERE queued.state='queued'
                  AND (SELECT count(*) FROM build_jobs WHERE state='running')<?2
                  AND NOT EXISTS (
                      SELECT 1 FROM build_jobs AS running
                      WHERE running.state='running' AND running.owner=queued.owner
                  )
                ORDER BY queued.rowid LIMIT 1
             )
             RETURNING id, owner, project, candidate_digest, input_digest, generation,
                       base_revision, snapshot, modules, operation, recovery",
            params![now_ms() + LEASE_MS, RUNNING_INSTALLATION],
            Lease::from_row,
        )
        .optional()?;
    if let Some(lease) = &lease {
        events::insert(
            &tx,
            &lease.build_id,
            &lease.candidate_digest,
            2,
            json!({"kind":"phase", "phase":"running"}),
        )?;
    }
    tx.commit()?;
    Ok(lease)
}

pub(crate) fn recover(db: &Connection) -> Result<Option<Lease>> {
    recover_except(db, &[])
}

pub(crate) fn recover_except(db: &Connection, active_ids: &[&str]) -> Result<Option<Lease>> {
    ensure!(
        active_ids.len() <= RUNNING_INSTALLATION,
        "Too many active build IDs for recovery."
    );
    let tx = write(db)?;
    let now = now_ms();
    let lease = tx
        .query_row(
            "UPDATE build_jobs SET generation=generation+1, lease_until=?2, recovery=1
             WHERE id=(
                 SELECT id FROM build_jobs WHERE state='running' AND lease_until<=?1
                   AND id IS NOT ?3 AND id IS NOT ?4
                 ORDER BY lease_until, rowid LIMIT 1
             )
             RETURNING id, owner, project, candidate_digest, input_digest, generation,
                       base_revision, snapshot, modules, operation, recovery",
            params![now, now + LEASE_MS, active_ids.first(), active_ids.get(1)],
            Lease::from_row,
        )
        .optional()?;
    tx.commit()?;
    Ok(lease)
}

pub(crate) fn renew(db: &Connection, lease: &Lease) -> Result<bool> {
    let tx = write(db)?;
    let now = now_ms();
    let cancel_requested = tx
        .query_row(
            "UPDATE build_jobs SET lease_until=?4
         WHERE id=?1 AND generation=?2 AND state='running' AND lease_until>?3
         RETURNING cancel_requested",
            params![lease.build_id, lease.generation, now, now + LEASE_MS],
            |row| row.get(0),
        )
        .optional()?
        .context(LeaseLost)?;
    tx.commit()?;
    Ok(cancel_requested)
}

fn current(tx: &Transaction<'_>, lease: &Lease) -> Result<(Job, bool, bool)> {
    tx.query_row(
        "SELECT id, project, candidate_digest, input_digest, state, base_revision,
                operation, cancel_requested, last_seq, result, forgotten, recovery
         FROM build_jobs WHERE id=?1 AND generation=?2 AND state='running' AND lease_until>?3",
        params![lease.build_id, lease.generation, now_ms()],
        |row| {
            Ok((
                Job::from_row(row)?,
                row.get("forgotten")?,
                row.get("recovery")?,
            ))
        },
    )
    .optional()?
    .context(LeaseLost)
}

pub(crate) fn append(db: &Connection, lease: &Lease, event: &Value) -> Result<()> {
    events::validate(event)?;
    let tx = write(db)?;
    let (job, _, _) = current(&tx, lease)?;
    events::append(&tx, &job, event)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn finish(
    db: &Connection,
    lease: &Lease,
    status: &str,
    cause: &str,
    details: &Value,
) -> Result<()> {
    let tx = write(db)?;
    complete(&tx, lease, status, cause, || {
        let mut result = result_fields(details)?;
        let diff = if status == "succeeded" {
            ensure!(
                lease.operation["kind"] == "dependencies",
                "Successful builds require verified artifacts."
            );
            let files = details["dependencyDiff"]["files"]
                .as_object()
                .context("Missing dependency diff.")?;
            ensure!(
                files.values().all(Value::is_string),
                "Expected dependency file contents."
            );
            let value = json!({"files": files});
            let bytes = serde_json::to_vec(&value)?;
            ensure!(
                bytes.len() <= MAX_DIFF_BYTES,
                "Dependency diff exceeds the transfer limit."
            );
            result["dependencyDiff"] = value;
            Some(bytes)
        } else {
            None
        };
        Ok((result, diff))
    })?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn finish_verified(
    db: &Connection,
    lease: &Lease,
    register: impl FnOnce(&Transaction<'_>) -> Result<Value>,
) -> Result<()> {
    let tx = write(db)?;
    complete(&tx, lease, "succeeded", "completed", || {
        ensure!(
            lease.operation["kind"] == "build",
            "Expected a production build."
        );
        let result = register(&tx)?;
        ensure!(
            ["buildRef", "artifactDigest"]
                .iter()
                .all(|field| { result[*field].as_str().is_some_and(|text| !text.is_empty()) }),
            "Missing verified build result."
        );
        current(&tx, lease)?;
        Ok((result, None))
    })?;
    tx.commit()?;
    Ok(())
}

fn result_fields(details: &Value) -> Result<Value> {
    ensure!(
        details.is_object() || details.is_null(),
        "Expected build result details."
    );
    let mut result = json!({});
    for field in ["exitCode", "signal", "diagnostics"] {
        if let Some(value) = details.get(field) {
            result[field] = value.clone();
        }
    }
    Ok(result)
}

fn complete(
    tx: &Transaction<'_>,
    lease: &Lease,
    status: &str,
    cause: &str,
    prepare: impl FnOnce() -> Result<(Value, Option<Vec<u8>>)>,
) -> Result<()> {
    let (job, forgotten, recovery) = current(tx, lease)?;
    if forgotten {
        tx.execute("DELETE FROM build_jobs WHERE id=?1", [&job.id])?;
        return Ok(());
    }
    let (status, cause, mut details, diff) = if job.cancel_requested {
        ("cancelled", "cancelled", json!({}), None)
    } else if recovery {
        ("failed", "worker_lost", json!({}), None)
    } else {
        ensure!(
            matches!(status, "succeeded" | "failed" | "cancelled"),
            "Invalid terminal build status."
        );
        let (details, diff) = prepare()?;
        (status, cause, details, diff)
    };
    if details.get("diagnostics").is_none() {
        let stored: String = tx.query_row(
            "SELECT diagnostics FROM build_jobs WHERE id=?1",
            [&job.id],
            |row| row.get(0),
        )?;
        details["diagnostics"] = serde_json::from_str(&stored)?;
    }
    terminal(tx, &job, status, cause, details, diff)
}
