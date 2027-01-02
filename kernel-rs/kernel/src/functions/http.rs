use super::file_resources::{self, FileResources};
use super::invocation::{Admission, InvocationConfig};
use super::trace::{self, TraceBuffer, TraceContext, TraceRecord};
use super::{Function, invocation as function_data, runtime::RunProgress};
use crate::{
    AppState, Deployment, Operation,
    usage::{FunctionOutcome, FunctionTiming},
};
use axum::{
    Json,
    body::{Body, BodyDataStream, Bytes},
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use konae_functions_executor::{
    Budget, Input, InvocationResources, Output, RequestBody,
    protocol::{DOCUMENTS_RENDER, FILES_OPEN, FILES_SAVE, FILES_SAVE_BEGIN, FILES_SAVE_FINISH, OCR_SCAN},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(crate) const MAX_FUNCTION_BODY_BYTES: usize = 100_000_000;
const MAX_AGGREGATE_PENDING_BODY_BYTES: usize = 8 * 1024 * 1024;
static FUNCTION_BODY_BUDGET: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();

fn function_body_budget() -> Arc<tokio::sync::Semaphore> {
    FUNCTION_BODY_BUDGET.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_AGGREGATE_PENDING_BODY_BYTES))).clone()
}

enum BodyFrame {
    Data(Vec<u8>, bool, tokio::sync::OwnedSemaphorePermit),
}
impl BodyFrame {
    fn chunk(self, maximum: usize) -> Result<konae_functions_executor::RequestBodyChunk, String> {
        let Self::Data(bytes, last, permit) = self;
        if bytes.len() > maximum {
            return Err("worker_protocol_error".into());
        }
        Ok(konae_functions_executor::RequestBodyChunk::retaining(bytes, last, Box::new(permit)))
    }
}
#[derive(Default)]
struct BodyState {
    length: usize,
    digest: Sha256,
    complete: bool,
    error: Option<&'static str>,
}
impl BodyState {
    fn record(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        if self.length.saturating_add(bytes.len()) > MAX_FUNCTION_BODY_BYTES {
            return Err("body_too_large");
        }
        self.length += bytes.len();
        self.digest.update(bytes);
        Ok(())
    }
}
struct IngressBody {
    receiver: Mutex<tokio::sync::mpsc::Receiver<BodyFrame>>,
    state: Mutex<BodyState>,
    #[cfg(test)]
    reads: std::sync::atomic::AtomicUsize,
}
impl konae_functions_executor::RequestBody for IngressBody {
    fn read_chunk(&self, maximum: usize) -> Result<konae_functions_executor::RequestBodyChunk, String> {
        #[cfg(test)]
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match self.receiver.lock().unwrap().blocking_recv() {
            Some(frame) => frame.chunk(maximum),
            None => {
                let state = self.state.lock().unwrap();
                match state.error {
                    Some(code) => Err(code.into()),
                    None if state.complete => Ok(konae_functions_executor::RequestBodyChunk::new(Vec::new(), true)),
                    None => Err("worker_protocol_error".into()),
                }
            }
        }
    }
    fn arrived_chunk(&self, maximum: usize) -> Result<Option<konae_functions_executor::RequestBodyChunk>, String> {
        let frame = self.receiver.lock().unwrap().try_recv().ok();
        frame.map(|frame| frame.chunk(maximum)).transpose()
    }
    fn complete(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.complete && state.error.is_none()
    }
}
impl IngressBody {
    fn request_fingerprint_input(
        &self,
        method: &str,
        intake: Option<&super::intake::IntakeEvent>,
    ) -> Option<(usize, [u8; 32])> {
        if method == "POST" {
            intake.and_then(|event| event.request_body_summary()).or_else(|| self.summary())
        } else {
            Some((0, Sha256::digest([]).into()))
        }
    }

    fn channel(complete: bool) -> (tokio::sync::mpsc::Sender<BodyFrame>, Arc<Self>) {
        let (sender, receiver) = tokio::sync::mpsc::channel(2);
        let ingress = Arc::new(Self {
            receiver: Mutex::new(receiver),
            state: Mutex::new(BodyState { complete, ..BodyState::default() }),
            #[cfg(test)]
            reads: std::sync::atomic::AtomicUsize::new(0),
        });
        (sender, ingress)
    }

