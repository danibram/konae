use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use konae_functions_executor::{
    Budget, Input, InvocationResources, MemoryPolicy, Output, RequestBody, Worker, WorkerError,
    WorkerLimits,
};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

use super::preparation::{self, PreparedPin};

const INSTANCES: usize = 8;
const ADMISSION: usize = 64;
const DEPLOYMENT_ADMISSION: usize = 8;

#[derive(Clone)]
struct Config {
    executable: PathBuf,
    policy: MemoryPolicy,
    wasm: bool,
}

struct Slot {
    allocation: Arc<AsyncMutex<WorkerAllocation>>,
    pins: AtomicUsize,
    last_used: Mutex<Instant>,
}

struct WorkerAllocation {
    worker: Option<Worker>,
    allocation: Option<OwnedSemaphorePermit>,
    changed: Arc<Notify>,
}

impl Drop for WorkerAllocation {
    fn drop(&mut self) {
        drop(self.worker.take());
        drop(self.allocation.take());
        self.changed.notify_waiters();
    }
}

#[derive(Debug)]
struct DeploymentCapacity {
    admission: Arc<Semaphore>,
    workers: Arc<Semaphore>,
}

#[derive(Default)]
struct State {
    slots: HashMap<String, Arc<Slot>>,
    reaper_running: bool,
}

// An extra worker can borrow capacity after a quiet interval. A first worker
// briefly prefers a busy spare over the last idle worker of another deployment.
const RECENT_USE: Duration = Duration::from_millis(250);
const FIRST_SLOT_WAIT: Duration = Duration::from_millis(5);

fn deployment_of(key: &str) -> &str {
    key.split([':', '#']).next().unwrap_or(key)
}

impl State {
    fn insert_slot(&mut self, key: &str, slot: Arc<Slot>) {
        let mut name = key.to_owned();
        let mut index = 0;
        while self.slots.contains_key(&name) {
            index += 1;
            name = format!("{key}#{index}");
        }
        self.slots.insert(name, slot);
    }

    // A missing victim means wait for a release or for the returned instant, whichever comes first.
    fn replacement(
        &self,
        deployment: &str,
        app_full: bool,
        expanding: bool,
        first_until: Instant,
    ) -> Result<String, Option<Instant>> {
        let now = Instant::now();
        let mut counts = HashMap::new();
        if !expanding && !app_full {
            for key in self.slots.keys() {
                *counts.entry(deployment_of(key)).or_insert(0usize) += 1;
            }
        }
        let mut retry = None;
        let mut best = None;
        for (key, slot) in &self.slots {
            let owner = deployment_of(key);
            if (app_full && owner != deployment) || slot.pins.load(Ordering::SeqCst) != 0 {
                continue;
            }
            let last = *slot.last_used.lock().unwrap();
            if expanding && owner != deployment && last + RECENT_USE > now {
                let ready = last + RECENT_USE;
                retry = Some(retry.map_or(ready, |t: Instant| t.min(ready)));
                continue;
            }
            let single = owner != deployment && counts.get(owner) == Some(&1);
            let rank = (single, last);
            if best.is_none_or(|(score, _)| rank < score) {
                best = Some((rank, key));
            }
        }
        let Some(((single, _), key)) = best else {
            return Err(retry);
        };
        if single && now < first_until && counts.values().any(|&count| count > 1) {
            return Err(Some(first_until));
        }
        Ok(key.clone())
    }
}

struct PreparedRelease {
    last_used: Instant,
    pin: Arc<Mutex<PreparedPin>>,
}

pub struct Runtime {
    config: Option<Config>,
    pub deadline: Duration,
    idle: Duration,
    state: Mutex<State>,
    admission: Arc<Semaphore>,
    deployment_capacity: Mutex<HashMap<String, Weak<DeploymentCapacity>>>,
    slots_changed: Arc<Notify>,
    active: Arc<Semaphore>,
    allocations: Arc<Semaphore>,
    app_slots: usize,
    protocol_failure: Arc<AtomicBool>,
    preparation_enabled: bool,
    prepared_pins: Mutex<HashMap<String, Option<PreparedRelease>>>,
}

struct Reservation(Arc<Slot>, Arc<Notify>);
impl Drop for Reservation {
    fn drop(&mut self) {
        *self.0.last_used.lock().unwrap() = Instant::now();
        self.0.pins.fetch_sub(1, Ordering::SeqCst);
        self.1.notify_waiters();
    }
}

#[derive(Clone, Default)]
pub struct RunProgress {
    pub cold: bool,
    pub initialization_started: Option<Instant>,
    pub execution_started: Option<Instant>,
    pub finished: Option<Instant>,
}

pub struct RunResult {
    pub output: anyhow::Result<Output>,
    pub initialization: Duration,
    pub execution: Duration,
    pub cold: bool,
}

pub struct Lease {
    allocation: OwnedMutexGuard<WorkerAllocation>,
    // Fields drop in order. Return execution capacity before waking the next
    // app waiter, which can otherwise sleep for 5 ms on a full pool.
    active: Option<OwnedSemaphorePermit>,
    _reservation: Reservation,
    _app_worker: OwnedSemaphorePermit,
    _capacity: Arc<DeploymentCapacity>,
    active_limit: Arc<Semaphore>,
    _admission: Option<Admission>,
    config: Config,
    prepared_pin: Option<Arc<Mutex<PreparedPin>>>,
    progress: Arc<Mutex<RunProgress>>,
    protocol_failure: Arc<AtomicBool>,
}

#[derive(Debug)]
pub(crate) struct Admission {
    _global: OwnedSemaphorePermit,
    _deployment: OwnedSemaphorePermit,
    capacity: Arc<DeploymentCapacity>,
}

impl Runtime {
    pub fn disabled() -> Self {
        Self::new(None, Duration::from_millis(1000), Duration::from_secs(60))
    }

    pub fn configured(
        executable: PathBuf,
        policy: MemoryPolicy,
        deadline: Duration,
        idle: Duration,
    ) -> Self {
        let wasm = wasm_selected();
        let mut runtime = Self::new(
            Some(Config {
                executable,
                policy,
                wasm,
            }),
            deadline,
            idle,
        );
        runtime.preparation_enabled = wasm
            && std::env::var_os("KONAE_TEST_FUNCTION_WORKER").is_some()
            || std::env::var_os("KONAE_FUNCTIONS_PREPARER").is_some();
        runtime
    }

