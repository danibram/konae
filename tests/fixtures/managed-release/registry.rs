use std::{env, path::PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{artifacts, jobs, open, record_profile};

#[test]
#[ignore = "Bun supplies a disposable installation and a fixture output directory"]
fn register_fixture_output() -> Result<()> {
    let root = PathBuf::from(env::var("CI6_FIXTURE_INSTALLATION")?);
    let db = open(&root)?;
    let output = env::var("CI6_FIXTURE_OUTPUT")?;
    if output.is_empty() {
        let case: Value = serde_json::from_str(include_str!(
            "../../../kernel-rs/kernel/src/build-identity-case.json"
        ))?;
        return record_profile(&db, &case["profile"]);
    }
    let build_id = env::var("CI6_FIXTURE_BUILD_ID")?;
    let lease = jobs::claim(&db)?.context("No queued build in the fixture installation")?;
    ensure!(lease.build_id == build_id, "Claimed a different build");
    let collected = artifacts::collect(&lease, PathBuf::from(output).as_path(), &root)?;
    jobs::finish_verified(&db, &lease, |tx| artifacts::register(tx, &lease, collected))
}