    fn drain(&self) -> Result<(), String> {
        loop {
            match self.read_chunk(konae_functions_executor::protocol::BODY_CHUNK_BYTES) {
                Ok(chunk) if chunk.done => return Ok(()),
                Ok(_) => {}
                Err(code) => return Err(code),
            }
        }
    }
    fn summary(&self) -> Option<(usize, [u8; 32])> {
        let state = self.state.lock().unwrap();
        (state.complete && state.error.is_none()).then(|| (state.length, state.digest.clone().finalize().into()))
    }
}
struct BodyPump(tokio::task::JoinHandle<()>);
impl BodyPump {
    #[cfg(test)]
    async fn cancel(&mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}
impl Drop for BodyPump {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn next_body_chunk(stream: &mut BodyDataStream, budget: &Budget) -> Result<Option<Bytes>, &'static str> {
    tokio::time::timeout_at(tokio::time::Instant::from_std(budget.deadline()), stream.next())
        .await
        .map_err(|_| "deadline_exceeded")?
        .transpose()
        .map_err(|_| "invalid_body")
}

#[cfg(test)]
fn start_body_pump(body: Body, budget: Budget) -> (Arc<IngressBody>, BodyPump) {
    start_body_pump_with_length(body, budget, None)
}

fn start_body_pump_with_length(body: Body, budget: Budget, declared: Option<usize>) -> (Arc<IngressBody>, BodyPump) {
    let (sender, ingress) = IngressBody::channel(false);
    let state = ingress.clone();
    let task = tokio::spawn(async move {
        let mut body = body;
        loop {
            let item = tokio::time::timeout_at(
                tokio::time::Instant::from_std(budget.deadline()),
                http_body_util::BodyExt::frame(&mut body),
            )
            .await;
            let frame = match item {
                Err(_) => {
                    state.state.lock().unwrap().error = Some("deadline_exceeded");
                    return;
                }
                Ok(None) => {
                    state.state.lock().unwrap().complete = true;
                    return;
                }
                Ok(Some(Err(_))) => {
                    state.state.lock().unwrap().error = Some("invalid_body");
                    return;
                }
                Ok(Some(Ok(frame))) => frame,
            };
            let Ok(chunk) = frame.into_data() else {
                continue;
            };
            let size = konae_functions_executor::protocol::BODY_CHUNK_BYTES;
            let received = state.state.lock().unwrap().length.saturating_add(chunk.len());
            let ended = axum::body::HttpBody::is_end_stream(&body) || declared.is_some_and(|length| received == length);
            let total = chunk.len().div_ceil(size);
            for (index, bytes) in chunk.chunks(size).enumerate() {
                let last = ended && index + 1 == total;
                {
                    let mut state = state.state.lock().unwrap();
                    if let Err(code) = state.record(bytes) {
                        state.error = Some(code);
                        return;
                    }
                    if last {
                        state.complete = true;
                    }
                }
                let permit = match function_body_budget().try_acquire_many_owned(bytes.len() as u32) {
                    Ok(permit) => permit,
                    Err(_) => {
                        state.state.lock().unwrap().error = Some("function.capacity");
                        return;
                    }
                };
                let frame = BodyFrame::Data(bytes.to_vec(), last, permit);
                if !matches!(
                    tokio::time::timeout_at(tokio::time::Instant::from_std(budget.deadline()), sender.send(frame),)
                        .await,
                    Ok(Ok(()))
                ) {
                    state.state.lock().unwrap().error = Some("deadline_exceeded");
                    return;
                }
            }
        }
    });
    (ingress, BodyPump(task))
}

fn open_ingress(body: Body, budget: &Budget, declared: Option<usize>) -> (Arc<IngressBody>, Option<BodyPump>) {
    if axum::body::HttpBody::is_end_stream(&body) {
        return (IngressBody::channel(true).1, None);
    }
    let (ingress, pump) = start_body_pump_with_length(body, budget.clone(), declared);
    (ingress, Some(pump))
}

struct Cancel(Budget);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
#[derive(Clone)]
pub(super) struct ResponseCode(pub String);
struct NativeTraceCompletion(TraceBuffer);
impl Drop for NativeTraceCompletion {
    fn drop(&mut self) {
        self.0.native_finished();
    }
}
struct Timed {
    response: Response,
    queue: Duration,
    initialization: Duration,
    execution: Duration,
    cold: bool,
    outcome: FunctionOutcome,
    error_code: Option<String>,
    error_detail: Option<String>,
}
struct PreparedRun {
    _write_slot: Option<tokio::sync::OwnedSemaphorePermit>,
    lease: super::runtime::Lease,
    config: InvocationConfig,
    body: Arc<IngressBody>,
    body_pump: Option<BodyPump>,
}

struct ActionResources {
    _slot: crate::limits::StatementPermit,
    _lock: crate::ActionLock,
}

impl ActionResources {
    async fn acquire(
        state: &AppState,
        deployment: &str,
        method: &str,
        budget: &Budget,
        trace: &TraceBuffer,
    ) -> Result<Self, &'static str> {
        tokio::time::timeout_at(tokio::time::Instant::from_std(budget.deadline()), async {
            let lock = {
                let _phase = trace.phase("konae.function.action_lock_wait");
                crate::action_lock(state, deployment, if method == "GET" { "query" } else { "mutation" }).await
            };
            let slot = {
                let _phase = trace.phase("konae.function.statement_wait");
                state.guards.statement_permit(deployment).await.map_err(|_| "function.capacity")?
            };
            Ok(Self { _slot: slot, _lock: lock })
        })
        .await
        .map_err(|_| "deadline_exceeded")?
    }

    fn in_worker(
        state: &AppState,
        deployment: &str,
        method: &str,
        budget: &Budget,
        trace: &TraceBuffer,
        files: &FileResources<'_>,
    ) -> Result<Self, &'static str> {
        files.enter_actions(method);
        tokio::runtime::Handle::current().block_on(Self::acquire(state, deployment, method, budget, trace))
    }
}

enum ActionAdmissionFailure {
    Resource(&'static str),
    Data(function_data::Failure),
}

struct InvocationLocks {
    _publication: crate::NamedLockGuard,
    _generation: tokio::sync::OwnedRwLockReadGuard<()>,
    _operation: Option<Operation>,
}
enum Prepared {
    Replay(Box<Timed>),
    Run(Box<PreparedRun>),
}
enum ReceiptPrelookup {
    Continue(Body),
    Replay(Box<Timed>),
}
async fn read_replay_body(body: Body, budget: &Budget) -> Result<(usize, [u8; 32]), Response> {
    let mut incoming = body.into_data_stream();
    let mut state = BodyState::default();
    while let Some(chunk) = next_body_chunk(&mut incoming, budget)
        .await
        .map_err(|code| if code == "deadline_exceeded" { executor_failure(code) } else { request_body_failure(code) })?
    {
        state.record(&chunk).map_err(request_body_failure)?;
    }
    Ok((state.length, state.digest.finalize().into()))
}
struct Completion {
    response: Response,
    outcome: FunctionOutcome,
    code: Option<String>,
    detail: Option<String>,
}

impl Completion {
    fn new(response: Response, outcome: FunctionOutcome) -> Self {
        Self { response, outcome, code: None, detail: None }
    }

    fn failure(response: Response, code: &str, detail: Option<String>) -> Self {
        Self { response, outcome: outcome(code), code: Some(code.to_owned()), detail }
    }

    fn native(error: function_data::Failure) -> Self {
        Self::failure(failure(error.status, error.code, &error.message), error.code, Some(error.message))
    }

