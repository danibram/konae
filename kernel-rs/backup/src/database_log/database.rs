use super::{
    AppCutRef, HeadClaim, PreparedAppCut, Recovery, Repository, Writer,
    repository::LeaseHeld,
    writer::{ExternalState, MaintenanceStep},
};
use anyhow::{Context, Result};
use rusqlite::{Connection, Transaction};
use serde_json::Value;
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, mpsc, oneshot};

type Work =
    Box<dyn for<'a> FnOnce(&'a mut Writer) -> Pin<Box<dyn Future<Output = ()> + 'a>> + Send>;
type ReadCheck = oneshot::Sender<std::result::Result<(), Arc<str>>>;

enum Job {
    Run(Work),
    VerifyResponse(ReadCheck),
    RefreshCachedHead(tokio::time::Instant),
    CheckHeadEarly,
    Shutdown(bool, oneshot::Sender<Result<Option<super::ClosedImage>>>),
}

const WAITING_OPERATIONS: usize = 32;

enum Startup {
    Create {
        repository: Repository,
        seed: PathBuf,
        destination: PathBuf,
        app_cut: Option<PreparedAppCut>,
    },
    Recover {
        repository: Repository,
        destination: PathBuf,
    },
    Recovered(Recovery),
}

#[derive(Clone)]
pub struct Database {
    requests: mpsc::Sender<Job>,
    external: Arc<ExternalState>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadRevision {
    pub sequence: u64,
    pub snapshot_sha256: String,
    pub tail_sha256: Option<String>,
}

pub struct ExternalCommitGuard {
    requests: mpsc::WeakSender<Job>,
    external: Arc<ExternalState>,
    _gate: OwnedRwLockWriteGuard<()>,
    resolved: bool,
}

impl ExternalCommitGuard {
    pub async fn confirm_commits(&self, cumulative_wal_frames: Vec<u32>) -> Result<u64> {
        let requests = self.requests.upgrade().context("Durable database is unavailable.")?;
        Database {
            requests,
            external: self.external.clone(),
        }
        .confirm_external_commits(cumulative_wal_frames)
        .await
    }