    fn new(config: Option<Config>, deadline: Duration, idle: Duration) -> Self {
        Self {
            config,
            deadline,
            idle,
            state: Mutex::new(State::default()),
            admission: Arc::new(Semaphore::new(env_capacity(
                "KONAE_FUNCTIONS_ADMISSION",
                ADMISSION,
            ))),
            deployment_capacity: Mutex::new(HashMap::new()),
            slots_changed: Arc::new(Notify::new()),
            active: Arc::new(Semaphore::new(env_capacity(
                "KONAE_FUNCTIONS_INSTANCES",
                INSTANCES,
            ))),
            allocations: Arc::new(Semaphore::new(env_capacity(
                "KONAE_FUNCTIONS_INSTANCES",
                INSTANCES,
            ))),
            app_slots: env_capacity("KONAE_FUNCTIONS_APP_SLOTS", 2),
            protocol_failure: Arc::new(AtomicBool::new(false)),
            preparation_enabled: false,
            prepared_pins: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn has_runner(&self) -> bool {
        self.config.is_some()
    }

    pub(crate) fn app_slots(&self) -> usize {
        self.app_slots
    }

    pub(super) fn preparation_enabled(&self) -> bool {
        self.preparation_enabled
    }

    pub(super) fn preparation_runner(&self) -> Option<(&Path, bool)> {
        self.config
            .as_ref()
            .map(|config| (config.executable.as_path(), config.wasm))
    }

    pub(crate) fn retain_prepared(&self, reference: &str, pin: PreparedPin) {
        self.prepared_pins.lock().unwrap().insert(reference.to_owned(), Some(PreparedRelease { last_used: Instant::now(), pin: Arc::new(Mutex::new(pin)) }));
    }

    pub(crate) fn block_preparation(&self, reference: &str) {
        self.prepared_pins.lock().unwrap().insert(reference.to_owned(), None);
    }

    #[cfg(test)]
    pub(crate) fn debug_state(&self) -> String {
        let state = self.state.lock().unwrap();
        let slots = state
            .slots
            .iter()
            .map(|(key, slot)| {
                let worker = match slot.allocation.try_lock() {
                    Ok(guard) => guard
                        .worker
                        .as_ref()
                        .map(|worker| {
                            format!(
                                "worker pid={:?} synchronized={}",
                                worker.pid(),
                                worker.is_synchronized()
) }).unwrap_or_else(|| "no worker".into()), Err(_) => "worker mutex held".into(), };
                format!("{key}: pins={} {worker}", slot.pins.load(Ordering::SeqCst)) }).collect::<Vec<_>>();
        format!(
            "slots={slots:?} admission={} active={} allocations={}",
            self.admission.available_permits(),
            self.active.available_permits(),
            self.allocations.available_permits()
        )
    }

    pub fn from_env() -> anyhow::Result<Self> {
        env_capacity_result("KONAE_FUNCTIONS_INSTANCES", INSTANCES)?;
        env_capacity_result("KONAE_FUNCTIONS_APP_SLOTS", 2)?;
        env_capacity_result("KONAE_FUNCTIONS_ADMISSION", ADMISSION)?;
        env_capacity_result("KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION", DEPLOYMENT_ADMISSION)?;
        kernel_environment::create()
    }

    fn checked_config(&self, budget: &Budget) -> Result<&Config, String> {
        let config = self.config.as_ref().ok_or("function.runner-unavailable")?;
        check(budget)?;
        if self.protocol_failure.load(Ordering::SeqCst) {
            return Err("worker_protocol_mismatch".into());
        }
        Ok(config)
    }

    pub(crate) fn admit(&self, deployment: &str, budget: &Budget) -> Result<Admission, String> {
        self.checked_config(budget)?;
        let global = self.admission.clone().try_acquire_owned().map_err(|_| "queue_full".to_owned())?;
        let capacity = {
            let mut limits = self.deployment_capacity.lock().unwrap();
            limits.retain(|_, limit| limit.strong_count() > 0);
            if let Some(limit) = limits.get(deployment).and_then(Weak::upgrade) {
                limit
            } else {
                let limit = Arc::new(DeploymentCapacity {
                    admission: Arc::new(Semaphore::new(env_capacity(
                        "KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION",
                        DEPLOYMENT_ADMISSION,
                    ))),
                    workers: Arc::new(Semaphore::new(self.app_slots)),
                });
                limits.insert(deployment.to_owned(), Arc::downgrade(&limit));
                limit } };
        let Ok(deployment) = capacity.admission.clone().try_acquire_owned() else { return Err("queue_full".into()); };
        Ok(Admission { _global: global, _deployment: deployment, capacity })
    }

    #[cfg(test)]
    async fn lease(self: &Arc<Self>, key: String, budget: &Budget) -> Result<Lease, String> {
        let deployment = key.split(':').next().unwrap_or(&key).to_owned();
        self.lease_admitted(key, budget, self.admit(&deployment, budget)?).await
    }

    pub(crate) async fn lease_admitted(
        self: &Arc<Self>,
        key: String,
        budget: &Budget,
        admission: Admission,
    ) -> Result<Lease, String> {
        let config = self.checked_config(budget)?.clone();
        let app = key.split(':').next().unwrap_or(&key);
        let prepared_pin = match self.prepared_pins.lock().unwrap().get_mut(app) {
            Some(None) => return Err("function.runner-unavailable".into()),
            Some(Some(release)) => {
                release.last_used = Instant::now();
                Some(release.pin.clone())
            }
            None => None,
        };
        let capacity = admission.capacity.clone();
        let app_worker = wait(budget, capacity.workers.clone().acquire_owned())
.await?.map_err(|_| "worker_failed")?;
        let reservation = self.reserve(key, budget).await?;
        self.start_reaper();
        let allocation = wait(budget, reservation.0.allocation.clone().lock_owned()).await?;
        check(budget)?;
        Ok(Lease {
            allocation,
            _reservation: reservation,
            _app_worker: app_worker,
            _capacity: capacity,
            active: None,
            active_limit: self.active.clone(),
            _admission: Some(admission),
            config,
            prepared_pin,
            progress: Arc::new(Mutex::new(RunProgress::default())),
            protocol_failure: self.protocol_failure.clone(),
        })
    }

    pub(crate) async fn release_changed(&self, app: &str, version: &str) {
        let retired = self.state.lock().unwrap().slots.extract_if(|key, _| {
            key.strip_prefix(app).and_then(|tail| tail.strip_prefix(':'))
                .and_then(|key| key.split_once(':').map(|(version, _)| version))
.is_some_and(|installed| installed != version) }).map(|(_, slot)| slot).collect();
        retire_slots(retired).await;
    }

    pub(crate) async fn close_idle_resources(&self, idle: Duration) {
        // Keep explicit preparation failures blocked. A missing cached component
        // is rebuilt by the normal verified bundle path on the next invocation.
        self.prepared_pins.lock().unwrap().retain(|_, release| {
            release.as_ref().is_none_or(|entry| {
                Arc::strong_count(&entry.pin) > 1 || entry.last_used.elapsed() < idle
            })
        });
        let retired = self.state.lock().unwrap().slots.extract_if(|_, slot| {
            slot.pins.load(Ordering::SeqCst) == 0 && slot.last_used.lock().unwrap().elapsed() >= idle
        }).map(|(_, slot)| slot).collect();
        retire_slots(retired).await;
    }

    pub(crate) async fn release_app(&self, app: &str) {
        self.prepared_pins.lock().unwrap().remove(app);
        let retired = self.state.lock().unwrap().slots.extract_if(|key, _| {
            key.strip_prefix(app).is_some_and(|tail| tail.is_empty() || tail.starts_with([':', '#']))
        }).map(|(_, slot)| slot).collect();
        retire_slots(retired).await;
    }

    async fn reserve(&self, key: String, budget: &Budget) -> Result<Reservation, String> {
        let deployment = deployment_of(&key);
        let same_function = format!("{key}#");
        let first_until = Instant::now() + FIRST_SLOT_WAIT;
        loop {
            let changed = self.slots_changed.notified();
            let decision = {
                let mut state = self.state.lock().unwrap();
                check(budget)?;
                let mut app_slots = 0;
                let mut expanding = false;
                for (candidate, slot) in &state.slots {
                    if candidate == &key || candidate.starts_with(&same_function) {
                        if slot.pins.load(Ordering::SeqCst) == 0 {
                            slot.pins.fetch_add(1, Ordering::SeqCst);
                            return Ok(Reservation(slot.clone(), self.slots_changed.clone()));
                        }
                        expanding = true;
                    }
                    app_slots += usize::from(deployment_of(candidate) == deployment);
                }
                let app_full = app_slots >= self.app_slots;
                if !app_full && let Ok(allocation) = self.allocations.clone().try_acquire_owned() {
                    let slot = Arc::new(Slot {
                        allocation: Arc::new(AsyncMutex::new(WorkerAllocation {
                            worker: None,
                            allocation: Some(allocation),
                            changed: self.slots_changed.clone(),
                        })),
                        pins: AtomicUsize::new(1),
                        last_used: Mutex::new(Instant::now()),
                    });
                    state.insert_slot(&key, slot.clone());
                    return Ok(Reservation(slot, self.slots_changed.clone()));
                }
                state.replacement(deployment, app_full, expanding, first_until).map(|victim| {
                    if victim == key || victim.starts_with(&same_function) {
                        let slot = state.slots[&victim].clone();
                        slot.pins.fetch_add(1, Ordering::SeqCst);
                        return (Reservation(slot, self.slots_changed.clone()), None);
                    }
                    let slot = state.slots.remove(&victim).unwrap();
                    // Publish the new reservation before shutdown so a concurrent request
                    // sees the first slot. Keep its permit and pin until the old worker exits.
                    let old = slot.allocation.try_lock().expect("idle slot is unlocked").worker.take();
                    slot.pins.fetch_add(1, Ordering::SeqCst);
                    state.insert_slot(&key, slot.clone());
                    (Reservation(slot, self.slots_changed.clone()), old)
                })
            };
            match decision {
                Ok((reservation, Some(mut old))) => {
                    return wait(
                        budget,
                        tokio::task::spawn_blocking(move || {
                            let _ = old.shutdown();
                            drop(old);
                            reservation
                        }),
                    )
                    .await?
                    .map_err(|_| "worker_failed".to_owned());
                }
                Ok((reservation, None)) => return Ok(reservation),
                Err(Some(retry)) => {
                    let _ = wait(budget, tokio::time::timeout_at(retry.into(), changed)).await?;
                }
                Err(None) => wait(budget, changed).await?,
            }
        }
    }

    fn start_reaper(self: &Arc<Self>) {
        let mut state = self.state.lock().unwrap();
        if state.reaper_running || state.slots.is_empty() {
            return;
        }
        state.reaper_running = true;
        let weak = Arc::downgrade(self);
        let interval = self.idle.clamp(Duration::from_millis(1), Duration::from_millis(100));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let Some(runtime) = weak.upgrade() else {
                    return;
                };
                let (retired, empty) = {
                    let mut state = runtime.state.lock().unwrap();
                    let retired = state.slots.extract_if(|_, slot| {
                        slot.pins.load(Ordering::SeqCst) == 0
                            && slot.last_used.lock().unwrap().elapsed() >= runtime.idle
                    }).map(|(_, slot)| slot).collect();
                    let empty = state.slots.is_empty();
                    if empty {
                        state.reaper_running = false;
                    }
                    (retired, empty) };
                drop(runtime);
                retire_slots(retired).await;
                if empty {
                    return;
                }
            }
        });
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.allocation.worker.take();
        }
    }
}