    fn worker(error: &anyhow::Error, native: Option<function_data::Failure>, budget: &Budget) -> Self {
        if let Some(error) = native {
            return Self::native(error);
        }
        let code = budget.failure_code().unwrap_or_else(|| executor_error_code(error));
        Self::failure(executor_failure(code), code, konae_functions_executor::error_detail(error).map(str::to_owned))
    }
}

impl Timed {
    fn refusal(response: Response, elapsed: Duration) -> Self {
        let error_code = response.extensions().get::<ResponseCode>().map(|value| value.0.clone());
        Self {
            response,
            queue: elapsed,
            initialization: Duration::ZERO,
            execution: Duration::ZERO,
            cold: false,
            outcome: FunctionOutcome::Refused,
            error_code,
            error_detail: None,
        }
    }
}

#[expect(clippy::too_many_arguments)]
async fn prelookup_receipt(
    database: &Path,
    locks: Option<Arc<InvocationLocks>>,
    actor: Option<&str>,
    function_name: &str,
    key: &str,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: Body,
    budget: &Budget,
    started: Instant,
) -> Result<ReceiptPrelookup, Response> {
    let database = database.to_owned();
    let actor = actor.map(str::to_owned);
    let function_name = function_name.to_owned();
    let key = key.to_owned();
    let lookup_budget = budget.clone();
    let candidate = tokio::task::spawn_blocking(move || {
        let _locks = locks;
        function_data::lookup_receipt(&database, actor.as_deref(), &function_name, &key, &lookup_budget)
    })
    .await
    .map_err(|_| failure(500, "receipt_lookup_failed", "The function receipt lookup failed."))?
    .map_err(data_refusal)?;
    let Some(stored_fingerprint) = candidate else {
        return Ok(ReceiptPrelookup::Continue(body));
    };
    let (body_len, body_digest) = read_replay_body(body, budget).await?;
    let fingerprint =
        function_data::request_fingerprint_v3(method, path, body_len, &body_digest, headers).map_err(data_refusal)?;
    if fingerprint != stored_fingerprint {
        return Err(failure(409, "idempotency_conflict", "Idempotency-Key was already used with a different request."));
    }
    let replay = function_data::Failure::replay();
    Ok(ReceiptPrelookup::Replay(Box::new(Timed {
        response: data_refusal(replay),
        queue: started.elapsed(),
        initialization: Duration::ZERO,
        execution: Duration::ZERO,
        cold: false,
        outcome: FunctionOutcome::Replayed,
        error_code: None,
        error_detail: None,
    })))
}

fn data_refusal(error: function_data::Failure) -> Response {
    failure(error.status, error.code, &error.message)
}

fn failure(status: u16, code: &str, message: &str) -> Response {
    let mut response = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(json!({"error":message,"code":code})),
    )
        .into_response();
    response.extensions_mut().insert(ResponseCode(code.to_owned()));
    response
}
fn executor_failure(code: &str) -> Response {
    let code = public_executor_code(code);
    let (status, message) = match code {
        "function.operation-forbidden" => (403, "The function cannot invoke this operation."),
        "authentication-required" => (401, "authentication-required"),
        file_resources::AFTER_ACTION => {
            (409, "Complete storage, OCR and document rendering before calling Server Actions in this request.")
        }
        file_resources::SAVE_CONFLICT => (409, "This Files idempotency key already names a different save."),
        file_resources::DESTINATION_REFUSED => (403, "The app did not authorize this file destination."),
        file_resources::INVALID_INPUT => (400, "The file name, options or idempotency key are invalid."),
        file_resources::LIMIT => (429, "The function exceeded its Files limit."),
        file_resources::UNAVAILABLE => (503, "The function could not access Files."),
        "sandbox_unavailable" => (503, "The host cannot apply the required OS isolation to function workers."),
        "worker_protocol_mismatch" => (
            503,
            "The Function runner protocol is incompatible. Restart the service with a matching Kernel and runner pair.",
        ),
        "deadline_exceeded" | "cancelled" => (504, "The function exceeded its execution budget."),
        "mutation_outcome_unknown" => {
            (409, "The mutation outcome is unknown. Repeat this request with the same Idempotency-Key.")
        }
        "function.runner-unavailable"
        | "containment_unavailable"
        | "function.capacity"
        | "queue_full"
        | "cache_busy" => (503, "The function executor is unavailable."),
        "worker_failed"
        | "worker_initialization_failed"
        | "worker_execution_failed"
        | "worker_protocol_error"
        | "invalid_response"
        | "worker_memory_limit"
        | "response_too_large"
        | "pending_work" => (502, "The function could not complete."),
        _ => (500, "The function could not complete."),
    };
    failure(status, code, message)
}
fn request_body_failure(code: &str) -> Response {
    let (status, message) = match code {
        "body_too_large" => (413, "The function request exceeds 100000000 bytes."),
        "function.capacity" => (503, "The function request capacity is full."),
        "invalid_body" => (400, "The function request body could not be read."),
        _ => (504, "The function exceeded its execution budget."),
    };
    failure(status, code, message)
}

fn public_executor_code(code: &str) -> &str {
    match code {
        "resource_byte_limit" | "resource_message_limit" | "resource_handle_limit" => file_resources::LIMIT,
        _ => code,
    }
}
fn executor_error_code(error: &anyhow::Error) -> &str {
    public_executor_code(konae_functions_executor::error_code(error))
}
fn outcome(code: &str) -> FunctionOutcome {
    match code {
        "deadline_exceeded" | "cancelled" => FunctionOutcome::DeadlineExceeded,
        "mutation_outcome_unknown" => FunctionOutcome::MutationOutcomeUnknown,
        function_data::IDEMPOTENCY_REPLAY_CODE => FunctionOutcome::Replayed,
        _ => FunctionOutcome::Failed,
    }
}

const COOPERATIVE_CANCEL_GRACE: Duration = Duration::from_millis(200);

fn abort_after_cancel_grace(budget: Budget) {
    tokio::spawn(async move {
        tokio::time::sleep(COOPERATIVE_CANCEL_GRACE).await;
        budget.abort();
    });
}

