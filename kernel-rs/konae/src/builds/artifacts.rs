use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Konae, now_ms, projects::build_identity};

use super::{jobs::Lease, open};
use tree::Files;

mod tree;
mod validation;

pub(crate) use validation::collect_dependencies;

const TTL_MS: u64 = 24 * 60 * 60 * 1_000;
const MIB: u64 = 1_024 * 1_024;
const PROJECT_BYTES: u64 = 128 * MIB;
const OWNER_BYTES: u64 = 256 * MIB;
const INSTALLATION_BYTES: u64 = 1_024 * MIB;
const SERVER_MANIFEST: &str = "server/manifest.json";

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct InventoryEntry {
    path: String,
    sha256: String,
    size: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Transfer {
    inventory: Vec<InventoryEntry>,
    files: BTreeMap<String, String>,
    artifact_digest: String,
}

pub(crate) struct CollectedBuild {
    build_id: String,
    generation: u64,
    observed_inventory: Value,
    artifact_digest: String,
    bytes: Vec<u8>,
}

impl CollectedBuild {
    pub(crate) fn observed_inventory(&self) -> &Value {
        &self.observed_inventory
    }
}

pub(crate) struct ReviewedBuild {
    pub(crate) project: Value,
    pub(crate) modules: Value,
    pub(crate) base_revision: u64,
    pub(crate) input_digest: String,
    pub(crate) candidate_digest: String,
    pub(crate) artifact_digest: String,
    pub(crate) expires_at: u64,
    pub(crate) artifact: Value,
    pub(crate) server_artifact: Option<Value>,
}

pub(crate) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS build_artifacts(
            id TEXT PRIMARY KEY, owner TEXT NOT NULL, project TEXT NOT NULL,
            expires_at INTEGER NOT NULL, artifact_digest TEXT NOT NULL,
            candidate_digest TEXT NOT NULL, input_digest TEXT NOT NULL,
            base_revision INTEGER NOT NULL,
            snapshot BLOB NOT NULL, modules BLOB NOT NULL, payload BLOB NOT NULL,
            retained_bytes INTEGER NOT NULL CHECK(retained_bytes > 0)
        );
        CREATE INDEX IF NOT EXISTS build_artifacts_expiry
            ON build_artifacts(expires_at);
        CREATE INDEX IF NOT EXISTS build_artifacts_scope ON build_artifacts(owner, project);",
    )?;
    Ok(())
}

// The worker stops and reaps the only writers before passing its private output directory here.
pub(crate) fn collect(lease: &Lease, root: &Path) -> Result<CollectedBuild> {
    ensure!(
        lease.operation["kind"] == "build" && lease.operation["mode"] == "production",
        "Expected a production build."
    );
    check_candidate(
        &lease.owner,
        &lease.project,
        &lease.snapshot,
        &lease.modules,
        &lease.candidate_digest,
    )?;
    let files = tree::collect(root)?;
    let paths = validation::static_paths(&lease.snapshot, &files)?;
    validation::server_artifact(&lease.snapshot, &lease.modules, &files, &paths)?;
    let entries = inventory(&files);
    let observed_inventory = serde_json::to_value(&entries)?;
    let artifact_digest = digest(&serde_json::to_vec(&entries)?);
    let bytes = serde_json::to_vec(&Transfer {
        inventory: entries,
        files: files
            .into_iter()
            .map(|(path, bytes)| (path, STANDARD.encode(bytes)))
            .collect(),
        artifact_digest: artifact_digest.clone(),
    })?;
    ensure!(
        bytes.len() <= kernel::transfers::MAX_TRANSFER,
        "Build artifacts exceed the review transfer limit."
    );
    Ok(CollectedBuild {
        build_id: lease.build_id.clone(),
        generation: lease.generation,
        observed_inventory,
        artifact_digest,
        bytes,
    })
}