impl Lease {
    pub(crate) fn take_admission(&mut self) -> Option<Admission> {
        self._admission.take()
    }

    pub fn is_cold(&self) -> bool {
        self.allocation.worker.is_none()
    }

    pub fn progress(&self) -> Arc<Mutex<RunProgress>> {
        self.progress.clone()
    }

    #[cfg(test)]
    pub fn run(
        &mut self,
        function: &str,
        bundle_dir: &Path,
        input: Input,
        budget: &Budget,
        callback: &mut dyn FnMut(&str, Value) -> Result<Value, String>,
    ) -> RunResult {
        let primary = bundle_dir.join(format!("{function}.mjs"));
        let source_path = if primary.exists() {
            primary } else { bundle_dir.join(format!("{function}.js")) };
        let source = std::fs::read_to_string(source_path).unwrap_or_default();
        let bundles = BTreeMap::from([(function.to_owned(), source)]);
        self.run_inner(function, &bundles, input, None, budget, &mut |op, args| callback(op, args).map(Into::into))
    }

    pub(crate) fn run_stream(
        &mut self,
        function: &str,
        bundles: &BTreeMap<String, String>,
        input: Input,
        body: Arc<dyn RequestBody>,
        resources: Option<&dyn InvocationResources>,
        budget: &Budget,
        callback: &mut dyn FnMut(&str, Value) -> Result<konae_functions_executor::OperationOutput, String>,
    ) -> RunResult {
        self.run_inner(
            function,
            bundles,
            input,
            Some((body, resources)),
            budget,
            callback,
        )
    }

