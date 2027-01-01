use crate::ActionDefinition;
use anyhow::Result;
use konae_backup::{civil_from_days as civil, parse_civil_day as parse_day};
#[cfg(test)]
use rusqlite::{Connection, params};
#[cfg(test)]
use serde_json::json;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant};

mod declaration;
mod function_latency;
mod query;
mod store;

pub use declaration::{Signal, check_signal_action, declaration};
pub use function_latency::{FunctionOutcome, FunctionTiming};
pub use query::{admin_call, compact_overview, read_signals, read_summary, read_usage, storage, validate_range};
#[cfg(test)]
use query::{read_accounts, retained_states};
use store::{BatchWrite, write};
pub use store::{Run, record_run, schedule_baseline, schedule_slots};
pub(crate) use store::{
    claim_cron, prepare_schedule_slot, record_cron, record_manual_schedule_run, replace,
    reset_restored_schedule_baseline, snapshot_for_export,
};
#[cfg(test)]
use store::{metric, open, prune, read_only};

#[derive(Clone, Debug)]
pub struct FunctionActionTiming {
    pub action: String,
    pub version: String,
    pub origin: String,
    pub duration: Duration,
    pub sqlite: Duration,
    pub rows_read: Option<u32>,
    pub rows_written: Option<u32>,
    pub reply_bytes: Option<u32>,
    pub error_code: Option<String>,
}

pub const USAGE_DATABASE: &str = "usage.sqlite";
pub const MAX_USAGE_DATABASE_BYTES: u64 = 128 * 1024 * 1024;
pub const USAGE_DAYS: i64 = 400;
pub const MAX_USAGE_ROWS: i64 = 100_000;
pub const MAX_SIGNALS: i64 = 50_000;
const MAX_METRIC_ROWS: i64 = 100_000;
const MAX_ACCOUNT_ROWS: i64 = 100_000;
const ACCOUNTS_PAGE: i64 = 20;
pub const MAX_SCHEDULED_RUNS: i64 = 10_000;
const SCHEDULED_PAGE: i64 = 500;
pub const MAX_SIGNAL_PROPERTIES: usize = 8;
const SIGNAL_ACTOR: &str = "actor";
pub const MAX_PROPERTY_BYTES: usize = 128;
const SIGNALS_PAGE: i64 = 100;
const QUEUE: usize = 16_384;
const BATCH: usize = 1_024;
const QUIET: Duration = Duration::from_millis(20);
const MAX_DELAY: Duration = Duration::from_millis(250);
const DURABLE_TELEMETRY_DELAY: Duration = Duration::from_secs(2);

/// None: write the batch now. Some(d): wait up to d for another message.
fn next_wait(now: Instant, opened: Instant) -> Option<Duration> {
    let left = (opened + MAX_DELAY).checked_duration_since(now)?;
    (!left.is_zero()).then(|| left.min(QUIET))
}
const DAY_MS: u64 = 86_400_000;
const MAX_FUNCTION_TRACE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FUNCTION_TRACE_READS: usize = 100;

pub enum Operation {
    Session,
    Action(String),
    Route(String, String),
    Upload,
    FileRead,
    Signup,
    Login,
    Refused(String),
    Notify(String),
    Call(String),
    PageView(String),
}

impl Operation {
    fn parts(self) -> (&'static str, String) {
        match self {
            Operation::Session => ("session", String::new()),
            Operation::Action(name) => ("action", name),
            Operation::Route(method, path) => ("route", format!("{method} {path}")),
            Operation::Upload => ("upload", String::new()),
            Operation::FileRead => ("file_read", String::new()),
            Operation::Signup => ("signup", String::new()),
            Operation::Login => ("login", String::new()),
            Operation::Refused(name) => ("refused", name),
            Operation::Notify(name) => ("notify", name),
            Operation::Call(name) => ("call", name),
            Operation::PageView(file) => ("page_view", file),
        }
    }
}

enum Message {
    Record { folder: PathBuf, generation: Option<uuid::Uuid>, at: u64, event: Box<Event> },
    Flush(SyncSender<()>),
}

enum Event {
    PageViews {
        name: String,
        total: i64,
    },
    Count {
        kind: &'static str,
        name: String,
    },
    Signal {
        name: String,
        properties: String,
        committed: Option<tokio::sync::oneshot::Sender<bool>>,
    },
    Execution {
        name: String,
        origin: String,
        outcome: String,
    },
    Account {
        account: String,
        kind: AccountKind,
    },
    #[cfg(test)]
    FunctionLatency(FunctionTiming),
    FunctionCapture {
        timing: FunctionTiming,
        trace: crate::functions::trace::TraceBuffer,
        local: bool,
    },
}

struct Writer {
    queue: SyncSender<Message>,
    thread: std::thread::Thread,
}

impl Writer {
    fn try_send(&self, message: Message) -> Result<(), TrySendError<Message>> {
        let urgent = match &message {
            Message::Flush(_) => true,
            Message::Record { event, .. } => matches!(**event, Event::Signal { committed: Some(_), .. }),
        };
        self.queue.try_send(message)?;
        if urgent {
            self.thread.unpark();
        }
        Ok(())
    }
}

static WRITER: OnceLock<Writer> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);
static WRITE_ERRORS: AtomicU64 = AtomicU64::new(0);

tokio::task_local! {
    static SIGNAL_COMMITS: std::cell::RefCell<Vec<tokio::sync::oneshot::Receiver<bool>>>;
}

pub(crate) fn confirmed_signals<T>(work: impl Future<Output = T>) -> impl Future<Output = Result<T>> {
    let work = Box::pin(work);
    SIGNAL_COMMITS.scope(Default::default(), async move {
        let result = work.await;
        let receipts = SIGNAL_COMMITS.with(|receipts| receipts.take());
        for receipt in receipts {
            anyhow::ensure!(
                tokio::time::timeout(Duration::from_secs(5), receipt).await??,
                "The action row committed but its Signal could not be written."
            );
        }
        Ok(result)
    })
}

fn sender() -> &'static Writer {
    WRITER.get_or_init(|| {
        let (queue, receiver) = sync_channel(QUEUE);
        let writer = std::thread::Builder::new()
            .name("konae-usage".into())
            .spawn(move || writer(receiver))
            .expect("start the usage writer");
        Writer { queue, thread: writer.thread().clone() }
    })
}

