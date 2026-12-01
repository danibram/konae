use super::{AppCutRef, Lease, PreparedAppCut, Recovery, Repository, WalCursor};
use crate::SqliteSnapshot;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, Transaction, TransactionBehavior, config::DbConfig};
use std::{
    cell::Cell,
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::OwnedRwLockWriteGuard;

const SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;
const SNAPSHOT_AGE: Duration = Duration::from_secs(300);
const SNAPSHOT_SEGMENTS: u32 = 128;

thread_local! {
    static COMMITTED_FRAMES: Cell<u32> = const { Cell::new(0) };
}

#[derive(Default)]
pub(super) struct ExternalState {
    pub access: Arc<tokio::sync::RwLock<()>>,
    pub active: AtomicBool,
    pub uncertain: AtomicBool,
    lost: AtomicBool,
    deadline: Mutex<Option<tokio::time::Instant>>,
}

impl ExternalState {
    fn update_deadline(&self, deadline: tokio::time::Instant) {
        if let Ok(mut current) = self.deadline.lock() {
            *current = Some(deadline);
        }
    }

    pub(super) fn ready(&self) -> bool {
        !self.lost.load(Ordering::Acquire)
            && !self.uncertain.load(Ordering::Acquire)
            && self
                .deadline
                .lock()
                .ok()
                .and_then(|deadline| *deadline)
                .is_some_and(|deadline| tokio::time::Instant::now() < deadline)
    }
}

/// Owns access to one recovered database. Borrowing the writer serializes
/// local reads, mutations, snapshot publication and lease renewal.
pub struct Writer {
    repository: Repository,
    lease: Lease,
    connection: Option<Connection>,
    path: PathBuf,
    wal: Option<WalCursor>,
    usable: bool,
    external: Arc<ExternalState>,
}

impl Writer {
    pub async fn create(repository: Repository, seed: &Path, destination: &Path) -> Result<Self> {
        Self::create_with_state(
            repository,
            seed,
            destination,
            Arc::new(ExternalState::default()),
        )
        .await
    }

    pub(super) async fn create_with_state(
        repository: Repository,
        seed: &Path,
        destination: &Path,
        external: Arc<ExternalState>,
    ) -> Result<Self> {
        let lease = repository.create(seed).await?;
        Self::open(repository, lease, destination, external).await
    }

    pub(super) async fn create_with_app_cut(
        repository: Repository,
        seed: &Path,
        destination: &Path,
        cut: PreparedAppCut,
        external: Arc<ExternalState>,
    ) -> Result<Self> {
        let lease = repository.create_with_app_cut(seed, cut).await?;
        Self::open(repository, lease, destination, external).await
    }

    pub async fn recover(repository: Repository, destination: &Path) -> Result<Self> {
        Self::recover_with_state(repository, destination, Arc::new(ExternalState::default())).await
    }

    pub(super) async fn recover_with_state(
        repository: Repository,
        destination: &Path,
        external: Arc<ExternalState>,
    ) -> Result<Self> {
        let recovery = repository.begin_recovery(destination).await?;
        Self::open_recovered(recovery, external).await
    }

    async fn open(
        repository: Repository,
        mut lease: Lease,
        path: &Path,
        external: Arc<ExternalState>,
    ) -> Result<Self> {
        repository.recover(&mut lease, path).await?;
        Self::from_recovered(repository, lease, path, external).await
    }

    pub(super) async fn open_recovered(
        recovery: Recovery,
        external: Arc<ExternalState>,
    ) -> Result<Self> {
        let (repository, lease, path) = recovery.into_parts()?;
        Self::from_recovered(repository, lease, &path, external).await
    }

    async fn from_recovered(
        repository: Repository,
        mut lease: Lease,
        path: &Path,
        external: Arc<ExternalState>,
    ) -> Result<Self> {
        ensure!(
            lease.recovered(),
            "Durable database recovery is incomplete."
        );
        repository.verify_lease(&mut lease).await?;
        external.update_deadline(lease.deadline());
        let connection = open_writer_connection(path)?;
        Ok(Self {
            repository,
            lease,
            connection: Some(connection),
            path: path.to_owned(),
            wal: None,
            usable: true,
            external,
        })
    }

    pub fn sequence(&self) -> u64 {
        self.lease.sequence()
    }

    pub fn app_cut_ref(&self) -> Option<AppCutRef> {
        self.lease.app_cut_ref().cloned()
    }

    pub(super) fn confirmed_sequence(&self) -> Result<u64> {
        self.require_ready()?;
        Ok(self.sequence())
    }

    pub async fn renew(&mut self) -> Result<()> {
        self.require_ready()?;
        self.repository.renew(&mut self.lease).await?;
        self.external.update_deadline(self.lease.deadline());
        Ok(())
    }

    pub async fn prepare_app_cut(
        &mut self,
        staging: &Path,
        metadata: serde_json::Value,
        published_revision: u64,
        permissions_sha256: &str,
    ) -> Result<PreparedAppCut> {
        self.require_ready()?;
        self.repository
            .prepare_app_cut(staging, metadata, published_revision, permissions_sha256)
            .await
    }

    pub async fn publish_app_cut(&mut self, cut: PreparedAppCut) -> Result<AppCutRef> {
        self.require_ready()?;
        let reference = self
            .repository
            .publish_app_cut(&mut self.lease, cut)
            .await?;
        self.external.update_deadline(self.lease.deadline());
        Ok(reference)
    }

    pub fn read<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.require_ready()?;
        ensure!(
            !self.external.active.load(Ordering::Acquire),
            "Cannot read while an external SQLite transaction is guarded."
        );
        let read =
            Connection::open_with_flags(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        read.execute_batch("PRAGMA query_only=ON;")?;
        work(&read)
    }

    pub async fn read_confirmed<T>(
        &mut self,
        work: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        self.verify_reader().await?;
        let value = self.read(work)?;
        self.verify_reader().await?;
        Ok(value)
    }

    pub(super) async fn verify_reader(&mut self) -> Result<()> {
        self.require_ready()?;
        if let Err(failure) = self.repository.verify_lease(&mut self.lease).await {
            self.external.lost.store(true, Ordering::Release);
            return Err(failure);
        }
        self.external.update_deadline(self.lease.deadline());
        Ok(())
    }

    /// Runs one trusted Kernel transaction. Its result becomes visible after
    /// the committed frames are reachable through the fenced S3 head.
    pub async fn write<T>(
        &mut self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.write_with_app_cut(None, work).await
    }

    pub async fn write_with_app_cut<T>(
        &mut self,
        app_cut: Option<PreparedAppCut>,
        work: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let access = self.external.access.clone().try_write_owned()?;
        self.write_admitted(access, app_cut, work).await
    }

    pub(super) async fn write_admitted<T>(
        &mut self,
        _access: OwnedRwLockWriteGuard<()>,
        app_cut: Option<PreparedAppCut>,
        work: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.maintain_lease().await?;
        if self.snapshot_due()? {
            self.snapshot_locked(None).await?;
        }

        self.usable = false;
        COMMITTED_FRAMES.set(0);
        let transaction = self
            .connection
            .as_mut()
            .context("Durable SQLite connection is closed.")?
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
        self.capture_and_publish(frames, app_cut).await?;
        self.usable = true;
        Ok(value)
    }

    pub async fn confirm_external_commit(
        &mut self,
        frames: u32,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<u64> {
        self.require_external_commit()?;
        self.usable = false;
        let sequence = self.capture_and_publish(frames, app_cut).await?;
        self.usable = true;
        self.external.update_deadline(self.lease.deadline());
        Ok(sequence)
    }

    pub(super) async fn confirm_external_commits(&mut self, frames: &[u32]) -> Result<u64> {
        self.require_external_commit()?;
        if frames.is_empty() {
            return Ok(self.sequence());
        }

        self.usable = false;
        let result = self.publish_external_commits(frames).await;
        if result.is_ok() {
            self.usable = true;
        } else {
            self.external.lost.store(true, Ordering::Release);
        }
        result
    }

    fn require_external_commit(&self) -> Result<()> {
        self.require_ready()?;
        ensure!(
            self.external.active.load(Ordering::Acquire),
            "External SQLite commit has no active database guard."
        );
        Ok(())
    }

    async fn publish_external_commits(&mut self, frames: &[u32]) -> Result<u64> {
        let (mut input, mut cursor) = self.open_wal()?;
        for boundaries in cursor.plan_segments(frames)? {
            let segment = cursor.capture_commits(&mut input, boundaries)?;
            self.repository.renew_if_due(&mut self.lease).await?;
            self.repository.append(&mut self.lease, &segment).await?;
            self.wal = Some(cursor.clone());
            self.external.update_deadline(self.lease.deadline());
        }
        self.repository.require_writer(&self.lease)?;
        Ok(self.sequence())
    }

    fn open_wal(&self) -> Result<(File, WalCursor)> {
        let mut wal_path = self.path.as_os_str().to_os_string();
        wal_path.push("-wal");
        let mut input = File::open(wal_path).context("Could not open the committed SQLite WAL.")?;
        let cursor = match &self.wal {
            Some(cursor) => cursor.clone(),
            None => WalCursor::open(&mut input)?,
        };
        Ok((input, cursor))
    }

    async fn capture_and_publish(
        &mut self,
        frames: u32,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<u64> {
        let segment = if frames == 0 {
            None
        } else {
            let (mut input, mut cursor) = self.open_wal()?;
            let segment = cursor.capture(&mut input, frames)?;
            self.wal = Some(cursor);
            segment
        };
        let sequence = match segment {
            Some(segment) => {
                self.repository
                    .append_with_app_cut(&mut self.lease, &segment, app_cut)
                    .await?
            }
            None => {
                if let Some(cut) = app_cut {
                    self.repository
                        .publish_app_cut(&mut self.lease, cut)
                        .await?;
                }
                self.repository.require_writer(&self.lease)?;
                self.lease.sequence()
            }
        };
        self.repository.require_writer(&self.lease)?;
        self.external.update_deadline(self.lease.deadline());
        Ok(sequence)
    }

    /// The owner's loop calls this between transactions and while idle.
    pub async fn maintain(&mut self) -> Result<()> {
        self.maintain_lease().await?;
        if !self.external.active.load(Ordering::Acquire) && self.snapshot_due()? {
            if let Ok(_access) = self.external.access.clone().try_write_owned() {
                self.snapshot_locked(None).await?;
            }
        }
        Ok(())
    }

    async fn maintain_lease(&mut self) -> Result<()> {
        self.require_ready()?;
        self.repository.renew_if_due(&mut self.lease).await?;
        self.external.update_deadline(self.lease.deadline());
        ensure!(
            !self.external.uncertain.load(Ordering::Acquire),
            "An external SQLite transaction ended without a confirmed outcome."
        );
        Ok(())
    }

    fn snapshot_due(&self) -> Result<bool> {
        Ok(self.lease.bytes_since_snapshot() >= SNAPSHOT_BYTES
            || self.lease.segments_since_snapshot() >= SNAPSHOT_SEGMENTS
            || (self.lease.segments_since_snapshot() > 0
                && self.lease.snapshot_age()? >= SNAPSHOT_AGE))
    }

    pub async fn snapshot(&mut self) -> Result<()> {
        self.snapshot_with_app_cut(None).await
    }

    pub async fn snapshot_with_app_cut(&mut self, app_cut: Option<PreparedAppCut>) -> Result<()> {
        let _access = self.external.access.clone().try_write_owned()?;
        self.snapshot_locked(app_cut).await
    }

    async fn snapshot_locked(&mut self, app_cut: Option<PreparedAppCut>) -> Result<()> {
        self.require_ready()?;
        ensure!(
            !self.external.active.load(Ordering::Acquire),
            "Cannot snapshot during an external SQLite transaction."
        );
        let path = self
            .path
            .with_extension(format!("snapshot-{}", uuid::Uuid::new_v4()));
        let image = RemoveSnapshot(path);
        SqliteSnapshot::pin(&self.path)?.materialize(&image.0, || Ok(()))?;
        self.repository
            .checkpoint_with_app_cut(&mut self.lease, &image.0, app_cut)
            .await?;
        self.external.update_deadline(self.lease.deadline());

        self.usable = false;
        let busy: u32 = self
            .connection
            .as_ref()
            .context("Durable SQLite connection is closed.")?
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        ensure!(busy == 0, "SQLite refused to reset the published WAL.");
        self.wal = None;
        self.usable = true;
        Ok(())
    }

    /// Replaces the local SQLite image and its app cut while admission is closed.
    pub async fn replace_with_app_cut(
        &mut self,
        image: &Path,
        app_cut: PreparedAppCut,
    ) -> Result<()> {
        self.replace_image_inner(image, Some(app_cut)).await
    }

    pub async fn replace_image(&mut self, image: &Path) -> Result<()> {
        ensure!(
            self.lease.app_cut_ref().is_none(),
            "An app database replacement requires its matching app cut."
        );
        self.replace_image_inner(image, None).await
    }

    async fn replace_image_inner(
        &mut self,
        image: &Path,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<()> {
        self.require_ready()?;
        let _access = self.external.access.clone().try_write_owned()?;
        ensure!(
            !self.external.active.load(Ordering::Acquire),
            "Cannot replace SQLite during an external transaction."
        );
        let replacement = self
            .path
            .with_extension(format!("replace-{}", uuid::Uuid::new_v4()));
        let staged = RemoveSnapshot(replacement);
        std::fs::copy(image, &staged.0)?;
        File::open(&staged.0)?.sync_all()?;
        validate_closed_image(&staged.0)?;

        self.usable = false;
        self.repository
            .checkpoint_with_app_cut(&mut self.lease, &staged.0, app_cut)
            .await?;
        self.connection.take();
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = self.path.as_os_str().to_os_string();
            sidecar.push(suffix);
            match std::fs::remove_file(PathBuf::from(sidecar)) {
                Ok(()) => {}
                Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
                Err(failure) => return Err(failure.into()),
            }
        }
        std::fs::rename(&staged.0, &self.path)?;
        if let Some(parent) = self.path.parent() {
            File::open(parent)?.sync_all()?;
        }
        let connection = open_writer_connection(&self.path)?;
        self.connection = Some(connection);
        self.wal = None;
        self.external.update_deadline(self.lease.deadline());
        self.usable = true;
        Ok(())
    }

    pub async fn begin_external_commit(&mut self) -> Result<()> {
        self.require_ready()?;
        if let Err(failure) = self.repository.verify_lease(&mut self.lease).await {
            self.external.lost.store(true, Ordering::Release);
            return Err(failure);
        }
        self.external.update_deadline(self.lease.deadline());
        ensure!(
            !self.external.active.swap(true, Ordering::AcqRel),
            "An external SQLite transaction is already guarded."
        );
        Ok(())
    }

    pub fn cancel_external_commit(&mut self) -> Result<()> {
        self.require_ready()?;
        ensure!(
            self.external.active.swap(false, Ordering::AcqRel),
            "External SQLite commit has no active database guard."
        );
        Ok(())
    }

    fn require_ready(&self) -> Result<()> {
        ensure!(self.usable, "Durable database writer needs recovery.");
        if !self.external.ready() {
            self.external.lost.store(true, Ordering::Release);
            anyhow::bail!("Durable database lease is expired or unavailable.");
        }
        ensure!(
            !self.external.uncertain.load(Ordering::Acquire),
            "An external SQLite transaction ended without a confirmed outcome."
        );
        self.repository.require_writer(&self.lease)
    }
}

fn open_writer_connection(path: &Path) -> Result<Connection> {
    let connection = Connection::open(path)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    connection.query_row("PRAGMA schema_version", [], |_| Ok(()))?;
    connection.wal_hook(Some(|_, frames| {
        COMMITTED_FRAMES.set(frames as u32);
        Ok(())
    }));
    Ok(connection)
}

fn validate_closed_image(path: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        ensure!(
            !PathBuf::from(sidecar).try_exists()?,
            "Replacement SQLite image must be closed."
        );
    }
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let check: String = connection.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    ensure!(
        check == "ok",
        "Replacement SQLite image failed its integrity check."
    );
    Ok(())
}

struct RemoveSnapshot(PathBuf);
impl Drop for RemoveSnapshot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