// The worker passes the transaction that commits the job's successful terminal.
pub(crate) fn register(
    tx: &Transaction<'_>,
    lease: &Lease,
    collected: CollectedBuild,
) -> Result<Value> {
    ensure!(
        collected.build_id == lease.build_id && collected.generation == lease.generation,
        "Collected artifact belongs to another build lease."
    );
    let snapshot = serde_json::to_vec(&lease.snapshot)?;
    let modules = serde_json::to_vec(&lease.modules)?;
    let bytes = (snapshot.len() + modules.len() + collected.bytes.len()) as u64;
    let now = now_ms();
    check_quota(tx, &lease.owner, &lease.project, now, bytes)?;
    let expires = now + TTL_MS;
    let reference = format!("b1.{expires}.{}", Uuid::new_v4().simple());
    tx.execute(
        "INSERT INTO build_artifacts
         (id,owner,project,expires_at,artifact_digest,candidate_digest,input_digest,
          base_revision,snapshot,modules,payload,retained_bytes)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            reference,
            lease.owner,
            lease.project,
            expires,
            collected.artifact_digest,
            lease.candidate_digest,
            lease.input_digest,
            lease.base_revision,
            snapshot,
            modules,
            collected.bytes,
            bytes,
        ],
    )?;
    Ok(json!({
        "buildRef":reference,
        "artifactDigest":collected.artifact_digest,
        "expiresAt":expires
    }))
}

fn check_quota(db: &Connection, owner: &str, project: &str, now: u64, bytes: u64) -> Result<()> {
    let (project_bytes, owner_bytes, installation_bytes): (u64, u64, u64) = db.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN owner=?1 AND project=?2 THEN retained_bytes END), 0),
            COALESCE(SUM(CASE WHEN owner=?1 THEN retained_bytes END), 0),
            COALESCE(SUM(retained_bytes), 0)
         FROM build_artifacts WHERE expires_at > ?3",
        params![owner, project, now],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    for (scope, used, limit) in [
        ("project", project_bytes, PROJECT_BYTES),
        ("owner", owner_bytes, OWNER_BYTES),
        ("installation", installation_bytes, INSTALLATION_BYTES),
    ] {
        ensure!(
            used.saturating_add(bytes) <= limit,
            "The {scope} has reached its retained build artifact limit of {} MiB.",
            limit / MIB
        );
    }
    Ok(())
}

pub(crate) fn gc(db: &Connection) -> Result<()> {
    expire(db, now_ms())
}

fn expire(db: &Connection, now: u64) -> Result<()> {
    db.execute("DELETE FROM build_artifacts WHERE expires_at <= ?1", [now])?;
    Ok(())
}

pub(crate) fn forget_project(tx: &Transaction<'_>, owner: &str, project: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM build_artifacts WHERE owner=?1 AND project=?2",
        params![owner, project],
    )?;
    Ok(())
}

pub(crate) async fn resolve(
    state: &Konae,
    owner: &str,
    project: &str,
    build_ref: &str,
) -> Result<ReviewedBuild> {
    let root = state.data_root.clone();
    let (owner, project, build_ref) = (owner.to_owned(), project.to_owned(), build_ref.to_owned());
    tokio::task::spawn_blocking(move || {
        let stored = load(&open(&root)?, &owner, &project, &build_ref, now_ms())?;
        let source: Value = serde_json::from_slice(&stored.snapshot)?;
        let modules: Value = serde_json::from_slice(&stored.modules)?;
        check_candidate(
            &owner,
            &project,
            &source,
            &modules,
            &stored.candidate_digest,
        )?;
        let files = decode_payload(&stored)?;
        let paths = validation::static_paths(&source, &files)?;
        let server_artifact = validation::server_artifact(&source, &modules, &files, &paths)?
            .map(serde_json::to_value)
            .transpose()?;
        let artifact = validation::static_artifact(&files, &paths);
        ensure!(stored.expires_at > now_ms(), "Build reference expired.");
        Ok(ReviewedBuild {
            project: source,
            modules,
            base_revision: stored.base_revision,
            input_digest: stored.input_digest,
            candidate_digest: stored.candidate_digest,
            artifact_digest: stored.artifact_digest,
            expires_at: stored.expires_at,
            artifact,
            server_artifact,
        })
    })
    .await?
}

