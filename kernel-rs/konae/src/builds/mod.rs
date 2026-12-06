use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::{Konae, now_ms, projects::build_identity};

pub(crate) mod artifacts;
pub(crate) mod jobs;
#[cfg(target_os = "linux")]
pub(crate) mod worker;

#[cfg(not(target_os = "linux"))]
pub(crate) mod worker {
    pub(crate) async fn run(_: &std::path::Path) -> anyhow::Result<()> {
        anyhow::bail!("The managed build worker requires Linux with cgroup v2.")
    }
}

pub(crate) fn managed() -> bool {
    std::env::var("KONAE_MANAGED_BUILDS").as_deref() == Ok("1")
}

pub(crate) fn open(root: &Path) -> Result<Connection> {
    let dir = root.join("builds");
    let mut directory = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.recursive(true).create(&dir)?;
    let db = Connection::open(dir.join("jobs.sqlite"))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "foreign_keys", true)?;
    let version = db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    ensure!(
        (0..=1).contains(&version),
        "Unsupported build store version {version}."
    );
    if version == 0 {
        db.pragma_update(None, "journal_mode", "WAL")?;
        initialize(&db)?;
        db.pragma_update(None, "user_version", 1)?;
    }
    Ok(db)
}

pub(crate) fn forget_project(root: &Path, owner: &str, project: &str) -> Result<()> {
    if root.join("builds/jobs.sqlite").is_file() {
        let mut db = open(root)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        artifacts::forget_project(&tx, owner, project)?;
        jobs::forget_project(&tx, owner, project)?;
        tx.commit()?;
    }
    Ok(())
}

pub(crate) fn initialize(db: &Connection) -> Result<()> {
    jobs::initialize(db)?;
    artifacts::initialize(db)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS build_worker_profile(
        singleton INTEGER PRIMARY KEY CHECK(singleton=1), profile TEXT NOT NULL, observed INTEGER NOT NULL
    )")?;
    Ok(())
}

pub(crate) fn record_profile(db: &Connection, profile: &Value) -> Result<()> {
    ensure!(profile.is_object(), "Missing worker profile.");
    db.execute(
        "INSERT INTO build_worker_profile VALUES(1,?1,?2)
        ON CONFLICT(singleton) DO UPDATE SET profile=excluded.profile,observed=excluded.observed",
        params![profile.to_string(), now_ms()],
    )?;
    Ok(())
}

pub(crate) fn clear_profile(db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE build_worker_profile SET observed=0 WHERE singleton=1",
        [],
    )?;
    Ok(())
}

fn profile(state: &Konae, require_live: bool) -> Result<Value> {
    let (serialized, observed): (String, u64) = open(&state.data_root)?
        .query_row(
            "SELECT profile,observed FROM build_worker_profile WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .context("Build worker unavailable.")?;
    let now = now_ms();
    ensure!(
        !require_live || (observed <= now && now - observed < 30_000),
        "Build worker unavailable."
    );
    Ok(serde_json::from_str(&serialized)?)
}

pub(crate) fn available(state: &Konae) -> bool {
    managed() && profile(state, true).is_ok()
}

pub(crate) fn admission_profile(state: &Konae) -> Result<Value> {
    ensure!(managed(), "Managed build admission is disabled.");
    profile(state, true)
}

pub(crate) fn job_profile(cli_profile: &Value, operation: &Value) -> Value {
    let mut profile = cli_profile.clone();
    if operation["kind"] == "dependencies" {
        profile["mode"] = json!("dependencies");
        profile["dependencyEdit"] = json!({"root":operation["root"],"package":operation["package"],"version":operation["version"]});
    } else {
        profile["mode"] = json!("production");
    }
    profile
}

pub(crate) fn check_current_profile(
    state: &Konae,
    candidate_digest: &str,
    project: &Value,
    input_digest: &str,
) -> Result<()> {
    let profile = job_profile(&profile(state, false)?, &json!({"kind":"build"}));
    ensure!(
        build_identity::input_digest(candidate_digest, project, &profile)? == input_digest,
        "Build policy changed. Build and review the current candidate."
    );
    Ok(())
}

pub(crate) async fn modules(state: &Konae, project: &str) -> Result<Value> {
    let existing = kernel::find_project_deployment(&*state.deployments.read().await, project);
    let Some(deployment) = existing else {
        return Ok(json!({}));
    };
    let description = kernel::modules::read(state, &deployment);
    let modules = description["modules"]
        .as_object()
        .context("Module state is unavailable.")?;
    Ok(Value::Object(
        modules
            .iter()
            .map(|(name, module)| (name.clone(), module["state"].clone()))
            .collect(),
    ))
}

#[cfg(test)]
#[path = "../../../../tests/fixtures/managed-release/registry.rs"]
mod managed_release_fixture;
