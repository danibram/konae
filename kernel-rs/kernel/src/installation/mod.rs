pub(crate) mod app_catalog;
pub(crate) mod app_wakes;
pub mod configuration;
pub mod database;
pub mod historical_restore;
pub mod inventory;
pub mod mail;
pub mod maintenance;
pub mod queue_migration;
pub mod recovery;
pub(crate) mod saved_sources;
pub mod source_objects;

mod stores;

pub use stores::{AccountDatabase, Installation, RevocationStore, RootDatabase};

/// Deleting a project removes its access. Its stored rows, uploads and sources
/// stay, and this record says whose they were and which sources were current.
pub fn keep_deleted_project(
    tx: &rusqlite::Transaction<'_>,
    project: &str,
    app: &str,
    owner: &str,
    body: &serde_json::Value,
) -> anyhow::Result<()> {
    let [draft, released] = source_objects::references(tx, project)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_deleted_projects (
            project TEXT NOT NULL, app TEXT NOT NULL, owner TEXT NOT NULL, body TEXT NOT NULL,
            draft_source TEXT, released_source TEXT, deleted_at_ms INTEGER NOT NULL
        );",
    )?;
    tx.execute(
        "INSERT INTO installation_deleted_projects VALUES(?1,?2,?3,?4,?5,?6,?7)",
        rusqlite::params![project, app, owner, body.to_string(), draft, released, crate::now_ms() as i64],
    )?;
    Ok(())
}

/// Whether the bucket holds every database of the app. An app whose first
/// publication never finished exists only in its folder.
pub fn stored_in_bucket(state: &crate::AppState, app: &str) -> anyhow::Result<bool> {
    Ok(state.app_recovery.protects(app)
        && state.app_recovery.ensure_history_copy_safe(app).is_ok()
        && crate::app_recovery::storage::app_enrollment(&state.data_root, app)? == Some(false))
}

/// Whether the ID names a deleted project, whose data must not mix with a new one.
pub async fn was_deleted(state: &crate::AppState, id: &str) -> anyhow::Result<bool> {
    if app_catalog::is_deleted(state, id).await? {
        return Ok(true);
    }
    let id = id.to_owned();
    database::read(state, move |db| {
        Ok(crate::exact_table_exists(db, "installation_deleted_projects")?
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM installation_deleted_projects WHERE project=?1 OR app=?1)",
                [&id],
                |row| row.get(0),
            )?)
    })
    .await
}

pub fn delete_app_records(tx: &rusqlite::Transaction<'_>, app: &str) -> anyhow::Result<()> {
    crate::functions::forget_release(app);
    source_objects::delete_app(tx, app)?;
    app_catalog::delete_app(tx, app)?;
    app_wakes::delete_app(tx, app)?;
    crate::app_recovery::storage::delete_app(tx, app)?;
    crate::app_recovery::auxiliary::delete_app(tx, app)?;
    crate::import::delete_app(tx, app)?;
    crate::deployments::publication::delete_app(tx, app)
}
