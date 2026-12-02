use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::Result;
use rusqlite::Connection;

use crate::{ActionProgram, copies, schema_change};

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
    schema: &str,
    program: &ActionProgram,
    transforms: Option<&str>,
    confirmation: Option<&str>,
) -> Result<schema_change::Change> {
    remove_database_files(staged);
    copies::vacuum_into(live, staged)?;
    let change = schema_change::apply_with_transforms(
        staged,
        schema,
        program,
        transforms,
        schema_change::Mode::Apply(confirmation),
    )?;

    Connection::open(staged)?.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    Ok(change)
}

fn database_sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub(super) fn remove_database_files(path: &Path) {
    for file in [
        path.to_path_buf(),
        database_sidecar(path, "-wal"),
        database_sidecar(path, "-shm"),
    ] {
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
    for suffix in ["-wal", "-shm"] {
        let from = database_sidecar(live, suffix);
        if from.exists() {
            if let Err(error_value) = std::fs::rename(&from, database_sidecar(replaced, suffix)) {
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
    for suffix in ["-wal", "-shm"] {
        let from = database_sidecar(replaced, suffix);
        if from.exists() {
            std::fs::rename(&from, database_sidecar(live, suffix))?;
        } else {
            let _ = std::fs::remove_file(database_sidecar(live, suffix));
        }
    }
    std::fs::rename(replaced, live)
}
