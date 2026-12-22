use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(test)]
use std::sync::atomic::AtomicUsize;

use anyhow::{Result, bail, ensure};
use tokio::{
    sync::{Mutex as AsyncMutex, RwLock, Semaphore},
    time::Instant,
};

const CONCURRENT_COLD_OPENS: usize = 4;
const COLD_OPEN_ADMISSION_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct AppLifecycle {
    slots: Arc<Mutex<HashMap<String, Arc<AppSlot>>>>,
    shutting_down: Arc<AtomicBool>,
    cold_opens: Arc<Semaphore>,
    #[cfg(test)]
    recovery_opens: Arc<AtomicUsize>,
    #[cfg(test)]
    app_head_reads: Arc<AtomicUsize>,
}

impl Default for AppLifecycle {
    fn default() -> Self {
        Self {
            slots: Default::default(),
            shutting_down: Default::default(),
            cold_opens: Arc::new(Semaphore::new(CONCURRENT_COLD_OPENS)),
            #[cfg(test)]
            recovery_opens: Default::default(),
            #[cfg(test)]
            app_head_reads: Default::default(),
        }
    }
}

#[derive(Default)]
struct AppSlot {
    last_finished: Mutex<Option<Instant>>,
    opening: Arc<AsyncMutex<()>>,
    state: Arc<AsyncMutex<SlotState>>,
    operations: Arc<RwLock<()>>,
    #[cfg(test)]
    waiting_for_active: tokio::sync::Notify,
}