    fn run_inner(
        &mut self,
        function: &str,
        bundles: &BTreeMap<String, String>,
        input: Input,
        body: Option<(Arc<dyn RequestBody>, Option<&dyn InvocationResources>)>,
        budget: &Budget,
        callback: &mut dyn FnMut(&str, Value) -> Result<konae_functions_executor::OperationOutput, String>,
    ) -> RunResult {
        let cold = self.is_cold();
        let mut initialization = Duration::ZERO;
        let mut execution = Duration::ZERO;
        let output = (|| {
            while self.active.is_none() {
                check(budget).map_err(WorkerError::new)?;
                match self.active_limit.clone().try_acquire_owned() {
                    Ok(permit) => self.active = Some(permit),
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
            check(budget).map_err(WorkerError::new)?;
            if cold && self.protocol_failure.load(Ordering::SeqCst) {
                return Err(WorkerError::new("worker_protocol_mismatch").into());
            }
            if cold {
                let started = Instant::now();
                {
                    let mut progress = self.progress.lock().unwrap();
                    progress.cold = true;
                    progress.initialization_started = Some(started);
                }
                let spawned = if self.config.wasm {
                    Worker::spawn_prepared_with_policy(
                        &self.config.executable,
                        preparation::configuration()?
                            .ok_or_else(|| anyhow::anyhow!("The Wasm preparer is missing"))?
                            .prepared_bundles(bundles, self.prepared_pin.clone())?,
                        budget,
                        WorkerLimits::default(),
                        self.config.policy.clone(),
                    )
                } else {
                    Worker::spawn_with_policy(
                        &self.config.executable,
                        bundles,
                        budget,
                        WorkerLimits::default(),
                        self.config.policy.clone(),
) };
                initialization = started.elapsed();
                match spawned {
                    Ok(worker) => self.allocation.worker = Some(worker),
                    Err(error) => {
                        if konae_functions_executor::error_code(&error)
                            == "worker_protocol_mismatch" { self.protocol_failure.store(true, Ordering::SeqCst);
                        }
                        return Err(error);
                    }
                }
            }
            check(budget).map_err(WorkerError::new)?;
            let started = Instant::now();
            self.progress.lock().unwrap().execution_started = Some(started);
            let worker = self.allocation.worker.as_mut().unwrap();
            let result = match body {
                Some((body, resources)) => {
                    worker.invoke_streaming(function, input, body, resources, budget, callback)
                }
                None => worker.invoke_with(function, input, budget, &mut |op, args| {
                    callback(op, args).map(konae_functions_executor::OperationOutput::into_value)
                }),
            };
            execution = started.elapsed();
            let output = result?;
            check(budget).map_err(WorkerError::new)?;
            Ok(output) })();
        self.progress.lock().unwrap().finished = Some(Instant::now());
        let reusable_failure = output.as_ref().is_err_and(|error| {
            let code = konae_functions_executor::error_code(error);
            let worker_is_synchronized = self.allocation.worker.as_ref().is_some_and(Worker::is_synchronized);
            let terminal = matches!(
                code,
                "worker_failed"
                    | "worker_initialization_failed"
                    | "worker_protocol_error"
                    | "worker_protocol_mismatch"
                    | "worker_memory_limit"
                    | "worker_pipe_failed"
                    | "sandbox_unavailable"
                    | "containment_unavailable"
                    | "containment_cleanup_failed" | "invalid_response" | "pending_work");
            worker_is_synchronized && !terminal });
        if output.is_err() && !reusable_failure {
            if let Some(mut worker) = self.allocation.worker.take() {
                let _ = worker.shutdown();
            }
        }
        RunResult {
            output,
            initialization,
            execution,
            cold,
        }
    }
}

fn env_capacity(name: &str, default: usize) -> usize {
    env_capacity_result(name, default).unwrap_or(default)
}

fn env_capacity_result(name: &str, default: usize) -> anyhow::Result<usize> {
    let value = match crate::optional_env(name)? {
        Some(value) => value.parse::<usize>()
            .map_err(|_| anyhow::anyhow!("{name} must be an integer from 1 to 4096"))?,
        None => default,
    };
    anyhow::ensure!((1..=4096).contains(&value), "{name} must be an integer from 1 to 4096");
    Ok(value)
}

async fn retire_slots(slots: Vec<Arc<Slot>>) {
    if !slots.is_empty() {
        let _ = tokio::task::spawn_blocking(move || slots.into_iter().for_each(retire)).await;
    }
}

fn retire(slot: Arc<Slot>) {
    if let Some(mut worker) = slot.allocation.blocking_lock().worker.take() {
        let _ = worker.shutdown();
    }
}

fn check(budget: &Budget) -> Result<(), String> {
    budget.check().map_err(|error| {
        if budget.cancel().may_have_committed() {
            "mutation_outcome_unknown".to_owned()
        } else {
            error.code().to_owned()
        }
    })
}

async fn wait<T>(budget: &Budget, future: impl Future<Output = T>) -> Result<T, String> {
    check(budget)?;
    tokio::pin!(future);
    loop {
        tokio::select! {
            biased;
            result = &mut future => { check(budget)?; return Ok(result); }
            _ = async {
                let deadline = tokio::time::Instant::from_std(budget.deadline());
                let next_check = tokio::time::Instant::now() + Duration::from_millis(5);
                tokio::time::sleep_until(deadline.min(next_check)).await;
            } => check(budget)?,
        }
    }
}

pub(super) fn wasm_selected() -> bool {
    std::env::var("KONAE_FUNCTIONS_RUNNER_KIND").as_deref() != Ok("deno")
}

pub(super) fn runner_path(wasm: bool) -> Option<PathBuf> {
    let packaged = PathBuf::from(if wasm {
        "/usr/local/lib/konae/functions-runner-wasm" } else { "/usr/local/lib/konae/functions-runner-deno" });
    std::env::var_os("KONAE_FUNCTIONS_RUNNER")
        .map(PathBuf::from)
        .or_else(|| packaged.is_file().then_some(packaged))
}

mod kernel_environment {
    use super::*;

    pub(super) fn runner_kind(kind: Option<&str>) -> anyhow::Result<bool> {
        match kind {
            Some("wasm") | None => Ok(true),
            Some("deno") => Ok(false),
            Some(_) => anyhow::bail!("KONAE_FUNCTIONS_RUNNER_KIND must be deno or wasm"),
        }
    }

    pub(super) fn create() -> anyhow::Result<Runtime> {
        let kind = crate::optional_env("KONAE_FUNCTIONS_RUNNER_KIND")?;
        let wasm = runner_kind(kind.as_deref())?;
        let Some(executable) = runner_path(wasm) else {
            let mut runtime = Runtime::disabled();
            runtime.preparation_enabled = true;
            return Ok(runtime);
        };
        if !wasm {
            anyhow::ensure!(
                executable.is_absolute() && executable.is_file(),
                "KONAE_FUNCTIONS_RUNNER must name an absolute executable file");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                anyhow::ensure!(
                    executable.metadata()?.permissions().mode() & 0o111 != 0,
                    "KONAE_FUNCTIONS_RUNNER must be executable");
            }
        }
        let development = match crate::optional_env("KONAE_FUNCTIONS_DEVELOPMENT")?.as_deref() {
            Some("1") => true,
            Some("0") | None => false,
            Some(_) => anyhow::bail!("KONAE_FUNCTIONS_DEVELOPMENT must be 0 or 1"),
        };
        if development {
            let bind = std::env::var("KONAE_BIND").unwrap_or_else(|_| "127.0.0.1".into());
            anyhow::ensure!(
                matches!(bind.as_str(), "127.0.0.1" | "localhost" | "::1"),
                "KONAE_FUNCTIONS_DEVELOPMENT=1 requires a loopback KONAE_BIND");
        }
        let policy = if wasm {
            if development {
                MemoryPolicy::DevelopmentPolling
            } else {
                MemoryPolicy::Wasm
            }
        } else if development {
            MemoryPolicy::DevelopmentPolling
        } else if let Some(root) = std::env::var_os("KONAE_FUNCTIONS_CGROUP") {
            konae_functions_executor::validate_linux_worker_identity()
                .map_err(|_| anyhow::anyhow!("KONAE_FUNCTIONS_UID and KONAE_FUNCTIONS_GID must name a separate worker identity, and the Kernel must hold CAP_KILL, CAP_SETUID and CAP_SETGID"))?;
            let delegated_root = PathBuf::from(root);
            anyhow::ensure!(delegated_root.is_absolute(), "KONAE_FUNCTIONS_CGROUP must be absolute");
            konae_functions_executor::validate_linux_worker_containment(&delegated_root)
                .map_err(|error| anyhow::anyhow!("KONAE_FUNCTIONS_CGROUP must be a writable cgroup v2 subtree with memory, pids and cgroup.kill enabled: {error}"))?;
            MemoryPolicy::LinuxCgroup { delegated_root }
        } else {
            anyhow::bail!(
                "KONAE_FUNCTIONS_CGROUP is required when KONAE_FUNCTIONS_RUNNER is set, unless KONAE_FUNCTIONS_DEVELOPMENT=1"
) };
        let deadline = env_duration("KONAE_FUNCTIONS_TIMEOUT_MS", 1000)?;
        let idle = env_duration("KONAE_FUNCTIONS_IDLE_MS", 60_000)?;
        let mut runtime = Runtime::new(
            Some(Config {
                executable,
                policy,
                wasm,
            }),
            deadline,
            idle,
        );
        runtime.preparation_enabled = true;
        Ok(runtime)
    }

    fn env_duration(name: &str, default: u64) -> anyhow::Result<Duration> {
        let milliseconds = match crate::optional_env(name)? {
            Some(value) => value.parse::<u64>()
                .map_err(|_| anyhow::anyhow!("{name} must be a positive millisecond count"))?,
            None => default,
        };
        anyhow::ensure!(milliseconds > 0 && milliseconds <= 86_400_000, "{name} must be between 1 and 86400000");
        Ok(Duration::from_millis(milliseconds))
    }
}
#[cfg(test)]
mod environment_tests {
    use super::kernel_environment::runner_kind;