fn interrupted(budget: &Budget, code: &str, started: Instant, progress: &RunProgress) -> Timed {
    let mutation = budget.cancel();
    let code = if mutation.may_have_committed() { "mutation_outcome_unknown" } else { code };
    let now = Instant::now();
    let queue = progress
        .initialization_started
        .or(progress.execution_started)
        .unwrap_or(now)
        .saturating_duration_since(started);
    let initialization = progress
        .initialization_started
        .map(|at| progress.execution_started.or(progress.finished).unwrap_or(now).saturating_duration_since(at))
        .unwrap_or_default();
    let execution = progress.execution_started.map(|at| now.saturating_duration_since(at)).unwrap_or_default();
    Timed {
        response: executor_failure(code),
        queue,
        initialization,
        execution,
        cold: progress.cold,
        outcome: outcome(code),
        error_code: Some(code.to_owned()),
        error_detail: None,
    }
}

fn record(
    state: &AppState,
    deployment: &Deployment,
    name: String,
    budget: &Budget,
    started: Instant,
    timed: Timed,
    trace: &TraceBuffer,
) -> Response {
    if timed.response.extensions().get::<CronSkipped>().is_some() {
        return timed.response;
    }
    let now = Instant::now();
    let status = timed.response.status().as_u16();
    trace.set_root_error(timed.error_code.as_deref());
    let timing = FunctionTiming {
        name,
        version: deployment.artifact_version.clone(),
        budget: budget.deadline().duration_since(started),
        total: now.duration_since(started),
        queue: timed.queue,
        initialization: timed.initialization,
        execution: timed.execution,
        cold: timed.cold,
        timed_out: now >= budget.deadline(),
        outcome: timed.outcome,
        error_code: timed.error_code,
        error_detail: timed.error_detail,
    };
    if timed.outcome == FunctionOutcome::Replayed {
        let _ = trace.push(TraceRecord {
            parent: Some(0),
            name: "konae.function.receipt_replay",
            duration_us: timed.queue.as_micros().min(u64::MAX as u128) as u64,
            error_code: Some(function_data::IDEMPOTENCY_REPLAY_CODE),
            ..TraceRecord::default()
        });
    }
    let outcome = timed.outcome.name();
    let data_root = state.data_root.clone();
    let deployment_id = deployment.id.clone();
    let local = state.execution_mode.is_test();
    crate::usage::function_capture(data_root, deployment_id, timing, trace.clone(), local);
    trace.finish(status, outcome);
    let mut response = timed.response;
    trace::attach_response(&mut response, trace);
    response
}
fn declaration<'a>(deployment: &'a Deployment, path: &str) -> Option<(&'a str, &'a Function)> {
    deployment
        .server
        .as_ref()?
        .manifest
        .functions
        .iter()
        .find(|(_, f)| {
            f.access != "scheduled"
                && (path == f.mount || path.strip_prefix(&f.mount).is_some_and(|rest| rest.starts_with('/')))
        })
        .map(|(name, function)| (name.as_str(), function))
}

async fn http_actor(
    state: &AppState,
    deployment: &Deployment,
    function: &Function,
    method: &Method,
    headers: &HeaderMap,
    peer: Option<std::net::SocketAddr>,
) -> Result<Option<String>, Response> {
    if !function.methods.iter().any(|allowed| allowed == method.as_str()) {
        let mut response =
            failure(405, "function.method-not-allowed", "The function does not declare this HTTP method.");
        response.headers_mut().insert(header::ALLOW, HeaderValue::from_str(&function.methods.join(", ")).unwrap());
        return Err(response);
    }
    if !crate::same_origin(headers) || crate::path::foreign_referer(state, headers, &deployment.id) {
        return Err(failure(403, "function.origin-refused", "Cross-origin function request rejected."));
    }
    if crate::runtime::bearer(headers).is_some_and(|token| token.starts_with("lbk_")) {
        return Err(failure(403, "function.key-refused", "Functions do not accept API keys."));
    }
    let actor = if crate::modules::is_on(&deployment.modules, "auth") {
        crate::authenticate_deployment(state, deployment, headers).await?
    } else {
        None
    };
    if (crate::is_private(deployment) || function.access == "authenticated") && actor.is_none() {
        return Err(failure(401, "authentication-required", "authentication-required"));
    }
    let client = state.guards.client_ip(peer, headers);
    let limited =
        state.guards.check_action(&deployment.id, actor.as_ref().map(|user| user.user_id.as_str()), || client);
    limited.map_err(crate::http::rate_limited)?;
    Ok(actor.map(|user| user.user_id))
}