    pub fn finish(mut self) {
        self.external.active.store(false, std::sync::atomic::Ordering::SeqCst);
        self.resolved = true;
    }
}

impl Drop for ExternalCommitGuard {
    fn drop(&mut self) {
        let external = &self.external;
        if !self.resolved && external.active.load(std::sync::atomic::Ordering::SeqCst) {
            external.uncertain.store(true, std::sync::atomic::Ordering::SeqCst);
            external.active.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl Database {
    /// Stops the dedicated worker and confirms release of an owned app writer lease.
    pub async fn close(self) -> Result<()> {
        self.shutdown(false).await.map(drop)
    }

    /// Issue a cache candidate only after a healthy app writer has stopped.
    pub async fn close_for_cache(self) -> Result<Option<super::ClosedImage>> {
        self.shutdown(true).await
    }

    async fn shutdown(self, cache: bool) -> Result<Option<super::ClosedImage>> {
        if self.requests.is_closed() {
            return Ok(None);
        }
        let (reply, waiting) = oneshot::channel();
        if self.requests.send(Job::Shutdown(cache, reply)).await.is_err() {
            return Ok(None);
        }
        waiting.await.context("Durable database stopped before confirming close.")?
    }

    pub async fn create(
        repository: Repository,
        seed: PathBuf,
        destination: PathBuf,
    ) -> Result<Self> {
        Self::start(Startup::Create {
            repository,
            seed,
            destination,
            app_cut: None,
        })
        .await
    }

    pub async fn create_with_app_cut(
        repository: Repository,
        seed: PathBuf,
        destination: PathBuf,
        app_cut: PreparedAppCut,
    ) -> Result<Self> {
        Self::start(Startup::Create {
            repository,
            seed,
            destination,
            app_cut: Some(app_cut),
        })
        .await
    }

    pub async fn recover(repository: Repository, destination: PathBuf) -> Result<Self> {
        Self::start(Startup::Recover {
            repository,
            destination,
        })
        .await
    }

    pub async fn open_recovered(recovery: Recovery) -> Result<Self> {
        Self::start(Startup::Recovered(recovery)).await
    }

    async fn start(startup: Startup) -> Result<Self> {
        let interval = match &startup {
            Startup::Create { repository, .. } | Startup::Recover { repository, .. } => {
                repository.heartbeat_interval()
            }
            Startup::Recovered(recovery) => recovery.heartbeat_interval(),
        };
        let external = Arc::new(ExternalState::default());
        let (requests, receiver) = mpsc::channel(WAITING_OPERATIONS);
        let (ready, waiting) = oneshot::channel();
        durable_pool()?.spawn({
            let external = external.clone();
            move || async move {
                let opened = match startup {
                    Startup::Create { repository, seed, destination, app_cut } => {
                        Writer::create_with_state(repository, &seed, &destination, app_cut, external).await
                    }
                    Startup::Recover { repository, destination } => {
                        recover_after_takeover(repository, &destination, interval, external).await
                    }
                    Startup::Recovered(recovery) => {
                        Writer::open_recovered(recovery, external).await
                    }
                };
                match opened {
                    Ok(writer) => {
                        if ready.send(Ok(())).is_ok() {
                            serve(writer, receiver, interval).await;
                        }
                    }
                    Err(failure) => {
                        let _ = ready.send(Err(failure));
                    }
                }
            }
        })?;
        waiting.await.context("Durable database stopped during recovery.")??;
        Ok(Self { requests, external })
    }

    pub fn is_ready_for_read(&self) -> bool {
        !self.requests.is_closed() && self.external.ready()
    }

    pub fn can_read_precommit_snapshot(&self) -> bool {
        !self.requests.is_closed() && self.external.active.load(Ordering::Acquire) && self.external.fresh()
    }

    pub fn needs_restore(&self) -> bool {
        matches!(self.external.availability(), super::writer::Availability::Recovering { .. })
    }

    /// Refuses access until the local image matches the confirmed history again.
    pub fn begin_restore(&self) -> bool {
        self.external.begin_restore()
    }

    /// False once another writer has claimed this database. A lost reply can hide this
    /// writer's own claim, so a head that names the same volume also counts.
    pub async fn owns_head(&self) -> Result<bool> {
        self.run(async |writer| writer.owns_head().await).await
    }

    pub async fn restore_confirmed(&self) -> Result<()> {
        if self.needs_restore() {
            self.run(async |writer| writer.restore_confirmed().await).await?;
        }
        anyhow::ensure!(self.is_ready_for_read(), "Database cannot resume serving.");
        Ok(())
    }

    pub fn is_stopped(&self) -> bool {
        self.requests.is_closed() || self.external.is_stopped()
    }

    #[doc(hidden)]
    pub fn set_read_margin_for_test(&self, margin: std::time::Duration) {
        self.external.set_read_margin_for_test(margin);
    }

    pub async fn sequence(&self) -> Result<u64> {
        self.run(async |writer| writer.confirmed_sequence()).await
    }

    pub async fn read_revision(&self) -> Result<ReadRevision> {
        self.run(async |writer| writer.confirmed_read_revision()).await
    }

    pub async fn verify_reader(&self) -> Result<()> {
        if self.external.fresh() {
            self.external.record_skipped();
            return Ok(());
        }
        self.run(async |writer| writer.verify_read_head().await).await
    }

    pub async fn verify_read_response(&self) -> Result<()> {
        if self.external.fresh() {
            if let Some(deadline) = self.external.schedule_refresh(tokio::time::Instant::now()) {
                let _ = self.requests.try_send(Job::RefreshCachedHead(deadline));
            }
            self.external.record_skipped();
            return Ok(());
        }
        let (reply, waiting) = oneshot::channel();
        self.send(Job::VerifyResponse(reply)).await?;
        waiting
            .await
            .context("Durable database stopped before verifying the response.")?
            .map_err(|failure| anyhow::anyhow!("{failure}"))
    }

    pub fn check_head_early(&self) {
        if self.external.schedule_early_check() {
            let _ = self.requests.try_send(Job::CheckHeadEarly);
        }
    }

    pub fn try_local_read(&self) -> Option<OwnedRwLockReadGuard<()>> {
        self.external.access.clone().try_read_owned().ok()
    }

    pub async fn begin_local_read(&self) -> OwnedRwLockReadGuard<()> {
        self.external.access.clone().read_owned().await
    }

    pub async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        if !self.is_ready_for_read() {
            anyhow::bail!("Durable database lease is expired or unavailable.");
        }
        let result = self.run(async move |writer| writer.read_confirmed(work).await).await?;
        if !self.is_ready_for_read() {
            anyhow::bail!("Durable database lease is expired or unavailable.");
        }
        Ok(result)
    }

    pub async fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.write_after_readers(None, work).await
    }

    pub async fn write_with_app_cut<T: Send + 'static>(
        &self,
        app_cut: PreparedAppCut,
        work: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.write_after_readers(Some(app_cut), work).await
    }

