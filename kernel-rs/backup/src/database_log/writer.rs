use super::repository::InstallationCheck;
use super::{AppCutRef, HeadClaim, Lease, PreparedAppCut, Recovery, Repository, WalCursor};
use crate::SqliteSnapshot;
use crate::TemporaryFile;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, Transaction, TransactionBehavior, config::DbConfig};
use std::{
    cell::Cell,
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::OwnedRwLockWriteGuard;

const SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;
/// A volume without a local image reads this many segments, one after another, before it opens.
const SNAPSHOT_SEGMENTS: u32 = 64;
pub const READ_MARGIN: Duration = Duration::from_secs(2);

static LEASE_READS_SKIPPED: AtomicU64 = AtomicU64::new(0);
static LEASE_READS_VERIFIED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LeaseReadCounts {
    pub skipped: u64,
    pub verified: u64,
}

pub fn lease_read_counts() -> LeaseReadCounts {
    LeaseReadCounts {
        skipped: LEASE_READS_SKIPPED.load(Ordering::Relaxed),
        verified: LEASE_READS_VERIFIED.load(Ordering::Relaxed),
    }
}

thread_local! {
    static COMMITTED_FRAMES: Cell<u32> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Default)]
pub(super) enum Availability {
    Ready {
        deadline: tokio::time::Instant,
    },
    Cached {
        verified_until: tokio::time::Instant,
        scheduled: bool,
    },
    #[default]
    Suspended,
    Recovering {
        retry_at: tokio::time::Instant,
        failures: u32,
    },
    Stopped,
}

impl Availability {
    /// The failed commit still holds its transaction, so an immediate attempt
    /// would fail. A request can restore sooner than `retry_at`.
    fn first_restore() -> Self {
        Self::Recovering { retry_at: tokio::time::Instant::now() + Duration::from_secs(2), failures: 0 }
    }
}

pub(super) enum MaintenanceStep {
    Healthy { recovered_epoch: Option<u64> },
    Retry { after: Duration, remaining: Duration, failure: anyhow::Error },
    Reclaim { after: Duration, failure: anyhow::Error },
    Stop { failure: anyhow::Error },
}

type SharedCheck = Arc<tokio::sync::Mutex<InstallationCheck>>;

#[derive(Default)]
pub(super) struct ExternalState {
    pub access: Arc<tokio::sync::RwLock<()>>,
    pub active: AtomicBool,
    pub uncertain: AtomicBool,
    availability: Mutex<Availability>,
    publishing: Mutex<Option<SharedCheck>>,
    read_margin_ms: AtomicU64,
}

impl ExternalState {
    pub(super) async fn verify_during_publication(&self) -> Result<bool> {
        let Some(publication) = self.publishing.lock().ok().and_then(|current| current.clone()) else {
            return Ok(false);
        };
        let check = publication.lock().await;
        if self.fresh() {
            self.record_skipped();
            return Ok(true);
        }
        let current = || {
            self.publishing
                .lock()
                .ok()
                .filter(|slot| slot.as_ref().is_some_and(|active| Arc::ptr_eq(active, &publication)))
        };
        if current().is_none() || !self.ready() {
            return Ok(false);
        }
        self.record_verified();
        // Only the writer can tell its own completed PUT from a takeover.
        let Some(deadline) = check.verify().await? else { return Ok(false) };
        let Some(_current) = current() else { return Ok(false) };
        self.extend_cached(deadline);
        Ok(self.fresh())
    }

    pub(super) fn availability(&self) -> Availability {
        self.availability.lock().map(|state| *state).unwrap_or(Availability::Stopped)
    }

    fn set_availability(&self, next: Availability) {
        if let Ok(mut current) = self.availability.lock() {
            *current = next;
        }
    }

    pub(super) fn set_cached(&self, verified_until: tokio::time::Instant) {
        self.set_availability(Availability::Cached { verified_until, scheduled: false });
    }

    /// A head check proves the S3 history, so it cannot end a pending restore of the local image.
    fn extend_cached(&self, verified_until: tokio::time::Instant) {
        if let Ok(mut current) = self.availability.lock()
            && let Availability::Cached { .. } = *current
        {
            *current = Availability::Cached { verified_until, scheduled: false };
        }
    }