    #[test]
    fn runner_kind_defaults_to_wasm_and_rejects_unknown_values() {
        assert_eq!(runner_kind(None).unwrap(), true);
        assert_eq!(runner_kind(Some("deno")).unwrap(), false);
        assert_eq!(runner_kind(Some("wasm")).unwrap(), true);
        assert!(runner_kind(Some("other")).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn release_change_keeps_workers_for_the_installed_version() {
        let runtime = runtime(Duration::from_secs(60));
        let budget = Budget::new(Duration::from_secs(2));
        let old = "app:build-a:digest-a";
        let installed = "app:build-b:digest-b";
        let neighbor = "neighbor:build-a:digest-a";
        for key in [old, installed, neighbor] {
            drop(runtime.lease(key.to_owned(), &budget).await.unwrap());
        }
        runtime.release_changed("app", "build-b").await;
        let state = runtime.state.lock().unwrap();
        assert!(!state.slots.contains_key(old));
        assert!(state.slots.contains_key(installed));
        assert!(state.slots.contains_key(neighbor));
    }

    #[tokio::test]
    async fn a_refused_startup_release_blocks_only_that_app() {
        let runtime = runtime(Duration::from_secs(60));
        let budget = Budget::new(Duration::from_secs(2));
        runtime.block_preparation("refused");
        let refused = "refused:version:server-digest";
        assert_eq!(runtime.lease(refused.into(), &budget).await.err().as_deref(), Some("function.runner-unavailable"));
        assert!(runtime.lease("other:version:server-digest".into(), &budget).await.is_ok());
        runtime.retain_prepared("refused", PreparedPin::default());
        assert!(runtime.lease(refused.into(), &budget).await.is_ok());
    }

    fn runtime(idle: Duration) -> Arc<Runtime> {
        Arc::new(Runtime::configured(
            PathBuf::from("/nonexistent/konae-worker"),
            MemoryPolicy::DevelopmentPolling,
            Duration::from_secs(2),
            idle,
        ))
    }
    fn budget() -> Budget {
        Budget::new(Duration::from_secs(5))
    }
    async fn eventually(mut condition: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }).await.expect("condition did not become true");
    }
    fn small_pool() -> Arc<Runtime> {
        let mut pool = runtime(Duration::from_secs(60));
        Arc::get_mut(&mut pool).unwrap().allocations = Arc::new(Semaphore::new(2));
        pool
    }

    #[tokio::test]
    async fn concurrent_cold_reservations_preserve_the_other_recent_deployment() {
        let pool = small_pool();
        for app in ["first:v:hash", "second:v:hash"] {
            drop(pool.lease(app.into(), &budget()).await.unwrap());
        }
        let first = pool.lease("incoming:v:hash".into(), &budget()).await.unwrap();
        let other_pool = pool.clone();
        let next =
            tokio::spawn(async move { other_pool.lease("incoming:v:hash".into(), &budget()).await.unwrap() });
        eventually(|| pool.admission.available_permits() == ADMISSION - 2).await;
        assert!(!next.is_finished());
        assert!(pool.state.lock().unwrap().slots.contains_key("second:v:hash"));
        let original = first._reservation.0.clone();
        drop(first);
        let reused = next.await.unwrap();
        assert!(Arc::ptr_eq(&original, &reused._reservation.0));
        assert_eq!(pool.allocations.available_permits(), 0);
    }

    #[tokio::test]
    async fn first_slot_reclaims_a_spare_before_an_older_single_worker() {
        let pool = runtime(Duration::from_secs(60));
        for n in 0..INSTANCES - 2 {
            drop(pool.lease(format!("quiet-{n}:v:hash"), &budget()).await.unwrap());
        }
        let busy = pool.lease("hot:v:hash".into(), &budget()).await.unwrap();
        drop(pool.lease("hot:v:hash".into(), &budget()).await.unwrap());
        let incoming = pool.lease("new:v:hash".into(), &budget()).await.unwrap();
        let state = pool.state.lock().unwrap();
        assert_eq!(state.slots.len(), INSTANCES);
        assert!(state.slots.contains_key("quiet-0:v:hash"));
        assert!(!state.slots.contains_key("hot:v:hash#1"));
        assert!(!Arc::ptr_eq(&busy._reservation.0, &incoming._reservation.0));
    }

    #[tokio::test]
    async fn expansion_can_reclaim_an_idle_slot_and_respects_the_request_deadline() {
        let pool = small_pool();
        let first = pool.lease("a:v:hash".into(), &budget()).await.unwrap();
        drop(pool.lease("b:v:hash".into(), &budget()).await.unwrap());
        let short = Budget::new(Duration::from_millis(20));
        let result = pool.lease("a:v:hash".into(), &short).await;
        assert_eq!(result.err().as_deref(), Some("deadline_exceeded"));
        assert_eq!(pool.admission.available_permits(), ADMISSION - 1);
        assert!(pool.state.lock().unwrap().slots.contains_key("b:v:hash"));
        let second = pool.lease("a:v:hash".into(), &budget()).await.unwrap();
        assert!(!Arc::ptr_eq(&first._reservation.0, &second._reservation.0));
        assert!(!pool.state.lock().unwrap().slots.contains_key("b:v:hash"));
        drop((first, second));
        assert_eq!(pool.admission.available_permits(), ADMISSION);
    }

    #[tokio::test]
    async fn a_cancelled_expansion_leaves_both_deployments_usable() {
        let pool = small_pool();
        let first = pool.lease("a:v:hash".into(), &budget()).await.unwrap();
        drop(pool.lease("b:v:hash".into(), &budget()).await.unwrap());
        let waiting_pool = pool.clone();
        let task = tokio::spawn(async move { waiting_pool.lease("a:v:hash".into(), &budget()).await });
        eventually(|| pool.admission.available_permits() == ADMISSION - 2).await;
        task.abort();
        assert!(task.await.is_err());
        let second = pool.lease("b:v:hash".into(), &budget()).await.unwrap();
        assert_eq!(pool.admission.available_permits(), ADMISSION - 2);
        drop((first, second));
        assert_eq!(pool.admission.available_permits(), ADMISSION);
    }

    #[tokio::test]
    async fn a_first_reservation_only_waits_briefly_for_a_busy_spare() {
        let mut pool = runtime(Duration::from_secs(60));
        Arc::get_mut(&mut pool).unwrap().allocations = Arc::new(Semaphore::new(3));
        drop(pool.lease("one:v:hash".into(), &budget()).await.unwrap());
        let a = pool.lease("two:v:hash".into(), &budget()).await.unwrap();
        let b = pool.lease("two:v:hash".into(), &budget()).await.unwrap();
        let before = Instant::now();
        let c = pool.lease("three:v:hash".into(), &budget()).await.unwrap();
        assert!(before.elapsed() >= FIRST_SLOT_WAIT);
        assert!(!pool.state.lock().unwrap().slots.contains_key("one:v:hash"));
        drop((a, b, c));
    }

    #[tokio::test]
    async fn replacing_a_version_at_the_deployment_cap_never_retires_another_app() {
        let mut pool = small_pool();
        Arc::get_mut(&mut pool).unwrap().app_slots = 1;
        drop(pool.lease("ab:v1:hash".into(), &budget()).await.unwrap());
        drop(pool.lease("a:v1:hash".into(), &budget()).await.unwrap());
        let _updated = pool.lease("a:v2:hash".into(), &budget()).await.unwrap();
        let state = pool.state.lock().unwrap();
        assert!(state.slots.contains_key("ab:v1:hash"));
        assert!(!state.slots.contains_key("a:v1:hash"));
        assert!(state.slots.contains_key("a:v2:hash"));
    }