#[derive(Clone, Copy)]
pub(super) enum Trigger<'a> {
    Http,
    Background(&'a super::background::Queue),
    Cron { id: &'a str, at: u64, manual: bool },
    Intake(&'a super::intake::IntakeEvent),
}

#[derive(Clone)]
pub(super) struct CronSkipped;

pub(crate) async fn dispatch(
    state: &Arc<AppState>,
    observed: &Deployment,
    mut request: Request,
) -> Result<Response, Request> {
    let Some((observed_name, function)) = declaration(observed, request.uri().path()) else {
        return Err(request);
    };
    let verify_read_response =
        state.app_recovery.protects(&observed.id) && request.method() == Method::GET && !function.actions.is_empty();
    let fenced_post = request.method() == Method::POST && !function.actions.is_empty();
    if verify_read_response {
        request.extensions_mut().insert(crate::server::DatabaseReadResponse);
    } else if !fenced_post && let Err(failure) = state.app_recovery.verify_available(&observed.id).await {
        return Ok(crate::error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string()));
    }
    let mut response = invoke(state, observed, observed_name.to_owned(), request, Trigger::Http).await?;
    if verify_read_response {
        response.extensions_mut().insert(crate::server::DatabaseReadResponse);
    }
    Ok(response)
}

pub(super) async fn invoke(
    state: &Arc<AppState>,
    observed: &Deployment,
    observed_name: String,
    request: Request,
    trigger: Trigger<'_>,
) -> Result<Response, Request> {
    let started = Instant::now();
    let verify_read_response = request.extensions().get::<crate::server::DatabaseReadResponse>().is_some();
    let runner_kind = if super::runtime::wasm_selected() { "wasm" } else { "deno" };
    let mut trace_context = TraceContext::from_headers(request.headers(), false);
    trace_context.sampled = state
        .otlp
        .as_ref()
        .map(|exporter| exporter.should_sample(&trace_context.trace_id))
        .unwrap_or(state.execution_mode.is_test());
    let exporter = state.otlp.clone().filter(|_| trace_context.sampled);
    let trace = TraceBuffer::new_with_exporter(trace_context, started, runner_kind, exporter);
    let timeout = match trigger {
        Trigger::Background(_) | Trigger::Intake(_) => {
            state.functions.processing.deadline(&observed.id, state.functions.deadline)
        }
        _ => state.functions.deadline,
    };
    let budget = Budget::until(started + timeout);
    let _cancel = Cancel(budget.clone());
    let deadline = tokio::time::Instant::from_std(budget.deadline());
    let preparation_timeout = || interrupted(&budget, "deadline_exceeded", started, &RunProgress::default());
    let record_invocation =
        |deployment: &Deployment, name, timed| record(state, deployment, name, &budget, started, timed, &trace);
    let early_admission = if matches!(trigger, Trigger::Http)
        && !crate::is_private(observed)
        && declaration(observed, request.uri().path()).is_some_and(|(_, function)| function.access == "anonymous")
    {
        match state.functions.admit(&observed.id, &budget) {
            Ok(admission) => Some(admission),
            Err(code) if code == "queue_full" => {
                let timed = Timed::refusal(executor_failure(&code), started.elapsed());
                return Ok(record_invocation(observed, observed_name, timed));
            }
            Err(_) => None,
        }
    } else {
        None
    };
    let skip_cron = || (StatusCode::NO_CONTENT, axum::Extension(CronSkipped)).into_response();
    let intake_release_unavailable =
        || failure(409, "intake.release-unavailable", "The accepted File intake release is unavailable.");
    let operation = request.extensions().get::<Operation>().cloned();
    let (locks, deployment) = match tokio::time::timeout_at(deadline, async {
        let generation = state.copies.generations.clone().read_owned().await;
        let publication = crate::AppLock::Publication.acquire(state, &observed.id, false).await;
        let deployment = state.deployments.read().await.shared_by_id(&observed.id);
        let locks = InvocationLocks { _publication: publication, _generation: generation, _operation: operation };
        (Arc::new(locks), deployment)
    })
    .await
    {
        Ok(held) => held,
        Err(_) if matches!(trigger, Trigger::Cron { manual: false, .. }) => return Ok(skip_cron()),
        Err(_) => {
            let timed = preparation_timeout();
            return Ok(record_invocation(observed, observed_name, timed));
        }
    };
    let Some(deployment) = deployment else {
        if matches!(trigger, Trigger::Intake(_)) {
            return Ok(intake_release_unavailable());
        }
        if matches!(trigger, Trigger::Cron { .. }) {
            return Ok(skip_cron());
        }
        let mut response = failure(404, "function.not-found", "Function not found.");
        trace::attach_response(&mut response, &trace);
        return Ok(response);
    };
    let (name, function) = match trigger {
        Trigger::Background(queue) => {
            if observed.artifact_version != deployment.artifact_version || !queue.permitted(state, &deployment) {
                return Ok(failure(409, "background.unavailable", "The background grant or release is unavailable."));
            }
            let Some((name, function)) = declaration(&deployment, request.uri().path()) else { return Err(request) };
            if name != queue.function
                || function.access != "authenticated"
                || !function.methods.iter().any(|m| m == "POST")
            {
                return Err(request);
            }
            (name.to_owned(), function.clone())
        }
        Trigger::Http => match declaration(&deployment, request.uri().path()) {
            Some((name, function)) => (name.to_owned(), function.clone()),
            None => return Err(request),
        },
        Trigger::Cron { id, at, manual } => {
            let Some(server) = &deployment.server else { return Ok(skip_cron()) };
            let Some(cron) = server.manifest.crons.get(id) else { return Ok(skip_cron()) };
            if deployment.artifact_version != observed.artifact_version
                || state.execution_mode.is_test() != manual
                || (!manual && !super::cron::released_before_slot(&deployment, at))
                || crate::maintenance::pause(&state.data_root, &deployment.id).is_some()
                || !crate::modules::is_on(&deployment.modules, "functions")
            {
                return Ok(skip_cron());
            }
            let Some(function) = server
                .manifest
                .functions
                .get(&cron.function)
                .filter(|fn_def| fn_def.access == "scheduled" && fn_def.operations.is_empty())
            else {
                return Ok(skip_cron());
            };
            (cron.function.clone(), function.clone())
        }
        Trigger::Intake(event) => {
            if deployment.artifact_version != event.release_id {
                return Ok(intake_release_unavailable());
            }
            let Some(function) = deployment
                .server
                .as_ref()
                .and_then(|server| server.manifest.functions.get(&event.function))
                .filter(|function| function.access == "scheduled")
            else {
                return Ok(intake_release_unavailable());
            };
            (event.function.clone(), function.clone())
        }
    };
    let require_replica = matches!(trigger, Trigger::Http)
        && request.method() == Method::POST
        && function.actions.iter().any(|action| state.copies.replica.requires(&deployment.id, action));
    let server_digest = super::pinned_release::release_digest(&deployment);
    if let Trigger::Cron { id, at, manual: false } = trigger {
        let folder = crate::layout::data(&state.data_root, &deployment.id);
        let name = super::cron::run_name(id);
        let locks = locks.clone();
        let task = tokio::task::spawn_blocking(move || {
            let _locks = locks;
            crate::usage::claim_cron(&folder, &name, super::cron::slot(at))
        });
        match task.await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return Ok(skip_cron()),
            _ => return Ok(failure(503, "cron.claim-failed", "The Kernel could not record the cron attempt.")),
        }
    }
    let prepare = async {
        if let Some(message) = crate::maintenance::pause(&state.data_root, &deployment.id) {
            return Err(crate::maintenance::refusal(&message));
        }
        crate::modules::require_on(&deployment.modules, "functions")
            .map_err(|refused| crate::refusal_error(&refused))?;
        if matches!(trigger, Trigger::Intake(_)) {
            crate::modules::require_on(&deployment.modules, "file-intake")
                .map_err(|refused| crate::refusal_error(&refused))?;
        }
        let actor_id = match trigger {
            Trigger::Http => {
                let peer = crate::request_peer(&request);
                http_actor(state, &deployment, &function, request.method(), request.headers(), peer).await?
            }
            Trigger::Background(queue) => Some(queue.user.clone()),
            Trigger::Cron { .. } | Trigger::Intake(_) => None,
        };
        let declared_length = crate::server::header_text(request.headers(), &header::CONTENT_LENGTH)
            .and_then(|value| value.parse::<usize>().ok());
        if declared_length.is_some_and(|length| length > MAX_FUNCTION_BODY_BYTES) {
            return Err(request_body_failure("body_too_large"));
        }
        let headers = [header::ACCEPT, header::CONTENT_TYPE]
            .into_iter()
            .filter_map(|name| {
                crate::server::header_text(request.headers(), &name)
                    .map(|value| (name.as_str().to_owned(), value.trim().to_owned()))
            })
            .collect::<Vec<_>>();
        let key = crate::server::header_text(request.headers(), "idempotency-key").map(str::to_owned);
        let path = request.uri().path_and_query().map(|value| value.as_str()).unwrap_or("/").to_owned();
        let method = request.method().as_str().to_owned();
        let has_data = !function.actions.is_empty();
        let mut request_body = Some(request.into_body());
        if has_data {
            crate::modules::require_on(&deployment.modules, "actions")
                .map_err(|refused| crate::refusal_error(&refused))?;
        }
        let trigger_name = match trigger {
            Trigger::Http | Trigger::Background(_) => "http",
            Trigger::Intake(_) => "intake",
            Trigger::Cron { .. } => "scheduled",
        };
        for operation in &function.operations {
            let module = super::module_for_trigger(operation, trigger_name)
                .ok_or_else(|| executor_failure("function.operation-forbidden"))?;
            crate::modules::check_requires("functions", module, crate::modules::is_on(&deployment.modules, module))
                .map_err(|refused| crate::refusal_error(&refused))?;
        }
        if has_data && method == "POST" {
            let key = function_data::required_receipt_key(key.as_deref()).map_err(data_refusal)?;
            let database = crate::layout::database(&state.data_root, &deployment.id);
            match prelookup_receipt(
                &database,
                Some(locks.clone()),
                actor_id.as_deref(),
                &name,
                key,
                &method,
                &path,
                &headers,
                request_body.take().unwrap(),
                &budget,
                started,
            )
            .await?
            {
                ReceiptPrelookup::Continue(body) => request_body = Some(body),
                ReceiptPrelookup::Replay(timed) => return Ok(Prepared::Replay(timed)),
            }
        }
        let cache_key = format!("{}:{}:{server_digest}", deployment.id, deployment.artifact_version);
        let admission = match early_admission {
            Some(admission) => admission,
            None => state.functions.admit(&deployment.id, &budget).map_err(|code| executor_failure(&code))?,
        };
        let write_slot = if has_data && method != "GET" {
            let _phase = trace.phase("konae.function.write_slot_wait");
            Some(
                state
                    .guards
                    .function_write_worker_permit(&deployment.id, state.functions.app_slots(), deadline)
                    .await
                    .map_err(executor_failure)?,
            )
        } else {
            None
        };
        let lease = {
            let _phase = trace.phase("konae.function.worker_wait");
            state
                .functions
                .lease_admitted(cache_key, &budget, admission)
                .await
                .map_err(|code| executor_failure(&code))?
        };
        let (body, body_pump) = match trigger {
            Trigger::Http | Trigger::Background(_) | Trigger::Intake(_) => {
                open_ingress(request_body.unwrap(), &budget, declared_length)
            }
            Trigger::Cron { .. } => (IngressBody::channel(true).1, None),
        };
        let program = crate::actions::checked_program(&state.data_root, &deployment)
            .map_err(|_| failure(500, "function.program-invalid", "The published actions cannot be read."))?;
        let config = InvocationConfig {
            app_id: deployment.id.clone(),
            release_id: deployment.artifact_version.clone(),
            database: has_data.then(|| crate::layout::database(&state.data_root, &deployment.id)),
            program,
            function_name: name.clone(),
            function,
            actor: actor_id,
            method,
            path,
            body_len: 0,
            fingerprint: String::new(),
            headers,
            idempotency_key: key,
        };
        Ok(Prepared::Run(Box::new(PreparedRun { _write_slot: write_slot, lease, config, body, body_pump })))
    };
    let prepared = tokio::time::timeout_at(deadline, prepare).await;
    let mut timed = match prepared {
        Err(_) => preparation_timeout(),
        Ok(Err(_)) if Instant::now() >= budget.deadline() => preparation_timeout(),
        Ok(Err(response)) => Timed::refusal(response, started.elapsed()),
        Ok(Ok(Prepared::Replay(timed))) => *timed,
        Ok(Ok(Prepared::Run(run))) => {
            let PreparedRun { _write_slot, mut lease, config, body, body_pump } = *run;
            let _body_pump = body_pump;
            let intake = match trigger {
                Trigger::Intake(event) => Some(event.clone()),
                _ => None,
            };
            let request_method = config.method.clone();
            let progress = lease.progress();
            let state = state.clone();
            let deployment = deployment.clone();
            let worker_budget = budget.clone();
            let name = name.clone();
            let worker_trace = trace.clone();
            trace.retain_native();
            let blocking_queued = trace.elapsed_us();
            let task = tokio::task::spawn_blocking(move || {
                worker_trace.record_phase("konae.function.blocking_wait", blocking_queued);
                let _native_trace_completion = NativeTraceCompletion(worker_trace.clone());
                let budget = worker_budget;
                let _locks = locks;
                let mut action_resources = None;
                let prepare_started = Instant::now();
                let bundles_result = pinned_bundle(&state, &deployment, &name);
                let prepare_us = prepare_started.elapsed().as_micros().min(u64::MAX as u128) as u64;
                let _ = worker_trace.push(TraceRecord {
                    parent: Some(0),
                    name: "konae.function.prepare",
                    start_us: worker_trace.elapsed_us().saturating_sub(prepare_us),
                    duration_us: prepare_us,
                    error_code: bundles_result.as_ref().err().map(|_| "function.artifact-changed"),
                    ..TraceRecord::default()
                });
                let bundles = match bundles_result {
                    Ok(bundles) => bundles,
                    Err(_) => {
                        return Timed::refusal(
                            failure(
                                503,
                                "function.artifact-changed",
                                "The function bundle does not match its published version.",
                            ),
                            started.elapsed(),
                        );
                    }
                };
                let began = Instant::now();
                let queue = began.duration_since(started);
                let mut native_failure = None;
                let mut admitted_actions = None;
                let granted = |operation| config.function.operations.iter().any(|grant| grant == operation);
                let files_open = granted(FILES_OPEN);
                let files_save = granted(FILES_SAVE);
                let ocr_scan = granted(OCR_SCAN);
                let documents_render = granted(DOCUMENTS_RENDER);
                let authenticated_post = request_method == "POST" && config.function.access == "authenticated";
                let actor = config.actor.clone();
                let files = FileResources::new(&state, &deployment, actor.as_deref(), authenticated_post, &budget);
                let input = Input {
                    url: format!("https://function.invalid{}", config.path),
                    method: config.method.clone(),
                    headers: config.headers.clone(),
                    body: Vec::new(),
                    body_len: 0,
                    actor: config.actor.clone().unwrap_or_default(),
                    operations: config.function.operations.clone(),
                };
                let mut config = Some(config);
                let mut admit_actions = |mut config: InvocationConfig, (body_len, body_digest): (usize, [u8; 32])| {
                    config.body_len = body_len;
                    config.fingerprint = function_data::request_fingerprint_v3(
                        &config.method,
                        &config.path,
                        body_len,
                        &body_digest,
                        &config.headers,
                    )
                    .map_err(ActionAdmissionFailure::Data)?;
                    if config.database.is_some() {
                        action_resources = Some(
                            ActionResources::in_worker(
                                &state,
                                &deployment.id,
                                &config.method,
                                &budget,
                                &worker_trace,
                                &files,
                            )
                            .map_err(ActionAdmissionFailure::Resource)?,
                        );
                    }
                    function_data::admit_checked_program(
                        config,
                        budget.clone(),
                        verify_read_response,
                        Some(&worker_trace),
                    )
                    .map_err(ActionAdmissionFailure::Data)
                };
                let mut ipc_sequence = 0u16;
                let request_body: Arc<dyn konae_functions_executor::RequestBody> = body.clone();
                let action_body = body.clone();
                let action_trace = worker_trace.clone();
                let handler_started = Instant::now();
                let resources =
                    (files_open || files_save || documents_render).then_some(&files as &dyn InvocationResources);
                let run = lease.run_stream(
                    &name,
                    &bundles,
                    input,
                    request_body,
                    resources,
                    &budget,
                    &mut |operation, args| {
                        ipc_sequence = ipc_sequence.saturating_add(1);
                        match operation {
                            FILES_OPEN if files_open => {
                                let _phase = action_trace.phase("konae.function.files_open");
                                return match &intake {
                                    Some(event) => files.open_intake(event, args),
                                    None => files.open(args),
                                };
                            }
                            FILES_SAVE_BEGIN if files_save => {
                                let _phase = action_trace.phase("konae.function.files_save_begin");
                                return files.begin_save(args);
                            }
                            FILES_SAVE_FINISH if files_save => {
                                let _phase = action_trace.phase("konae.function.files_save_finish");
                                return files.finish_save(args);
                            }
                            OCR_SCAN if ocr_scan => {
                                let _phase = action_trace.phase("konae.function.ocr_scan");
                                return match &intake {
                                    Some(event) => files.scan_intake(event, args),
                                    None => files.scan(args),
                                };
                            }
                            DOCUMENTS_RENDER if documents_render => {
                                let _phase = action_trace.phase("konae.function.documents_render");
                                return files.render(args);
                            }
                            _ => {}
                        }
                        if operation != "action" {
                            let _ = action_trace.push(TraceRecord {
                                error_code: Some("function.operation-forbidden"),
                                ..TraceRecord::action("<unknown>", ipc_sequence, action_trace.elapsed_us())
                            });
                            return Err("function.operation-forbidden".into());
                        }
                        if request_method == "POST" && intake.is_none() && !action_body.complete() {
                            let error = function_data::Failure {
                                code: "function.request-body-incomplete",
                                message: "Consume the complete request body before calling a Server Action.".into(),
                                status: 400,
                            };
                            return Err(native_failure.insert(error).code.to_owned());
                        }
                        let admission = if matches!(admitted_actions, Some(Admission::Run(_))) {
                            admitted_actions.as_mut().unwrap()
                        } else {
                            let summary = action_body
                                .request_fingerprint_input(&request_method, intake.as_ref())
                                .ok_or("worker_protocol_error")?;
                            let config = config.take().ok_or("worker_protocol_error")?;
                            match admit_actions(config, summary) {
                                Ok(admission) => admitted_actions.insert(admission),
                                Err(failure) => {
                                    let error = match failure {
                                        ActionAdmissionFailure::Data(error) => error,
                                        ActionAdmissionFailure::Resource(code) => {
                                            let (status, message) = if code == "function.capacity" {
                                                (503, "The function could not acquire a data slot.")
                                            } else {
                                                (504, "The function exceeded its execution budget.")
                                            };
                                            function_data::Failure { code, status, message: message.into() }
                                        }
                                    };
                                    return Err(native_failure.insert(error).code.to_owned());
                                }
                            }
                        };
                        let invocation = match admission {
                            Admission::Run(invocation) => invocation,
                            Admission::Replay(error) => return Err(error.code.to_owned()),
                        };
                        let Some(action) = args["name"].as_str() else {
                            let _ = action_trace.push(TraceRecord {
                                error_code: Some("function.input-invalid"),
                                ..TraceRecord::action("<unknown>", ipc_sequence, action_trace.elapsed_us())
                            });
                            return Err("function.input-invalid".into());
                        };
                        match invocation.action_traced(
                            action,
                            args.get("input").unwrap_or(&Value::Null),
                            &action_trace,
                            ipc_sequence,
                        ) {
                            Ok(answer) => Ok(answer),
                            Err(error) => Err(native_failure.insert(error).code.to_owned()),
                        }
                    },
                );
                let worker_us = handler_started.elapsed().as_micros().min(u64::MAX as u128) as u64;
                let init_us = run.initialization.as_micros().min(u64::MAX as u128) as u64;
                let handler_us = worker_us.saturating_sub(init_us);
                let _ = action_trace.push(TraceRecord {
                    parent: Some(0),
                    name: "konae.function.worker",
                    start_us: action_trace.elapsed_us().saturating_sub(worker_us),
                    duration_us: worker_us,
                    action_name: Some(if run.cold { "cold" } else { "warm" }),
                    ..TraceRecord::default()
                });
                let _ = action_trace.push(TraceRecord {
                    parent: Some(0),
                    name: "konae.function.handler",
                    start_us: action_trace.elapsed_us().saturating_sub(handler_us),
                    duration_us: handler_us,
                    error_code: run.output.as_ref().err().map(executor_error_code),
                    ..TraceRecord::default()
                });
                if run.cold {
                    let _ = action_trace.push(TraceRecord {
                        parent: Some(0),
                        name: "konae.function.init",
                        start_us: action_trace.elapsed_us().saturating_sub(handler_us).saturating_sub(init_us),
                        duration_us: init_us,
                        ..TraceRecord::default()
                    });
                }
                let _admission = lease.take_admission();
                drop(lease);
                let initialization = run.initialization;
                let cold = run.cold;
                let timed = |result: Completion| Timed {
                    response: result.response,
                    queue,
                    initialization,
                    execution: began.elapsed().saturating_sub(initialization),
                    cold,
                    outcome: result.outcome,
                    error_code: result.code,
                    error_detail: result.detail,
                };
                let ingress = body.drain().and_then(|()| {
                    if intake.as_ref().is_some_and(|event| body.summary() != event.request_body_summary()) {
                        Err("invalid_body".into())
                    } else {
                        Ok(())
                    }
                });
                if let Err(code) = ingress {
                    if let Some(Admission::Run(mut invocation)) = admitted_actions.take() {
                        let _ = invocation.abort();
                    }
                    return timed(Completion::failure(request_body_failure(&code), &code, None));
                }
                if let Err(error) = &run.output
                    && admitted_actions.is_none()
                {
                    return timed(Completion::worker(error, native_failure, &budget));
                }
                let admission = if let Some(admission) = admitted_actions {
                    admission
                } else {
                    let Some(summary) = body.request_fingerprint_input(&request_method, None) else {
                        return Timed::refusal(executor_failure("worker_protocol_error"), started.elapsed());
                    };
                    match admit_actions(config.take().unwrap(), summary) {
                        Ok(admission) => admission,
                        Err(error) => {
                            let response = match error {
                                ActionAdmissionFailure::Data(error) => data_refusal(error),
                                ActionAdmissionFailure::Resource(code) => executor_failure(code),
                            };
                            return Timed::refusal(response, started.elapsed());
                        }
                    }
                };
                let mut invocation = match admission {
                    Admission::Run(invocation) => invocation,
                    Admission::Replay(error) => {
                        return timed(Completion::new(data_refusal(error), FunctionOutcome::Replayed));
                    }
                };
                let result = match run.output {
                    Ok(output) => match invocation.finish(output) {
                        Ok(output) => {
                            let outcome = match output.status {
                                500.. => FunctionOutcome::Failed,
                                400.. => FunctionOutcome::Refused,
                                _ => FunctionOutcome::Ok,
                            };
                            Completion::new(respond(output), outcome)
                        }
                        Err(error) => Completion::native(error),
                    },
                    Err(error) => {
                        let _ = invocation.abort();
                        Completion::worker(&error, native_failure, &budget)
                    }
                };
                drop(action_resources);
                drop(_write_slot);
                timed(result)
            });
            match tokio::time::timeout_at(deadline, task).await {
                Ok(Ok(timed)) if Instant::now() < budget.deadline() => timed,
                Ok(Err(_)) if Instant::now() < budget.deadline() => {
                    let progress = progress.lock().unwrap_or_else(|error| error.into_inner());
                    interrupted(&budget, "function.executor-failed", started, &progress)
                }
                _ => {
                    let progress = progress.lock().unwrap_or_else(|error| error.into_inner());
                    abort_after_cancel_grace(budget.clone());
                    interrupted(&budget, "deadline_exceeded", started, &progress)
                }
            }
        }
    };
    if require_replica && matches!(timed.outcome, FunctionOutcome::Ok | FunctionOutcome::Replayed) {
        timed.response.extensions_mut().insert(crate::copies::disk::RequireReplica);
    }
    Ok(record_invocation(&deployment, name, timed))
}

fn pinned_bundle(
    state: &AppState,
    deployment: &Arc<Deployment>,
    name: &str,
) -> anyhow::Result<Arc<std::collections::BTreeMap<String, String>>> {
    super::pinned_release::pinned_bundle(state, deployment, name)
}
fn respond(output: Output) -> Response {
    let mut response = Response::new(Body::from(output.body));
    *response.status_mut() = StatusCode::from_u16(output.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (name, value) in output.headers {
        if let (Ok(name), Ok(value)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(&value)) {
            response.headers_mut().append(name, value);
        }
    }
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