    pub(super) fn begin_restore(&self) -> bool {
        let Ok(mut current) = self.availability.lock() else { return false };
        if let Availability::Cached { .. } = *current {
            *current = Availability::first_restore();
        }
        matches!(*current, Availability::Recovering { .. })
    }

    fn set_ready(&self, deadline: tokio::time::Instant) {
        self.set_availability(Availability::Ready { deadline });
    }

    fn read_margin(&self) -> Duration {
        match self.read_margin_ms.load(Ordering::Relaxed) {
            0 => READ_MARGIN,
            millis => Duration::from_millis(millis),
        }
    }

    pub(super) fn set_read_margin_for_test(&self, margin: Duration) {
        self.read_margin_ms.store(u64::try_from(margin.as_millis()).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    fn ready_with_margin(&self, margin: Duration) -> bool {
        if self.uncertain.load(Ordering::Acquire) {
            return false;
        }
        match self.availability() {
            Availability::Ready { deadline } => {
                tokio::time::Instant::now().checked_add(margin).is_some_and(|limit| limit < deadline)
            }
            Availability::Cached { .. } => true,
            _ => false,
        }
    }

    pub(super) fn fresh(&self) -> bool {
        if let Availability::Cached { verified_until, .. } = self.availability() {
            return !self.uncertain.load(Ordering::Acquire) && tokio::time::Instant::now() < verified_until;
        }
        self.ready_with_margin(self.read_margin())
    }

    pub(super) fn schedule_refresh(&self, now: tokio::time::Instant) -> Option<tokio::time::Instant> {
        let mut current = self.availability.lock().ok()?;
        let Availability::Cached { verified_until, scheduled } = &mut *current else { return None };
        if *scheduled
            || now >= *verified_until
            || *verified_until - now > Duration::from_millis(350)
            || self.uncertain.load(Ordering::Acquire)
            || self.active.load(Ordering::Acquire)
        {
            return None;
        }
        *scheduled = true;
        Some(*verified_until)
    }

    pub(super) fn schedule_early_check(&self) -> bool {
        let Ok(mut current) = self.availability.lock() else { return false };
        let Availability::Cached { verified_until, scheduled } = &mut *current else { return false };
        if *scheduled || tokio::time::Instant::now() < *verified_until || self.uncertain.load(Ordering::Acquire) {
            return false;
        }
        *scheduled = true;
        true
    }

    pub(super) fn ready(&self) -> bool {
        self.ready_with_margin(Duration::ZERO)
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.uncertain.load(Ordering::Acquire) || matches!(self.availability(), Availability::Stopped)
    }

    pub(super) fn record_skipped(&self) {
        LEASE_READS_SKIPPED.fetch_add(1, Ordering::Relaxed);
    }

    fn record_verified(&self) {
        LEASE_READS_VERIFIED.fetch_add(1, Ordering::Relaxed);
    }
}

struct InstallationPublication(Arc<ExternalState>);

impl Drop for InstallationPublication {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.0.publishing.lock() {
            *slot = None;
        }
    }
}

struct LeaseGuard {
    external: Arc<ExternalState>,
    armed: bool,
}

impl LeaseGuard {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if self.armed {
            self.external.set_availability(Availability::Stopped);
        }
    }
}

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
        Self::create_with_state(repository, seed, destination, None, Arc::new(ExternalState::default())).await
    }

    pub(super) async fn create_with_state(
        repository: Repository,
        seed: &Path,
        destination: &Path,
        app_cut: Option<PreparedAppCut>,
        external: Arc<ExternalState>,
    ) -> Result<Self> {
        let lease = repository.create_inner(seed, app_cut).await?;
        Self::open(repository, lease, destination, external).await
    }

    pub async fn recover(repository: Repository, destination: &Path, claim: HeadClaim) -> Result<Self> {
        Self::recover_with_state(repository, destination, Arc::new(ExternalState::default()), claim).await
    }

    pub(super) async fn recover_with_state(
        repository: Repository,
        destination: &Path,
        external: Arc<ExternalState>,
        claim: HeadClaim,
    ) -> Result<Self> {
        let recovery = repository.begin_recovery(destination, claim).await?;
        Self::open_recovered(recovery, external).await
    }

    async fn open(repository: Repository, mut lease: Lease, path: &Path, external: Arc<ExternalState>) -> Result<Self> {
        repository.recover(&mut lease, path).await?;
        Self::from_recovered(repository, lease, path, external).await
    }

    pub(super) async fn open_recovered(recovery: Recovery, external: Arc<ExternalState>) -> Result<Self> {
        let (repository, lease, path) = recovery.into_parts()?;
        Self::from_recovered(repository, lease, &path, external).await
    }

    async fn from_recovered(
        repository: Repository,
        mut lease: Lease,
        path: &Path,
        external: Arc<ExternalState>,
    ) -> Result<Self> {
        ensure!(lease.recovered(), "Durable database recovery is incomplete.");
        ensure!(
            !lease.is_read_only() || (repository.read_window().is_some() && !repository.installation_store()),
            "Read-only recovery can open a lazy writer only for app storage."
        );
        let started = tokio::time::Instant::now();
        repository.verify_lease(&mut lease).await?;
        if let Some(window) = repository.read_window() {
            external.set_cached(started + window);
        } else {
            let deadline = lease.deadline().context("Recovered lease has no deadline.")?;
            external.set_ready(deadline);
        }
        let connection = if lease.is_read_only() { None } else { Some(open_writer_connection(path)?) };
        Ok(Self { repository, lease, connection, path: path.to_owned(), wal: None, usable: true, external })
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

    pub(super) fn confirmed_read_revision(&self) -> Result<super::ReadRevision> {
        self.require_ready()?;
        Ok(self.lease.read_revision())
    }

    pub(super) fn store_label(&self) -> &str {
        self.repository.store_label()
    }

    pub(super) fn keeps_lease_warm(&self) -> bool {
        self.repository.read_window().is_none()
    }

    pub(super) async fn close(&mut self, cache: bool) -> Result<Option<super::ClosedImage>> {
        self.external.set_availability(Availability::Stopped);
        let installation = cache && self.repository.installation_store();
        if (self.keeps_lease_warm() && !installation) || !self.usable || self.lease.is_fenced() {
            return Ok(None);
        }
        ensure!(
            !self.external.active.load(Ordering::Acquire) && !self.external.uncertain.load(Ordering::Acquire),
            "Cannot release the durable database lease with an unresolved external commit."
        );
        // The last SQLite connection checkpoints only after every commit
        // has been acknowledged. A remaining WAL disqualifies this image.
        let mut candidate = cache.then(|| self.repository.closed_image(&self.lease, &self.path)).flatten();
        if let Some(connection) = self.connection.take() {
            if candidate.is_some()
                && connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false).is_err()
            {
                candidate = None;
            }
            connection.close().map_err(|(_, failure)| failure)?;
        }
        if !self.lease.is_read_only() {
            self.repository.release_lease(&mut self.lease, candidate.as_mut()).await?;
        }
        Ok(candidate)
    }

    fn sync_deadline(&self) {
        if !self.keeps_lease_warm() {
            return;
        }
        if let Some(deadline) = self.lease.deadline() {
            self.external.set_ready(deadline);
        } else {
            self.external.set_availability(Availability::Suspended);
        }
    }

    fn can_reclaim(&self) -> bool {
        self.usable
            && self.lease.is_reclaimable()
            && !self.external.active.load(Ordering::Acquire)
            && !self.external.uncertain.load(Ordering::Acquire)
    }

    fn suspend(&mut self) {
        self.lease.expire();
        self.external.set_availability(Availability::Suspended);
    }

    pub(super) fn stop(&mut self) {
        self.usable = false;
        if !self.lease.is_fenced() {
            self.lease.fault();
        }
        self.external.set_availability(Availability::Stopped);
    }

    pub(super) async fn step_maintenance(&mut self, failures: u32, interval: Duration) -> MaintenanceStep {
        let retry_delay = (interval / 4).clamp(Duration::from_millis(100), Duration::from_secs(1));
        let reclaim_base = (interval / 2).clamp(Duration::from_millis(200), Duration::from_secs(1));
        let reclaim_delay = reclaim_base.saturating_mul(1u32 << failures.min(3)).min(Duration::from_secs(5));

        if !self.lease.is_live() {
            if !self.can_reclaim() {
                self.stop();
                return MaintenanceStep::Stop {
                    failure: anyhow::anyhow!("Durable database writer cannot reclaim its lease."),
                };
            }
            self.suspend();
            return match self.repository.reclaim_if_unchanged(&mut self.lease).await {
                Ok(epoch) => {
                    self.sync_deadline();
                    MaintenanceStep::Healthy { recovered_epoch: Some(epoch) }
                }
                Err(failure) if self.can_reclaim() => MaintenanceStep::Reclaim { after: reclaim_delay, failure },
                Err(failure) => {
                    self.stop();
                    MaintenanceStep::Stop { failure }
                }
            };
        }

        match self.maintain().await {
            Ok(()) => MaintenanceStep::Healthy { recovered_epoch: None },
            Err(failure) if self.usable && self.lease.is_live() && !self.external.uncertain.load(Ordering::Acquire) => {
                let remaining = self.lease.remaining();
                let after = retry_delay.min(remaining).max(Duration::from_millis(50));
                MaintenanceStep::Retry { after, remaining, failure }
            }
            Err(failure) if self.can_reclaim() => {
                self.suspend();
                MaintenanceStep::Reclaim { after: reclaim_delay, failure }
            }
            Err(failure) => {
                self.stop();
                MaintenanceStep::Stop { failure }
            }
        }
    }

    pub async fn renew(&mut self) -> Result<()> {
        self.require_ready()?;
        let _publication = self.share_installation_head();
        let result = self.repository.renew(&mut self.lease).await;
        self.after_lease_check(result)?;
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
        self.repository.prepare_app_cut(staging, metadata, published_revision, permissions_sha256).await
    }

    pub async fn publish_app_cut(&mut self, cut: PreparedAppCut) -> Result<AppCutRef> {
        self.prepare_publication().await?;
        let result = self.repository.publish_app_cut(&mut self.lease, cut).await;
        self.after_lease(result)
    }

    pub fn read<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.require_ready()?;
        ensure!(self.keeps_lease_warm() || self.external.fresh(), "Durable database image needs revalidation.");
        self.read_local(work)
    }

    fn read_local<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        ensure!(
            !self.external.active.load(Ordering::Acquire),
            "Cannot read while an external SQLite transaction is guarded."
        );
        let read = Connection::open_with_flags(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        read.execute_batch("PRAGMA query_only=ON;")?;
        work(&read)
    }

    pub async fn read_confirmed<T>(&mut self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.verify_read_head().await?;
        let value = self.read_local(work)?;
        self.verify_read_head().await?;
        Ok(value)
    }

    pub(super) async fn verify_read_head(&mut self) -> Result<()> {
        self.require_ready()?;
        if self.external.fresh() {
            self.external.record_skipped();
            return Ok(());
        }
        self.check_remote_head().await
    }

    pub(super) async fn refresh_cached_head(&mut self, deadline: tokio::time::Instant) {
        if matches!(self.external.availability(), Availability::Cached { verified_until, .. } if verified_until == deadline)
            && !self.external.active.load(Ordering::Acquire)
            && self.require_ready().is_ok()
        {
            // A transient failure leaves the old deadline intact. A different
            // confirmed image fences this writer through after_lease_check.
            if tokio::time::Instant::now() < deadline {
                let _ = tokio::time::timeout_at(deadline, self.check_remote_head()).await;
            }
        }
    }

    pub(super) async fn check_head_early(&mut self) {
        if matches!(self.external.availability(), Availability::Cached { .. })
            && !self.external.fresh()
            && self.require_ready().is_ok()
        {
            let _ = tokio::time::timeout(self.repository.head_call_timeout() / 4, self.check_remote_head()).await;
        }
    }

    async fn check_remote_head(&mut self) -> Result<()> {
        self.external.record_verified();
        if let Some(window) = self.repository.read_window() {
            let started = tokio::time::Instant::now();
            let result = self.repository.revalidate_image(&mut self.lease).await;
            self.after_lease_check(result)?;
            self.external.extend_cached(started + window);
            return self.require_ready();
        }
        let result = self.repository.verify_lease(&mut self.lease).await;
        self.after_lease_check(result)?;
        Ok(())
    }

    #[doc(hidden)]
    pub fn set_read_margin_for_test(&self, margin: Duration) {
        self.external.set_read_margin_for_test(margin);
    }

    fn share_installation_head(&self) -> Option<InstallationPublication> {
        let check = self.repository.installation_check(&self.lease)?;
        *self.external.publishing.lock().ok()? = Some(Arc::new(tokio::sync::Mutex::new(check)));
        Some(InstallationPublication(self.external.clone()))
    }

    fn begin_unusable(&mut self) -> LeaseGuard {
        self.usable = false;
        LeaseGuard { external: Arc::clone(&self.external), armed: true }
    }

    fn after_lease<T>(&mut self, result: Result<T>) -> Result<T> {
        if result.is_err() {
            self.stop();
        }
        let value = result?;
        self.sync_deadline();
        Ok(value)
    }

    fn after_lease_check<T>(&mut self, result: Result<T>) -> Result<T> {
        if result.is_err() {
            if self.lease.is_fenced() {
                self.stop();
            } else if self.keeps_lease_warm() && !self.lease.is_live() {
                self.suspend();
            }
        }
        let value = result?;
        self.sync_deadline();
        Ok(value)
    }

    pub async fn write<T>(&mut self, work: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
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
        if self.snapshot_due() {
            self.snapshot_locked(None).await?;
        }

        let guard = self.begin_unusable();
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
                ensure!(COMMITTED_FRAMES.get() == 0, "A rejected transaction wrote to the WAL.");
                self.usable = true;
                guard.disarm();
                return Err(failure);
            }
        };
        transaction.commit()?;
        let frames = COMMITTED_FRAMES.replace(0);
        let ordinary = app_cut.is_none();
        let result = self.capture_and_publish(frames, app_cut).await;
        self.finish_publication(guard, ordinary, result)?;
        Ok(value)
    }

    pub async fn confirm_external_commit(&mut self, frames: u32, app_cut: Option<PreparedAppCut>) -> Result<u64> {
        let ordinary = app_cut.is_none();
        let guard = self.guard_committed(ordinary).await?;
        let result = self.capture_and_publish(frames, app_cut).await;
        self.finish_publication(guard, ordinary, result)
    }

    pub(super) async fn confirm_external_commits(&mut self, frames: &[u32]) -> Result<u64> {
        if frames.is_empty() {
            self.require_external_commit(true).await?;
            return Ok(self.sequence());
        }
        let guard = self.guard_committed(true).await?;
        let result = self.publish_external_commits(frames).await;
        self.finish_publication(guard, true, result)
    }

    async fn guard_committed(&mut self, ordinary: bool) -> Result<LeaseGuard> {
        let admitted = self.require_external_commit(ordinary).await;
        let guard = self.begin_unusable();
        if let Err(failure) = admitted {
            let active = self.external.active.load(Ordering::Acquire);
            return self.finish_publication(guard, ordinary && active, Err(failure));
        }
        Ok(guard)
    }

    fn finish_publication<T>(&mut self, guard: LeaseGuard, ordinary: bool, result: Result<T>) -> Result<T> {
        if result.is_ok() {
            self.usable = true;
            guard.disarm();
        } else if ordinary && !self.keeps_lease_warm() && self.lease.can_restore() {
            self.external.set_availability(Availability::first_restore());
            guard.disarm();
        }
        result
    }

    pub(super) async fn owns_head(&self) -> Result<bool> {
        self.repository.is_owner(&self.lease).await
    }

    pub(super) fn restore_deadline(&self) -> Option<tokio::time::Instant> {
        match self.external.availability() {
            Availability::Recovering { retry_at, .. } => Some(retry_at),
            _ => None,
        }
    }

    pub(super) async fn restore_confirmed(&mut self) -> Result<()> {
        let Availability::Recovering { retry_at, failures } = self.external.availability() else {
            return self.require_ready();
        };
        ensure!(failures == 0 || tokio::time::Instant::now() >= retry_at, "Waiting to retry database recovery.");
        // Never wait on a connection that needs this worker to finish its transaction.
        let result = match self.external.access.clone().try_write_owned() {
            Ok(_access) if self.external.uncertain.load(Ordering::Acquire) => {
                self.stop();
                anyhow::bail!("Cannot restore an abandoned SQLite transaction.");
            }
            Ok(_access) if !self.external.active.load(Ordering::Acquire) => self.restore_locked().await,
            _ => Err(anyhow::anyhow!("SQLite transaction still active.")),
        };
        if result.is_err() {
            if !self.lease.can_restore() {
                self.stop();
            } else {
                let delay = Duration::from_secs(1 << failures.min(4));
                self.external.set_availability(Availability::Recovering {
                    retry_at: tokio::time::Instant::now() + delay,
                    failures: failures.saturating_add(1),
                });
            }
        }
        result
    }

    async fn restore_locked(&mut self) -> Result<()> {
        self.repository.resolve_publication(&mut self.lease).await?;
        let image = TemporaryFile(self.path.with_extension(format!("restore-{}", uuid::Uuid::new_v4())));
        self.repository.recover(&mut self.lease, &image.0).await?;
        // Copy through SQLite so idle readers keep the same inode and see the
        // restored pages on their next transaction. No reader holds a snapshot.
        let source = Connection::open_with_flags(&image.0, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let target = self.connection.as_mut().context("Durable SQLite connection is closed.")?;
        {
            use rusqlite::backup::{Backup, StepResult};
            let backup = Backup::new(&source, target)?;
            ensure!(matches!(backup.step(-1)?, StepResult::Done), "SQLite restore was busy.");
        }
        let busy: u32 = target.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        ensure!(busy == 0, "SQLite refused to reset the restored WAL.");
        COMMITTED_FRAMES.set(0);
        self.wal = None;
        let started = tokio::time::Instant::now();
        self.repository.verify_lease(&mut self.lease).await?;
        self.usable = true;
        let window = self.repository.read_window().context("Missing recovery window.")?;
        self.external.set_cached(started + window);
        Ok(())
    }

    async fn require_external_commit(&mut self, ordinary: bool) -> Result<()> {
        self.require_ready()?;
        ensure!(self.external.active.load(Ordering::Acquire), "External SQLite commit has no active database guard.");
        if ordinary && self.repository.commit_can_claim(&self.lease) {
            return Ok(());
        }
        if !self.keeps_lease_warm() && !self.lease.is_live() {
            self.maintain_lease().await?;
        }
        self.repository.require_writer(&self.lease)
    }

    fn require_publisher(&self) -> Result<()> {
        if self.repository.commit_can_claim(&self.lease) {
            return Ok(());
        }
        self.repository.require_writer(&self.lease)
    }

    async fn publish_external_commits(&mut self, frames: &[u32]) -> Result<u64> {
        let (mut input, mut cursor) = self.open_wal()?;
        for boundaries in cursor.plan_segments(frames)? {
            let segment = cursor.capture_commits(&mut input, boundaries)?;
            if !self.repository.commit_can_claim(&self.lease) {
                self.renew_if_due().await?;
            }
            let _publication = self.share_installation_head();
            self.repository.append(&mut self.lease, &segment).await?;
            self.wal = Some(cursor.clone());
            self.sync_deadline();
        }
        self.require_publisher()?;
        Ok(self.sequence())
    }

    fn open_wal(&self) -> Result<(File, WalCursor)> {
        let wal_path = crate::sqlite_files::with_suffix(&self.path, "-wal");
        let mut input = File::open(wal_path).context("Could not open the committed SQLite WAL.")?;
        let cursor = match &self.wal {
            Some(cursor) => cursor.clone(),
            None => WalCursor::open(&mut input)?,
        };
        Ok((input, cursor))
    }

    async fn capture_and_publish(&mut self, frames: u32, app_cut: Option<PreparedAppCut>) -> Result<u64> {
        let segment = if frames == 0 {
            None
        } else {
            let (mut input, mut cursor) = self.open_wal()?;
            let segment = cursor.capture(&mut input, frames)?;
            self.wal = Some(cursor);
            segment
        };
        let _publication = self.share_installation_head();
        let sequence = match (segment, app_cut) {
            (Some(segment), Some(cut)) => self.repository.append_with_app_cut(&mut self.lease, &segment, cut).await?,
            (Some(segment), None) => self.repository.append(&mut self.lease, &segment).await?,
            (None, Some(cut)) => {
                self.repository.publish_app_cut(&mut self.lease, cut).await?;
                self.lease.sequence()
            }
            (None, None) => self.lease.sequence(),
        };
        self.require_publisher()?;
        self.sync_deadline();
        Ok(sequence)
    }

    pub(super) async fn rotate_if_due(&mut self) -> Result<()> {
        if self.usable
            && self.snapshot_due()
            && let Ok(_access) = self.external.access.clone().try_write_owned()
        {
            self.snapshot_locked(None).await?;
        }
        Ok(())
    }

    pub async fn maintain(&mut self) -> Result<()> {
        self.maintain_lease().await?;
        if !self.external.active.load(Ordering::Acquire)
            && self.snapshot_due()
            && let Ok(_access) = self.external.access.clone().try_write_owned()
        {
            self.snapshot_locked(None).await?;
        }
        Ok(())
    }

    async fn renew_if_due(&mut self) -> Result<()> {
        if self.repository.renewal_due(&self.lease) {
            let _publication = self.share_installation_head();
            self.repository.renew(&mut self.lease).await?;
        }
        Ok(())
    }

    async fn maintain_lease(&mut self) -> Result<()> {
        self.require_ready()?;
        if self.lease.is_read_only() {
            let result = self.repository.claim_recovered_image(&mut self.lease).await;
            self.after_lease_check(result)?;
        } else if !self.keeps_lease_warm() && !self.lease.is_live() {
            let _publication = self.share_installation_head();
            let result = self.repository.reclaim_if_unchanged(&mut self.lease).await;
            self.after_lease_check(result)?;
        } else {
            let result = self.renew_if_due().await;
            self.after_lease_check(result)?;
        }
        if self.connection.is_none() {
            self.connection = Some(open_writer_connection(&self.path)?);
        }
        Ok(())
    }

    async fn prepare_publication(&mut self) -> Result<()> {
        if self.keeps_lease_warm() { self.require_ready() } else { self.maintain_lease().await }
    }

    fn snapshot_due(&self) -> bool {
        self.lease.bytes_since_snapshot() >= SNAPSHOT_BYTES || self.lease.segments_since_snapshot() >= SNAPSHOT_SEGMENTS
    }

    pub async fn snapshot(&mut self) -> Result<()> {
        self.snapshot_with_app_cut(None).await
    }

    pub async fn snapshot_with_app_cut(&mut self, app_cut: Option<PreparedAppCut>) -> Result<()> {
        let _access = self.external.access.clone().try_write_owned()?;
        self.snapshot_locked(app_cut).await
    }

    async fn snapshot_locked(&mut self, app_cut: Option<PreparedAppCut>) -> Result<()> {
        self.prepare_publication().await?;
        ensure!(
            !self.external.active.load(Ordering::Acquire),
            "Cannot snapshot during an external SQLite transaction."
        );
        let path = self.path.with_extension(format!("snapshot-{}", uuid::Uuid::new_v4()));
        let image = TemporaryFile(path);
        SqliteSnapshot::pin(&self.path)?.materialize(&image.0, || Ok(()))?;
        let ordinary = app_cut.is_none();
        let _publication = self.share_installation_head();
        let result = self.repository.checkpoint_with_app_cut(&mut self.lease, &image.0, app_cut).await;
        if result.is_err() && !self.lease.is_reclaimable() && self.lease.can_restore() {
            let guard = self.begin_unusable();
            self.finish_publication(guard, ordinary, result)?;
        } else if self.lease.is_reclaimable() {
            self.after_lease_check(result)?;
        } else {
            self.after_lease(result)?;
        }

        let guard = self.begin_unusable();
        let busy: u32 = self.connection.as_ref().context("Durable SQLite connection is closed.")?.query_row(
            "PRAGMA wal_checkpoint(TRUNCATE)",
            [],
            |row| row.get(0),
        )?;
        ensure!(busy == 0, "SQLite refused to reset the published WAL.");
        self.wal = None;
        self.usable = true;
        guard.disarm();
        Ok(())
    }

    pub async fn replace_with_app_cut(&mut self, image: &Path, app_cut: PreparedAppCut) -> Result<()> {
        self.replace_image_inner(image, Some(app_cut)).await
    }

    pub async fn replace_image(&mut self, image: &Path) -> Result<()> {
        ensure!(self.lease.app_cut_ref().is_none(), "An app database replacement requires its matching app cut.");
        self.replace_image_inner(image, None).await
    }

    async fn replace_image_inner(&mut self, image: &Path, app_cut: Option<PreparedAppCut>) -> Result<()> {
        self.require_ready()?;
        let _access = self.external.access.clone().try_write_owned()?;
        ensure!(!self.external.active.load(Ordering::Acquire), "Cannot replace SQLite during an external transaction.");
        let replacement = self.path.with_extension(format!("replace-{}", uuid::Uuid::new_v4()));
        let staged = TemporaryFile(replacement);
        std::fs::copy(image, &staged.0)?;
        File::open(&staged.0)?.sync_all()?;
        validate_closed_image(&staged.0)?;

        self.prepare_publication().await?;
        let guard = self.begin_unusable();
        self.repository.checkpoint_with_app_cut(&mut self.lease, &staged.0, app_cut).await?;
        self.connection.take();
        for sidecar in crate::sqlite_files::sidecars(&self.path) {
            crate::sqlite_files::remove_if_present(&sidecar)?;
        }
        std::fs::rename(&staged.0, &self.path)?;
        if let Some(parent) = self.path.parent() {
            File::open(parent)?.sync_all()?;
        }
        let connection = open_writer_connection(&self.path)?;
        self.connection = Some(connection);
        self.wal = None;
        self.sync_deadline();
        self.usable = true;
        guard.disarm();
        Ok(())
    }

    pub async fn begin_external_commit(&mut self) -> Result<()> {
        self.verify_read_head().await?;
        if !self.keeps_lease_warm() {
            if self.connection.is_none() || !self.repository.commit_can_claim(&self.lease) {
                self.maintain_lease().await?;
            }
            if !self.repository.installation_store() && self.snapshot_due() {
                self.snapshot_locked(None).await?;
            }
        }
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
            if self.restore_deadline().is_none() {
                self.external.set_availability(Availability::Suspended);
            }
            anyhow::bail!("Durable database lease is expired or unavailable.");
        }
        ensure!(
            !self.external.uncertain.load(Ordering::Acquire),
            "An external SQLite transaction ended without a confirmed outcome."
        );
        if self.keeps_lease_warm() {
            self.repository.require_writer(&self.lease)?;
        }
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.stop();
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
    for sidecar in crate::sqlite_files::sidecars(path) {
        ensure!(!sidecar.try_exists()?, "Replacement SQLite image must be closed.");
    }
    ensure!(crate::sqlite_files::check_image(path)?, "Replacement SQLite image failed its integrity check.");
    Ok(())
}