    #[tokio::test]
    #[ignore = "requires KONAE_TEST_FUNCTION_WORKER and starts real child processes"]
    async fn real_worker_replacement_cannot_reuse_another_deployments_process() {
        let fixture = Fixture::new();
        prepare_fixture(&fixture);
        let mut pool = real_runtime(Duration::from_secs(60));
        Arc::get_mut(&mut pool).unwrap().allocations = Arc::new(Semaphore::new(1));
        let (first, original) = run(&pool, "one:v:hash", &fixture.0, "alice", "").await;
        assert_eq!(first.output.unwrap().body, "1:alice");
        let (second, replacement) = run(&pool, "two:v:hash", &fixture.0, "bob", "").await;
        assert!(second.cold);
        assert_eq!(second.output.unwrap().body, "1:bob");
        assert_ne!(original, replacement);
        assert!(!alive(original.unwrap()));
        assert!(alive(replacement.unwrap()));
        assert_eq!(pool.allocations.available_permits(), 0);
        pool.release_app("two").await;
        assert!(!alive(replacement.unwrap()));
        assert_eq!(pool.allocations.available_permits(), 1);
    }

    #[test]
    #[ignore = "requires KONAE_TEST_FUNCTION_WORKER and starts real child processes"]
    fn real_worker_cancelled_replacement_keeps_the_permit_until_shutdown() {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        executor.block_on(async {
            let fixture = Fixture::new();
            prepare_fixture(&fixture);
            let mut pool = real_runtime(Duration::from_secs(60));
            Arc::get_mut(&mut pool).unwrap().allocations = Arc::new(Semaphore::new(1));
            let (first, original) = run(&pool, "one:v:hash", &fixture.0, "alice", "").await;
            assert_eq!(first.output.unwrap().body, "1:alice");
            let pid = original.unwrap();

            // Hold the only blocking thread so shutdown cannot finish before cancellation.
            let (ready, started) = tokio::sync::oneshot::channel();
            let (resume, paused) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                ready.send(()).unwrap();
                paused.recv_timeout(Duration::from_secs(10)).unwrap();
            });
            started.await.unwrap();
            let other = pool.clone();
            let pending = tokio::spawn(async move { other.lease("two:v:hash".into(), &budget()).await });
            eventually(|| pool.state.lock().unwrap().slots.contains_key("two:v:hash")).await;
            pending.abort();
            assert!(pending.await.is_err());
            assert!(alive(pid));
            assert_eq!(pool.admission.available_permits(), ADMISSION);
            assert_eq!(pool.allocations.available_permits(), 0);
            let reserved = pool.state.lock().unwrap().slots["two:v:hash"].clone();
            assert_eq!(reserved.pins.load(Ordering::SeqCst), 1);

            resume.send(()).unwrap();
            blocker.await.unwrap();
            let next = pool.lease("two:v:hash".into(), &budget()).await.unwrap();
            assert!(Arc::ptr_eq(&reserved, &next._reservation.0));
            assert!(next.is_cold());
            assert!(!alive(pid));
            drop((next, reserved));
            pool.release_app("two").await;
            assert_eq!(pool.allocations.available_permits(), 1);
        });
    }

    fn input(actor: &str, path: &str) -> Input {
        Input {
            url: format!("https://function.invalid/{path}"),
            method: "GET".into(),
            headers: vec![],
            body: vec![],
            body_len: 0,
            actor: actor.into(),
            operations: vec![],
        }
    }

    #[tokio::test]
    async fn disabled_and_expired_requests_create_no_slots_or_tasks() {
        let disabled = Arc::new(Runtime::disabled());
        assert_eq!(disabled.lease("a".into(), &budget()).await.err().unwrap(), "function.runner-unavailable");
        assert!(disabled.state.lock().unwrap().slots.is_empty());
        assert!(!disabled.state.lock().unwrap().reaper_running);
        let runtime = runtime(Duration::from_secs(60));
        assert_eq!(runtime.lease("a".into(), &Budget::new(Duration::ZERO)).await.err().unwrap(), "deadline_exceeded");
        assert!(runtime.state.lock().unwrap().slots.is_empty());
        assert!(!runtime.state.lock().unwrap().reaper_running);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires KONAE_TEST_LEGACY_FUNCTION_WORKER pointing to the frozen IPC v1 runner"]
    async fn legacy_runner_mismatch_is_reaped_and_latched_without_retry() {
        let executable = PathBuf::from(std::env::var_os("KONAE_TEST_LEGACY_FUNCTION_WORKER").unwrap());
        let runtime = Arc::new(Runtime::configured(
            executable.clone(),
            MemoryPolicy::DevelopmentPolling,
            Duration::from_secs(5),
            Duration::from_secs(60),
        ));
        let root = std::env::temp_dir().join(format!("konae-worker-abi-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("orders.mjs"), "throw new Error('bundle must not execute')").unwrap();
        let first_budget = budget();
        let admission = runtime.admit("a", &first_budget).unwrap();
        let lease = runtime.lease_admitted("a:orders".into(), &first_budget, admission).await.unwrap();
        let run_budget = budget();
        let run_root = root.clone();
        let (lease, result) = tokio::task::spawn_blocking(move || {
            let mut lease = lease;
            let result = lease.run("orders", &run_root, input("alice", "orders"), &run_budget, &mut |_, _| Ok(Value::Null));
            (lease, result) }).await.unwrap();
        assert_eq!(konae_functions_executor::error_code(result.output.as_ref().unwrap_err()), "worker_protocol_mismatch");
        assert!(lease.is_cold());
        drop(lease);
        assert_eq!(runtime.admit("a", &budget()).unwrap_err(), "worker_protocol_mismatch");
        let output = std::process::Command::new("ps").args(["-axo", "pid=,ppid=,command="]).output().unwrap();
        let ppid = std::process::id().to_string();
        let command = String::from_utf8_lossy(&output.stdout);
        assert!(!command.lines().any(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            fields.get(1) == Some(&ppid.as_str())
                && line.contains(executable.to_str().unwrap()) && line.contains("--function-worker") }));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn leases_obey_per_deployment_pool_cap() {
        let runtime = runtime(Duration::from_secs(60));
        let other_app = runtime.lease("other:orders".into(), &budget()).await.unwrap();
        drop(other_app);
        let first = runtime.lease("app:orders".into(), &budget()).await.unwrap();
        let second = runtime.lease("app:orders".into(), &budget()).await.unwrap();
        let waiting_runtime = runtime.clone();
        let deadline = Budget::new(Duration::from_millis(80));
        let waiting = tokio::spawn(async move { waiting_runtime.lease("app:orders".into(), &deadline).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished(), "third request should queue at the app cap");
        {
            let state = runtime.state.lock().unwrap();
            let app_slots = state.slots.keys().filter(|key| key.as_str() == "app:orders" || key.starts_with("app:orders#")).count();
            assert_eq!(app_slots, 2);
            assert!(state.slots.contains_key("other:orders"));
        }
        assert_eq!(waiting.await.unwrap().err().unwrap(), "deadline_exceeded");
        assert!(runtime.state.lock().unwrap().slots.contains_key("other:orders"));
        assert!(first.is_cold() && second.is_cold());
    }

    #[tokio::test]
    async fn an_unread_body_lease_does_not_hold_an_active_permit() {
        let runtime = runtime(Duration::from_secs(60));
        let available = runtime.active.available_permits();
        let lease = runtime.lease("app:orders".into(), &budget()).await.unwrap();
        assert_eq!(runtime.active.available_permits(), available);
        drop(lease);
        assert_eq!(runtime.active.available_permits(), available);
    }

    #[tokio::test]
    async fn the_next_app_waiter_sees_the_returned_execution_permit() {
        use std::task::{Context, Wake, Waker};

        struct Waiter {
            active: Arc<Semaphore>,
            woke: AtomicBool,
        }
        impl Wake for Waiter {
            fn wake(self: Arc<Self>) {
                assert_eq!(self.active.available_permits(), 1);
                self.woke.store(true, Ordering::SeqCst);
            }
        }

        let mut pool = runtime(Duration::from_secs(60));
        let config = Arc::get_mut(&mut pool).unwrap();
        config.app_slots = 1;
        config.active = Arc::new(Semaphore::new(1));
        let mut lease = pool.lease("app:v:hash".into(), &budget()).await.unwrap();
        lease.active = Some(pool.active.clone().try_acquire_owned().unwrap());

        let waiter = Arc::new(Waiter { active: pool.active.clone(), woke: AtomicBool::new(false) });
        let waker = Waker::from(waiter.clone());
        let mut next = Box::pin(lease._capacity.workers.clone().acquire_owned());
        assert!(next.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
        drop(lease);
        assert!(waiter.woke.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn request_admission_outlives_the_worker_lease() {
        let runtime = runtime(Duration::from_secs(60));
        let mut lease = runtime.lease("app:orders".into(), &budget()).await.unwrap();
        let admission = lease.take_admission().unwrap();
        drop(lease);
        assert_eq!(runtime.admission.available_permits(), ADMISSION - 1);
        assert!(runtime.state.lock().unwrap().slots["app:orders"].pins.load(Ordering::SeqCst) == 0);
        drop(admission);
        assert_eq!(runtime.admission.available_permits(), ADMISSION);
    }

    #[tokio::test]
    async fn same_deployment_queues_a_third_until_a_worker_is_free() {
        let runtime = runtime(Duration::from_secs(60));
        let held = runtime.lease("a".into(), &budget()).await.unwrap();
        let second = runtime.lease("a".into(), &budget()).await.unwrap();
        let waiting_runtime = runtime.clone();
        let waiting_budget = budget();
        let waiting = tokio::spawn(async move { waiting_runtime.lease("a".into(), &waiting_budget).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished(), "third request should queue at the app cap");
        assert_eq!(runtime.admission.available_permits(), ADMISSION - 3);
        drop(held);
        let third = tokio::time::timeout(Duration::from_secs(1), waiting)
.await.expect("queued request should wake when a pin is released").unwrap().unwrap();
        assert_eq!(runtime.state.lock().unwrap().slots.len(), 2);
        assert!(second.is_cold());
        assert!(third.is_cold());
    }

    #[tokio::test]
    async fn a_released_worker_goes_to_the_first_waiter() {
        use std::{future::Future, task::{Context, Waker}};

        let runtime = runtime(Duration::from_secs(60));
        let budget = budget();
        let first = runtime.lease("a".into(), &budget).await.unwrap();
        let second = runtime.lease("a".into(), &budget).await.unwrap();
        let mut oldest = Box::pin(runtime.lease("a".into(), &budget));
        let mut context = Context::from_waker(Waker::noop());
        assert!(oldest.as_mut().poll(&mut context).is_pending());

        drop(first);
        let mut newcomer = Box::pin(runtime.lease("a".into(), &budget));
        assert!(newcomer.as_mut().poll(&mut context).is_pending());
        let oldest = oldest.await.unwrap();
        assert!(newcomer.as_mut().poll(&mut context).is_pending());

        drop(oldest);
        let next = newcomer.await.unwrap();
        assert_eq!(runtime.state.lock().unwrap().slots.len(), 2);
        drop((next, second));
    }

    #[tokio::test]
    async fn cancelling_the_first_waiter_does_not_hold_the_queue() {
        use std::{future::Future, task::{Context, Waker}};

        let runtime = runtime(Duration::from_secs(60));
        let budget = budget();
        let first = runtime.lease("a".into(), &budget).await.unwrap();
        let second = runtime.lease("a".into(), &budget).await.unwrap();
        let mut cancelled = Box::pin(runtime.lease("a".into(), &budget));
        let mut waiting = Box::pin(runtime.lease("a".into(), &budget));
        let mut context = Context::from_waker(Waker::noop());
        assert!(cancelled.as_mut().poll(&mut context).is_pending());
        assert!(waiting.as_mut().poll(&mut context).is_pending());
        drop(cancelled);
        drop(first);
        let next = waiting.await.unwrap();
        drop((next, second));
        assert_eq!(runtime.admission.available_permits(), ADMISSION);
    }

    #[tokio::test]
    async fn admission_is_bounded_and_released_with_its_permits() {
        let runtime = runtime(Duration::from_secs(60));
        let mut permits = (0..ADMISSION).map(|index| runtime.admit(&format!("app-{index}"), &budget()).unwrap()).collect::<Vec<_>>();
        assert_eq!(runtime.lease("b".into(), &budget()).await.err().unwrap(), "queue_full");
        permits.pop();
        assert_eq!(runtime.admission.available_permits(), 1);
        drop(permits);
        assert_eq!(runtime.admission.available_permits(), ADMISSION);
    }

    #[tokio::test]
    async fn one_deployment_cannot_consume_another_deployments_admission_slots() {
        let runtime = runtime(Duration::from_secs(60));
        let permits = (0..DEPLOYMENT_ADMISSION).map(|_| runtime.admit("busy", &budget()).unwrap()).collect::<Vec<_>>();
        assert_eq!(runtime.admit("busy", &budget()).err().unwrap(), "queue_full");
        assert!(runtime.admit("available", &budget()).is_ok());
        drop(permits);
        assert!(runtime.admit("busy", &budget()).is_ok());
    }

    #[test]
    fn ready_wait_needs_no_timer_and_checks_cancellation_after_acquisition() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(async {
            let budget = budget();
            assert_eq!(wait(&budget, std::future::ready(7)).await.unwrap(), 7);
            let permit = Arc::new(Semaphore::new(1));
            let result = wait(&budget, async {
                let acquired = permit.clone().acquire_owned().await.unwrap();
                budget.cancel();
                acquired
            }).await;
            assert_eq!(result.unwrap_err(), "cancelled");
            assert_eq!(permit.available_permits(), 1);
        });
    }

    #[tokio::test]
    async fn expired_and_cancelled_requests_do_not_reserve_workers() {
        let runtime = runtime(Duration::from_secs(60));
        let expired = Budget::until(Instant::now() - Duration::from_millis(1));
        assert_eq!(runtime.lease("a".into(), &expired).await.err().unwrap(), "deadline_exceeded");
        let cancelled = budget();
        cancelled.cancel();
        assert_eq!(runtime.lease("a".into(), &cancelled).await.err().unwrap(), "cancelled");
        assert!(runtime.state.lock().unwrap().slots.is_empty());
        assert_eq!(runtime.admission.available_permits(), ADMISSION);
    }

    #[tokio::test]
    async fn app_idle_close_preserves_busy_workers_and_preparation_failures() {
        let runtime = runtime(Duration::from_secs(60));
        let held = runtime.lease("busy".into(), &budget()).await.unwrap();
        runtime.block_preparation("blocked");
        runtime.close_idle_resources(Duration::ZERO).await;
        assert_eq!(runtime.state.lock().unwrap().slots.len(), 1);
        assert!(runtime.prepared_pins.lock().unwrap().contains_key("blocked"));
        drop(held);
        runtime.close_idle_resources(Duration::ZERO).await;
        assert!(runtime.state.lock().unwrap().slots.is_empty());
    }

    #[tokio::test]
    async fn idle_reaper_preserves_held_leases_then_stops_when_empty() {
        let runtime = runtime(Duration::from_millis(10));
        let held = runtime.lease("a".into(), &budget()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(runtime.state.lock().unwrap().slots.len(), 1);
        drop(held);
        eventually(|| !runtime.state.lock().unwrap().reaper_running).await;
        eventually(|| runtime.allocations.available_permits() == INSTANCES).await;
        assert!(runtime.state.lock().unwrap().slots.is_empty());
        let again = runtime.lease("a".into(), &budget()).await.unwrap();
        assert!(runtime.state.lock().unwrap().reaper_running);
        assert!(again.is_cold());
    }

    #[tokio::test]
    async fn spawn_failure_retains_initialization_progress_and_releases_worker() {
        let runtime = runtime(Duration::from_secs(60));
        let mut lease = runtime.lease("a".into(), &budget()).await.unwrap();
        let progress = lease.progress();
        let result = tokio::task::spawn_blocking(move || {
            let result = lease.run(
                "a",
                Path::new("/nonexistent"),
                input("alice", ""),
                &budget(),
                &mut |_, _| panic!("unexpected native callback"),
            );
            assert!(lease.is_cold());
            result }).await.unwrap();
        assert!(result.output.is_err());
        assert!(result.cold);
        let progress = progress.lock().unwrap();
        assert!(progress.cold);
        assert!(progress.initialization_started.is_some());
        assert!(progress.execution_started.is_none());
        assert!(progress.finished.is_some());
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("konae-runtime-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            std::fs::write(
                path.join("example.mjs"),
                r#"
let count = 0;
export function handle(request, context) {
    if (new URL(request.url).pathname === '/spin') while (true) {}
    if (new URL(request.url).pathname === '/fail') throw new Error('test failure');
    return new Response(`${++count}:${context.actor.userId}`);
}
"#,
).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn real_runtime(idle: Duration) -> Arc<Runtime> {
        let path = PathBuf::from(
            std::env::var_os("KONAE_TEST_FUNCTION_WORKER").expect("set KONAE_TEST_FUNCTION_WORKER to the built spike executable"));
        Arc::new(Runtime::configured(
            path,
            MemoryPolicy::DevelopmentPolling,
            Duration::from_secs(2),
            idle,
        ))
    }
    fn prepare_fixture(fixture: &Fixture) {
        if !wasm_selected() {
            return;
        }
        let source = std::fs::read_to_string(fixture.0.join("example.mjs")).unwrap();
        preparation::prepare_test_bundles(&BTreeMap::from([("example".into(), source)])).unwrap();
    }
    async fn run(
        runtime: &Arc<Runtime>,
        key: &str,
        directory: &Path,
        actor: &str,
        path: &str,
    ) -> (RunResult, Option<u32>) {
        run_with_budget(runtime, key, directory, actor, path, Duration::from_secs(5)).await
    }
    async fn run_with_budget(
        runtime: &Arc<Runtime>,
        key: &str,
        directory: &Path,
        actor: &str,
        path: &str,
        timeout: Duration,
    ) -> (RunResult, Option<u32>) {
        let budget = Budget::new(timeout);
        let mut lease = runtime.lease(key.to_owned(), &budget).await.unwrap();
        let directory = directory.to_owned();
        let input = input(actor, path);
        tokio::task::spawn_blocking(move || {
            let result = lease.run("example", &directory, input, &budget, &mut |_, _| { panic!("unexpected native callback") });
            let pid = lease.allocation.worker.as_ref().and_then(Worker::pid);
            (result, pid)
        })
        .await
        .unwrap()
    }
    fn alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    #[tokio::test]
    #[ignore = "requires KONAE_TEST_FUNCTION_WORKER and starts real child processes"]
    async fn real_worker_reuses_after_handler_error_and_idle_processes() {
        let fixture = Fixture::new();
        prepare_fixture(&fixture);
        let runtime = real_runtime(Duration::from_millis(200));
        let (first, pid) = run(&runtime, "app:v1:server-digest-a", &fixture.0, "alice", "").await;
        let response = first.output.unwrap();
        assert_eq!(response.body, "1:alice");
        assert!(first.cold);
        let pid = pid.unwrap();
        let (second, second_pid) = run(&runtime, "app:v1:server-digest-a", &fixture.0, "bob", "").await;
        assert_eq!(second.output.unwrap().body, "1:bob");
        assert!(!second.cold);
        assert_eq!(second_pid, Some(pid));
        let (spun, spin_pid) = run_with_budget(
            &runtime,
            "app:v1:server-digest-a",
            &fixture.0,
            "alice",
            "spin",
            Duration::from_millis(100),
).await;
        assert_eq!(konae_functions_executor::error_code(spun.output.as_ref().unwrap_err()), "deadline_exceeded");
        assert_eq!(spin_pid, Some(pid));
        let (after_spin, after_spin_pid) = run(&runtime, "app:v1:server-digest-a", &fixture.0, "carol", "").await;
        assert_eq!(after_spin.output.unwrap().body, "1:carol");
        assert_eq!(after_spin_pid, Some(pid));
        let (failed, failed_pid) = run(&runtime, "app:v1:server-digest-a", &fixture.0, "alice", "fail").await;
        let handler_failure = konae_functions_executor::error_code(failed.output.as_ref().unwrap_err());
        assert_eq!(handler_failure, "handler_error");
        let detail = konae_functions_executor::error_detail(failed.output.as_ref().unwrap_err()).unwrap();
        assert!(detail.len() <= 4096);
        assert!(!detail.contains("alice"));
        assert_eq!(failed_pid, Some(pid));
        assert!(alive(pid));
        let (recovered, recovered_pid) = run(&runtime, "app:v1:server-digest-a", &fixture.0, "alice", "").await;
        assert!(!recovered.cold);
        assert_eq!(recovered.output.unwrap().body, "1:alice");
        assert_eq!(recovered_pid, Some(pid));
        eventually(|| !alive(pid)).await;
        eventually(|| runtime.allocations.available_permits() == INSTANCES).await;
        assert!(!runtime.state.lock().unwrap().reaper_running);
    }

    #[tokio::test]
    #[ignore = "requires KONAE_TEST_FUNCTION_WORKER and starts real child processes"]
    async fn real_worker_new_version_and_lru_eviction_reap_before_replacement() {
        let fixture = Fixture::new();
        prepare_fixture(&fixture);
        let runtime = real_runtime(Duration::from_secs(60));
        let mut pids = Vec::new();
        for version in 0..2 {
            let (result, pid) = run(&runtime, &format!("app:example:v{version}"), &fixture.0, "alice", "").await;
            assert!(result.cold);
            let response = result.output.unwrap();
            assert_eq!(response.body, "1:alice");
            pids.push(pid.unwrap());
        }
        assert!(pids.iter().all(|pid| alive(*pid)));
        let (result, third_pid) = run(&runtime, "app:v2:server-digest-b", &fixture.0, "bob", "").await;
        assert!(result.cold);
        assert_eq!(result.output.unwrap().body, "1:bob");
        assert!(!alive(pids[0]));
        assert!(alive(pids[1]));
        let third_pid = third_pid.unwrap();
        runtime.release_changed("app", "v2").await;
        assert!(pids.iter().all(|pid| !alive(*pid)));
        assert!(alive(third_pid));
        drop(runtime);
        assert!(!alive(third_pid));
    }
}
