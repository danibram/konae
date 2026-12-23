pub mod historical_restore;
pub mod configuration;
pub mod source_objects;
pub mod database;
pub(crate) mod app_catalog;
pub(crate) mod app_wakes;
pub mod inventory;
pub mod maintenance;
pub mod mail;
pub mod queue_migration;
pub mod recovery;

mod stores;

pub use stores::{AccountDatabase, Installation, RevocationStore, RootDatabase};

/// Deleting a project removes its access. Its stored rows, uploads and sources
/// stay, and this record says whose they were and which sources were current.
pub fn keep_deleted_project(
    tx: &rusqlite::Transaction<'_>, project: &str, app: &str, owner: &str, body: &serde_json::Value,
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

pub fn delete_app_records(tx: &rusqlite::Transaction<'_>, app: &str) -> anyhow::Result<()> {
    source_objects::delete_app(tx, app)?;
    app_catalog::delete_app(tx, app)?;
    app_wakes::delete_app(tx, app)?;
    crate::app_recovery::storage::delete_app(tx, app)?;
    crate::app_recovery::auxiliary::delete_app(tx, app)?;
    crate::import::delete_app(tx, app)?;
    crate::deployments::publication::delete_app(tx, app)
}
