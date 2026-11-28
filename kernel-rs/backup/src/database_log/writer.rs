use super::{Lease, Repository, WalCursor};
use crate::SqliteSnapshot;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::{
    cell::Cell,
    fs::File,
    path::{Path, PathBuf},
    time::Duration,
};

const SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;
const SNAPSHOT_AGE: Duration = Duration::from_secs(300);
const SNAPSHOT_SEGMENTS: u32 = 128;

thread_local! {
    static COMMITTED_FRAMES: Cell<u32> = const { Cell::new(0) };
}

/// Owns access to one recovered database. Borrowing the writer serializes
/// local reads, mutations, snapshot publication and lease renewal.
pub struct Writer {
    repository: Repository,
    lease: Lease,
    connection: Connection,
    path: PathBuf,
    wal: Option<WalCursor>,
    usable: bool,
}

impl Writer {
    pub async fn create(repository: Repository, seed: &Path, destination: &Path) -> Result<Self> {
        let lease = repository.create(seed).await?;
        Self::open(repository, lease, destination).await
    }

    pub async fn recover(repository: Repository, destination: &Path) -> Result<Self> {
        let lease = repository.claim().await?;
        Self::open(repository, lease, destination).await
    }

    async fn open(repository: Repository, mut lease: Lease, path: &Path) -> Result<Self> {
        repository.recover(&mut lease, path).await?;
        let connection = Connection::open(path)?;
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        connection.wal_hook(Some(|_, frames| {
            COMMITTED_FRAMES.set(frames as u32);
            Ok(())
        }));
        Ok(Self {
            repository,
            lease,
            connection,
            path: path.to_owned(),
            wal: None,
            usable: true,
        })
    }

    pub fn sequence(&self) -> u64 {
        self.lease.sequence()
    }

    pub(super) fn confirmed_sequence(&self) -> Result<u64> {
        self.require_ready()?;
        Ok(self.sequence())
    }

    pub async fn renew(&mut self) -> Result<()> {
        self.require_ready()?;
        self.repository.renew(&mut self.lease).await
    }

    pub fn read<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.require_ready()?;
        let read =
            Connection::open_with_flags(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        read.execute_batch("PRAGMA query_only=ON;")?;
        work(&read)
    }

    /// Runs one trusted Kernel transaction. Its result becomes visible after
    /// the committed frames are reachable through the fenced S3 head.
    pub async fn write<T>(
        &mut self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.maintain().await?;

        self.usable = false;
        COMMITTED_FRAMES.set(0);
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = match work(&transaction) {
            Ok(value) => value,
            Err(failure) => {
                transaction.rollback()?;
                ensure!(
                    COMMITTED_FRAMES.get() == 0,
                    "A rejected transaction wrote to the WAL."
                );
                self.usable = true;
                return Err(failure);
            }
        };
        transaction.commit()?;
        let frames = COMMITTED_FRAMES.replace(0);
        if frames != 0 {
            let mut wal_path = self.path.as_os_str().to_os_string();
            wal_path.push("-wal");
            let mut input =
                File::open(wal_path).context("Could not open the committed SQLite WAL.")?;
            if self.wal.is_none() {
                self.wal = Some(WalCursor::open(&mut input)?);
            }
            let segment = self
                .wal
                .as_mut()
                .expect("open cursor")
                .capture(&mut input, frames)?
                .context("SQLite committed without producing a new WAL segment.")?;
            self.repository.append(&mut self.lease, &segment).await?;
        }
        self.repository.require_writer(&self.lease)?;
        self.usable = true;
        Ok(value)
    }

    /// The owner's loop calls this between transactions and while idle.
    pub async fn maintain(&mut self) -> Result<()> {
        self.require_ready()?;
        self.repository.renew_if_due(&mut self.lease).await?;
        if self.lease.bytes_since_snapshot() >= SNAPSHOT_BYTES
            || self.lease.segments_since_snapshot() >= SNAPSHOT_SEGMENTS
            || (self.lease.segments_since_snapshot() > 0
                && self.lease.snapshot_age()? >= SNAPSHOT_AGE)
        {
            self.snapshot().await?;
        }

        Ok(())
    }

    pub async fn snapshot(&mut self) -> Result<()> {
        self.require_ready()?;
        let path = self
            .path
            .with_extension(format!("snapshot-{}", uuid::Uuid::new_v4()));
        let image = RemoveSnapshot(path);
        SqliteSnapshot::pin(&self.path)?.materialize(&image.0, || Ok(()))?;
        self.repository
            .checkpoint(&mut self.lease, &image.0)
            .await?;

        self.usable = false;
        let busy: u32 =
            self.connection
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        ensure!(busy == 0, "SQLite refused to reset the published WAL.");
        self.wal = None;
        self.usable = true;
        Ok(())
    }

    fn require_ready(&self) -> Result<()> {
        ensure!(self.usable, "Durable database writer needs recovery.");
        self.repository.require_writer(&self.lease)
    }
}

struct RemoveSnapshot(PathBuf);
impl Drop for RemoveSnapshot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