    async fn write_after_readers<T: Send + 'static>(
        &self,
        app_cut: Option<PreparedAppCut>,
        work: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let access = self.external.access.clone().write_owned().await;
        self.run(async move |writer| writer.write_admitted(access, app_cut, work).await).await
    }

    pub async fn prepare_app_cut(
        &self,
        staging: PathBuf,
        metadata: Value,
        published_revision: u64,
        permissions_sha256: String,
    ) -> Result<PreparedAppCut> {
        self.run(async move |writer| {
            writer
                .prepare_app_cut(&staging, metadata, published_revision, &permissions_sha256)
                .await
        })
        .await
    }

    pub async fn publish_app_cut(&self, app_cut: PreparedAppCut) -> Result<AppCutRef> {
        self.run(async move |writer| writer.publish_app_cut(app_cut).await).await
    }

    pub async fn app_cut_ref(&self) -> Result<Option<AppCutRef>> {
        self.run(async |writer| writer.confirmed_sequence().map(|_| writer.app_cut_ref()))
            .await
    }

    pub async fn replace_with_app_cut(
        &self,
        image: PathBuf,
        app_cut: PreparedAppCut,
    ) -> Result<()> {
        self.run(async move |writer| writer.replace_with_app_cut(&image, app_cut).await).await
    }

    pub async fn replace_image(&self, image: PathBuf) -> Result<()> {
        self.run(async move |writer| writer.replace_image(&image).await).await
    }

    pub async fn begin_external_commit(&self) -> Result<ExternalCommitGuard> {
        if !self.is_ready_for_read() {
            anyhow::bail!("Durable database lease is expired or unavailable.");
        }
        let gate = self.external.access.clone().write_owned().await;
        let requests = self.requests.downgrade();
        let external = self.external.clone();
        self.run(async move |writer| {
            let guard = ExternalCommitGuard {
                requests,
                external,
                _gate: gate,
                resolved: false,
            };
            writer.begin_external_commit().await?;
            Ok(guard)
        })
        .await
    }

    pub async fn confirm_external_commit(
        &self,
        frames: u32,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<u64> {
        self.run(async move |writer| writer.confirm_external_commit(frames, app_cut).await).await
    }

    pub async fn confirm_external_commits(&self, frames: Vec<u32>) -> Result<u64> {
        self.run(async move |writer| writer.confirm_external_commits(&frames).await).await
    }

    pub async fn maintain(&self) -> Result<()> {
        self.run(async |writer| writer.maintain().await).await
    }

    pub async fn snapshot(&self) -> Result<()> {
        self.run(async |writer| writer.snapshot().await).await
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl for<'a> AsyncFnOnce(&'a mut Writer) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, waiting) = oneshot::channel();
        let job = Job::Run(Box::new(move |writer| {
            Box::pin(async move {
                let _ = reply.send(work(writer).await);
            }) }));
        self.send(job).await?;
        waiting
            .await
            .context("Durable database stopped before returning a result.")?
    }

    async fn send(&self, job: Job) -> Result<()> {
        self.requests
            .send(job)
            .await
            .ok()
            .context("Durable database is unavailable.")
    }
}

async fn recover_after_takeover(
    repository: Repository,
    destination: &std::path::Path,
    interval: Duration,
    external: Arc<ExternalState>,
) -> Result<Writer> {
    let stop = tokio::time::Instant::now() + repository.lease_duration() + interval;
    loop {
        match Writer::recover_with_state(
            repository.clone(),
            destination,
            external.clone(),
            HeadClaim::WhenFree,
        )
        .await
        {
            Err(failure) if failure.is::<LeaseHeld>() && tokio::time::Instant::now() < stop => {
                tokio::time::sleep(interval).await;
            }
            result => return result,
        }
    }
}

const DURABLE_WORKERS: usize = 4;

type SpawnTask = Box<dyn FnOnce() + Send>;