#[cfg(test)]
mod refresh_tests {
    use super::*;
    use tokio::time::Instant;

    #[test]
    fn a_head_check_cannot_end_a_pending_restore() {
        let state = ExternalState::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        state.set_cached(deadline);
        assert!(state.begin_restore());
        state.extend_cached(deadline);
        assert!(!state.ready() && matches!(state.availability(), Availability::Recovering { .. }));
        state.set_cached(deadline);
        state.extend_cached(deadline + Duration::from_secs(5));
        assert!(state.ready() && !state.is_stopped());
        state.uncertain.store(true, Ordering::Release);
        assert!(state.is_stopped());
    }

    #[test]
    fn only_a_hot_cached_image_can_refresh_once_before_expiry() {
        let state = ExternalState::default();
        let now = Instant::now();
        let deadline = now + Duration::from_secs(5);
        let near = deadline - Duration::from_millis(325);
        state.set_ready(deadline);
        assert_eq!(state.schedule_refresh(near), None);
        state.set_cached(deadline);
        assert_eq!(state.schedule_refresh(now), None);
        state.uncertain.store(true, Ordering::Release);
        assert_eq!(state.schedule_refresh(near), None);
        state.uncertain.store(false, Ordering::Release);
        assert_eq!(state.schedule_refresh(near), Some(deadline));
        assert_eq!(state.schedule_refresh(near), None);
        assert!(
            matches!(state.availability(), Availability::Cached { verified_until, .. } if verified_until == deadline)
        );
        state.set_cached(deadline);
        assert_eq!(state.schedule_refresh(deadline), None);
    }
}
