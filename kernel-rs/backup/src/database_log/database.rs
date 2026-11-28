use super::{Repository, Writer, repository::LeaseHeld};
use anyhow::{Context, Result};
use rusqlite::{Connection, Transaction};
use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};
use tokio::sync::{mpsc, oneshot};

type Job = Box<dyn for<'a> FnOnce(&'a mut Writer) -> Pin<Box<dyn Future<Output = ()> + 'a>> + Send>;

const WAITING_OPERATIONS: usize = 32;

/// The local process exposes a database after it has claimed and recovered it.
/// A dedicated thread owns SQLite and keeps the lease live between requests.
#[derive(Clone)]
pub struct Database {
    requests: mpsc::Sender<Job>,
}

impl Database {
    pub async fn create(
        repository: Repository,
        seed: PathBuf,
        destination: PathBuf,
    ) -> Result<Self> {
        Self::start(repository, Some(seed), destination).await
    }

    pub async fn recover(repository: Repository, destination: PathBuf) -> Result<Self> {
        Self::start(repository, None, destination).await
    }

    async fn start(
        repository: Repository,
        seed: Option<PathBuf>,
        destination: PathBuf,
    ) -> Result<Self> {
        let interval = repository.heartbeat_interval();
        let (requests, receiver) = mpsc::channel(WAITING_OPERATIONS);
        let (ready, waiting) = oneshot::channel();
        std::thread::Builder::new()
            .name("konae-durable-sqlite".into())
            .spawn(move || {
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
                    let opened = match seed {
                        Some(seed) => Writer::create(repository, &seed, &destination).await,
                        None => recover_after_takeover(repository, &destination, interval).await,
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
            })?;
        waiting
            .await
            .context("Durable database stopped during recovery.")??;
        Ok(Self { requests })
    }

    pub async fn sequence(&self) -> Result<u64> {
        self.run(|writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.confirmed_sequence());
            })
        })
        .await
    }

    pub async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(move |writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.read(work));
            })
        })
        .await
    }

    pub async fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(move |writer, reply| {
            Box::pin(async move {
                let _ = reply.send(writer.write(work).await);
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
        let job: Job = Box::new(move |writer| work(writer, reply));
        self.requests
            .send(job)
            .await
            .ok()
            .context("Durable database is unavailable.")?;
        waiting
            .await
            .context("Durable database stopped before returning a result.")?
    }
}

async fn recover_after_takeover(
    repository: Repository,
    destination: &std::path::Path,
    interval: Duration,
) -> Result<Writer> {
    let stop = tokio::time::Instant::now() + interval * 5;
    loop {
        match Writer::recover(repository.clone(), destination).await {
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
    loop {
        tokio::select! {
            biased;
            _ = heartbeat.tick() => {
                if writer.maintain().await.is_err() {
                    break;
                }
            }
            job = requests.recv() => match job {
                Some(job) => job(&mut writer).await,
                None => break,
            }
        }
    }
}