struct DurablePool {
    workers: Vec<mpsc::UnboundedSender<SpawnTask>>,
    next: AtomicUsize,
}

impl DurablePool {
    fn start() -> Result<Self> {
        let mut workers = Vec::with_capacity(DURABLE_WORKERS);
        for index in 0..DURABLE_WORKERS {
            let (tx, mut rx) = mpsc::unbounded_channel::<SpawnTask>();
            std::thread::Builder::new()
                .name(format!("konae-durable-{index}"))
                .spawn(move || {
                    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    let local = tokio::task::LocalSet::new();
                    runtime.block_on(local.run_until(async move {
                        while let Some(task) = rx.recv().await {
                            task();
                        }
                    }));
                })?;
            workers.push(tx);
        }
        Ok(Self {
            workers,
            next: AtomicUsize::new(0),
        })
    }

    fn spawn<F, Make>(&self, make: Make) -> Result<()>
    where
        F: Future<Output = ()> + 'static,
        Make: FnOnce() -> F + Send + 'static,
    {
        let slot = self.next.fetch_add(1, Ordering::Relaxed) % self.workers.len();
        self.workers[slot]
            .send(Box::new(move || {
                tokio::task::spawn_local(make());
            }))
            .ok()
            .context("Durable SQLite worker pool stopped.")
    }
}

fn durable_pool() -> Result<&'static DurablePool> {
    static POOL: OnceLock<DurablePool> = OnceLock::new();
    if let Some(pool) = POOL.get() {
        return Ok(pool);
    }
    let pool = DurablePool::start()?;
    let _ = POOL.set(pool);
    Ok(POOL.get().expect("durable pool initialized"))
}

fn stagger_offset(label: &str, interval: Duration) -> Duration {
    let mut hash = 14695981039346656037u64;
    for byte in label.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(1099511628211);
    }
    let max_ms = u64::try_from(interval.as_millis()).unwrap_or(1).max(1);
    Duration::from_millis(hash % max_ms)
}

