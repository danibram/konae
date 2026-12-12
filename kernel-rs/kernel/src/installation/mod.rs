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

pub fn delete_app_records(tx: &rusqlite::Transaction<'_>, app: &str) -> anyhow::Result<()> {
    source_objects::delete_app(tx, app)?;
    app_catalog::delete_app(tx, app)?;
    app_wakes::delete_app(tx, app)?;
    crate::app_recovery::storage::delete_app(tx, app)?;
    crate::app_recovery::auxiliary::delete_app(tx, app)?;
    crate::import::delete_app(tx, app)?;
    crate::deployments::publication::delete_app(tx, app)
}
