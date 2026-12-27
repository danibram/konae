use crate::{Konae, now_ms};
use anyhow::{Result, ensure};
use kernel::app_folders::assets::{MAX_UPLOAD, Upload, inventory};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub(super) fn directory(root: &Path, project: &str) -> Result<PathBuf> {
    ensure!(crate::runtime::valid_app_id(project), "Invalid project ID.");
    Ok(root.join("builds/assets").join(project))
}

async fn live(state: &Konae, project: &str) -> PathBuf {
    let published = kernel::find_project_deployment(&*state.deployments.read().await, project);
    kernel::layout::assets(
        &state.data_root,
        published.as_ref().map_or(project, |d| &d.id),
    )
}

pub(crate) async fn freeze(
    state: &Konae,
    project: &str,
    principal: &str,
    id: Option<&str>,
    snapshot: &mut Value,
) -> Result<Option<Upload>> {
    let path = live(state, project).await;
    if let Some(id) = id {
        let upload = Upload::from_transfer(state, principal, project, id)?;
        let checked = upload.check(path, HashSet::new()).await?;
        snapshot["assetsDigest"] = checked["digest"].clone();
        snapshot["assetsBundle"] = checked["sha256"].clone();
        Ok(Some(upload))
    } else {
        let files = inventory(path).await?;
        if !files.is_empty() {
            snapshot["inheritedAssets"] = json!(kernel::digest(&serde_json::to_vec(&files)?));
        }
        Ok(None)
    }
}

fn prune(tx: &rusqlite::Transaction<'_>, dir: &Path, project: &str) -> Result<u64> {
    let retained = tx.prepare(
        "SELECT json_extract(snapshot, '$.assetsBundle') FROM build_jobs
           WHERE project=?1 AND (expires_at IS NULL OR expires_at>?2)
             AND state IN ('queued','running','succeeded') AND json_extract(operation,'$.assetsTransferId') IS NOT NULL"
    )?.query_map(rusqlite::params![project, now_ms()], |row| row.get::<_,String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let mut bytes = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if retained.contains(entry.file_name().to_string_lossy().as_ref()) {
            bytes += entry.metadata()?.len();
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(bytes)
}

pub(crate) fn retain(
    tx: &rusqlite::Transaction<'_>,
    root: &Path,
    project: &str,
    upload: &Upload,
) -> Result<()> {
    let dir = directory(root, project)?;
    kernel::private_dir_builder().recursive(true).create(&dir)?;
    let bytes = prune(tx, &dir, project)?;
    upload.retain(&dir, (3 * MAX_UPLOAD).saturating_sub(bytes))
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn gc(root: &Path, db: &rusqlite::Connection) -> Result<()> {
    let cache = root.join("builds/assets");
    if !cache.try_exists()? {
        return Ok(());
    }
    for entry in std::fs::read_dir(cache)? {
        let entry = entry?;
        let project = entry.file_name();
        let tx =
            rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        if entry
            .path()
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
            && prune(&tx, &entry.path(), &project.to_string_lossy())? == 0
        {
            std::fs::remove_dir(entry.path())?;
        }
        tx.commit()?;
    }
    Ok(())
}

pub(crate) async fn resolve(
    state: &Konae,
    project: &str,
    snapshot: &Value,
) -> Result<Option<Upload>> {
    let path = live(state, project).await;
    if let Some(hash) = snapshot["assetsBundle"].as_str() {
        let upload = Upload::retained(&directory(&state.data_root, project)?, hash)?;
        let checked = upload.check(path, HashSet::new()).await?;
        ensure!(
            checked["digest"] == snapshot["assetsDigest"],
            "Assets changed. Build and review again."
        );
        Ok(Some(upload))
    } else {
        let files = inventory(path).await?;
        let digest = if files.is_empty() {
            Value::Null
        } else {
            json!(kernel::digest(&serde_json::to_vec(&files)?))
        };
        ensure!(
            snapshot["inheritedAssets"] == digest && snapshot.get("assetsDigest").is_none(),
            "Published assets changed. Build and review again."
        );
        Ok(None)
    }
}