pub(crate) async fn download(
    state: &Konae,
    principal: &str,
    owner: &str,
    project: &str,
    build_ref: &str,
) -> Result<Value> {
    let root = state.data_root.clone();
    let (owner, project_id, build_ref) =
        (owner.to_owned(), project.to_owned(), build_ref.to_owned());
    let (payload, expires_at) = tokio::task::spawn_blocking(move || -> Result<_> {
        let stored = load(&open(&root)?, &owner, &project_id, &build_ref, now_ms())?;
        decode_payload(&stored)?;
        Ok((stored.payload, stored.expires_at))
    })
    .await??;
    ensure!(expires_at > now_ms(), "Build reference expired.");
    kernel::transfers::build_download(state, principal, &payload, project).await
}

struct StoredBuild {
    expires_at: u64,
    artifact_digest: String,
    candidate_digest: String,
    input_digest: String,
    base_revision: u64,
    snapshot: Vec<u8>,
    modules: Vec<u8>,
    payload: Vec<u8>,
}

fn load(
    db: &Connection,
    owner: &str,
    project: &str,
    build_ref: &str,
    now: u64,
) -> Result<StoredBuild> {
    let read = db
        .query_row(
            "SELECT expires_at,artifact_digest,candidate_digest,input_digest,base_revision,
                CASE WHEN expires_at>?4 THEN snapshot END,
                CASE WHEN expires_at>?4 THEN modules END,
                CASE WHEN expires_at>?4 THEN payload END
         FROM build_artifacts WHERE id=?1 AND owner=?2 AND project=?3",
            params![build_ref, owner, project, now],
            |row| {
                Ok((
                    row.get::<_, u64>(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get::<_, Option<Vec<u8>>>(5)?,
                    row.get::<_, Option<Vec<u8>>>(6)?,
                    row.get::<_, Option<Vec<u8>>>(7)?,
                ))
            },
        )
        .optional()?;
    let Some(read) = read else {
        // The date only preserves the expiry response after GC deletes the scoped row.
        anyhow::bail!(
            if reference_expiry(build_ref).is_some_and(|expires| expires <= now) {
                "Build reference expired."
            } else {
                "Build reference not found."
            }
        );
    };
    let (
        expires_at,
        artifact_digest,
        candidate_digest,
        input_digest,
        base_revision,
        snapshot,
        modules,
        payload,
    ) = read;
    ensure!(expires_at > now, "Build reference expired.");
    Ok(StoredBuild {
        expires_at,
        artifact_digest,
        candidate_digest,
        input_digest,
        base_revision,
        snapshot: snapshot.context("Build snapshot is unavailable.")?,
        modules: modules.context("Build modules are unavailable.")?,
        payload: payload.context("Build artifact bytes are unavailable.")?,
    })
}

fn reference_expiry(reference: &str) -> Option<u64> {
    let (expires, id) = reference.strip_prefix("b1.")?.split_once('.')?;
    Uuid::try_parse(id).ok()?;
    expires.parse().ok()
}

fn check_candidate(
    owner: &str,
    project: &str,
    snapshot: &Value,
    modules: &Value,
    expected: &str,
) -> Result<()> {
    ensure!(
        snapshot["id"] == project,
        "Build belongs to another project."
    );
    ensure!(
        build_identity::candidate_digest(owner, snapshot, modules)? == expected,
        "The candidate no longer matches the frozen build."
    );
    Ok(())
}

fn decode_payload(stored: &StoredBuild) -> Result<Files> {
    let transfer: Transfer = serde_json::from_slice(&stored.payload)?;
    ensure!(
        transfer.artifact_digest == stored.artifact_digest
            && digest(&serde_json::to_vec(&transfer.inventory)?) == stored.artifact_digest,
        "Reviewed artifact digest changed."
    );
    let files = transfer
        .files
        .into_iter()
        .map(|(path, bytes)| {
            tree::check_path(&path)?;
            Ok((path, STANDARD.decode(bytes)?))
        })
        .collect::<Result<Files>>()?;
    ensure!(
        inventory(&files) == transfer.inventory,
        "Reviewed artifact bytes changed."
    );
    Ok(files)
}

fn inventory(files: &Files) -> Vec<InventoryEntry> {
    files
        .iter()
        .map(|(path, bytes)| InventoryEntry {
            path: path.clone(),
            sha256: digest(bytes),
            size: bytes.len(),
        })
        .collect()
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests;