fn next_message(receiver: &Receiver<Message>, opened: Instant) -> Option<Message> {
    let now = Instant::now();
    let until = now + next_wait(now, opened)?;
    loop {
        if let Ok(message) = receiver.try_recv() {
            return Some(message);
        }
        let left = until.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())?;
        std::thread::park_timeout(left);
    }
}

fn enqueue(data_root: &Path, deployment_id: &str, at: u64, event: Event) {
    let folder = crate::layout::data(data_root, deployment_id);
    let generation = crate::app_recovery::database_generation(&folder.join(USAGE_DATABASE));
    if sender().try_send(Message::Record { folder, generation, at, event: Box::new(event) }).is_err() {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

type ViewCounts = HashMap<(String, u64, String), i64>;

#[derive(Clone, Default)]
pub(crate) struct PendingViews(std::sync::Arc<std::sync::Mutex<ViewCounts>>);

impl PendingViews {
    pub fn record(&self, state: &crate::AppState, app: &str, name: String) {
        let mut counts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let path = crate::layout::data(&state.data_root, app).join(USAGE_DATABASE);
        if crate::app_recovery::database_generation(&path).is_some() {
            count(&state.data_root, app, Operation::PageView(name));
            return;
        }
        let key = (app.to_owned(), super::now_ms() / DAY_MS, name);
        if counts.len() >= QUEUE && !counts.contains_key(&key) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        *counts.entry(key).or_default() += 1;
    }

    pub(crate) async fn checkpoint(&self, state: &crate::AppState) -> Result<()> {
        let views = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if views.is_empty() {
            return Ok(());
        }
        crate::installation::database::transaction(state, move |tx| {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS pending_page_views(
                app TEXT NOT NULL, revision INTEGER NOT NULL, day INTEGER NOT NULL,
                path TEXT NOT NULL, total INTEGER NOT NULL, PRIMARY KEY(app,day,path)
            )",
            )?;
            let mut save = tx.prepare(
                "INSERT INTO pending_page_views(app,revision,day,path,total)
                 SELECT app_id,publication_revision,?2,?3,?4 FROM installation_app_catalog
                 WHERE app_id=?1 AND deleted_at_ms IS NULL AND pending_cut IS NULL
                    AND publication_revision IS NOT NULL
                 ON CONFLICT(app,day,path) DO UPDATE SET revision=excluded.revision,total=excluded.total",
            )?;
            for ((app, day, path), total) in views {
                save.execute(rusqlite::params![app, day, path, total])?;
            }
            Ok(())
        })
        .await
    }

    pub(crate) fn resume(&self, tx: &rusqlite::Transaction<'_>) -> Result<()> {
        if !crate::table_exists(tx, "pending_page_views")? {
            return Ok(());
        }
        let rows = crate::query_rows(
            tx,
            "SELECT app,day,path,total FROM pending_page_views p
             JOIN installation_app_catalog c ON c.app_id=p.app AND c.publication_revision=p.revision
             WHERE c.deleted_at_ms IS NULL AND c.pending_cut IS NULL AND total>0 LIMIT ?1",
            [QUEUE],
            |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?)),
        )?;
        crate::app_data::clear_existing_tables(tx, &["pending_page_views"])?;
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend(rows);
        Ok(())
    }

    pub fn flush(&self, root: &Path, app: &str) {
        let mut counts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for ((_, day, name), total) in counts.extract_if(|(id, _, _), _| id == app) {
            enqueue(root, app, day * DAY_MS, Event::PageViews { name, total });
        }
    }
}

pub fn count(data_root: &Path, deployment_id: &str, operation: Operation) {
    let (kind, name) = operation.parts();
    enqueue(data_root, deployment_id, super::now_ms(), Event::Count { kind, name });
}

pub fn signal(
    data_root: &Path,
    deployment_id: &str,
    action_name: &str,
    action: &ActionDefinition,
    input: &Value,
    actor: Option<&str>,
) {
    let Ok(Some(declared)) = declaration(action_name, action) else {
        return;
    };
    let mut properties = Map::new();
    for key in &declared.properties {
        if key == SIGNAL_ACTOR {
            properties.insert(key.clone(), actor.map_or(Value::Null, |id| Value::String(id.to_owned())));
            continue;
        }
        let value = match input.get(key) {
            Some(Value::String(text)) => Value::String(truncate(text, MAX_PROPERTY_BYTES).to_owned()),
            Some(value) => value.clone(),
            None => Value::Null,
        };
        properties.insert(key.clone(), value);
    }
    let committed = SIGNAL_COMMITS
        .try_with(|receipts| {
            let (sent, received) = tokio::sync::oneshot::channel();
            receipts.borrow_mut().push(received);
            sent
        })
        .ok();
    enqueue(
        data_root,
        deployment_id,
        super::now_ms(),
        Event::Signal { committed, name: declared.name, properties: Value::Object(properties).to_string() },
    );
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountKind {
    Open,
    Action,
}

impl AccountKind {
    fn name(self) -> &'static str {
        match self {
            AccountKind::Open => "open",
            AccountKind::Action => "action",
        }
    }
}

pub fn count_account(data_root: &Path, deployment_id: &str, account: &str, kind: AccountKind) {
    if account.is_empty() || account == "anonymous" {
        return;
    }
    enqueue(data_root, deployment_id, super::now_ms(), Event::Account { account: account.to_owned(), kind });
}

pub fn execution(data_root: &Path, deployment_id: &str, name: &str, origin: &str, outcome: &str) {
    enqueue(
        data_root,
        deployment_id,
        super::now_ms(),
        Event::Execution { name: name.into(), origin: origin.into(), outcome: outcome.into() },
    );
}

pub(crate) fn function_capture(
    data_root: PathBuf,
    deployment_id: String,
    timing: FunctionTiming,
    trace: crate::functions::trace::TraceBuffer,
    local: bool,
) {
    let at = super::now_ms();
    if !timing.valid() {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        enqueue(&data_root, &deployment_id, at, Event::Count { kind: "function", name: timing.name });
        return;
    }
    enqueue(&data_root, &deployment_id, at, Event::FunctionCapture { timing, trace, local });
}

