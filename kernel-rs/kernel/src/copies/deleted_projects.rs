//! Deleting a project keeps its rows, uploads and owner backups in the bucket.
//! This moves them with the installation. They stay out of `apps/`, because an
//! app may already use the address of a deleted one.
use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use rusqlite::Connection;

use super::bucket_image::{self, MissingBuild, StoredDatabase};
use crate::{
    app_recovery::{StorageConfig, Store, auxiliary, repository},
    file_store::{self, S3Store},
    layout,
};

/// A volume inside the stage with only the deleted apps in its `apps/`.
pub(super) fn volume(root: &Path) -> PathBuf {
    root.join(".deleted-projects")
}

pub(super) fn list(db: &Connection) -> Result<Vec<String>> {
    if !crate::exact_table_exists(db, "installation_deleted_projects")? {
        return Ok(Vec::new());
    }
    Ok(crate::query_rows(db, "SELECT app FROM installation_deleted_projects", [], |row| row.get(0))?)
}

pub(super) async fn materialize(config: &StorageConfig, stage: &Path) -> Result<Vec<StoredDatabase>> {
    let deleted = list(&Connection::open(crate::installation::database::path(stage))?)?;
    let volume = volume(stage);
    let mut databases = Vec::new();
    for app in deleted {
        // Deletion parks the folder of an app whose first publication never
        // finished, because the bucket does not have all of its databases.
        let mut complete = true;
        for store in Store::of_app(&app) {
            complete &= config.repository(store)?.has_head().await?;
        }
        if complete {
            fs::create_dir_all(layout::apps(&volume))?;
            databases.extend(bucket_image::materialize_app(config, &volume, &app, MissingBuild::Skip).await?);
        }
    }
    Ok(databases)
}

/// Deleted projects that the bucket does not have in full, so the stage has only
/// their row and saved sources.
pub(super) fn skipped(stage: &Path) -> Result<Vec<String>> {
    let volume = volume(stage);
    Ok(list(&Connection::open(crate::installation::database::path(stage))?)?
        .into_iter()
        .filter(|app| !layout::database(&volume, app).is_file())
        .collect())
}

/// Konae 0.31.0 sweeps deleted projects but cannot read a head that holds WAL pages.
/// A project that cannot be sealed must not hold back the restore of the others.
pub(crate) async fn seal_heads(config: &StorageConfig, stage: &Path) -> Result<()> {
    let deleted = list(&Connection::open(crate::installation::database::path(stage))?)?;
    for app in deleted {
        let sealed = async { config.repository(Store::App(&app))?.seal_tail().await }.await;
        if let Err(error) = sealed {
            eprintln!("Do not roll back to 0.31.0. Could not seal deleted project {app} for the sweep: {error:#}");
        }
    }
    Ok(())
}

/// Writes every deleted project of the volume into its folder of the bucket.
pub(super) async fn store(config: &StorageConfig, root: &Path) -> Result<()> {
    let volume = volume(root);
    if layout::apps(&volume).try_exists()? {
        file_store::upload_again(&volume, &config.s3).await?;
        let files = S3Store::open(config.s3.clone());
        for app in names(&layout::apps(&volume))? {
            // An app without databases in the bucket has only its owner backups here.
            if !layout::database(&volume, &app).is_file() {
                continue;
            }
            let data = config.app_repository(root, Store::App(&app))?;
            let cut = repository::prepare(&data, &volume, &app, &files, None).await?;
            data.store(&layout::database(&volume, &app), Some(cut)).await?;
            for kind in auxiliary::KINDS {
                config
                    .app_repository(root, Store::Auxiliary(&app, kind))?
                    .store(&auxiliary::path(&volume, &app, kind)?, None)
                    .await?;
            }
        }
    }
    Ok(())
}

pub(super) fn names(folder: &Path) -> Result<Vec<String>> {
    let Some(entries) = crate::optional_file(fs::read_dir(folder))? else { return Ok(Vec::new()) };
    entries
        .map(|entry| {
            entry?.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid name in {}.", folder.display()))
        })
        .collect()
}
