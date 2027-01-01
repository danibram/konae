//! Moves the source documents of an installation byte for byte. The installation
//! database names each one by its digest, so those names stay valid.
use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use rusqlite::Connection;

use crate::app_recovery::StorageConfig;

pub(crate) fn folder(root: &Path) -> PathBuf {
    root.join(".saved-sources")
}

/// Whether the stage has the documents of this project, so nothing captures them again.
pub(super) fn holds(root: &Path, project: &str) -> bool {
    folder(root).join(project).is_dir()
}

fn references(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut references = Vec::new();
    for (table, query) in [
        ("source_versions", "SELECT project,reference FROM source_versions"),
        (
            "installation_deleted_projects",
            "SELECT project,draft_source FROM installation_deleted_projects WHERE draft_source IS NOT NULL
             UNION SELECT project,released_source FROM installation_deleted_projects WHERE released_source IS NOT NULL",
        ),
    ] {
        if crate::exact_table_exists(db, table)? {
            references.extend(crate::query_rows(db, query, [], |row| Ok((row.get(0)?, row.get(1)?)))?);
        }
    }
    Ok(references)
}

pub(crate) async fn materialize(config: &StorageConfig, stage: &Path) -> Result<()> {
    for (project, reference) in references(&Connection::open(super::database::path(stage))?)? {
        let bytes = config.sources(&project)?.read_source_object(&reference).await?;
        fs::create_dir_all(folder(stage).join(&project))?;
        fs::write(folder(stage).join(&project).join(&reference), bytes)?;
    }
    Ok(())
}

pub(crate) async fn store(config: &StorageConfig, root: &Path) -> Result<()> {
    if !folder(root).try_exists()? {
        return Ok(());
    }
    for (project, reference) in references(&Connection::open(super::database::path(root))?)? {
        let bytes = fs::read(folder(root).join(&project).join(&reference))?;
        ensure!(
            config.sources(&project)?.put_source_object(&bytes).await? == reference,
            "Source {reference} of project {project} changed in the stage."
        );
    }
    Ok(())
}
