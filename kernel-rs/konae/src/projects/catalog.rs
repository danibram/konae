use anyhow::Result;
use kernel::installation::{
    database::ProtectedConnection,
    source_objects::{self, CapturedSource},
};
use rusqlite::{Transaction, params};
use serde_json::Value;

use crate::{
    database::{store, table_columns},
    state::Konae,
};

pub(crate) fn sources_revision(db: &ProtectedConnection, project: &str) -> rusqlite::Result<u64> {
    db.query_row("SELECT sources FROM projects WHERE id=?1", [project], |row| row.get(0))
}

pub(crate) async fn confirm_draft(
    state: &Konae,
    project: &str,
    update: impl FnOnce(&Transaction<'_>) -> Result<()>,
) -> Result<()> {
    let reference = source_objects::capture(&state.data_root, project).await?;
    confirm_captured_draft(state, reference.as_ref(), update)
}

pub(crate) fn confirm_captured_draft(
    state: &Konae,
    reference: Option<&CapturedSource>,
    update: impl FnOnce(&Transaction<'_>) -> Result<()>,
) -> Result<()> {
    let mut db = store(state)?;
    let tx = db.transaction()?;
    update(&tx)?;
    source_objects::record_draft(&tx, reference)?;
    Ok(tx.commit()?)
}

pub(crate) fn confirm_release(
    tx: &Transaction<'_>,
    project: &str,
    release: &kernel::deployments::ProjectRelease,
    receipt: &Value,
) -> Result<()> {
    anyhow::ensure!(
        tx.execute(
            "UPDATE projects SET revision=revision+1,sources=sources+1,body=?1
         WHERE id=?2 AND owner=?3 AND revision=?4 AND sources=?5",
            params![release.metadata.to_string(), project, release.owner, release.revision, release.sources_revision],
        )? == 1,
        "The project changed before the release receipt could be recorded."
    );
    anyhow::ensure!(
        tx.execute(
            "UPDATE plans SET receipt=?1 WHERE id=?2 AND project=?3 AND owner=?4 AND receipt IS NULL",
            params![receipt.to_string(), release.plan, project, release.owner],
        )? == 1,
        "The release plan changed before its receipt could be recorded."
    );
    if table_columns(tx, "plans")?.contains("package_id") {
        tx.execute(
            "INSERT INTO package_imports(package_id,project,plan)
             SELECT package_id,project,id FROM plans WHERE id=?1 AND project=?2 AND package_id IS NOT NULL
             ON CONFLICT(package_id,project) DO UPDATE SET plan=excluded.plan
             WHERE NOT EXISTS (SELECT 1 FROM plans WHERE id=package_imports.plan AND receipt IS NOT NULL)",
            params![release.plan, project],
        )?;
    }
    Ok(())
}

pub(crate) fn confirm_import(
    tx: &Transaction<'_>,
    project: &str,
    owner: &str,
    revision: u64,
    metadata: &Value,
) -> Result<()> {
    anyhow::ensure!(tx.execute(
        "UPDATE projects SET revision=revision+1,sources=sources+1,body=?1 WHERE id=?2 AND owner=?3 AND revision=?4",
        params![metadata.to_string(), project, owner, revision],
    )? == 1, "The project changed before the import could complete.");
    Ok(())
}
