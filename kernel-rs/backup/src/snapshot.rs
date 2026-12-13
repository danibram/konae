use anyhow::{bail, ensure, Result};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use std::{path::Path, time::Duration};

pub struct SqliteSnapshot {
    source: Connection,
    pub wal: bool,
    pub bytes: u64,
}

impl SqliteSnapshot {
    pub fn pin(path: &Path) -> Result<Self> {
        let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        source.busy_timeout(Duration::ZERO)?;
        source.execute_batch("BEGIN")?;
        source.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |_| Ok(()))?;
        let mode: String = source.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        let pages: u64 = source.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let size: u64 = source.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        Ok(Self {
            source,
            wal: mode == "wal",
            bytes: pages * size,
        })
    }

    pub fn materialize(self, path: &Path, check: impl FnMut() -> Result<()>) -> Result<()> {
        self.copy_into(Connection::open(path)?, check)
    }

    /// Only for disposable copy images that are vacuumed into a separate file before publication.
    pub fn stage_for_vacuum(self, path: &Path, check: impl FnMut() -> Result<()>) -> Result<()> {
        std::fs::File::create_new(path)?;
        let target = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        target.execute_batch("PRAGMA journal_mode=MEMORY; PRAGMA synchronous=OFF")?;
        self.copy_into(target, check)
    }

    fn copy_into(self, mut target: Connection, mut check: impl FnMut() -> Result<()>) -> Result<()> {
        let backup = Backup::new(&self.source, &mut target)?;
        loop {
            check()?;
            match backup.step(64)? {
                StepResult::Done => break,
                StepResult::More => {}
                _ => bail!("SQLite could not copy the pinned pages."),
            }
        }
        drop(backup);
        let mode: String = target.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
        ensure!(mode == "delete", "SQLite could not seal the pinned image as a single file.");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_copy_preserves_the_cut_and_refuses_existing_paths() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-stage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let source = root.join("source.sqlite");
        let raw = root.join("scratch");
        let target = root.join("target.sqlite");
        let writer = Connection::open(&source)?;
        writer.execute_batch("PRAGMA journal_mode=DELETE; CREATE TABLE test(id); INSERT INTO test VALUES(1)")?;
        SqliteSnapshot::pin(&source)?.stage_for_vacuum(&raw, || Ok(()))?;
        writer.execute("INSERT INTO test VALUES(2)", [])?;
        assert!(SqliteSnapshot::pin(&source)?.stage_for_vacuum(&raw, || Ok(())).is_err());
        crate::vacuum_into(&raw, &target)?;
        let copy = Connection::open(&target)?;
        assert_eq!(copy.query_row("SELECT count(*) FROM test", [], |row| row.get::<_, i64>(0))?, 1);
        drop((writer, copy));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn a_pinned_wal_is_materialized_as_one_delete_mode_image() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-pinned-wal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let source = root.join("source.sqlite");
        let image = root.join("image.sqlite");
        let writer = Connection::open(&source)?;
        writer.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture(id); INSERT INTO fixture VALUES (1);")?;
        let pinned = SqliteSnapshot::pin(&source)?;
        assert!(pinned.wal);
        writer.execute("INSERT INTO fixture VALUES (2)", [])?;
        pinned.materialize(&image, || Ok(()))?;
        assert!(!root.join("image.sqlite-wal").exists());
        let copy = Connection::open_with_flags(image, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let (mode, count): (String, u64) = copy.query_row(
            "SELECT journal_mode, (SELECT count(*) FROM fixture) FROM pragma_journal_mode",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((mode.as_str(), count), ("delete", 1));
        drop((writer, copy));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
