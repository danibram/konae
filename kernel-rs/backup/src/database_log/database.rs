use super::{
    AppCutRef, PreparedAppCut, Recovery, Repository, Writer, repository::LeaseHeld,
    writer::ExternalState,
};
use anyhow::{Context, Result};
use rusqlite::{Connection, Transaction};
use serde_json::Value;
use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc, time::Duration};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, mpsc, oneshot};

type Work =
    Box<dyn for<'a> FnOnce(&'a mut Writer) -> Pin<Box<dyn Future<Output = ()> + 'a>> + Send>;
type ReadCheck = oneshot::Sender<std::result::Result<(), Arc<str>>>;

enum Job {
    Run(Work),
    VerifyResponse(ReadCheck),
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

/// The local process exposes a database after it has claimed and recovered it.
/// A dedicated thread owns SQLite and keeps the lease live between requests.
#[derive(Clone)]
pub struct Database {
    requests: mpsc::Sender<Job>,
    external: Arc<ExternalState>,
}

/// Prevents an automatic WAL snapshot while an external SQLite connection is open.
pub struct ExternalCommitGuard {
    external: Arc<ExternalState>,
    _gate: OwnedRwLockWriteGuard<()>,
    resolved: bool,
}

impl ExternalCommitGuard {
    /// Releases the snapshot barrier after the external connection closes and its outcome is known.
    pub fn finish(mut self) {
        self.external
            .active
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.resolved = true;
    }
}

impl Drop for ExternalCommitGuard {
    fn drop(&mut self) {
        if !self.resolved
            && self
                .external
                .active
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            self.external
                .uncertain
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.external
                .active
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl Database {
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

    /// Opens an already recovered lease without making another claim.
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
        std::thread::Builder::new()
            .name("konae-durable-sqlite".into())
            .spawn({
                let external = external.clone();
                move || {
                    let runtime = match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(runtime) => runtime,
                        Err(failure) => {
                            let _ = ready.send(Err(failure.into()));
                            return;
                        }
                    };
                    runtime.block_on(async move {
                        let opened = match startup {
                            Startup::Create {
                                repository,
                                seed,
                                destination,
                                app_cut: Some(app_cut),
                            } => {
                                Writer::create_with_app_cut(
                                    repository,
                                    &seed,
                                    &destination,
                                    app_cut,
                                    external,
                                )
                                .await
                            }
                            Startup::Create {
                                repository,
                                seed,
                                destination,
                                app_cut: None,
                            } => {
                                Writer::create_with_state(repository, &seed, &destination, external)
                                    .await
                            }
                            Startup::Recover {
                                repository,
                                destination,
                            } => {
                                recover_after_takeover(repository, &destination, interval, external)
                                    .await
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
                    });
                }
            })?;
        waiting
            .await
            .context("Durable database stopped during recovery.")??;
        Ok(Self { requests, external })
    }

    /// Checks the local lease deadline and actor state without blocking.
    pub fn is_ready_for_read(&self) -> bool {
        !self.requests.is_closed() && self.external.ready()
    }

    pub async fn sequence(&self) -> Result<u64> {
        self.run(|writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.confirmed_sequence());
            })
        })
        .await
    }

    /// Proves the current epoch before bytes from the local app leave the Kernel.
    pub async fn verify_reader(&self) -> Result<()> {
        self.run(|writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.verify_reader().await);
            })
        })
        .await
    }

    /// Checks a completed SQLite response against a fresh authenticated head.
    pub async fn verify_read_response(&self) -> Result<()> {
        let (reply, waiting) = oneshot::channel();
        self.send(Job::VerifyResponse(reply)).await?;
        waiting
            .await
            .context("Durable database stopped before verifying the response.")?
            .map_err(|failure| anyhow::anyhow!("{failure}"))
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
        let result = self
            .run(move |writer, reply| {
                Box::pin(async move {
                    let _ = reply.send(writer.read_confirmed(work).await);
                })
            })
            .await?;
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
        // A reader may still need the writer loop to verify its response.
        let access = self.external.access.clone().write_owned().await;
        self.run(move |writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.write_admitted(access, app_cut, work).await);
            })
        })
        .await
    }

    pub async fn prepare_app_cut(
        &self,
        staging: PathBuf,
        metadata: Value,
        published_revision: u64,
        permissions_sha256: String,
    ) -> Result<PreparedAppCut> {
        self.run(move |writer, reply| {
            Box::pin(async move {
                let _ = reply.send(
                    writer
                        .prepare_app_cut(
                            &staging,
                            metadata,
                            published_revision,
                            &permissions_sha256,
                        )
                        .await,
                );
            })
        })
        .await
    }

    pub async fn publish_app_cut(&self, app_cut: PreparedAppCut) -> Result<AppCutRef> {
        self.run(move |writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.publish_app_cut(app_cut).await);
            })
        })
        .await
    }

    pub async fn app_cut_ref(&self) -> Result<Option<AppCutRef>> {
        self.run(|writer, reply| {
            Box::pin(async move {
                let result = writer.confirmed_sequence().map(|_| writer.app_cut_ref());
                let _ = reply.send(result);
            })
        })
        .await
    }

    pub async fn replace_with_app_cut(
        &self,
        image: PathBuf,
        app_cut: PreparedAppCut,
    ) -> Result<()> {
        self.run(move |writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.replace_with_app_cut(&image, app_cut).await);
            })
        })
        .await
    }

    /// Replaces a standalone store without introducing an app-cut contract.
    pub async fn replace_image(&self, image: PathBuf) -> Result<()> {
        self.run(move |writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.replace_image(&image).await);
            })
        })
        .await
    }

    /// Installs an actor guard before the Kernel opens an external SQLite connection.
    pub async fn begin_external_commit(&self) -> Result<ExternalCommitGuard> {
        if !self.is_ready_for_read() {
            anyhow::bail!("Durable database lease is expired or unavailable.");
        }
        let gate = self.external.access.clone().write_owned().await;
        let external = self.external.clone();
        let guard = self
            .run(move |writer, reply| {
                Box::pin(async move {
                    let guard = ExternalCommitGuard {
                        external,
                        _gate: gate,
                        resolved: false,
                    };
                    match writer.begin_external_commit().await {
                        Ok(()) => {
                            let _ = reply.send(Ok(guard));
                        }
                        Err(failure) => {
                            let _ = reply.send(Err(failure));
                        }
                    }
                })
            })
            .await?;
        Ok(guard)
    }

    /// Confirms an external connection's committed WAL frames under one head CAS.
    pub async fn confirm_external_commit(
        &self,
        frames: u32,
        app_cut: Option<PreparedAppCut>,
    ) -> Result<u64> {
        self.run(move |writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.confirm_external_commit(frames, app_cut).await);
            })
        })
        .await
    }

    /// Publishes consecutive commits and returns the last confirmed commit sequence.
    ///
    /// Hold the external commit guard and pass the cumulative WAL frame count from
    /// SQLite's WAL hook for each commit that changed the database, in commit order.
    /// Keep the WAL generation intact until this call returns. An empty list returns
    /// the current sequence without publishing a segment.
    ///
    /// The writer packs complete commits into segments of up to 64 MiB of encoded
    /// WAL. If any single commit exceeds that limit, the writer rejects the batch
    /// before publishing a segment.
    ///
    /// Each segment advances the head separately. On error, any segments already
    /// installed in the head remain durable. A failed reply can also leave the
    /// last attempted segment published. Close the external connection, drop the
    /// guard and recover from the authoritative head before resuming writes.
    pub async fn confirm_external_commits(&self, frames: Vec<u32>) -> Result<u64> {
        self.run(move |writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.confirm_external_commits(&frames).await);
            })
        })
        .await
    }

    /// Forces the normal idle maintenance path. The durable integration test uses this to
    /// cross the automatic snapshot threshold while an external transaction is guarded.
    pub async fn maintain(&self) -> Result<()> {
        self.run(|writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.maintain().await);
            })
        })
        .await
    }

    pub async fn snapshot(&self) -> Result<()> {
        self.run(|writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.snapshot().await);
            })
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl for<'a> FnOnce(
            &'a mut Writer,
            oneshot::Sender<Result<T>>,
        ) -> Pin<Box<dyn Future<Output = ()> + 'a>>
        + Send
        + 'static,
    ) -> Result<T> {
        let (reply, waiting) = oneshot::channel();
        self.send(Job::Run(Box::new(move |writer| work(writer, reply))))
            .await?;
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
    let stop = tokio::time::Instant::now() + interval * 5;
    loop {
        match Writer::recover_with_state(repository.clone(), destination, external.clone()).await {
            Err(failure) if failure.is::<LeaseHeld>() && tokio::time::Instant::now() < stop => {
                tokio::time::sleep(interval).await;
            }
            result => return result,
        }
    }
}

async fn serve(mut writer: Writer, mut requests: mpsc::Receiver<Job>, interval: Duration) {
    let mut heartbeat = tokio::time::interval(interval);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut next_job = None;
    loop {
        tokio::select! {
            biased;
            _ = heartbeat.tick() => {
                if writer.maintain().await.is_err() {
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
                Some(Job::VerifyResponse(first)) => {
                    let mut batch = vec![first];
                    // Every response in the batch was built before this GET starts.
                    for _ in 0..WAITING_OPERATIONS {
                        match requests.try_recv() {
                            Ok(Job::VerifyResponse(reply)) => batch.push(reply),
                            Ok(job) => {
                                next_job = Some(job);
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    let result = writer.verify_reader().await.map_err(|failure| Arc::from(format!("{failure:#}")));
                    for reply in batch {
                        let _ = reply.send(result.clone());
                    }
                }
                None => break,
            }
        }
    }
}