#[derive(Default)]
struct SlotState {
    admission: Admission,
    deletion_uncertain: bool,
    open: OpenState,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Admission {
    #[default]
    Available,
    Closed,
    Deleted,
}

#[derive(Default)]
enum OpenState {
    #[default]
    Dormant,
    Open,
    Failed {
        reason: String,
        retry: Option<Retry>,
    },
}

struct Retry {
    after: Instant,
    failures: u32,
}

impl Retry {
    fn after_failure(failures: u32) -> Self {
        let failures = failures.saturating_add(1);
        let base_ms = 100_u64 << (failures - 1).min(5);
        let jitter = u64::from(uuid::Uuid::new_v4().as_bytes()[0]) * base_ms / 512;
        Self {
            after: Instant::now() + Duration::from_millis(base_ms + jitter),
            failures,
        }
    }
}

/// A cold-open error that requires an operator to repair the app or installation.
#[derive(Debug)]
pub struct PermanentOpenFailure(anyhow::Error);

impl PermanentOpenFailure {
    pub fn new(failure: anyhow::Error) -> Self {
        Self(failure)
    }
}

impl std::fmt::Display for PermanentOpenFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

impl std::error::Error for PermanentOpenFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

#[derive(Clone)]
pub struct AppHandle {
    _operation: Arc<ActiveOperation>,
}

struct ActiveOperation {
    slot: Arc<AppSlot>,
    _guard: tokio::sync::OwnedRwLockReadGuard<()>,
}

impl Drop for ActiveOperation {
    fn drop(&mut self) {
        // Record completion before releasing the read lock, once per operation,
        // even when a detached task owns the last clone of its handle.
        self.slot.finished();
    }
}

impl AppSlot {
    fn finished(&self) {
        *self.last_finished.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }
}

pub struct AppCopyGuard {
    _operation: tokio::sync::OwnedRwLockWriteGuard<()>,
}

impl AppLifecycle {
    pub(crate) fn record_recovery_open(&self) {
        #[cfg(test)]
        self.recovery_opens.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn record_app_head_read(&self) {
        #[cfg(test)]
        self.app_head_reads.fetch_add(1, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn startup_observation(&self) -> (usize, usize) {
        (
            self.recovery_opens.load(Ordering::SeqCst),
            self.app_head_reads.load(Ordering::SeqCst),
        )
    }

    fn slot(&self, app: &str) -> Arc<AppSlot> {
        self.slots
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(app.to_owned())
            .or_default()
            .clone()
    }

    fn admitting(&self, state: &SlotState) -> bool {
        state.admission == Admission::Available && !self.shutting_down.load(Ordering::Acquire)
    }

    /// Coalesces a cold open and pins the app until the returned handle drops.
    pub async fn acquire<Deleted, DeletedFuture, Open, OpenFuture>(
        &self,
        app: &str,
        is_deleted: Deleted,
        open: Open,
    ) -> Result<AppHandle>
    where
        Deleted: FnOnce() -> DeletedFuture,
        DeletedFuture: Future<Output = Result<bool>>,
        Open: FnOnce() -> OpenFuture + Send + 'static,
        OpenFuture: Future<Output = Result<()>> + Send + 'static,
    {
        let slot = self.slot(app);
        let opening = slot.opening.clone().lock_owned().await;
        let operation = slot.operations.clone().read_owned().await;
        {
            let state = slot.state.lock().await;
            ensure!(
                self.admitting(&state),
                "App {app} is closing and cannot be opened."
            );
            // mark_deleted holds this same lock across the durable catalog write.
            if matches!(state.open, OpenState::Open) && !state.deletion_uncertain {
                return Ok(AppHandle {
                    _operation: Arc::new(ActiveOperation {
                        slot: slot.clone(),
                        _guard: operation,
                    }),
                });
            }
        }
        if is_deleted().await? {
            slot.state.lock().await.admission = Admission::Deleted;
            bail!("App {app} is marked for deletion.");
        }
        let handle = AppHandle {
            _operation: Arc::new(ActiveOperation {
                slot: slot.clone(),
                _guard: operation,
            }),
        };
        let failures = {
            let state = slot.state.lock().await;
            ensure!(
                self.admitting(&state),
                "App {app} is closing and cannot be opened."
            );
            match &state.open {
                OpenState::Open => return Ok(handle),
                OpenState::Dormant => 0,
                OpenState::Failed { reason, retry } => match retry {
                    Some(retry) if Instant::now() >= retry.after => retry.failures,
                    _ => bail!("App {app} is unavailable: {reason}"),
                },
            }
        };

        let permit = tokio::time::timeout(
            COLD_OPEN_ADMISSION_TIMEOUT,
            self.cold_opens.clone().acquire_owned(),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!("App {app} is waiting for cold-open capacity. Try again.")
        })??;
        {
            let state = slot.state.lock().await;
            ensure!(
                self.admitting(&state),
                "App {app} is closing and cannot be opened."
            );
        }

        // Recovery can install files and database handles across several awaits.
        // Keep both locks through recovery even if its initiating request leaves.
        let lifecycle = self.clone();
        let app = app.to_owned();
        tokio::spawn(async move {
            let _opening = opening;
            let _permit = permit;
            let result = open().await;
            let mut state = slot.state.lock().await;
            if let Err(failure) = result {
                let permanent = failure
                    .chain()
                    .any(|cause| cause.is::<PermanentOpenFailure>());
                state.open = OpenState::Failed {
                    reason: format!("{failure:#}"),
                    retry: (!permanent).then(|| Retry::after_failure(failures)),
                };
                return Err(failure);
            }
            ensure!(
                lifecycle.admitting(&state),
                "App {app} began closing while it was opening."
            );
            state.open = OpenState::Open;
            Ok(handle)
        })
        .await?
    }

    /// Stops new operations for one app and waits for its current handles.
    /// Sibling apps retain independent admission while this guard is held.
    pub async fn copy_barrier(&self, app: &str) -> Result<AppCopyGuard> {
        let slot = self.slot(app);
        {
            let state = slot.state.lock().await;
            ensure!(
                self.admitting(&state),
                "App {app} is closing and cannot be copied."
            );
        }
        let operation = slot.operations.clone().write_owned().await;
        let state = slot.state.lock().await;
        ensure!(
            self.admitting(&state),
            "App {app} began closing while its copy was waiting."
        );
        Ok(AppCopyGuard {
            _operation: operation,
        })
    }

    /// Holds the state lock across final connection installation. Deletion
    /// takes the same lock before persisting its tombstone.
    pub(crate) async fn install_guard(&self, app: &str) -> Result<InstallGuard> {
        let slot = self.slot(app);
        let state = slot.state.clone().lock_owned().await;
        ensure!(
            self.admitting(&state),
            "App {app} is closing and cannot install database handles."
        );
        Ok(InstallGuard { _state: state })
    }

    /// Persists the tombstone while preventing a concurrent final install.
    pub async fn mark_deleted<F, Fut>(&self, app: &str, persist: F) -> Result<()>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let slot = self.slot(app);
        let mut state = slot.state.clone().lock_owned().await;
        // A failed read-back can follow a committed tombstone. Require a catalog
        // check on subsequent admissions even if this app is already open.
        state.deletion_uncertain = true;
        let persist = persist();
        tokio::spawn(async move {
            persist.await?;
            state.admission = Admission::Deleted;
            Ok(())
        })
        .await?
    }

    /// Permanently stops admission and waits for outstanding work before teardown.
    pub async fn drain<F, Fut>(&self, app: &str, close: F) -> Result<()>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let slot = self.slot(app);
        {
            let mut state = slot.state.lock().await;
            if state.admission == Admission::Available {
                state.admission = Admission::Closed;
            }
        }
        let close = close();
        tokio::spawn(async move {
            let _operation = Self::draining(&slot).await;
            slot.state.lock().await.open = OpenState::Dormant;
            close.await
        })
        .await?
    }

