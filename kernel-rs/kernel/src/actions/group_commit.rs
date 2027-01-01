use std::{
    cell::Cell,
    collections::{HashMap, VecDeque, hash_map::Entry},
    ffi::{c_char, c_int, c_void},
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use super::ActionFailure;
use rusqlite::{Connection, OpenFlags, config::DbConfig, ffi, types::Value};
use tokio::{runtime::Handle, sync::{oneshot, watch}};

use crate::{ActionDefinition, ActionLock, AppState, Deployment, Ran, action_lock};
use tokio_util::sync::CancellationToken;

const MAX_QUEUED: usize = 64;
const MAX_BATCH: usize = 8;

type Reply = std::result::Result<Result<Ran>, ActionFailure>;

#[derive(Clone)]
pub(crate) struct BatchAdmission {
    pub(crate) _operation: Arc<tokio::sync::OwnedRwLockReadGuard<()>>,
    pub(crate) cancellation: CancellationToken,
}

#[derive(Default)]
pub(crate) struct Queues {
    apps: Mutex<HashMap<String, Queue>>,
    pub(super) readers: super::confirmed::Readers,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Job>,
    publishing: Vec<(Option<String>, watch::Receiver<()>)>,
}

impl Queues {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Queue>> {
        self.apps.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn latest_save(&self, app: &str, account: Option<&str>) -> Option<watch::Receiver<()>> {
        let queues = self.lock();
        let queue = queues.get(app)?;
        let waiting = queue.waiting.iter().rfind(|job| job.account.as_deref() == account);
        if let Some(job) = waiting {
            return Some(job.settled.subscribe());
        }
        let (_, settled) = queue.publishing.iter().rfind(|(author, _)| author.as_deref() == account)?;
        Some(settled.clone())
    }
}

struct Job {
    account: Option<String>,
    settled: watch::Sender<()>,
    revision: String,
    private: bool,
    action: ActionDefinition,
    params: Vec<Value>,
    request: BatchAdmission,
    reply: oneshot::Sender<Reply>,
}

impl Job {
    fn cancelled(&self) -> bool {
        self.reply.is_closed() || self.request.cancellation.is_cancelled()
    }

    fn matches(&self, deployment: &Deployment) -> bool {
        self.revision == deployment.artifact_version
            && self.private == crate::is_private(deployment)
            && crate::modules::is_on(&deployment.modules, "actions")
    }
}

pub(super) fn supports_batch(
    state: &AppState,
    deployment: &Deployment,
    action: &ActionDefinition,
) -> bool {
    eligible(action) && state.app_recovery.protects(&deployment.id)
}

fn eligible(action: &ActionDefinition) -> bool {
    action.kind == "mutation"
        && action.issue.is_none()
        && action.signal.is_none()
        && action.notify.is_none()
        && action.subscribe.is_none()
}

pub(super) async fn submit(
    state: &AppState,
    deployment: &Deployment,
    action: &ActionDefinition,
    params: Vec<Value>,
    account: Option<&str>,
    request: BatchAdmission,
) -> Reply {
    let (reply, response) = oneshot::channel();
    let job = Job {
        account: account.map(str::to_owned),
        settled: watch::Sender::new(()),
        revision: deployment.artifact_version.clone(),
        private: crate::is_private(deployment),
        action: action.clone(),
        params,
        request,
        reply,
    };
    let app = &deployment.id;
    let writer = {
        let mut queues = state.guards.action_commits.lock();
        match queues.entry(app.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(Queue { waiting: VecDeque::from([job]), publishing: Vec::new() });
                Some(Writer {
                    state: state.clone(),
                    app: app.clone(),
                    registered: true,
                }) } Entry::Occupied(mut entry) => { let queue = &mut entry.get_mut().waiting;
                if queue.len() == MAX_QUEUED {
                    queue.retain(|job| !job.cancelled());
                    if queue.len() == MAX_QUEUED {
                        return Err(ActionFailure::Busy(crate::limits::STATEMENT_WAIT));
                    }
                }
                queue.push_back(job);
                None } } };
    if let Some(writer) = writer {
        tokio::spawn(writer.serve());
    }
    response
        .await
        .unwrap_or_else(|_| Err(unavailable("The action writer stopped.")))
}

struct Writer {
    state: AppState,
    app: String,
    registered: bool,
}

impl Writer {
    fn has_work(&mut self) -> bool {
        let mut queues = self.state.guards.action_commits.lock();
        if queues[&self.app].waiting.is_empty() {
            queues.remove(&self.app);
            self.registered = false;
            return false;
        }
        true
    }

    async fn next_batch(&self) -> Batch {
        let lock = action_lock(&self.state, &self.app, "mutation").await;
        let mut queues = self.state.guards.action_commits.lock();
        let queue = queues.get_mut(&self.app).expect("registered writer");
        queue.waiting.retain(|job| !job.cancelled());
        let jobs: Vec<Job> = queue.waiting.drain(..queue.waiting.len().min(MAX_BATCH)).collect();
        queue.publishing = jobs.iter().map(|job| (job.account.clone(), job.settled.subscribe())).collect();
        Batch { jobs, _lock: lock }
    }

    async fn serve(mut self) {
        while self.has_work() {
            let mut batch = self.next_batch().await;
            let current = crate::deployment_by_id(&self.state, &self.app).await;
            for job in batch.jobs.extract_if(.., |job| {
                !current
                    .as_ref()
                    .is_some_and(|deployment| job.matches(deployment))
            }) {
                let _ = job.reply.send(Err(ActionFailure::Conflict(
                    "The app changed while the action was waiting. Retry the request.".into(),
                )));
            }
            if batch.jobs.is_empty() {
                continue;
            }

            let state = self.state.clone();
            let app = self.app.clone();
            if tokio::task::spawn_blocking(move || batch.publish(state, &app))
.await.is_err() { return;
            }
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if self.registered {
            self.state.guards.action_commits.lock().remove(&self.app);
        }
    }
}

fn unavailable(message: &str) -> ActionFailure {
    ActionFailure::Unavailable(message.into())
}

enum Outcome {
    Sql(Result<Ran>),
    Busy(Duration),
    Cancelled,
}

struct Batch {
    jobs: Vec<Job>,
    _lock: ActionLock,
}

impl Batch {
    fn publish(mut self, state: AppState, app: &str) {
        match execute_batch(&state, app, &mut self) {
            Ok(outcomes) => {
                for (job, outcome) in self.jobs.into_iter().zip(outcomes) {
                    let response = match outcome {
                        Outcome::Sql(result) => Ok(result),
                        Outcome::Busy(wait) => Err(ActionFailure::Busy(wait)),
                        Outcome::Cancelled => continue,
                    };
                    let _ = job.reply.send(response);
                }
            }
            Err(error) => {
                eprintln!("Could not confirm grouped SQLite actions for app {app}: {error:#}");
                for job in self.jobs {
                    let _ = job.reply.send(Err(unavailable(
                        "The app database could not confirm its S3 commit.",
                    )));
                }
            }
        }
    }
}

fn execute_batch(state: &AppState, app: &str, batch: &mut Batch) -> Result<Vec<Outcome>> {
    let jobs = &mut batch.jobs;
    let runtime = Handle::current();
    state.app_recovery.ensure_data_and_identity(app)?;
    let database = state.app_recovery.database(app).context("The app has no S3 writer.")?;
    let mut connection = None;
    let mut frames = Vec::with_capacity(jobs.len());
    let mut outcomes = Vec::with_capacity(jobs.len());

    for job in jobs {
        if job.cancelled() {
            outcomes.push(Outcome::Cancelled);
            continue;
        }
        let permit = match runtime.block_on(state.guards.statement_permit(app)) {
            Ok(permit) => permit,
            Err(wait) => {
                outcomes.push(Outcome::Busy(wait));
                continue;
            }
        };
        if job.cancelled() {
            outcomes.push(Outcome::Cancelled);
            continue;
        }
        state.app_recovery.ensure_data_and_identity(app)?;
        if connection.is_none() {
            let external = runtime.block_on(database.begin_external_commit())?;
            let path = crate::layout::database(&state.data_root, app);
            let sqlite = match BatchConnection::open(&path) {
                Ok(sqlite) => sqlite,
                Err(error) => {
                    external.finish();
                    return Err(error);
                }
            };
            let reader = if crate::installation::app_catalog::enabled(state) {
                super::confirmed::pin(&path).ok()
            } else {
                None
            };
            connection = Some((sqlite, reader, external));
        }
        let outcome = if job.cancelled() {
            Outcome::Cancelled
        } else {
            let (connection, _, _) = connection.as_mut().expect("group connection is open");
            Outcome::Sql(connection.transaction(&mut frames, &job.action, std::mem::take(&mut job.params))?) };
        drop(permit);
        outcomes.push(outcome);
    }

    if let Some((connection, reader, external)) = connection {
        let confirmation = if frames.is_empty() {
            drop(reader);
            Ok(())
        } else {
            let _published = reader.map(|reader| {
                let job = &batch.jobs[0];
                state.guards.action_commits.readers.publish(app, &job.revision, job.private, reader)
            });
            runtime.block_on(external.confirm_commits(frames)).map(|_| ())
        };
        drop(connection);
        if let Err(failure) = confirmation {
            if database.needs_restore() {
                external.finish();
            }
            return Err(failure);
        }
        let verified = runtime.block_on(database.verify_reader())
            .and_then(|_| state.app_recovery.ensure_data_and_identity(app));
        external.finish();
        verified?;
    }
    Ok(outcomes)
}

#[derive(Default)]
struct WalCapture {
    frame: Cell<u32>,
    invalid: Cell<bool>,
}

unsafe extern "C" fn observe_commit(
    context: *mut c_void,
    _database: *mut ffi::sqlite3,
    _name: *const c_char,
    frames: c_int,
) -> c_int {
    let capture = unsafe { &*context.cast::<WalCapture>() };
    if frames <= 0 || capture.frame.replace(frames as u32) != 0 {
        capture.invalid.set(true);
    }
    ffi::SQLITE_OK
}

struct BatchConnection {
    connection: Connection,
    capture: Rc<WalCapture>,
}

impl BatchConnection {
    fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        connection.pragma_update(None, "wal_autocheckpoint", 0)?;
        let mode: String = connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        ensure!(mode.eq_ignore_ascii_case("wal"), "The app database is outside WAL mode.");
        crate::app_data::restrict_app_database(&connection, Default::default())?;

        let capture = Rc::new(WalCapture::default());
        unsafe {
            ffi::sqlite3_wal_hook(
                connection.handle(),
                Some(observe_commit),
                Rc::as_ptr(&capture).cast_mut().cast(),
            );
        }
        Ok(Self {
            connection,
            capture,
        })
    }

    fn transaction(
        &mut self,
        frames: &mut Vec<u32>,
        action: &ActionDefinition,
        params: Vec<Value>,
    ) -> Result<Result<Ran>> {
        let connection = &mut self.connection;
        crate::app_data::arm_deadline(connection)?;
        unsafe { ffi::sqlite3_set_last_insert_rowid(connection.handle(), 0) };
        let result = (|| {
            let tx = connection.transaction()?;
            let ran = super::run_mutation_on_connection(&tx, action, params)?;
            tx.commit()?;
            Ok(ran) })();

        ensure!(connection.is_autocommit(), "The action left a transaction open.");
        ensure!(!self.capture.invalid.get(), "The action emitted an invalid WAL boundary.");
        let frame = self.capture.frame.replace(0);
        if frame != 0 {
            ensure!(result.is_ok(), "A failed action emitted a WAL boundary.");
            ensure!(frames.last().is_none_or(|last| *last < frame), "WAL boundaries did not increase.");
            frames.push(frame);
        }
        Ok(result)
    }
}

impl Drop for BatchConnection {
    fn drop(&mut self) {
        unsafe {
            ffi::sqlite3_wal_hook(self.connection.handle(), None, std::ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests;