async fn serve(mut writer: Writer, mut requests: mpsc::Receiver<Job>, interval: Duration) {
    let keeps_lease_warm = writer.keeps_lease_warm();
    let catalog = !keeps_lease_warm && writer.store_label() == "installation";
    let start = tokio::time::Instant::now() + stagger_offset(writer.store_label(), interval);
    let mut heartbeat = tokio::time::interval_at(start, interval);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut retry_at: Option<tokio::time::Instant> = None;
    let mut failures: u32 = 0;
    let mut next_job = None;
    loop {
        let retry_sleep = async {
            match retry_at {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        let restore = writer.restore_deadline();
        tokio::select! {
            biased;
            _ = async {
                if let Some(deadline) = restore {
                    tokio::time::sleep_until(deadline).await;
                }
            }, if restore.is_some() => {
                if let Err(error) = writer.restore_confirmed().await {
                    eprintln!("Could not restore confirmed database {}: {error:#}", writer.store_label());
                }
            }
            _ = retry_sleep => {
                if !run_maintenance(&mut writer, &mut retry_at, &mut failures, interval).await {
                    break;
                }
            }
            _ = heartbeat.tick(), if keeps_lease_warm || catalog => {
                if catalog {
                    if let Err(error) = writer.rotate_if_due().await {
                        eprintln!("Could not rotate installation snapshot: {error:#}");
                    }
                    continue;
                }
                if retry_at.is_some() {
                    continue;
                }
                if !run_maintenance(&mut writer, &mut retry_at, &mut failures, interval).await {
                    break;
                }
            }
            job = async {
                match next_job.take() {
                    Some(job) => Some(job),
                    None => requests.recv().await,
                }
            } => match job {
                Some(Job::Run(work)) => work(&mut writer).await,
                Some(Job::RefreshCachedHead(deadline)) => {
                    tokio::select! {
                        biased;
                        job = requests.recv() => {
                            let Some(job) = job else { break };
                            next_job = Some(job);
                        }
                        _ = writer.refresh_cached_head(deadline) => {}
                    }
                }
                Some(Job::CheckHeadEarly) => writer.check_head_early().await,
                Some(Job::VerifyResponse(first)) => {
                    let batch = completed_responses(first, &mut requests, &mut next_job);
                    let result = writer.verify_read_head().await.map_err(|failure| Arc::from(format!("{failure:#}")));
                    for reply in batch {
                        let _ = reply.send(result.clone());
                    }
                }
                Some(Job::Shutdown(cache, reply)) => {
                    let result = writer.close(cache).await;
                    drop(writer);
                    // Restore can immediately close a second handle from the registry.
                    // It must see a stopped worker before the first caller wakes up.
                    requests.close();
                    let _ = reply.send(result);
                    return refuse_waiting(requests).await;
                }
                None => break,
            }
        }
    }
    refuse_waiting(requests).await;
}

async fn refuse_waiting(mut requests: mpsc::Receiver<Job>) {
    requests.close();
    while let Some(job) = requests.recv().await {
        drop(job);
    }
}

async fn run_maintenance(
    writer: &mut Writer,
    retry_at: &mut Option<tokio::time::Instant>,
    failures: &mut u32,
    interval: Duration,
) -> bool {
    match writer.step_maintenance(*failures, interval).await {
        MaintenanceStep::Healthy { recovered_epoch } => {
            if let Some(epoch) = recovered_epoch {
                eprintln!(
                    "Durable database {} reclaimed its unchanged S3 writer lease (epoch {epoch}).",
                    writer.store_label()
                );
            } else if *failures > 0 {
                eprintln!(
                    "Durable database {} recovered its S3 writer lease renewal.",
                    writer.store_label()
                );
            }
            *retry_at = None;
            *failures = 0;
            true
        }
        MaintenanceStep::Retry {
            after,
            remaining,
            failure,
        } => {
            *failures = failures.saturating_add(1);
            *retry_at = Some(tokio::time::Instant::now() + after);
            eprintln!(
                "Durable database {} lease maintenance failed transiently ({:.1}s remaining): {failure:#}",
                writer.store_label(),
                remaining.as_secs_f64()
            );
            true
        }
        MaintenanceStep::Reclaim { after, failure } => {
            *failures = failures.saturating_add(1);
            *retry_at = Some(tokio::time::Instant::now() + after);
            eprintln!(
                "Durable database {} lease suspended during S3 outage; retrying reclaim in {:.1}s: {failure:#}",
                writer.store_label(),
                after.as_secs_f64()
            );
            true
        }
        MaintenanceStep::Stop { failure } => {
            eprintln!(
                "Durable database {} permanently lost its S3 writer lease: {failure:#}",
                writer.store_label()
            );
            false
        }
    }
}

fn completed_responses(
    first: ReadCheck,
    requests: &mut mpsc::Receiver<Job>,
    next_job: &mut Option<Job>,
) -> Vec<ReadCheck> {
    let mut batch = vec![first];
    for _ in 0..WAITING_OPERATIONS {
        match requests.try_recv() {
            Ok(Job::VerifyResponse(reply)) => batch.push(reply),
            Ok(job) => {
                *next_job = Some(job);
                break;
            }
            Err(_) => break,
        }
    }
    batch
}


#[cfg(test)]
mod refresh_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_request_sent_while_the_worker_stops_is_refused() {
        let (requests, queue) = mpsc::channel(1);
        let admitted = requests.reserve().await.unwrap();
        let (reply, waiting) = oneshot::channel();
        let caller = async {
            tokio::task::yield_now().await;
            assert!(requests.is_closed());
            admitted.send(Job::VerifyResponse(reply));
            tokio::time::timeout(Duration::from_secs(1), waiting).await
        };
        let ((), answer) = tokio::join!(refuse_waiting(queue), caller);
        assert!(answer.expect("the caller waits for a stopped worker").is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_queue_skips_speculation_but_cannot_extend_a_read_window() {
        let (requests, mut queue) = mpsc::channel(1);
        let external = Arc::new(ExternalState::default());
        let database = Database { requests, external };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(75);
        database.external.set_cached(deadline);
        let (reply, _response) = oneshot::channel();
        database.requests.try_send(Job::VerifyResponse(reply)).unwrap();
        database.verify_read_response().await.unwrap();
        assert!(matches!(queue.try_recv(), Ok(Job::VerifyResponse(_))));
        database.verify_read_response().await.unwrap();
        assert!(queue.try_recv().is_err());
        tokio::time::advance(Duration::from_millis(76)).await;
        assert!(tokio::time::timeout(Duration::from_millis(10), database.verify_read_response()).await.is_err());
        assert!(matches!(queue.try_recv(), Ok(Job::VerifyResponse(_))));
    }
}