    pub(crate) fn enrolled(&self, app: &str) {
        // First publication can install writers without a preceding cold open.
        self.slot(app).finished();
    }

    /// The idle pass never queues a writer behind active work. A busy app,
    /// including one being copied, will be considered on the next pass.
    pub(crate) async fn close_if_idle<F, Fut>(
        &self,
        app: &str,
        idle: Duration,
        close: F,
    ) -> Result<bool>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<bool>> + Send + 'static,
    {
        let slot = self.slot(app);
        // Steady traffic can hold this lock at every attempt, so a stopped app queues for it.
        let operation = if idle.is_zero() {
            tokio::time::timeout(Duration::from_secs(5), slot.operations.clone().write_owned()).await.ok()
        } else {
            slot.operations.clone().try_write_owned().ok()
        };
        let Some(operation) = operation else { return Ok(false) };
        {
            let Ok(state) = slot.state.try_lock() else {
                return Ok(false);
            };
            if !self.admitting(&state) || matches!(state.open, OpenState::Failed { .. }) {
                return Ok(false);
            }
            let last = *slot.last_finished.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_none_or(|last| last.elapsed() < idle) {
                return Ok(false);
            }
        }
        let close = close();
        tokio::spawn(async move {
            let _operation = operation;
            let result = close.await;
            if !matches!(result, Ok(false)) {
                slot.state.lock().await.open = OpenState::Dormant;
                *slot.last_finished.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            result
        })
        .await?
    }

    /// Waits for outstanding work, tears down handles and allows a later cold open.
    pub async fn evict<F, Fut>(&self, app: &str, close: F) -> Result<()>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let slot = self.slot(app);
        let operation = Self::draining(&slot).await;
        {
            let mut state = slot.state.lock().await;
            ensure!(
                self.admitting(&state),
                "App {app} is closing and cannot be evicted."
            );
            if !matches!(state.open, OpenState::Open) {
                return Ok(());
            }
            state.open = OpenState::Dormant;
        }
        let close = close();
        tokio::spawn(async move {
            let _operation = operation;
            close.await
        })
        .await?
    }

    async fn draining(slot: &AppSlot) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        #[cfg(test)]
        slot.waiting_for_active.notify_waiters();
        slot.operations.clone().write_owned().await
    }

