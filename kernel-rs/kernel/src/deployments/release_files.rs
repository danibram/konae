use std::{collections::HashMap, path::Path};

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
    let change = schema_change::apply_target(staged, target, schema_change::Mode::Apply(confirmation))?;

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
            if let Err(failure) = std::fs::rename(&from, to) {
                return Err(undone(failure, put_moved_files_back(live, replaced)));
            }
        }
    }
    between_renames();
    if let Err(failure) = std::fs::rename(staged, live) {
        return Err(undone(failure, put_moved_files_back(live, replaced)));
    }
    Ok(())
}

fn put_moved_files_back(live: &Path, replaced: &Path) -> std::io::Result<()> {
    for (from, to) in wal_sidecars(replaced).zip(wal_sidecars(live)) {
        if from.is_file() {
            std::fs::rename(from, to)?;
        }
    }
    std::fs::rename(replaced, live)
}

fn undone(failure: std::io::Error, undo: std::io::Result<()>) -> std::io::Error {
    match undo {
        Ok(()) => failure,
        Err(undo) => {
            std::io::Error::new(failure.kind(), format!("{failure}. The live database could not be put back: {undo}"))
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swap_that_cannot_move_the_wal_keeps_its_commits() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("konae-swap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let (live, staged, replaced) =
            (root.join("live.sqlite"), root.join("staged.sqlite"), root.join("replaced.sqlite"));
        let writer = Connection::open(&live)?;
        writer.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE notes(body TEXT); INSERT INTO notes VALUES('kept');")?;
        std::fs::write(&staged, b"staged")?;
        std::fs::create_dir(root.join("replaced.sqlite-wal"))?;
        std::fs::write(root.join("replaced.sqlite-wal/occupied"), b"")?;
        assert!(swap_database(&live, &staged, &replaced).is_err());
        assert!(root.join("live.sqlite-wal").metadata()?.len() > 0);
        let kept: String = Connection::open(&live)?.query_row("SELECT body FROM notes", [], |row| row.get(0))?;
        assert_eq!(kept, "kept");
        drop(writer);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
