use std::{
    collections::HashMap,
    path::Path,
};

use anyhow::Result;
use konae_backup::sqlite_files::wal_sidecars;
use rusqlite::Connection;

use crate::{copies, schema_change};

pub(super) async fn write_artifact(root: &Path, files: &HashMap<String, Vec<u8>>) -> Result<()> {
    for (path, contents) in files {
        let local_path = root.join(path);
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&local_path, contents).await?;
    }
    Ok(())
}

pub(super) fn stage_database(
    live: &Path,
    staged: &Path,
    target: schema_change::TargetSchema<'_>,
    confirmation: Option<&str>,
) -> Result<schema_change::Change> {
    remove_database_files(staged);
    copies::vacuum_into(live, staged)?;
    let change = schema_change::apply_target(
        staged,
        target,
        schema_change::Mode::Apply(confirmation),
    )?;

    Connection::open(staged)?.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    Ok(change)
}

pub(super) fn remove_database_files(path: &Path) {
    for file in std::iter::once(path.to_owned()).chain(wal_sidecars(path)) {
        let _ = std::fs::remove_file(file);
    }
}

pub(super) fn swap_database(live: &Path, staged: &Path, replaced: &Path) -> std::io::Result<()> {
    swap_database_with(live, staged, replaced, || {})
}

pub(crate) fn swap_database_with(
    live: &Path,
    staged: &Path,
    replaced: &Path,
    between_renames: impl FnOnce(),
) -> std::io::Result<()> {
    std::fs::rename(live, replaced)?;
    for (from, to) in wal_sidecars(live).zip(wal_sidecars(replaced)) {
        if from.exists() {
            if let Err(error_value) = std::fs::rename(&from, to) {
                let _ = restore_database(live, replaced);
                return Err(error_value);
            }
        }
    }
    between_renames();
    if let Err(error_value) = std::fs::rename(staged, live) {
        let _ = restore_database(live, replaced);
        return Err(error_value);
    }
    Ok(())
}

pub(super) fn restore_database(live: &Path, replaced: &Path) -> std::io::Result<()> {
    for (from, to) in wal_sidecars(replaced).zip(wal_sidecars(live)) {
        if from.exists() {
            std::fs::rename(&from, to)?;
        } else {
            let _ = std::fs::remove_file(to);
        }
    }
    std::fs::rename(replaced, live)
}