pub fn read_function_traces(data_root: &Path, deployment_id: &str, from: &str, to: &str) -> Result<Vec<Value>> {
    let from = parse_day(from).ok_or_else(|| anyhow::anyhow!("Invalid event range."))? * 86_400_000;
    let to = (parse_day(to).ok_or_else(|| anyhow::anyhow!("Invalid event range."))? + 1) * 86_400_000;
    let path = crate::layout::function_traces(data_root, deployment_id);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let retained_after = super::now_ms().saturating_sub(86_400_000) as i64;
    let mut traces = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|trace| trace["at"].as_i64().is_some_and(|at| at >= from && at < to && at >= retained_after))
        .collect::<Vec<_>>();
    traces.sort_by_key(|trace| trace["at"].as_i64().unwrap_or_default());
    if traces.len() > MAX_FUNCTION_TRACE_READS {
        traces.drain(..traces.len() - MAX_FUNCTION_TRACE_READS);
    }
    Ok(traces)
}

fn truncate(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub fn flush() {
    let _ = flush_status();
}

pub fn drain() -> bool {
    WRITER.get().is_none() || flush_status()
}

pub fn flush_status() -> bool {
    let (done, wait) = sync_channel(1);
    send_waiting(Message::Flush(done)).is_ok() && wait.recv_timeout(Duration::from_secs(5)).is_ok()
}

fn send_waiting(message: Message) -> std::result::Result<(), ()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut message = message;
    loop {
        match sender().try_send(message) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Disconnected(_)) => return Err(()),
            Err(TrySendError::Full(back)) => {
                if std::time::Instant::now() >= deadline {
                    return Err(());
                }
                message = back;
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

#[derive(Default)]
struct Batch {
    counts: HashMap<(u64, &'static str, String), i64>,
    signals: Vec<(u64, String, String)>,
    commits: Vec<tokio::sync::oneshot::Sender<bool>>,
    executions: HashMap<ExecutionKey, (i64, u64)>,
    accounts: HashMap<(String, String, AccountKind), (i64, u64)>,
    function_timings: Vec<(u64, FunctionTiming)>,
    function_action_timings: Vec<(u64, FunctionActionTiming)>,
    function_traces: Vec<(u64, Value)>,
}

type UsageTarget = (PathBuf, Option<uuid::Uuid>);

struct DeferredBatch {
    deadline: Instant,
    entries: usize,
    batch: Batch,
}

struct PendingFunctionTrace {
    target: UsageTarget,
    at: u64,
    version: String,
    trace: crate::functions::trace::TraceBuffer,
    local: bool,
}

#[derive(PartialEq, Eq, Hash)]
struct ExecutionKey {
    day: u64,
    name: String,
    origin: String,
    outcome: String,
}

impl Batch {
    fn count(&mut self, at: u64, kind: &'static str, name: String) {
        *self.counts.entry((at / DAY_MS, kind, name)).or_default() += 1;
    }

    fn record_function(&mut self, at: u64, timing: FunctionTiming) {
        self.count(at, "function", timing.name.clone());
        self.function_timings.push((at, timing));
    }
}

fn writer(receiver: Receiver<Message>) {
    let mut reported_drops = 0;
    let mut pending_traces = Vec::new();
    let mut deferred: HashMap<UsageTarget, DeferredBatch> = HashMap::new();
    loop {
        let trace_wait = (!pending_traces.is_empty()).then_some(QUIET);
        let batch_wait = deferred
            .values()
            .map(|batch| batch.deadline)
            .min()
            .map(|deadline| deadline.saturating_duration_since(Instant::now()));
        let wait = trace_wait.into_iter().chain(batch_wait).min();
        let received = match wait {
            Some(wait) => receiver.recv_timeout(wait),
            None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let first = match received {
            Ok(message) => Some(message),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let mut batches: HashMap<UsageTarget, Batch> = HashMap::new();
        let mut flush = None;
        let mut receipt_waiting = false;
        let opened = Instant::now();
        let mut next = first;
        let mut taken = 0;
        while let Some(message) = next.take() {
            let (folder, generation, at, event) = match message {
                Message::Record { folder, generation, at, event } => (folder, generation, at, *event),
                Message::Flush(done) => {
                    flush = Some(done);
                    break;
                }
            };
            let target = (folder, generation);
            let batch = if generation.is_some() && !matches!(event, Event::Signal { .. }) {
                let deferred_batch = deferred.entry(target.clone()).or_insert_with(|| DeferredBatch {
                    deadline: Instant::now() + DURABLE_TELEMETRY_DELAY,
                    entries: 0,
                    batch: Batch::default(),
                });
                deferred_batch.entries += 1;
                &mut deferred_batch.batch
            } else {
                batches.entry(target.clone()).or_default()
            };
            match event {
                Event::PageViews { name, total } => {
                    *batch.counts.entry((at / DAY_MS, "page_view", name)).or_default() += total;
                }
                Event::Count { kind, name } => batch.count(at, kind, name),
                Event::Signal { name, properties, committed } => {
                    batch.signals.push((at, name, properties));
                    receipt_waiting |= committed.is_some();
                    batch.commits.extend(committed);
                }
                Event::Execution { name, origin, outcome } => {
                    let key = ExecutionKey { day: at / DAY_MS, name, origin, outcome };
                    let (count, last_at) = batch.executions.entry(key).or_default();
                    *count += 1;
                    *last_at = (*last_at).max(at);
                }
                Event::Account { account, kind } => {
                    let (count, last_at) = batch.accounts.entry((day(at), account, kind)).or_default();
                    *count += 1;
                    *last_at = (*last_at).max(at);
                }
                #[cfg(test)]
                Event::FunctionLatency(timing) => batch.record_function(at, timing),
                Event::FunctionCapture { timing, trace, local } => {
                    let version = timing.version.clone();
                    batch.record_function(at, timing);
                    if let Some(completed) = trace.completed() {
                        record_completed_trace(batch, at, &version, completed, local);
                    } else {
                        pending_traces.push(PendingFunctionTrace { target, at, version, trace, local });
                    }
                }
            }
            taken += 1;
            next = if taken >= BATCH {
                None
            } else if receipt_waiting {
                receiver.try_recv().ok()
            } else {
                next_message(&receiver, opened)
            };
        }
        let mut still_pending = Vec::with_capacity(pending_traces.len());
        for pending in pending_traces.drain(..) {
            if let Some(completed) = pending.trace.completed() {
                record_completed_trace(
                    batches.entry(pending.target).or_default(),
                    pending.at,
                    &pending.version,
                    completed,
                    pending.local,
                );
            } else {
                still_pending.push(pending);
            }
        }
        pending_traces = still_pending;
        for (target, batch) in batches {
            write_batch(&target, batch, super::now_ms());
        }
        let now = Instant::now();
        let flush_all = flush.is_some() || deferred.values().map(|batch| batch.entries).sum::<usize>() >= QUEUE;
        deferred.retain(|target, deferred_batch| {
            if flush_all || deferred_batch.deadline <= now || deferred_batch.entries >= BATCH {
                write_batch(target, std::mem::take(&mut deferred_batch.batch), super::now_ms());
                false
            } else {
                true
            }
        });
        let dropped = DROPPED.load(Ordering::Relaxed);
        if dropped > reported_drops && (reported_drops == 0 || dropped - reported_drops >= 1_000) {
            eprintln!("Usage dropped {dropped} entries since restart.");
            reported_drops = dropped;
        }
        if let Some(done) = flush {
            let _ = done.try_send(());
        }
    }
}

fn write_batch((folder, generation): &UsageTarget, batch: Batch, now: u64) {
    if crate::app_recovery::database_generation(&folder.join(USAGE_DATABASE)) != *generation {
        for receipt in batch.commits {
            let _ = receipt.send(false);
        }
        return;
    }
    let result = write(folder, &batch, now);
    let committed = matches!(result, Ok(BatchWrite::Committed));
    for receipt in batch.commits {
        let _ = receipt.send(committed);
    }
    if let Err(error) = result {
        WRITE_ERRORS.fetch_add(1, Ordering::Relaxed);
        eprintln!("Usage write failed for {}: {error}", folder.display());
    }
    if committed
        && !batch.function_traces.is_empty()
        && let Err(error) = write_function_traces(folder, &batch.function_traces, now)
    {
        WRITE_ERRORS.fetch_add(1, Ordering::Relaxed);
        eprintln!("Local Function trace write failed for {}: {error}", folder.display());
    }
}

fn record_completed_trace(
    batch: &mut Batch,
    at: u64,
    version: &str,
    trace: crate::functions::trace::CompletedTrace,
    local: bool,
) {
    batch.function_action_timings.extend(trace.action_timings(version).into_iter().map(|sample| (at, sample)));
    if local {
        batch.function_traces.push((at, trace.local_json(at)));
    }
}

fn write_function_traces(data_folder: &Path, traces: &[(u64, Value)], now: u64) -> Result<()> {
    let app = data_folder.parent().ok_or_else(|| anyhow::anyhow!("Usage folder has no app parent"))?;
    let directory = app.join(".konae");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join("function-traces.jsonl");
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
        for (_, trace) in traces {
            serde_json::to_writer(&mut file, trace)?;
            file.write_all(b"\n")?;
        }
        file.flush()?;
    }
    if std::fs::metadata(&path)?.len() > MAX_FUNCTION_TRACE_FILE_BYTES {
        let mut kept = std::fs::read_to_string(&path)?
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["at"].as_u64().is_some_and(|at| at >= now.saturating_sub(86_400_000)))
            .collect::<Vec<_>>();
        kept.sort_by_key(|entry| entry["at"].as_u64().unwrap_or_default());
        if kept.len() > MAX_FUNCTION_TRACE_READS {
            kept.drain(..kept.len() - MAX_FUNCTION_TRACE_READS);
        }
        let mut bytes = Vec::new();
        for entry in kept {
            serde_json::to_writer(&mut bytes, &entry)?;
            bytes.push(b'\n');
        }
        std::fs::write(directory.join("function-traces.jsonl.tmp"), bytes)?;
        std::fs::rename(directory.join("function-traces.jsonl.tmp"), path)?;
    }
    Ok(())
}

pub fn day(ms: u64) -> String {
    let (year, month, date) = civil((ms / DAY_MS) as i64);
    format!("{year:04}-{month:02}-{date:02}")
}

#[cfg(test)]
fn signal_count(path: &Path) -> i64 {
    read_only(path)
        .unwrap()
        .map(|db| db.query_row("SELECT COUNT(*) FROM signals", [], |row| row.get(0)).unwrap())
        .unwrap_or(0)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ActionProgram;

    #[test]
    fn only_a_flush_or_a_confirmed_signal_wakes_the_parked_writer() {
        let wakes = |message: Message| {
            let (queue, receiver) = sync_channel(1);
            let parked = std::thread::spawn(|| {
                let started = Instant::now();
                std::thread::park_timeout(Duration::from_secs(2));
                started.elapsed() < Duration::from_secs(1)
            });
            Writer { queue, thread: parked.thread().clone() }.try_send(message).unwrap();
            assert!(receiver.try_recv().is_ok());
            parked.join().unwrap()
        };
        let signal = |committed| Message::Record {
            folder: PathBuf::new(),
            generation: None,
            at: 0,
            event: Box::new(Event::Signal { name: "order.paid".into(), properties: "{}".into(), committed }),
        };
        assert!(wakes(Message::Flush(sync_channel(1).0)));
        assert!(wakes(signal(Some(tokio::sync::oneshot::channel().0))));
        assert!(!wakes(signal(None)));
    }

    #[test]
    fn a_confirmed_signal_depends_on_sqlite_even_if_the_local_trace_write_fails() -> Result<()> {
        let root = scratch("confirm-signal-trace");
        let folder = root.join("app/data");
        std::fs::create_dir_all(&folder)?;
        std::fs::write(root.join("app/.konae"), "blocked trace directory")?;
        let now = crate::now_ms();
        let (receipt, mut confirmation) = tokio::sync::oneshot::channel();
        write_batch(
            &(folder.clone(), None),
            Batch {
                signals: vec![(now, "orders.placed".into(), "{}".into())],
                commits: vec![receipt],
                function_traces: vec![(now, json!({"at":now}))],
                ..Batch::default()
            },
            now,
        );
        assert!(confirmation.try_recv()?);
        assert_eq!(signal_count(&folder.join(USAGE_DATABASE)), 1);

        std::fs::remove_dir_all(&root)?;
        let (receipt, mut confirmation) = tokio::sync::oneshot::channel();
        write_batch(
            &(folder.clone(), None),
            Batch {
                signals: vec![(now, "orders.placed".into(), "{}".into())],
                commits: vec![receipt],
                ..Batch::default()
            },
            now,
        );
        assert!(!confirmation.try_recv()?);
        assert!(!folder.exists());
        Ok(())
    }

    #[test]
    fn telemetry_from_a_previous_generation_does_not_create_a_local_database() -> Result<()> {
        let folder = scratch("previous-generation");
        let path = folder.join(USAGE_DATABASE);
        let now = crate::now_ms();
        let mut batch = Batch::default();
        batch.count(now, "action", "orders.place".into());

        write_batch(&(folder.clone(), Some(uuid::Uuid::new_v4())), batch, now);

        assert!(!path.exists());
        std::fs::remove_dir_all(folder)?;
        Ok(())
    }

    #[test]
    fn a_usage_snapshot_keeps_its_totals_when_the_writer_commits_another_batch() -> Result<()> {
        let root = scratch("read-snapshot");
        let path = root.join(USAGE_DATABASE);
        let now = crate::now_ms();
        let mut batch = Batch::default();
        batch.count(now, "action", "orders.place".into());
        write(&root, &batch, now)?;
        store::read_snapshot(&path, |db| {
            let db = db.unwrap();
            let count = || db.query_row("SELECT count FROM usage_daily", [], |row| row.get::<_, i64>(0));
            assert_eq!(count()?, 1);
            Connection::open(&path)?.execute("UPDATE usage_daily SET count=2", [])?;
            assert_eq!(count()?, 1);
            Ok(())
        })?;
        assert_eq!(read_usage(&path, &day(now), &day(now))?["totals"][0]["count"], 2);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn an_empty_image_reads_like_an_app_without_usage() -> Result<()> {
        let root = scratch("empty-image");
        let path = root.join(USAGE_DATABASE);
        let range = "2026-01-01";
        let empty_usage = read_usage(&path, range, range)?;
        let empty_signals = read_signals(&path, None, None)?;

        let db = Connection::open(&path)?;
        db.execute_batch("VACUUM")?;
        assert_eq!(read_usage(&path, range, range)?, empty_usage);
        assert_eq!(read_signals(&path, None, None)?, empty_signals);
        assert_eq!(db.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |row| row.get::<_, i64>(0))?, 0);

        db.execute_batch("CREATE TABLE usage_daily(wrong TEXT); CREATE TABLE signals(wrong TEXT);")?;
        assert!(read_usage(&path, range, range).is_err());
        assert!(read_signals(&path, None, None).is_err());
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn local_function_trace_ring_keeps_only_100_recent_records() {
        let root = std::env::temp_dir().join(format!("konae-function-trace-ring-{}", uuid::Uuid::new_v4()));
        let data = root.join("app/data");
        std::fs::create_dir_all(&data).unwrap();
        let now = 1_800_000_000_000u64;
        let traces = (0..205)
            .map(|index| {
                (
                    now + index,
                    json!({"at": now + index, "traceId": format!("{index:032x}"), "padding": "x".repeat(21_000)}),
                )
            })
            .collect::<Vec<_>>();
        write_function_traces(&data, &traces, now + 204).unwrap();
        let text = std::fs::read_to_string(root.join("app/.konae/function-traces.jsonl")).unwrap();
        let records = text.lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).collect::<Vec<_>>();
        assert_eq!(records.len(), 100);
        assert_eq!(records[0]["at"], now + 105);
        assert_eq!(records[99]["at"], now + 204);
        std::fs::remove_dir_all(root).unwrap();
    }

    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::sync_channel,
    };

    fn private_writer() -> SyncSender<Message> {
        let (sender, receiver) = sync_channel(64);
        std::thread::Builder::new().name("konae-usage-test".into()).spawn(move || writer(receiver)).unwrap();
        sender
    }

    fn recorded_count(path: &Path, at: u64) -> i64 {
        let today = day(at);
        read_usage(path, &today, &today)
            .ok()
            .and_then(|usage| usage["totals"].as_array().cloned())
            .map(|rows| rows.iter().map(|row| row["count"].as_i64().unwrap_or(0)).sum())
            .unwrap_or(0)
    }

    fn sample_timing() -> FunctionTiming {
        FunctionTiming {
            name: "orders".into(),
            version: "version-a".into(),
            budget: Duration::from_millis(100),
            total: Duration::from_millis(4),
            queue: Duration::from_millis(1),
            initialization: Duration::ZERO,
            execution: Duration::from_millis(3),
            cold: false,
            timed_out: false,
            outcome: FunctionOutcome::Ok,
            error_code: None,
            error_detail: None,
        }
    }

    #[test]
    fn a_batch_waits_for_quiet_and_never_past_its_limit() {
        let opened = Instant::now();
        assert_eq!(next_wait(opened, opened), Some(QUIET));
        assert_eq!(next_wait(opened + Duration::from_millis(240), opened), Some(Duration::from_millis(10)));
        assert_eq!(next_wait(opened + MAX_DELAY, opened), None);
        assert_eq!(next_wait(opened + MAX_DELAY + Duration::from_millis(1), opened), None);
    }

    #[test]
    fn a_lone_record_is_readable_without_a_flush() {
        let root = scratch("lone-record");
        let at = crate::now_ms();
        let path = root.join(USAGE_DATABASE);
        let sender = private_writer();
        sender
            .send(Message::Record {
                folder: root.clone(),
                generation: None,
                at,
                event: Box::new(Event::Count { kind: "action", name: "orders.place".into() }),
            })
            .unwrap();
        let started = Instant::now();
        while recorded_count(&path, at) < 1 && started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(recorded_count(&path, at), 1);
        drop(sender);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_flush_during_a_steady_stream_returns_every_record_sent_before_it() {
        let root = scratch("flush-stream");
        let at = crate::now_ms();
        let path = root.join(USAGE_DATABASE);
        let sender = private_writer();
        let sent = Arc::new(AtomicU64::new(0));
        let sent_by_producer = Arc::clone(&sent);
        let producer_sender = sender.clone();
        let folder = root.clone();
        let started = Instant::now();
        let producer = std::thread::spawn(move || {
            while started.elapsed() < Duration::from_millis(150) {
                producer_sender
                    .send(Message::Record {
                        folder: folder.clone(),
                        generation: None,
                        at,
                        event: Box::new(Event::Count { kind: "action", name: "orders.place".into() }),
                    })
                    .unwrap();
                sent_by_producer.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        while sent.load(Ordering::SeqCst) < 20 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let before = sent.load(Ordering::SeqCst);
        let (done, wait) = sync_channel(1);
        let acked = Instant::now();
        sender.send(Message::Flush(done)).unwrap();
        assert!(wait.recv_timeout(Duration::from_secs(1)).is_ok());
        assert!(acked.elapsed() < Duration::from_secs(1));
        assert!(recorded_count(&path, at) >= before as i64);
        producer.join().unwrap();
        let total = sent.load(Ordering::SeqCst);
        let (done, wait) = sync_channel(1);
        sender.send(Message::Flush(done)).unwrap();
        assert!(wait.recv_timeout(Duration::from_secs(1)).is_ok());
        assert_eq!(recorded_count(&path, at), total as i64);
        drop(sender);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_steady_stream_is_written_in_few_transactions() {
        let root = scratch("few-transactions");
        let path = root.join(USAGE_DATABASE);
        // Count the writer batches after schema creation and WAL setup.
        drop(open(&path).unwrap());
        let sampling = Arc::new(AtomicU64::new(1));
        let sampling_flag = Arc::clone(&sampling);
        let changes = Arc::new(AtomicU64::new(0));
        let changes_seen = Arc::clone(&changes);
        let ready = Arc::new(AtomicU64::new(0));
        let ready_flag = Arc::clone(&ready);
        let watched = path.clone();
        let sampler = std::thread::spawn(move || {
            let watch = Connection::open(&watched).unwrap();
            let mut last: i64 = watch.query_row("PRAGMA data_version", [], |row| row.get(0)).unwrap();
            ready_flag.store(1, Ordering::SeqCst);
            while sampling_flag.load(Ordering::SeqCst) == 1 {
                let current: i64 = watch.query_row("PRAGMA data_version", [], |row| row.get(0)).unwrap();
                if current != last {
                    changes_seen.fetch_add(1, Ordering::SeqCst);
                    last = current;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        while ready.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let sender = private_writer();
        let at = crate::now_ms();
        for _ in 0..100 {
            sender
                .send(Message::Record {
                    folder: root.clone(),
                    generation: None,
                    at,
                    event: Box::new(Event::FunctionLatency(sample_timing())),
                })
                .unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        let (done, wait) = sync_channel(1);
        sender.send(Message::Flush(done)).unwrap();
        assert!(wait.recv_timeout(Duration::from_secs(5)).is_ok());
        sampling.store(0, Ordering::SeqCst);
        sampler.join().unwrap();
        let db = Connection::open(&path).unwrap();
        let rows: i64 = db.query_row("SELECT COUNT(*) FROM function_latency", [], |row| row.get(0)).unwrap();
        let max_id: i64 = db.query_row("SELECT MAX(id) FROM function_latency", [], |row| row.get(0)).unwrap();
        assert_eq!(rows, 100);
        assert_eq!(max_id, 100);
        let commits = changes.load(Ordering::SeqCst);
        assert!(commits <= 5, "data_version changed {commits} times");
        drop(sender);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_clean_stop_drains_usage() {
        let root = scratch("clean-stop");
        let id = "deployment-drain";
        std::fs::create_dir_all(crate::layout::data(&root, id)).unwrap();
        count(&root, id, Operation::Action("orders.place".into()));
        crate::AppState::for_test(&root).shutdown_exporters().await;
        let path = crate::layout::usage(&root, id);
        let rows: i64 =
            Connection::open(&path).unwrap().query_row("SELECT count FROM usage_daily", [], |row| row.get(0)).unwrap();
        assert_eq!(rows, 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn program(actions: &Value) -> ActionProgram {
        serde_json::from_value(json!({"version": 1, "actions": actions})).unwrap()
    }

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("konae-usage-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn the_overview_keeps_why_a_notice_was_not_sent_and_drops_other_names() {
        let summary = json!({"usage": {"days": [], "totals": [
            {"kind": "action", "name": "messages.send", "count": 3},
            {"kind": "notify", "name": "messages.send: no-transport", "count": 2},
            {"kind": "notify", "name": "replies.send: no-transport", "count": 1},
            {"kind": "notify", "name": "messages.send: queued", "count": 4},
        ]}, "metrics": []});
        assert_eq!(
            compact_overview(summary)["usage"]["totals"],
            json!([
                {"kind": "action", "name": "", "count": 3},
                {"kind": "notify", "name": "*: no-transport", "count": 3},
                {"kind": "notify", "name": "*: queued", "count": 4},
            ])
        );
    }

    #[test]
    fn signals_refuse_what_the_editor_refuses_with_the_same_message() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("signal-cases.json")).unwrap();
        assert!(cases.len() > 15);
        for case in cases {
            let program = program(&case["actions"]);
            let mut names = program.actions.keys().collect::<Vec<_>>();
            names.sort();
            let outcome = names.into_iter().try_for_each(|name| crate::validate_action(name, &program.actions[name]));
            crate::refusal::assert_case(&case, outcome);
        }
    }

    #[test]
    fn accounts_count_by_id_and_read_back_with_their_email_and_storage_by_part() {
        let root = scratch("accounts");
        let id = "deployment-accounts";
        let data = crate::layout::data(&root, id);
        std::fs::create_dir_all(data.join("files")).unwrap();
        std::fs::write(data.join("files/index.json"), r#"[{"id":"a","size":1000},{"id":"b","size":24}]"#).unwrap();
        std::fs::create_dir_all(crate::layout::dist(&root, id)).unwrap();
        std::fs::write(crate::layout::dist(&root, id).join("index.html"), "<p>hi</p>").unwrap();
        let identity = Connection::open(crate::layout::identity(&root, id)).unwrap();
        identity.execute_batch("CREATE TABLE app_users(id TEXT PRIMARY KEY, email TEXT); INSERT INTO app_users VALUES('u-ana', 'ana@example.com');").unwrap();
        drop(identity);
        for _ in 0..3 {
            count_account(&root, id, "u-ana", AccountKind::Action);
        }
        count_account(&root, id, "u-ana", AccountKind::Open);
        count_account(&root, id, "u-gone", AccountKind::Open);
        count_account(&root, id, "anonymous", AccountKind::Open);
        count_account(&root, id, "", AccountKind::Action);
        assert!(flush_status());
        let today = day(super::super::now_ms());
        let accounts =
            read_accounts(&crate::layout::usage(&root, id), &crate::layout::identity(&root, id), &today, &today)
                .unwrap();
        assert_eq!(
            (accounts["active"].as_i64(), accounts["opens"].as_i64(), accounts["actions"].as_i64()),
            (Some(2), Some(2), Some(3))
        );
        assert_eq!(accounts["days"], json!([{"day": today, "active": 2}]));
        let top = accounts["top"].as_array().unwrap();
        assert_eq!(
            (
                top[0]["account"].as_str(),
                top[0]["email"].as_str(),
                top[0]["actions"].as_i64(),
                top[0]["opens"].as_i64()
            ),
            (Some("u-ana"), Some("ana@example.com"), Some(3), Some(1))
        );
        assert_eq!((top[1]["account"].as_str(), top[1]["email"].clone()), (Some("u-gone"), Value::Null));
        let old = scratch("accounts-old").join(USAGE_DATABASE);
        Connection::open(&old)
            .unwrap()
            .execute_batch("CREATE TABLE usage_daily(day TEXT, kind TEXT, name TEXT, count INTEGER);")
            .unwrap();
        assert_eq!(read_accounts(&old, &old, &today, &today).unwrap()["active"], 0);

        let storage = storage(&root, id);
        let part =
            |name: &str| storage["parts"].as_array().unwrap().iter().find(|p| p["part"] == name).unwrap().clone();
        assert_eq!(
            part("files")["bytes"].as_u64().unwrap(),
            1024 + std::fs::metadata(data.join("files/index.json")).unwrap().len()
        );
        assert_eq!(part("published")["bytes"], 9);
        assert_eq!(part("database")["exported"], false);
        assert_eq!(part("backups")["exported"], false);
        assert_eq!(storage["files"], 2);
        assert!(part("usage")["bytes"].as_u64().unwrap() > 0 && part("accounts")["bytes"].as_u64().unwrap() > 0);
        assert_eq!(
            storage["total"].as_u64().unwrap(),
            storage["parts"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p["exported"] == true)
                .map(|p| p["bytes"].as_u64().unwrap())
                .sum::<u64>()
        );
    }

    #[test]
    fn events_read_call_states_from_the_apps_portable_database() {
        let root = scratch("calls-portable-events");
        let app_id = "deployment-events";
        let database = crate::layout::database(&root, app_id);
        std::fs::create_dir_all(database.parent().unwrap()).unwrap();
        let db = Connection::open(&database).unwrap();
        db.execute_batch("CREATE TABLE __konae_calls (deployment TEXT, state TEXT, created_at INTEGER);").unwrap();
        let today = super::super::now_ms() as i64;
        db.execute("INSERT INTO __konae_calls VALUES (?1, 'pending', ?2)", params![app_id, today]).unwrap();
        db.execute("INSERT INTO __konae_calls VALUES (?1, 'delivered', ?2)", params![app_id, today]).unwrap();
        drop(db);
        let states = retained_states(&database, "__konae_calls", "deployment", app_id, today - 1, today + 1).unwrap();
        assert_eq!(states["states"], json!([{"state":"delivered","count":1},{"state":"pending","count":1}]));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn days_are_utc_calendar_dates() {
        assert_eq!(day(0), "1970-01-01");
        assert_eq!(day(1_762_430_000_000), "2025-11-06");
        assert_eq!(day(951_782_400_000), "2000-02-29");
        for days in [-1, 0, 59, 11_016, 20_398, 40_000] {
            let (y, m, d) = civil(days);
            assert_eq!(parse_day(&format!("{y:04}-{m:02}-{d:02}")), Some(days));
        }
        assert_eq!(parse_day("2026-02-29"), None);
        assert_eq!(parse_day("2026-13-01"), None);
        assert_eq!(parse_day("2026-1-01"), None);
    }

    #[tokio::test]
    async fn a_confirmed_signal_is_visible_without_flushing_metrics() {
        let root = scratch("confirmed-signal");
        let id = "deployment-confirmed";
        std::fs::create_dir_all(crate::layout::data(&root, id)).unwrap();
        let program = program(&json!({
            "orders.place": {"kind": "mutation", "access": "anonymous",
                "statement": "INSERT INTO orders VALUES (1)", "bindings": [],
                "signal": {"name": "order.placed", "properties": []}}
        }));
        confirmed_signals(async {
            count(&root, id, Operation::Action("orders.place".into()));
            signal(&root, id, "orders.place", &program.actions["orders.place"], &json!({}), None);
        })
        .await
        .unwrap();
        let path = crate::layout::usage(&root, id);
        assert_eq!(read_signals(&path, Some("order.placed"), None).unwrap()["signals"][0]["name"], "order.placed");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_writer_counts_and_records_off_the_request_path() {
        let root = scratch("writer");
        let id = "deployment-a";
        std::fs::create_dir_all(crate::layout::data(&root, id)).unwrap();
        let program = program(&json!({
            "orders.place": {"kind": "mutation", "access": "anonymous", "statement": "INSERT INTO orders (id, note) VALUES (?1, ?2)",
              "bindings": [{"source": "input", "key": "id", "type": "string"}, {"source": "input", "key": "note", "type": "string", "nullable": true}],
              "signal": {"name": "order.placed", "properties": ["id", "note"]}}
        }));
        let action = &program.actions["orders.place"];
        for _ in 0..3 {
            count(&root, id, Operation::Action("orders.place".into()));
            execution(&root, id, "orders.place", "runtime", "ok");
        }
        count(&root, id, Operation::Route("POST".into(), "/hooks/orders".into()));
        count(&root, id, Operation::Login);
        let long = "é".repeat(100);
        signal(&root, id, "orders.place", action, &json!({"id": long}), None);
        count(&root, "deployment-gone", Operation::Session);
        flush();
        let path = crate::layout::usage(&root, id);
        let today = day(super::super::now_ms());
        let usage = read_usage(&path, &today, &today).unwrap();
        let totals = usage["totals"].as_array().unwrap();
        assert!(usage["days"].as_array().unwrap().contains(&json!({
            "day": today, "kind": "action", "name": "orders.place", "count": 3,
        })));
        let db = Connection::open(&path).unwrap();
        assert_eq!(db.query_row(
            "SELECT count FROM metric_daily WHERE day=?1 AND feature='execution' AND name='orders.place' AND origin='runtime' AND outcome='ok'",
            [&today], |row| row.get::<_, i64>(0),
        ).unwrap(), 3);
        drop(db);

        assert!(totals.contains(&json!({"kind": "action", "name": "orders.place", "count": 3})), "{usage}");
        assert!(totals.contains(&json!({"kind": "route", "name": "POST /hooks/orders", "count": 1})));
        assert!(totals.contains(&json!({"kind": "login", "name": "", "count": 1})));
        let signals = read_signals(&path, Some("order.placed"), None).unwrap();
        let recorded = &signals["signals"][0]["properties"];
        assert_eq!(recorded["note"], Value::Null, "an omitted nullable input records null");
        let kept = recorded["id"].as_str().unwrap();
        assert!(kept.len() <= MAX_PROPERTY_BYTES && kept.chars().all(|c| c == 'é'), "cut at a character boundary");
        assert!(!crate::layout::folder(&root, "deployment-gone").exists());
        assert_eq!(read_signals(&path, Some("other.name"), None).unwrap()["signals"], json!([]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_store_drops_the_oldest_rows_past_its_bounds() {
        let root = scratch("bounds");
        let path = root.join(USAGE_DATABASE);
        let now = 1_800_000_000_000u64;
        {
            let mut db = open(&path).unwrap();
            let transaction = db.transaction().unwrap();
            let old = day(now - USAGE_DAYS as u64 * 86_400_000);
            transaction.execute("INSERT INTO usage_daily VALUES(?1, 'login', '', 7)", [&old]).unwrap();
            let mut insert = transaction.prepare("INSERT INTO usage_daily VALUES(?1, 'action', ?2, 1)").unwrap();
            for index in 0..(MAX_USAGE_ROWS + 10) {
                let at = now - (index as u64 % 300) * 86_400_000;
                insert.execute(params![day(at), format!("a.n{index}")]).unwrap();
            }
            drop(insert);
            let mut insert = transaction
                .prepare("INSERT INTO signals(name, at, properties) VALUES('page.liked', ?1, '{}')")
                .unwrap();
            for index in 0..(MAX_SIGNALS + 25) {
                insert.execute([index]).unwrap();
            }
            drop(insert);
            prune(&transaction, now).unwrap();
            transaction.commit().unwrap();
        }
        let db = Connection::open(&path).unwrap();
        let rows: i64 = db.query_row("SELECT COUNT(*) FROM usage_daily", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, MAX_USAGE_ROWS);
        let oldest_kept: String = db.query_row("SELECT MIN(day) FROM usage_daily", [], |r| r.get(0)).unwrap();
        assert_eq!(oldest_kept, day(now - 299 * 86_400_000), "the oldest day lost rows first");
        let today: i64 =
            db.query_row("SELECT COUNT(*) FROM usage_daily WHERE day=?1", [day(now)], |r| r.get(0)).unwrap();
        assert!(today > 300, "the newest day is whole");
        assert_eq!(signal_count(&path), MAX_SIGNALS);
        let oldest_signal: i64 = db.query_row("SELECT MIN(at) FROM signals", [], |r| r.get(0)).unwrap();
        assert_eq!(oldest_signal, 25, "the first 25 Signals were dropped");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn daily_signal_totals_survive_detail_pruning_and_old_stores_stay_readable() {
        let root = scratch("metric-history");
        let path = root.join(USAGE_DATABASE);
        let at = super::super::now_ms();
        let mut db = open(&path).unwrap();
        let tx = db.transaction().unwrap();
        metric(&tx, at, "signal", "order.placed", "kernel", "recorded", MAX_SIGNALS + 10).unwrap();
        tx.execute("INSERT INTO signals(name, at, properties) VALUES('order.placed', ?1, '{}')", [at as i64]).unwrap();
        tx.execute("DELETE FROM signals", []).unwrap();
        prune(&tx, at).unwrap();
        tx.commit().unwrap();
        assert_eq!(signal_count(&path), 0);
        assert_eq!(
            db.query_row("SELECT count FROM metric_daily WHERE name = 'order.placed'", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            MAX_SIGNALS + 10
        );
        let old = root.join("old.sqlite");
        Connection::open(&old)
            .unwrap()
            .execute_batch("CREATE TABLE usage_daily(day TEXT, kind TEXT, name TEXT, count INTEGER);")
            .unwrap();
        assert_eq!(read_usage(&old, &day(at), &day(at)).unwrap()["totals"], json!([]));
        assert!(
            !Connection::open(&old)
                .unwrap()
                .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='metric_daily')", [], |r| r
                    .get::<_, bool>(0))
                .unwrap()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reads_refuse_bad_ranges_and_cursors_and_page_signals() {
        let root = scratch("reads");
        let path = root.join(USAGE_DATABASE);
        assert_eq!(
            read_usage(&path, "2026-11-01", "2026-11-06").unwrap()["days"],
            json!([]),
            "no store yet reads as empty"
        );
        assert!(!path.exists(), "a read never creates the store");
        for (from, to, message) in [
            ("2026-11-6", "2026-11-06", "from and to must be dates written YYYY-MM-DD."),
            ("2026-11-07", "2026-11-06", "from must not be after to."),
            ("2025-01-01", "2026-11-06", "Usage covers at most 400 days at a time."),
        ] {
            assert_eq!(read_usage(&path, from, to).unwrap_err().to_string(), message);
        }
        {
            let db = open(&path).unwrap();
            for index in 0..150 {
                db.execute("INSERT INTO signals(name, at, properties) VALUES('page.liked', ?1, '{}')", [index])
                    .unwrap();
            }
        }
        let first = read_signals(&path, None, None).unwrap();
        assert_eq!(first["signals"].as_array().unwrap().len(), 100);
        assert_eq!(first["signals"][0]["at"], 149, "newest first");
        let second = read_signals(&path, None, first["nextCursor"].as_str()).unwrap();
        assert_eq!(second["signals"].as_array().unwrap().len(), 50);
        assert_eq!(second["nextCursor"], Value::Null);
        assert_eq!(
            read_signals(&path, None, Some("abc")).unwrap_err().to_string(),
            "Invalid cursor. Pass back the nextCursor of an earlier page."
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