    pub async fn drain_all<F, Fut>(&self, mut close: F) -> Result<()>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.shutting_down.store(true, Ordering::Release);
        let apps = self
            .slots
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let mut failure = None;
        for app in apps {
            if let Err(error) = self.drain(&app, || close(app.clone())).await {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

pub(crate) struct InstallGuard {
    _state: tokio::sync::OwnedMutexGuard<SlotState>,
}

impl InstallGuard {
    pub(crate) fn suspend_for_restore(&mut self) {
        self._state.admission = Admission::Closed;
        self._state.open = OpenState::Dormant;
    }

    #[cfg(unix)]
    pub(crate) fn restore_suspended(&self) -> bool {
        self._state.admission == Admission::Closed
    }

    #[cfg(unix)]
    pub(crate) fn resume_after_restore(&mut self) {
        self._state.admission = Admission::Available;
    }
}

impl std::fmt::Debug for AppHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AppHandle")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppLifecycle, CONCURRENT_COLD_OPENS, Duration, Instant, OpenState, PermanentOpenFailure,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::{
        future::{Future, poll_fn},
        pin::Pin,
        task::Poll,
    };
    use tokio::sync::Barrier;

    async fn is_pending(mut future: Pin<&mut impl Future>) -> bool {
        poll_fn(|context| Poll::Ready(future.as_mut().poll(context).is_pending())).await
    }

    #[tokio::test]
    async fn idle_timeout_starts_at_last_drop_and_never_queues_behind_a_copy() {
        let lifecycle = AppLifecycle::default();
        let acquire = || lifecycle.acquire("notes", || async { Ok(false) }, || async { Ok(()) });
        let handle = acquire().await.unwrap();
        let other = acquire().await.unwrap();
        let retained = handle.clone();
        let idle = Duration::from_secs(60);
        let expire = || {
            *lifecycle.slot("notes").last_finished.lock().unwrap() = Some(Instant::now() - idle);
        };
        let close = || lifecycle.close_if_idle("notes", idle, || async { Ok(true) });
        drop(handle);
        drop(other);
        expire();
        assert!(!close().await.unwrap());
        drop(retained);
        assert!(!close().await.unwrap(), "the last clone completed just now");
        expire();
        let copy = lifecycle.copy_barrier("notes").await.unwrap();
        assert!(!close().await.unwrap());
        drop(copy);
        assert!(close().await.unwrap());
        assert!(
            !close().await.unwrap(),
            "a sleeping app is not closed twice"
        );
        let opened = Arc::new(AtomicUsize::new(0));
        let count = opened.clone();
        let next = lifecycle
            .acquire(
                "notes",
                || async { Ok(false) },
                || async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        drop(next);
    }

    #[tokio::test]
    async fn idle_pass_handles_new_enrollment_and_skips_deleted_apps() {
        let lifecycle = AppLifecycle::default();
        lifecycle.enrolled("new");
        let close = || lifecycle.close_if_idle("new", Duration::ZERO, || async { Ok(true) });
        assert!(
            !lifecycle
                .close_if_idle("new", Duration::ZERO, || async { Ok(false) })
                .await
                .unwrap()
        );
        assert!(close().await.unwrap());
        lifecycle.enrolled("new");
        lifecycle
            .mark_deleted("new", || async { Ok(()) })
            .await
            .unwrap();
        assert!(!close().await.unwrap());
    }

    #[tokio::test]
    async fn concurrent_cold_callers_share_one_open() {
        let lifecycle = AppLifecycle::default();
        let opens = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(8));
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let lifecycle = lifecycle.clone();
            let opens = opens.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                lifecycle
                    .acquire(
                        "synthetic",
                        || async { Ok(false) },
                        move || async move {
                            opens.fetch_add(1, Ordering::SeqCst);
                            tokio::task::yield_now().await;
                            Ok(())
                        },
                    )
                    .await
                    .unwrap()
            }));
        }
        let handles = futures_util::future::join_all(tasks).await;
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        drop(handles);
    }

    #[tokio::test]
    async fn open_failure_is_scoped_to_its_app() {
        let lifecycle = AppLifecycle::default();
        let failure = lifecycle
            .acquire(
                "broken",
                || async { Ok(false) },
                || async { anyhow::bail!("synthetic recovery failure") },
            )
            .await
            .unwrap_err();
        assert!(failure.to_string().contains("synthetic recovery failure"));
        let other = lifecycle
            .acquire("healthy", || async { Ok(false) }, || async { Ok(()) })
            .await
            .unwrap();
        drop(other);
    }

    #[tokio::test]
    async fn tombstone_during_open_blocks_final_install() {
        let lifecycle = AppLifecycle::default();
        let install_barrier = Arc::new(Barrier::new(2));
        let started = Arc::new(Barrier::new(2));
        let opening = {
            let lifecycle = lifecycle.clone();
            let install_barrier = install_barrier.clone();
            let started = started.clone();
            tokio::spawn(async move {
                let installer = lifecycle.clone();
                lifecycle
                    .acquire(
                        "deleting",
                        || async { Ok(false) },
                        move || async move {
                            started.wait().await;
                            install_barrier.wait().await;
                            let _install = installer.install_guard("deleting").await?;
                            Ok(())
                        },
                    )
                    .await
            })
        };
        started.wait().await;
        lifecycle
            .mark_deleted("deleting", || async { Ok(()) })
            .await
            .unwrap();
        install_barrier.wait().await;
        assert!(opening.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn drain_waits_for_handles_before_closing() {
        let lifecycle = AppLifecycle::default();
        let handle = lifecycle
            .acquire("busy", || async { Ok(false) }, || async { Ok(()) })
            .await
            .unwrap();
        let session_clone = handle.clone();
        let slot = lifecycle.slot("busy");
        let waiting = slot.waiting_for_active.notified();
        tokio::pin!(waiting);
        waiting.as_mut().enable();
        let closed = Arc::new(AtomicUsize::new(0));
        let task = {
            let lifecycle = lifecycle.clone();
            let closed = closed.clone();
            tokio::spawn(async move {
                lifecycle
                    .drain("busy", || async move {
                        closed.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
                    .unwrap()
            })
        };
        waiting.await;
        assert_eq!(closed.load(Ordering::SeqCst), 0);
        drop(handle);
        tokio::task::yield_now().await;
        assert_eq!(closed.load(Ordering::SeqCst), 0);
        drop(session_clone);
        task.await.unwrap();
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        assert!(
            lifecycle
                .acquire("busy", || async { Ok(false) }, || async { Ok(()) })
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn copy_barrier_drains_one_app_and_keeps_sibling_admission_open() -> anyhow::Result<()> {
        let lifecycle = AppLifecycle::default();
        let active = lifecycle
            .acquire("selected", || async { Ok(false) }, || async { Ok(()) })
            .await
            .unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let barrier = {
            let lifecycle = lifecycle.clone();
            let entered = entered.clone();
            tokio::spawn(async move {
                let _guard = lifecycle.copy_barrier("selected").await?;
                entered.notify_one();
                let _ = release_rx.await;
                Ok::<_, anyhow::Error>(())
            })
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), entered.notified())
                .await
                .is_err()
        );

        let sibling = lifecycle
            .acquire("sibling", || async { Ok(false) }, || async { Ok(()) })
            .await?;
        drop(sibling);
        drop(active);
        tokio::time::timeout(std::time::Duration::from_secs(1), entered.notified()).await?;

        let selected_waiter = {
            let lifecycle = lifecycle.clone();
            tokio::spawn(async move {
                lifecycle
                    .acquire("selected", || async { Ok(false) }, || async { Ok(()) })
                    .await
            })
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), async {
                let sibling = lifecycle
                    .acquire("sibling", || async { Ok(false) }, || async { Ok(()) })
                    .await?;
                drop(sibling);
                Ok::<_, anyhow::Error>(())
            })
            .await
            .is_ok()
        );
        assert!(!selected_waiter.is_finished());
        let _ = release_tx.send(());
        barrier.await??;
        let selected =
            tokio::time::timeout(std::time::Duration::from_secs(1), selected_waiter).await??;
        drop(selected?);
        Ok(())
    }

    #[tokio::test]
    async fn warm_admission_uses_the_slot_until_a_deletion_is_attempted() -> anyhow::Result<()> {
        let lifecycle = AppLifecycle::default();
        let open = || async { Ok(()) };
        drop(lifecycle.acquire("warm", || async { Ok(false) }, open).await?);
        drop(lifecycle.acquire("warm", || async { panic!("warm catalog read") }, open).await?);
        assert!(lifecycle.mark_deleted("warm", || async {
            anyhow::bail!("lost deletion acknowledgement")
        }).await.is_err());
        assert!(lifecycle.acquire("warm", || async { Ok(true) }, open).await.is_err());
        assert!(lifecycle.acquire("warm", || async { Ok(false) }, open).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn a_confirmed_deletion_stops_warm_admission() -> anyhow::Result<()> {
        let lifecycle = AppLifecycle::default();
        let active = lifecycle.acquire("warm", || async { Ok(false) }, || async { Ok(()) }).await?;
        lifecycle.mark_deleted("warm", || async { Ok(()) }).await?;
        assert!(lifecycle.acquire("warm", || async { Ok(false) }, || async { Ok(()) }).await.is_err());
        drop(active);
        Ok(())
    }

    #[tokio::test]
    async fn failed_tombstone_persistence_restores_admission() {
        let lifecycle = AppLifecycle::default();
        assert!(
            lifecycle
                .mark_deleted("retryable", || async {
                    anyhow::bail!("synthetic konae.sqlite failure")
                })
                .await
                .is_err()
        );
        let handle = lifecycle
            .acquire("retryable", || async { Ok(false) }, || async { Ok(()) })
            .await
            .unwrap();
        drop(handle);
    }

    #[tokio::test]
    async fn cancelled_delete_request_finishes_tombstone_before_admission() -> anyhow::Result<()> {
        let lifecycle = AppLifecycle::default();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let deleting = tokio::spawn({
            let lifecycle = lifecycle.clone();
            async move {
                lifecycle
                    .mark_deleted("deleting", move || async move {
                        let _ = started_tx.send(());
                        finish_rx.await?;
                        Ok(())
                    })
                    .await
            }
        });
        started_rx.await?;
        deleting.abort();
        assert!(deleting.await.unwrap_err().is_cancelled());
        let acquiring = lifecycle.acquire(
            "deleting",
            || async { Ok(false) },
            || async { panic!("app must not open after its tombstone has confirmed") },
        );
        tokio::pin!(acquiring);
        assert!(is_pending(acquiring.as_mut()).await);
        finish_tx.send(()).unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), acquiring).await?;
        assert!(result.unwrap_err().to_string().contains("closing"));
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_copy_barrier_does_not_block_drain() -> anyhow::Result<()> {
        let lifecycle = AppLifecycle::default();
        let handle = lifecycle
            .acquire("copy", || async { Ok(false) }, || async { Ok(()) })
            .await?;
        {
            let copy = lifecycle.copy_barrier("copy");
            tokio::pin!(copy);
            assert!(is_pending(copy.as_mut()).await);
        }
        drop(handle);
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            lifecycle.drain("copy", || async { Ok(()) }),
        )
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_terminal_drain_still_closes_after_last_handle() -> anyhow::Result<()> {
        let lifecycle = AppLifecycle::default();
        let handle = lifecycle
            .acquire("busy", || async { Ok(false) }, || async { Ok(()) })
            .await?;
        let slot = lifecycle.slot("busy");
        let waiting = slot.waiting_for_active.notified();
        tokio::pin!(waiting);
        waiting.as_mut().enable();
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
        let drain = tokio::spawn({
            let lifecycle = lifecycle.clone();
            async move {
                lifecycle
                    .drain("busy", move || async move {
                        let _ = closed_tx.send(());
                        Ok(())
                    })
                    .await
            }
        });
        waiting.await;
        drain.abort();
        assert!(drain.await.unwrap_err().is_cancelled());
        drop(handle);
        tokio::time::timeout(std::time::Duration::from_secs(1), closed_rx).await??;
        assert!(
            lifecycle
                .acquire(
                    "busy",
                    || async { Ok(false) },
                    || async {
                        panic!("terminal drain must leave admission closed");
                    }
                )
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn transient_failure_can_retry_and_permanent_failure_stays_isolated() -> anyhow::Result<()>
    {
        let lifecycle = AppLifecycle::default();
        let transient = lifecycle
            .acquire(
                "temporary",
                || async { Ok(false) },
                || async { anyhow::bail!("temporary failure") },
            )
            .await
            .unwrap_err();
        assert_eq!(transient.to_string(), "temporary failure");
        let slot = lifecycle.slot("temporary");
        {
            let mut state = slot.state.lock().await;
            let OpenState::Failed {
                retry: Some(retry), ..
            } = &mut state.open
            else {
                panic!("transient failure should include a retry deadline");
            };
            assert_eq!(retry.failures, 1);
            assert!(retry.after > Instant::now());
            retry.after = Instant::now() + std::time::Duration::from_secs(60);
        }
        let backoff = lifecycle
            .acquire(
                "temporary",
                || async { Ok(false) },
                || async { panic!("must not open before the retry deadline") },
            )
            .await
            .unwrap_err();
        assert!(backoff.to_string().contains("temporary failure"));
        {
            let mut state = slot.state.lock().await;
            let OpenState::Failed {
                retry: Some(retry), ..
            } = &mut state.open
            else {
                panic!("transient retry should remain pending");
            };
            retry.after = Instant::now();
        }
        lifecycle
            .acquire("temporary", || async { Ok(false) }, || async { Ok(()) })
            .await?;
        let permanent = lifecycle
            .acquire(
                "corrupt",
                || async { Ok(false) },
                || async {
                    Err(
                        anyhow::Error::new(PermanentOpenFailure::new(anyhow::anyhow!(
                            "corrupt app"
                        )))
                        .context("could not recover"),
                    )
                },
            )
            .await
            .unwrap_err();
        assert!(format!("{permanent:#}").contains("corrupt app"));
        lifecycle
            .evict("corrupt", || async {
                panic!("failed app has nothing to evict")
            })
            .await?;
        let cached = lifecycle
            .acquire(
                "corrupt",
                || async { Ok(false) },
                || async { panic!("permanent failure must not retry") },
            )
            .await
            .unwrap_err();
        assert!(cached.to_string().contains("corrupt app"));
        lifecycle
            .acquire("sibling", || async { Ok(false) }, || async { Ok(()) })
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_cold_open_caller_does_not_interrupt_recovery() -> anyhow::Result<()> {
        let lifecycle = AppLifecycle::default();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let request = tokio::spawn({
            let lifecycle = lifecycle.clone();
            async move {
                lifecycle
                    .acquire(
                        "opening",
                        || async { Ok(false) },
                        move || async move {
                            let _ = started_tx.send(());
                            finish_rx.await?;
                            Ok(())
                        },
                    )
                    .await
            }
        });
        started_rx.await?;
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        let next = lifecycle.acquire(
            "opening",
            || async { Ok(false) },
            || async { panic!("the original open should finish") },
        );
        tokio::pin!(next);
        assert!(is_pending(next.as_mut()).await);
        finish_tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), next).await??;
        assert_eq!(
            lifecycle.cold_opens.available_permits(),
            CONCURRENT_COLD_OPENS
        );
        Ok(())
    }

    #[tokio::test]
    async fn cold_open_capacity_waiter_can_cancel_without_holding_admission() -> anyhow::Result<()>
    {
        let lifecycle = AppLifecycle::default();
        lifecycle
            .acquire("warm", || async { Ok(false) }, || async { Ok(()) })
            .await?;
        let permits = lifecycle
            .cold_opens
            .clone()
            .acquire_many_owned(CONCURRENT_COLD_OPENS as u32)
            .await?;
        {
            let waiting = lifecycle.acquire(
                "cold",
                || async { Ok(false) },
                || async { panic!("cold open exceeded the concurrency limit") },
            );
            tokio::pin!(waiting);
            assert!(is_pending(waiting.as_mut()).await);
            lifecycle
                .acquire(
                    "warm",
                    || async { Ok(false) },
                    || async { panic!("warm app already open") },
                )
                .await?;
        }
        drop(permits);
        lifecycle
            .acquire("cold", || async { Ok(false) }, || async { Ok(()) })
            .await?;
        assert_eq!(
            lifecycle.cold_opens.available_permits(),
            CONCURRENT_COLD_OPENS
        );
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_eviction_finishes_teardown_before_reopening() -> anyhow::Result<()> {
        let lifecycle = AppLifecycle::default();
        let handle = lifecycle
            .acquire("busy", || async { Ok(false) }, || async { Ok(()) })
            .await?;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let eviction = tokio::spawn({
            let lifecycle = lifecycle.clone();
            async move {
                lifecycle
                    .evict("busy", move || async move {
                        let _ = started_tx.send(());
                        finish_rx.await?;
                        Ok(())
                    })
                    .await
            }
        });
        tokio::pin!(started_rx);
        assert!(is_pending(started_rx.as_mut()).await);
        drop(handle);
        started_rx.await?;
        eviction.abort();
        assert!(eviction.await.unwrap_err().is_cancelled());
        let opened = Arc::new(AtomicUsize::new(0));
        let opens = opened.clone();
        let next = lifecycle.acquire(
            "busy",
            || async { Ok(false) },
            move || async move {
                opens.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );
        tokio::pin!(next);
        assert!(is_pending(next.as_mut()).await);
        finish_tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), next).await??;
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        lifecycle.mark_deleted("busy", || async { Ok(()) }).await?;
        assert!(
            lifecycle
                .evict("busy", || async { panic!("deleted app cannot be evicted") })
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_rejects_new_slots_even_when_one_teardown_fails() -> anyhow::Result<()> {
        let lifecycle = AppLifecycle::default();
        for app in ["first", "second"] {
            lifecycle
                .acquire(app, || async { Ok(false) }, || async { Ok(()) })
                .await?;
        }
        let mut closed = Vec::new();
        let result = lifecycle
            .drain_all(|app| {
                closed.push(app);
                async { anyhow::bail!("teardown failed") }
            })
            .await;
        assert!(result.is_err());
        assert_eq!(closed.len(), 2);
        assert!(
            lifecycle
                .acquire(
                    "new",
                    || async { Ok(false) },
                    || async { panic!("shutdown must reject new slots") }
                )
                .await
                .is_err()
        );
        Ok(())
    }
}
