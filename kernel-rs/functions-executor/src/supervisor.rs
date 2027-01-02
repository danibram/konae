use crate::{
    ExecutionBudget, Input, InvocationResources, MemoryPolicy, Output, RequestBodyChunk, WorkerLimits,
    budget::AbortRegistration,
    containment::Containment,
    protocol::{self, Capability, ChildMessage, ParentMessage},
    resources::Streams,
};
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{PipeWriter, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, OnceLock, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const CANCEL_GRACE: Duration = Duration::from_millis(100);
const MEMORY_CHECK_INTERVAL: Duration = Duration::from_millis(5);
// Reservations for eight linear memories. RSS and the cgroup bound physical memory.
#[cfg(target_os = "linux")]
const WASM_ADDRESS_SPACE_LIMIT: i64 = 40 * 1024 * 1024 * 1024;

enum WorkerInit {
    Sources(BTreeMap<String, String>),
    Prepared(BTreeMap<String, std::fs::File>),
}

struct Opening {
    message: ParentMessage,
    capability: Capability,
    retained: Option<Box<dyn Send>>,
}

struct BufferedBody {
    bytes: Vec<u8>,
    offset: usize,
}
fn buffered_request(bytes: Vec<u8>) -> Arc<dyn crate::RequestBody> {
    Arc::new(Mutex::new(BufferedBody { bytes, offset: 0 }))
}

impl crate::RequestBody for Mutex<BufferedBody> {
    fn read_chunk(&self, maximum: usize) -> std::result::Result<crate::RequestBodyChunk, String> {
        let mut body = self.lock().unwrap();
        let end = body.offset.saturating_add(maximum).min(body.bytes.len());
        let bytes = body.bytes[body.offset..end].to_vec();
        body.offset = end;
        Ok(crate::RequestBodyChunk::new(bytes, end == body.bytes.len()))
    }
    fn arrived_chunk(&self, maximum: usize) -> std::result::Result<Option<RequestBodyChunk>, String> {
        (!self.complete()).then(|| self.read_chunk(maximum)).transpose()
    }
    fn complete(&self) -> bool {
        let body = self.lock().unwrap();
        body.offset == body.bytes.len()
    }
}

#[derive(Debug)]
pub struct WorkerError {
    code: String,
    detail: Option<String>,
}
impl WorkerError {
    pub fn new(code: impl Into<String>) -> Self {
        Self { code: code.into(), detail: None }
    }
    pub fn with_detail(code: impl Into<String>, detail: Option<String>) -> Self {
        Self { code: code.into(), detail: detail.map(|text| bounded_detail(&text)) }
    }
    pub fn code(&self) -> &str {
        &self.code
    }
    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }
}
impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.code)
    }
}
impl std::error::Error for WorkerError {}
pub fn error_code(error: &anyhow::Error) -> &str {
    error.downcast_ref::<WorkerError>().map_or("worker_failed", WorkerError::code)
}
pub fn error_detail(error: &anyhow::Error) -> Option<&str> {
    error.downcast_ref::<WorkerError>().and_then(WorkerError::detail)
}
fn bounded_detail(detail: &str) -> String {
    let mut end = detail.len().min(4096);
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    detail[..end].to_owned()
}
fn fail(code: &str) -> anyhow::Error {
    WorkerError::new(code).into()
}
fn validate_bundles(bundles: &BTreeMap<String, String>) -> Result<()> {
    protocol::validate_bundles(bundles).map_err(fail)
}
fn nonce() -> Result<String> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| fail("entropy_unavailable"))?;
    let mut text = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        text.push(DIGITS[usize::from(byte >> 4)] as char);
        text.push(DIGITS[usize::from(byte & 15)] as char);
    }
    Ok(text)
}
fn remaining(budget: &impl ExecutionBudget) -> Result<Duration> {
    let left = budget.deadline().saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(fail("deadline_exceeded"));
    }
    if budget.is_cancelled() {
        return Err(fail("cancelled"));
    }
    Ok(left)
}
struct Until(Instant);
impl ExecutionBudget for Until {
    fn deadline(&self) -> Instant {
        self.0
    }
    fn is_cancelled(&self) -> bool {
        false
    }
}

struct SpawnRequest {
    command: Command,
    reply: mpsc::SyncSender<std::io::Result<Child>>,
}

fn child_spawner() -> std::io::Result<&'static mpsc::Sender<SpawnRequest>> {
    static SPAWNER: OnceLock<std::result::Result<mpsc::Sender<SpawnRequest>, ()>> = OnceLock::new();
    SPAWNER
        .get_or_init(|| {
            let (sender, requests) = mpsc::channel::<SpawnRequest>();
            thread::Builder::new()
                .name("konae-function-spawner".into())
                .spawn(move || {
                    while let Ok(mut request) = requests.recv() {
                        let result = request.command.spawn();
                        let _ = request.reply.send(result);
                    }
                })
                .map_err(|_| ())?;
            Ok(sender)
        })
        .as_ref()
        .map_err(|_| std::io::Error::other("worker_spawner_failed"))
}

fn spawn_child(mut command: Command) -> std::io::Result<Child> {
    command.process_group(0);
    let (reply, result) = mpsc::sync_channel(1);
    child_spawner()?
        .send(SpawnRequest { command, reply })
        .map_err(|_| std::io::Error::other("worker_spawner_failed"))?;
    result.recv().map_err(|_| std::io::Error::other("worker_spawner_failed"))?
}

fn kill_worker_group(pid: u32) {
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

fn discard_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn set_nonblocking(fd: RawFd) -> std::io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn reset_worker_oom_score() -> std::io::Result<()> {
    let fd = unsafe { libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let written = unsafe { libc::write(fd, b"0".as_ptr().cast(), 1) };
    let result = if written == 1 { Ok(()) } else { Err(std::io::Error::last_os_error()) };
    unsafe { libc::close(fd) };
    result
}

pub struct Worker {
    child: Option<Child>,
    input: Option<ChildStdin>,
    output: ChildStdout,
    interrupts: Option<PipeWriter>,
    received: Vec<u8>,
    resident: Option<ResidentMemory>,
    memory_checked: Option<Instant>,
    stderr_reader: Option<JoinHandle<()>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    limits: WorkerLimits,
    generation: String,
    functions: BTreeSet<String>,
    request: u64,
    busy: bool,
    synchronized: bool,
    containment: Containment,
    oom_kills_at_spawn: Option<u64>,
    require_rss: bool,
}
impl Worker {
    pub fn spawn_with_policy(
        executable: &Path,
        bundles: &BTreeMap<String, String>,
        budget: &impl ExecutionBudget,
        limits: WorkerLimits,
        policy: MemoryPolicy,
    ) -> Result<Self> {
        Self::spawn_with_expected_engine(executable, bundles, budget, limits, policy, crate::protocol::EngineKind::Deno)
    }

    pub fn spawn_with_expected_engine(
        executable: &Path,
        bundles: &BTreeMap<String, String>,
        budget: &impl ExecutionBudget,
        limits: WorkerLimits,
        policy: MemoryPolicy,
        expected_engine: crate::protocol::EngineKind,
    ) -> Result<Self> {
        Self::spawn_initialized(
            executable,
            WorkerInit::Sources(bundles.clone()),
            budget,
            limits,
            policy,
            Some(expected_engine),
        )
    }

    pub fn spawn_prepared_with_policy(
        executable: &Path,
        components: BTreeMap<String, std::fs::File>,
        budget: &impl ExecutionBudget,
        limits: WorkerLimits,
        policy: MemoryPolicy,
    ) -> Result<Self> {
        Self::spawn_initialized(
            executable,
            WorkerInit::Prepared(components),
            budget,
            limits,
            policy,
            Some(crate::protocol::EngineKind::Starlingmonkey),
        )
    }

    fn spawn_initialized(
        executable: &Path,
        init: WorkerInit,
        budget: &impl ExecutionBudget,
        limits: WorkerLimits,
        policy: MemoryPolicy,
        expected_engine: Option<crate::protocol::EngineKind>,
    ) -> Result<Self> {
        remaining(budget)?;
        if !limits.validate() {
            return Err(fail("invalid_worker_limits"));
        }
        let functions: BTreeSet<String> = match &init {
            WorkerInit::Sources(bundles) => {
                validate_bundles(bundles)?;
                bundles.keys().cloned().collect()
            }
            WorkerInit::Prepared(components) => {
                anyhow::ensure!(!components.is_empty(), fail("invalid_init"));
                let mut fds = BTreeSet::new();
                for (name, file) in components {
                    anyhow::ensure!(
                        !name.is_empty()
                            && name.len() <= 64
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                        fail("invalid_init")
                    );
                    let fd = file.as_raw_fd();
                    anyhow::ensure!(fd > 2 && fds.insert(fd), fail("invalid_init"));
                    let metadata = file.metadata()?;
                    anyhow::ensure!(
                        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
                        fail("invalid_init")
                    );
                    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                    anyhow::ensure!(flags >= 0 && flags & libc::O_ACCMODE == libc::O_RDONLY, fail("invalid_init"));
                }
                components.keys().cloned().collect()
            }
        };
        remaining(budget)?;
        let generation = nonce()?;
        let strict_linux = matches!(policy, MemoryPolicy::LinuxCgroup { .. });
        let wasm_linux = matches!(policy, MemoryPolicy::Wasm);
        #[cfg(target_os = "linux")]
        let worker_identity = if strict_linux || wasm_linux { Some(worker_identity()?) } else { None };
        let mut containment = Containment::prepare(policy, limits.rss_bytes, &generation)?;
        let oom_kills_at_spawn = containment.oom_kill_count();
        remaining(budget)?;
        let (interrupt_reader, interrupts) = match &init {
            WorkerInit::Sources(_) => (None, None),
            WorkerInit::Prepared(_) => {
                let (reader, writer) = std::io::pipe()?;
                set_nonblocking(writer.as_raw_fd())?;
                (Some(reader), Some(writer))
            }
        };
        let mut child_command = Command::new(executable);
        child_command
            .arg("--function-worker")
            .env_clear()
            .env(
                "KONAE_INTERNAL_FUNCTIONS_SANDBOX",
                if strict_linux {
                    "linux-v1"
                } else if wasm_linux {
                    "wasm-v1"
                } else {
                    "disabled"
                },
            )
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(reader) = &interrupt_reader {
            child_command.env(protocol::INTERRUPT_FD_ENV, reader.as_raw_fd().to_string());
        }
        if let WorkerInit::Prepared(components) = &init {
            let mut inherited: Vec<RawFd> = components
                .values()
                .map(AsRawFd::as_raw_fd)
                .chain(interrupt_reader.as_ref().map(AsRawFd::as_raw_fd))
                .collect();
            inherited.sort_unstable();
            unsafe {
                child_command.pre_exec(move || {
                    for fd in &inherited {
                        let flags = libc::fcntl(*fd, libc::F_GETFD);
                        if flags < 0 || libc::fcntl(*fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    let close_from = |start: u32, end: u32| -> std::io::Result<()> {
                        if start > end {
                            return Ok(());
                        }
                        #[cfg(target_os = "linux")]
                        if libc::syscall(libc::SYS_close_range, start, end, libc::CLOSE_RANGE_CLOEXEC) == 0 {
                            return Ok(());
                        }
                        let mut limit = std::mem::MaybeUninit::<libc::rlimit>::zeroed();
                        if libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        let end = end.min((limit.assume_init().rlim_cur.min(1_048_576) as u32).saturating_sub(1));
                        for fd in start..=end {
                            if libc::fcntl(fd as RawFd, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
                                let error = std::io::Error::last_os_error();
                                if error.raw_os_error() != Some(libc::EBADF) {
                                    return Err(error);
                                }
                            }
                        }
                        Ok(())
                    };
                    let mut start = 3u32;
                    for fd in &inherited {
                        let fd = *fd as u32;
                        close_from(start, fd.saturating_sub(1))?;
                        start = fd.saturating_add(1);
                    }
                    close_from(start, u32::MAX)?;
                    Ok(())
                });
            }
        }
        #[cfg(target_os = "linux")]
        if let Some((uid, gid)) = worker_identity {
            if !wasm_linux {
                child_command
                    .env("KONAE_INTERNAL_FUNCTIONS_UID", uid.to_string())
                    .env("KONAE_INTERNAL_FUNCTIONS_GID", gid.to_string());
            }
            let supervisor_pid = std::process::id() as i32;
            let network_filter = wasm_linux.then(crate::sandbox::network_filter);
            unsafe {
                child_command.pre_exec(move || {
                    reset_worker_oom_score()?;
                    if let Some(network_filter) = &network_filter {
                        if libc::setgroups(0, std::ptr::null()) != 0
                            || libc::setresgid(gid, gid, gid) != 0
                            || libc::setresuid(uid, uid, uid) != 0
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                        crate::sandbox::drop_privileges()?;
                        network_filter()?;
                        for (resource, soft, hard) in [
                            (libc::RLIMIT_CORE, 0, 0),
                            (libc::RLIMIT_NOFILE, 64, 64),
                            (libc::RLIMIT_NPROC, 64, 64),
                            (libc::RLIMIT_FSIZE, 0, 0),
                            (libc::RLIMIT_AS, WASM_ADDRESS_SPACE_LIMIT, WASM_ADDRESS_SPACE_LIMIT),
                        ] {
                            let limit = libc::rlimit { rlim_cur: soft as libc::rlim_t, rlim_max: hard as libc::rlim_t };
                            if libc::setrlimit(resource, &limit) != 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                        }
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 || libc::getppid() != supervisor_pid
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                    } else if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                        || libc::getppid() != supervisor_pid
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut child = spawn_child(child_command)?;
        if let Err(error) = containment.attach(child.id()) {
            discard_child(&mut child);
            return Err(error);
        }
        let mut input = child.stdin.take().unwrap();
        if strict_linux && input.write_all(&protocol::STRICT_WORKER_BOOTSTRAP).is_err() {
            discard_child(&mut child);
            containment.kill();
            containment.cleanup();
            return Err(fail("worker_failed"));
        }
        let output = child.stdout.take().unwrap();
        let mut stderr_pipe = child.stderr.take().unwrap();
        if set_nonblocking(input.as_raw_fd()).and_then(|()| set_nonblocking(output.as_raw_fd())).is_err() {
            discard_child(&mut child);
            return Err(fail("worker_pipe_failed"));
        }
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let captured = stderr.clone();
        let stderr_reader = thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = stderr_pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let mut tail = captured.lock().unwrap();
                tail.extend_from_slice(&chunk[..n]);
                if tail.len() > 65536 {
                    let excess = tail.len() - 65536;
                    tail.drain(..excess);
                }
            }
        });
        let mut worker = Self {
            resident: None,
            child: Some(child),
            input: Some(input),
            output,
            interrupts,
            received: Vec::new(),
            memory_checked: None,
            stderr_reader: Some(stderr_reader),
            stderr,
            limits: limits.clone(),
            generation: generation.clone(),
            functions,
            request: 0,
            busy: false,
            synchronized: true,
            containment,
            oom_kills_at_spawn,
            require_rss: wasm_linux,
        };
        let initialized = (|| {
            let init_message = match &init {
                WorkerInit::Sources(bundles) => {
                    ParentMessage::Init { abi: protocol::ABI.into(), bundles: bundles.clone(), generation, limits }
                }
                WorkerInit::Prepared(components) => ParentMessage::InitPrepared {
                    abi: protocol::ABI.into(),
                    generation,
                    limits,
                    components: components.iter().map(|(name, file)| (name.clone(), file.as_raw_fd() as u32)).collect(),
                },
            };
            worker.send(&init_message, budget)?;
            let ready = match worker.receive(budget) {
                Ok(message) => message,
                Err(error) => {
                    worker.stop();
                    let stderr = worker.stderr.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if stderr.windows(b"invalid_init".len()).any(|window| window == b"invalid_init") {
                        return Err(fail("worker_protocol_mismatch"));
                    }
                    return Err(error);
                }
            };
            match ready {
                ChildMessage::Ready { abi, generation, engine }
                    if abi == protocol::ABI
                        && generation == worker.generation
                        && engine.is_some()
                        && expected_engine.is_none_or(|expected| engine == Some(expected)) =>
                {
                    Ok(())
                }
                ChildMessage::Failure { capability: None, code, detail } => {
                    Err(WorkerError::with_detail(code, detail).into())
                }
                _ => Err(fail("worker_initialization_failed")),
            }
        })();
        if let Err(error) = initialized {
            worker.stop();
            return Err(error);
        }
        Ok(worker)
    }
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }
    pub fn diagnostics(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock().unwrap()).into_owned()
    }
    pub fn is_synchronized(&self) -> bool {
        self.synchronized && self.child.is_some()
    }
    fn memory_check_when_due(&mut self) -> Result<()> {
        if self.memory_checked.is_some_and(|last| last.elapsed() < MEMORY_CHECK_INTERVAL) {
            return Ok(());
        }
        self.memory_check()
    }
    fn memory_check(&mut self) -> Result<()> {
        self.memory_checked = Some(Instant::now());
        let Some(pid) = self.pid() else {
            return Err(self.crash_error("worker_failed"));
        };
        if self.resident.is_none() {
            self.resident = ResidentMemory::of(pid);
        }
        if let Some(rss) = self.resident.as_ref().and_then(ResidentMemory::bytes) {
            if rss > self.limits.rss_bytes {
                return Err(self.crash_error("worker_memory_limit"));
            }
        } else if self.require_rss {
            return Err(self.crash_error("worker_memory_limit"));
        }
        Ok(())
    }
    fn send(&mut self, message: &ParentMessage, budget: &impl ExecutionBudget) -> Result<()> {
        let frame = protocol::encode_parent(message).map_err(|_| fail("frame_too_large"))?;
        let mut offset = 0;
        while offset < frame.len() {
            remaining(budget)?;
            self.memory_check_when_due()?;
            let write_result = match self.input.as_mut() {
                Some(input) => input.write(&frame[offset..]),
                None => return Err(self.crash_error("worker_failed")),
            };
            match write_result {
                Ok(0) => return Err(self.crash_error("worker_failed")),
                Ok(n) => offset += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Err(error) = poll_writable(
                        self.input.as_ref().ok_or_else(|| self.crash_error("worker_failed"))?.as_raw_fd(),
                        budget,
                    ) {
                        if matches!(error_code(&error), "deadline_exceeded" | "cancelled") {
                            return Err(error);
                        }
                        return Err(self.crash_error("worker_failed"));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(self.crash_error("worker_failed")),
            }
        }
        Ok(())
    }
    fn receive(&mut self, budget: &impl ExecutionBudget) -> Result<ChildMessage> {
        loop {
            let frame = protocol::take_frame(&mut self.received).map_err(|_| self.exit_error())?;
            if let Some(frame) = frame {
                return protocol::decode_child(frame).map_err(|_| self.exit_error());
            }
            self.memory_check_when_due()?;
            let wait = remaining(budget)?.min(MEMORY_CHECK_INTERVAL);
            if !poll_pipe(self.output.as_raw_fd(), libc::POLLIN, wait).map_err(|_| self.exit_error())? {
                continue;
            }
            let mut chunk = [0u8; 16 * 1024];
            match self.output.read(&mut chunk) {
                Ok(0) => return Err(self.exit_error()),
                Ok(n) => self.received.extend_from_slice(&chunk[..n]),
                Err(error)
                    if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {}
                Err(_) => return Err(self.exit_error()),
            }
        }
    }
    fn exit_error(&self) -> anyhow::Error {
        if oom_kill_confirmed(self.oom_kills_at_spawn, self.containment.oom_kill_count()) {
            self.crash_error("worker_memory_limit")
        } else {
            self.crash_error("worker_failed")
        }
    }
    fn crash_error(&self, code: &str) -> anyhow::Error {
        WorkerError::with_detail(code, self.stderr_tail()).into()
    }
    fn stderr_tail(&self) -> Option<String> {
        let stderr = self.stderr.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let start = stderr.len().saturating_sub(4096);
        (!stderr.is_empty()).then(|| String::from_utf8_lossy(&stderr[start..]).into_owned())
    }
    fn capability(&mut self) -> Result<Capability> {
        self.request = self
            .request
            .checked_add(1)
            .filter(|x| *x < (1u64 << 53))
            .ok_or_else(|| fail("worker_generation_exhausted"))?;
        Ok(Capability { generation: self.generation.clone(), request: self.request, token: nonce()? })
    }
    pub fn invoke_with(
        &mut self,
        function: &str,
        mut input: Input,
        budget: &impl ExecutionBudget,
        callback: &mut dyn FnMut(&str, Value) -> std::result::Result<Value, String>,
    ) -> Result<Output> {
        let body = std::mem::take(&mut input.body);
        let length = body.len();
        let body = buffered_request(body);
        let opening = self.request(function, input, Some(length), body.as_ref())?;
        self.execute(opening, body, None, budget, callback)
    }
    pub fn invoke_with_body(
        &mut self,
        function: &str,
        input: Input,
        body: Arc<dyn crate::RequestBody>,
        budget: &impl ExecutionBudget,
        callback: &mut dyn FnMut(&str, Value) -> std::result::Result<Value, String>,
    ) -> Result<Output> {
        self.invoke_streaming(function, input, body, None, budget, callback)
    }
    pub fn invoke_with_resources(
        &mut self,
        function: &str,
        input: Input,
        body: Arc<dyn crate::RequestBody>,
        resources: &dyn InvocationResources,
        budget: &impl ExecutionBudget,
        callback: &mut dyn FnMut(&str, Value) -> std::result::Result<Value, String>,
    ) -> Result<Output> {
        self.invoke_streaming(function, input, body, Some(resources), budget, callback)
    }
    fn invoke_streaming(
        &mut self,
        function: &str,
        input: Input,
        body: Arc<dyn crate::RequestBody>,
        resources: Option<&dyn InvocationResources>,
        budget: &impl ExecutionBudget,
        callback: &mut dyn FnMut(&str, Value) -> std::result::Result<Value, String>,
    ) -> Result<Output> {
        let opening = self.request(function, input, None, body.as_ref())?;
        self.execute(opening, body, resources, budget, callback)
    }
    fn request(
        &mut self,
        function: &str,
        input: Input,
        buffered_length: Option<usize>,
        body: &dyn crate::RequestBody,
    ) -> Result<Opening> {
        if !self.functions.contains(function) {
            return Err(fail("invalid_function_name"));
        }
        if buffered_length.is_some_and(|length| length != input.body_len)
            || !input.body.is_empty()
            || input.body_len > 100_000_000
            || header_bytes(&input.headers) > protocol::MAX_HEADER_BYTES
            || input.url.len() > 8192
            || input.actor.len() > 4096
        {
            return Err(fail("invalid_input"));
        }
        let capability = self.capability()?;
        let arrived = if self.interrupts.is_some() && input.method == "POST" {
            body.arrived_chunk(protocol::BODY_CHUNK_BYTES).map_err(|code| fail(&code))?
        } else {
            None
        };
        let (arrived, retained) = match arrived {
            Some(RequestBodyChunk { bytes, done, retained }) => (Some(protocol::BodyChunk { bytes, done }), retained),
            None => (None, None),
        };
        let message =
            ParentMessage::Invoke { capability: capability.clone(), function: function.to_owned(), input, arrived };
        Ok(Opening { message, capability, retained })
    }
    pub fn spin(&mut self, budget: &impl ExecutionBudget) -> Result<Output> {
        let capability = self.capability()?;
        self.execute(
            Opening { message: ParentMessage::Spin { capability: capability.clone() }, capability, retained: None },
            buffered_request(Vec::new()),
            None,
            budget,
            &mut |_, _| Err("forbidden".into()),
        )
    }
    fn execute(
        &mut self,
        opening: Opening,
        body: Arc<dyn crate::RequestBody>,
        resources: Option<&dyn InvocationResources>,
        budget: &impl ExecutionBudget,
        callback: &mut dyn FnMut(&str, Value) -> std::result::Result<Value, String>,
    ) -> Result<Output> {
        if self.busy {
            return Err(fail("worker_busy"));
        }
        let Opening { message, capability, retained } = opening;
        let grants = |operation| {
            matches!(&message, ParentMessage::Invoke { input, .. }
            if input.operations.iter().any(|grant| grant == operation))
        };
        let files_open = resources.is_some() && grants(protocol::FILES_OPEN);
        let files_save = resources.is_some() && grants(protocol::FILES_SAVE);
        let ocr_scan = grants(protocol::OCR_SCAN);
        let documents_render = resources.is_some() && grants(protocol::DOCUMENTS_RENDER);
        let mut streams = Streams::new(resources);
        self.busy = true;
        self.synchronized = false;
        let abort = self.pid().map(|pid| {
            let kill_containment = self.containment.kill_handle();
            AbortRegistration::new(budget, move || {
                if kill_containment() {
                    kill_worker_group(pid);
                    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                }
            })
        });
        let mut can_resynchronize = false;
        let result = (|| {
            self.send_at_frame_boundary(&message, budget, &mut can_resynchronize)?;
            drop((message, retained));
            let mut sequence = 0u64;
            let mut body_sequence = 0u64;
            let mut native_error: Option<String> = None;
            loop {
                let mut unsent = None;
                let response = match self.receive(budget)? {
                    ChildMessage::Operation { capability: received, sequence: seq, operation, args } => {
                        if received != capability || seq != sequence + 1 {
                            can_resynchronize = false;
                            return Err(fail("capability_expired"));
                        }
                        sequence = seq;
                        if sequence > self.limits.operation_limit as u64 {
                            can_resynchronize = false;
                            return Err(fail("operation_limit"));
                        }
                        if !protocol::operation_fits(&operation, &args) {
                            can_resynchronize = false;
                            return Err(fail("operation_too_large"));
                        }
                        let mut interrupted = remaining(budget).err();
                        let mut reply = if let Some(error) = &interrupted {
                            Err(error_code(error).to_owned())
                        } else if let Some(code) = &native_error {
                            Err(code.clone())
                        } else {
                            match operation.as_str() {
                                "action" => callback(&operation, args),
                                protocol::OCR_SCAN if ocr_scan => callback(&operation, args),
                                operation
                                    if (operation == protocol::FILES_OPEN && files_open)
                                        || (operation == protocol::DOCUMENTS_RENDER && documents_render) =>
                                {
                                    callback(operation, args).and_then(|value| {
                                        if operation == protocol::DOCUMENTS_RENDER || !value.is_null() {
                                            streams.opened(&value)?;
                                        }
                                        Ok(value)
                                    })
                                }
                                protocol::FILES_SAVE_BEGIN if files_save => {
                                    callback(&operation, args).and_then(|value| {
                                        streams.began(&value)?;
                                        Ok(value)
                                    })
                                }
                                protocol::FILES_SAVE_FINISH if files_save => streams.writer(&args).and_then(|handle| {
                                    let value = callback(&operation, args)?;
                                    streams.finished(handle);
                                    Ok(value)
                                }),
                                _ => Err("function.operation-forbidden".into()),
                            }
                        };
                        if interrupted.is_none() {
                            interrupted = remaining(budget).err();
                        }
                        if let Some(error) = &interrupted {
                            reply = Err(error_code(error).to_owned());
                        }
                        if let Err(code) = &reply {
                            native_error.get_or_insert_with(|| code.clone());
                        }
                        let response =
                            ParentMessage::OperationResult { capability: capability.clone(), sequence, result: reply };
                        if let Some(error) = interrupted {
                            let emergency = Until(Instant::now() + CANCEL_GRACE);
                            self.send_at_frame_boundary(&response, &emergency, &mut can_resynchronize)?;
                            return Err(error);
                        }
                        response
                    }
                    ChildMessage::BodyRead { capability: received, sequence: seq, maximum } => {
                        if received != capability
                            || seq != body_sequence + 1
                            || maximum == 0
                            || maximum > protocol::BODY_CHUNK_BYTES
                        {
                            can_resynchronize = false;
                            return Err(fail("worker_protocol_error"));
                        }
                        body_sequence = seq;
                        remaining(budget)?;
                        let RequestBodyChunk { bytes, done, retained } =
                            body.read_chunk(maximum).map_err(|code| fail(&code))?;
                        unsent = retained;
                        ParentMessage::BodyChunk {
                            capability: capability.clone(),
                            sequence: body_sequence,
                            body_len: bytes.len(),
                            done,
                            bytes,
                        }
                    }
                    ChildMessage::Resource { capability: received, sequence, handle, request, bytes } => {
                        if received != capability || !(files_open || files_save || documents_render) {
                            can_resynchronize = false;
                            return Err(fail("worker_protocol_error"));
                        }
                        if let Some(code) = &native_error {
                            can_resynchronize = false;
                            return Err(fail(code));
                        }
                        remaining(budget)?;
                        let chunk = streams.exchange(sequence, handle, request, &bytes).map_err(|code| fail(&code))?;
                        ParentMessage::ResourceChunk {
                            capability: capability.clone(),
                            sequence,
                            handle,
                            body_len: chunk.bytes.len(),
                            done: chunk.done,
                            bytes: chunk.bytes,
                        }
                    }
                    ChildMessage::Reply { capability: received, output } => {
                        if received != capability {
                            return Err(fail("capability_expired"));
                        }
                        self.synchronized = true;
                        if let Some(code) = native_error {
                            return Err(fail(&code));
                        }
                        remaining(budget)?;
                        self.memory_check()?;
                        validate_output(&output, &self.limits)?;
                        return Ok(output);
                    }
                    ChildMessage::Failure { capability: Some(received), code, detail } if received == capability => {
                        self.synchronized = true;
                        let code = native_error.as_deref().unwrap_or(&code);
                        let code =
                            if code == "cancelled" && !budget.is_cancelled() && budget.deadline() <= Instant::now() {
                                "deadline_exceeded"
                            } else {
                                code
                            };
                        return Err(WorkerError::with_detail(code, detail).into());
                    }
                    _ => return Err(fail("worker_protocol_error")),
                };
                self.send_at_frame_boundary(&response, budget, &mut can_resynchronize)?;
                drop(unsent);
            }
        })();
        drop(streams);
        let should_stop = if let Err(error) = &result {
            let code = error_code(error);
            let interrupted = matches!(code, "deadline_exceeded" | "cancelled");
            let reusable_handler_error = code == "handler_error" && self.synchronized;
            if interrupted && can_resynchronize && !self.synchronized {
                self.synchronized = self.cancel_and_resynchronize(capability);
            }
            (!interrupted && !reusable_handler_error) || !self.synchronized
        } else {
            false
        };
        drop(abort);
        if should_stop {
            self.stop();
        }
        self.busy = false;
        result
    }
    fn send_at_frame_boundary(
        &mut self,
        message: &ParentMessage,
        budget: &impl ExecutionBudget,
        can_resynchronize: &mut bool,
    ) -> Result<()> {
        *can_resynchronize = false;
        self.send(message, budget)?;
        *can_resynchronize = true;
        Ok(())
    }
    fn cancel_and_resynchronize(&mut self, capability: Capability) -> bool {
        let grace = Until(Instant::now() + CANCEL_GRACE);
        if let Some(interrupts) = &mut self.interrupts {
            let _ = interrupts.write_all(&capability.request.to_be_bytes());
        }
        let message = ParentMessage::Cancel { capability: capability.clone() };
        if self.send(&message, &grace).is_err() {
            return false;
        }
        match self.receive(&grace) {
            Ok(ChildMessage::Failure { capability: Some(received), .. }) => received == capability,
            Ok(ChildMessage::Reply { capability: received, output }) => {
                received == capability && validate_output(&output, &self.limits).is_ok()
            }
            _ => false,
        }
    }
    pub fn shutdown(&mut self) -> Result<()> {
        if self.child.is_none() {
            return Ok(());
        }
        let busy = self.busy;
        let stopped = self.stop();
        if busy {
            return Err(fail("worker_busy"));
        }
        if !stopped {
            return Err(fail("containment_cleanup_failed"));
        }
        Ok(())
    }
    fn stop(&mut self) -> bool {
        self.synchronized = false;
        self.containment.kill();
        if let Some(mut child) = self.child.take() {
            kill_worker_group(child.id());
            discard_child(&mut child);
        }
        self.input.take();
        self.interrupts.take();
        self.resident.take();
        if let Some(reader) = self.stderr_reader.take() {
            let _ = reader.join();
        }
        self.containment.cleanup()
    }
}

/// Waits until the pipe is ready or closed. `false` when the time ran out.
fn poll_pipe(fd: RawFd, events: libc::c_short, wait: Duration) -> std::io::Result<bool> {
    let mut descriptor = libc::pollfd { fd, events, revents: 0 };
    match unsafe { libc::poll(&mut descriptor, 1, wait.as_millis().max(1) as i32) } {
        result if result >= 0 => Ok(result > 0),
        _ => match std::io::Error::last_os_error() {
            error if error.kind() == std::io::ErrorKind::Interrupted => Ok(false),
            error => Err(error),
        },
    }
}

fn poll_writable(fd: RawFd, budget: &impl ExecutionBudget) -> Result<()> {
    loop {
        let wait = remaining(budget)?.min(Duration::from_millis(5));
        if poll_pipe(fd, libc::POLLOUT, wait).map_err(|_| fail("worker_failed"))? {
            return Ok(());
        }
    }
}
#[cfg(target_os = "linux")]
pub fn validate_linux_worker_identity() -> Result<()> {
    worker_identity().map(|_| ())
}

pub fn validate_linux_worker_containment(root: &Path) -> Result<()> {
    let generation = nonce()?;
    let mut containment =
        Containment::prepare(MemoryPolicy::LinuxCgroup { delegated_root: root.to_owned() }, 1024 * 1024, &generation)?;
    if !containment.cleanup() {
        return Err(fail("containment_unavailable"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn worker_identity() -> Result<(libc::uid_t, libc::gid_t)> {
    let unavailable = || fail("sandbox_unavailable");
    let uid = std::env::var("KONAE_FUNCTIONS_UID")
        .ok()
        .and_then(|value| value.parse::<libc::uid_t>().ok())
        .filter(|uid| *uid != 0 && *uid != u32::MAX && *uid != unsafe { libc::geteuid() })
        .ok_or_else(unavailable)?;
    let gid = std::env::var("KONAE_FUNCTIONS_GID")
        .ok()
        .and_then(|value| value.parse::<libc::gid_t>().ok())
        .filter(|gid| *gid != 0 && *gid != u32::MAX && *gid != unsafe { libc::getegid() })
        .ok_or_else(unavailable)?;
    let status = std::fs::read_to_string("/proc/self/status").map_err(|_| unavailable())?;
    let effective = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:\t"))
        .and_then(|value| u64::from_str_radix(value, 16).ok())
        .ok_or_else(unavailable)?;
    let required = (1u64 << 5) | (1u64 << 6) | (1u64 << 7);
    if effective & required != required {
        return Err(unavailable());
    }
    Ok((uid, gid))
}
#[cfg(not(target_os = "linux"))]
pub fn validate_linux_worker_identity() -> Result<()> {
    Err(fail("sandbox_unavailable"))
}

fn oom_kill_confirmed(before: Option<u64>, after: Option<u64>) -> bool {
    matches!((before, after), (Some(before), Some(after)) if after > before)
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
fn header_bytes(headers: &[(String, String)]) -> usize {
    headers.iter().fold(0usize, |sum, (k, v)| sum.saturating_add(k.len()).saturating_add(v.len()))
}
fn validate_output(output: &Output, limits: &WorkerLimits) -> Result<()> {
    if output.body.len() > limits.response_bytes || header_bytes(&output.headers) > protocol::MAX_HEADER_BYTES {
        return Err(fail("response_too_large"));
    }
    if !(200..=599).contains(&output.status) || output.headers.len() > 128 {
        return Err(fail("invalid_response"));
    }
    for (name, value) in &output.headers {
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
        {
            return Err(fail("invalid_response"));
        }
    }
    Ok(())
}
struct ResidentMemory {
    #[cfg(target_os = "linux")]
    statm: std::fs::File,
    #[cfg(target_os = "macos")]
    pid: u32,
}
#[cfg(target_os = "linux")]
impl ResidentMemory {
    fn of(pid: u32) -> Option<Self> {
        Some(Self { statm: std::fs::File::open(format!("/proc/{pid}/statm")).ok()? })
    }
    fn bytes(&self) -> Option<usize> {
        use std::os::unix::fs::FileExt;
        let mut text = [0u8; 128];
        let length = self.statm.read_at(&mut text, 0).ok()?;
        let pages = std::str::from_utf8(&text[..length]).ok()?.split(' ').nth(1)?.parse::<usize>().ok()?;
        Some(pages.saturating_mul(unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize))
    }
}
#[cfg(target_os = "macos")]
impl ResidentMemory {
    fn of(pid: u32) -> Option<Self> {
        Some(Self { pid })
    }
    fn bytes(&self) -> Option<usize> {
        let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
        let size = std::mem::size_of::<libc::proc_taskinfo>();
        let read = unsafe {
            libc::proc_pidinfo(self.pid as i32, libc::PROC_PIDTASKINFO, 0, info.as_mut_ptr().cast(), size as i32)
        };
        if read == size as i32 {
            return Some(unsafe { info.assume_init().pti_resident_size as usize });
        }
        let exited = std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        exited.then_some(0)
    }
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl ResidentMemory {
    fn of(_: u32) -> Option<Self> {
        None
    }
    fn bytes(&self) -> Option<usize> {
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{PipeReader, PipeWriter},
        os::fd::OwnedFd,
        sync::atomic::{AtomicBool, Ordering},
    };

    struct CancellableBudget {
        deadline: Instant,
        cancelled: AtomicBool,
    }

    impl ExecutionBudget for CancellableBudget {
        fn deadline(&self) -> Instant {
            self.deadline
        }

        fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn preserves_authored_framing_headers_for_kernel_validation() {
        let output = Output { status: 200, headers: vec![("content-length".into(), "1".into())], body: "x".into() };
        assert!(validate_output(&output, &WorkerLimits::default()).is_ok());
    }

    #[test]
    fn blocked_pipe_write_observes_cancellation_before_deadline() {
        let mut descriptors = [-1; 2];
        assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
        let (read_fd, write_fd) = (descriptors[0], descriptors[1]);
        set_nonblocking(write_fd).unwrap();

        let bytes = [0u8; 8192];
        loop {
            let written = unsafe { libc::write(write_fd, bytes.as_ptr().cast(), bytes.len()) };
            if written < 0 {
                assert_eq!(std::io::Error::last_os_error().kind(), std::io::ErrorKind::WouldBlock);
                break;
            }
        }

        let budget = Arc::new(CancellableBudget {
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: AtomicBool::new(false),
        });
        let canceller = Arc::clone(&budget);
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(25));
            canceller.cancelled.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        let error = poll_writable(write_fd, budget.as_ref()).unwrap_err();
        let elapsed = start.elapsed();

        cancel_thread.join().unwrap();
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
        assert_eq!(error_code(&error), "cancelled");
        assert!(elapsed < Duration::from_millis(500), "poll waited {elapsed:?}");
    }

    /// `play` is the other end of the worker's pipes. The process only gives the supervisor something to watch and to stop.
    fn played_worker(play: impl FnOnce(PipeReader, PipeWriter, u32) + Send + 'static) -> (Worker, JoinHandle<()>) {
        let child = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let (requests, input) = std::io::pipe().unwrap();
        let (output, replies) = std::io::pipe().unwrap();
        let (input, output) = (ChildStdin::from(OwnedFd::from(input)), ChildStdout::from(OwnedFd::from(output)));
        set_nonblocking(input.as_raw_fd()).and_then(|()| set_nonblocking(output.as_raw_fd())).unwrap();
        let worker = Worker {
            child: Some(child),
            input: Some(input),
            output,
            interrupts: None,
            received: Vec::new(),
            resident: None,
            memory_checked: None,
            stderr_reader: None,
            stderr: Default::default(),
            limits: WorkerLimits::default(),
            generation: "generation".into(),
            functions: BTreeSet::from(["orders".into()]),
            request: 0,
            busy: false,
            synchronized: true,
            containment: Containment::prepare(MemoryPolicy::Wasm, 0, "generation").unwrap(),
            oom_kills_at_spawn: None,
            require_rss: false,
        };
        (worker, thread::spawn(move || play(requests, replies, pid)))
    }

    fn an_order() -> Input {
        Input {
            url: "http://orders.localhost/".into(),
            method: "GET".into(),
            headers: Vec::new(),
            body: Vec::new(),
            body_len: 0,
            actor: String::new(),
            operations: Vec::new(),
        }
    }

    fn order(worker: &mut Worker, budget: &impl ExecutionBudget) -> Result<Output> {
        worker.invoke_with("orders", an_order(), budget, &mut |_, _| Err("forbidden".into()))
    }

    fn next_reply(requests: &mut PipeReader, body: &str) -> Vec<u8> {
        let ParentMessage::Invoke { capability, .. } = protocol::read_parent(requests).unwrap() else {
            panic!("expected a request")
        };
        let output = Output { status: 200, headers: Vec::new(), body: body.into() };
        protocol::encode_child(&ChildMessage::Reply { capability, output }).unwrap()
    }

    fn in_a_second() -> Until {
        Until(Instant::now() + Duration::from_secs(1))
    }

    fn wait_until_its_memory_is_counted(worker: &Worker) {
        let resident = ResidentMemory::of(worker.pid().unwrap()).unwrap();
        let began = Instant::now();
        while resident.bytes().is_none_or(|bytes| bytes == 0) {
            assert!(began.elapsed() < Duration::from_secs(1), "the worker still reads no resident memory");
            thread::yield_now();
        }
    }

    #[test]
    fn a_worker_over_its_resident_limit_is_refused_when_it_replies() {
        let (mut worker, player) = played_worker(|mut requests, mut replies, _| {
            for _ in 0..2 {
                let frame = next_reply(&mut requests, "ok");
                replies.write_all(&frame).unwrap();
            }
        });
        assert_eq!(order(&mut worker, &in_a_second()).unwrap().body, "ok");
        wait_until_its_memory_is_counted(&worker);
        worker.limits.rss_bytes = 1;
        worker.memory_checked = Some(Instant::now() + Duration::from_secs(60));
        assert_eq!(error_code(&order(&mut worker, &in_a_second()).unwrap_err()), "worker_memory_limit");
        assert!(worker.pid().is_none());
        player.join().unwrap();
    }

    fn swallowed(mut requests: PipeReader, _replies: PipeWriter, _pid: u32) {
        std::io::copy(&mut requests, &mut std::io::sink()).unwrap();
    }

    #[test]
    fn a_worker_over_its_resident_limit_is_refused_while_its_reply_is_awaited() {
        let (mut worker, player) = played_worker(swallowed);
        wait_until_its_memory_is_counted(&worker);
        worker.limits.rss_bytes = 1;
        let sent_unchecked = Duration::from_millis(50);
        let began = Instant::now();
        worker.memory_checked = Some(began + sent_unchecked);
        let error = order(&mut worker, &Until(began + Duration::from_secs(5))).unwrap_err();
        assert_eq!(error_code(&error), "worker_memory_limit");
        assert!(began.elapsed() >= sent_unchecked, "refused after {:?}", began.elapsed());
        assert!(began.elapsed() < Duration::from_secs(2), "refused after {:?}", began.elapsed());
        assert!(worker.pid().is_none());
        player.join().unwrap();
    }

    fn exit_without_being_reaped(pid: u32) {
        unsafe {
            assert_eq!(libc::kill(pid as i32, libc::SIGKILL), 0);
            let mut exit = std::mem::zeroed::<libc::siginfo_t>();
            assert_eq!(libc::waitid(libc::P_PID, pid as libc::id_t, &mut exit, libc::WEXITED | libc::WNOWAIT), 0);
        }
    }

    #[test]
    fn a_worker_that_died_has_failed_and_is_not_over_its_memory_limit() {
        let (mut worker, player) = played_worker(|mut requests, replies, _| {
            drop(replies);
            std::io::copy(&mut requests, &mut std::io::sink()).unwrap();
        });
        worker.require_rss = true;
        exit_without_being_reaped(worker.pid().unwrap());
        assert_eq!(error_code(&order(&mut worker, &in_a_second()).unwrap_err()), "worker_failed");
        assert!(worker.pid().is_none());
        player.join().unwrap();
    }

    #[test]
    fn the_reply_of_a_worker_that_has_died_is_still_delivered() {
        let (mut worker, player) = played_worker(|mut requests, mut replies, pid| {
            let frame = next_reply(&mut requests, "ok");
            exit_without_being_reaped(pid);
            replies.write_all(&frame).unwrap();
        });
        worker.require_rss = true;
        assert_eq!(order(&mut worker, &in_a_second()).unwrap().body, "ok");
        player.join().unwrap();
    }

    #[test]
    fn a_worker_whose_interrupt_pipe_is_full_is_stopped_after_the_grace() {
        let (interrupts, mut writer) = std::io::pipe().unwrap();
        set_nonblocking(writer.as_raw_fd()).unwrap();
        while writer.write(&[0; 8]).is_ok() {}
        let (mut worker, player) = played_worker(move |mut requests, _replies, _| {
            std::io::copy(&mut requests, &mut std::io::sink()).unwrap();
            drop(interrupts);
        });
        worker.interrupts = Some(writer);
        let began = Instant::now();
        let error = order(&mut worker, &Until(began + Duration::from_millis(50))).unwrap_err();
        assert_eq!(error_code(&error), "deadline_exceeded");
        assert!(worker.pid().is_none());
        assert!(began.elapsed() < Duration::from_secs(5), "stopped after {:?}", began.elapsed());
        player.join().unwrap();
    }

    struct CountedBody(Arc<AtomicBool>, Mutex<Vec<RequestBodyChunk>>);

    struct Counted(Arc<AtomicBool>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }

    impl CountedBody {
        fn next(&self) -> RequestBodyChunk {
            self.0.store(true, Ordering::SeqCst);
            self.1.lock().unwrap().pop().unwrap()
        }
    }

    impl crate::RequestBody for CountedBody {
        fn read_chunk(&self, _: usize) -> std::result::Result<RequestBodyChunk, String> {
            Ok(self.next())
        }
        fn arrived_chunk(&self, _: usize) -> std::result::Result<Option<RequestBodyChunk>, String> {
            Ok(Some(self.next()))
        }
        fn complete(&self) -> bool {
            self.1.lock().unwrap().is_empty()
        }
    }

    #[test]
    fn body_bytes_stay_counted_until_the_worker_has_them() {
        let counted = Arc::new(AtomicBool::new(false));
        let chunk = |done| {
            RequestBodyChunk::retaining(
                vec![b'x'; protocol::BODY_CHUNK_BYTES],
                done,
                Box::new(Counted(counted.clone())),
            )
        };
        let body = Arc::new(CountedBody(counted.clone(), vec![chunk(true), chunk(false)].into()));
        let seen = counted.clone();
        let (mut worker, player) = played_worker(move |mut requests, mut replies, _| {
            let taken_while_counted = |requests: &mut PipeReader| {
                let mut started = [0];
                requests.read_exact(&mut started).unwrap();
                thread::sleep(Duration::from_millis(20));
                assert!(seen.load(Ordering::SeqCst));
                let message = protocol::read_parent(&mut started.as_slice().chain(requests)).unwrap();
                while seen.load(Ordering::SeqCst) {
                    thread::yield_now();
                }
                message
            };
            let ParentMessage::Invoke { capability, arrived: Some(first), .. } = taken_while_counted(&mut requests)
            else {
                panic!("expected a body")
            };
            assert_eq!((first.bytes.len(), first.done), (protocol::BODY_CHUNK_BYTES, false));
            let read = ChildMessage::BodyRead {
                capability: capability.clone(),
                sequence: 1,
                maximum: protocol::BODY_CHUNK_BYTES,
            };
            protocol::write_child(&mut replies, &read).unwrap();
            assert!(matches!(taken_while_counted(&mut requests), ParentMessage::BodyChunk { done: true, .. }));
            let output = Output { status: 200, headers: Vec::new(), body: "ok".into() };
            protocol::write_child(&mut replies, &ChildMessage::Reply { capability, output }).unwrap();
        });
        worker.interrupts = Some(std::io::pipe().unwrap().1);
        let input = Input { method: "POST".into(), ..an_order() };
        let output = worker
            .invoke_with_body("orders", input, body, &in_a_second(), &mut |_, _| Err("forbidden".into()))
            .unwrap();
        assert_eq!(output.body, "ok");
        player.join().unwrap();
    }

    #[test]
    fn a_cancel_interrupts_by_request_number_before_it_reaches_the_request_pipe() {
        let budget = Arc::new(CancellableBudget {
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: AtomicBool::new(false),
        });
        let cancelled = budget.clone();
        let (mut interrupts, writer) = std::io::pipe().unwrap();
        let (mut worker, player) = played_worker(move |mut requests, mut replies, _| {
            let frame = next_reply(&mut requests, "first");
            cancelled.cancelled.store(true, Ordering::SeqCst);
            let mut request = [0; 8];
            interrupts.read_exact(&mut request).unwrap();
            assert_eq!(u64::from_be_bytes(request), 1);
            assert!(matches!(protocol::read_parent(&mut requests).unwrap(), ParentMessage::Cancel { .. }));
            replies.write_all(&frame).unwrap();
        });
        worker.interrupts = Some(writer);
        assert_eq!(error_code(&order(&mut worker, budget.as_ref()).unwrap_err()), "cancelled");
        assert!(worker.is_synchronized());
        player.join().unwrap();
    }

    #[test]
    fn a_reply_that_arrives_in_pieces_is_whole_and_leaves_nothing_for_the_next_request() {
        let large = (0..20_000).map(|line| format!("{line},")).collect::<String>();
        let expected = large.clone();
        let (mut worker, player) = played_worker(move |mut requests, mut replies, _| {
            let frame = next_reply(&mut requests, &large);
            for byte in &frame[..6] {
                replies.write_all(&[*byte]).unwrap();
                thread::sleep(Duration::from_millis(1));
            }
            for piece in frame[6..].chunks(777) {
                replies.write_all(piece).unwrap();
            }
            let frame = next_reply(&mut requests, "second");
            replies.write_all(&frame).unwrap();
        });
        assert_eq!(order(&mut worker, &in_a_second()).unwrap().body, expected);
        assert_eq!(order(&mut worker, &in_a_second()).unwrap().body, "second");
        assert!(worker.is_synchronized());
        player.join().unwrap();
    }

    #[test]
    fn a_worker_that_dies_in_the_middle_of_a_reply_fails_the_request_and_is_not_used_again() {
        let (mut worker, player) = played_worker(|mut requests, mut replies, pid| {
            let frame = next_reply(&mut requests, "never whole");
            replies.write_all(&frame[..frame.len() / 2]).unwrap();
            kill_worker_group(pid);
        });
        let started = Instant::now();
        let error = order(&mut worker, &in_a_second()).unwrap_err();
        assert_eq!(error_code(&error), "worker_failed");
        assert!(started.elapsed() < Duration::from_millis(500), "noticed after {:?}", started.elapsed());
        assert!(!worker.is_synchronized());
        assert!(order(&mut worker, &in_a_second()).is_err());
        player.join().unwrap();
    }

    #[test]
    fn a_reply_that_was_half_read_when_its_request_was_cancelled_does_not_reach_the_next_one() {
        let budget = Arc::new(CancellableBudget {
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: AtomicBool::new(false),
        });
        let cancelled = budget.clone();
        let (mut worker, player) = played_worker(move |mut requests, mut replies, _| {
            let frame = next_reply(&mut requests, "first");
            let (start, rest) = frame.split_at(frame.len() / 2);
            replies.write_all(start).unwrap();
            thread::sleep(Duration::from_millis(20));
            cancelled.cancelled.store(true, Ordering::SeqCst);
            assert!(matches!(protocol::read_parent(&mut requests).unwrap(), ParentMessage::Cancel { .. }));
            replies.write_all(rest).unwrap();
            let frame = next_reply(&mut requests, "second");
            replies.write_all(&frame).unwrap();
        });
        assert_eq!(error_code(&order(&mut worker, budget.as_ref()).unwrap_err()), "cancelled");
        assert!(worker.is_synchronized());
        assert_eq!(order(&mut worker, &in_a_second()).unwrap().body, "second");
        player.join().unwrap();
    }

    #[test]
    fn a_cancelled_worker_that_never_finishes_its_reply_is_stopped() {
        let budget = Arc::new(CancellableBudget {
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: AtomicBool::new(false),
        });
        let cancelled = budget.clone();
        let (mut worker, player) = played_worker(move |mut requests, mut replies, _| {
            let frame = next_reply(&mut requests, "never whole");
            replies.write_all(&frame[..frame.len() / 2]).unwrap();
            cancelled.cancelled.store(true, Ordering::SeqCst);
            while requests.read(&mut [0; 1024]).unwrap() > 0 {}
        });
        assert_eq!(error_code(&order(&mut worker, budget.as_ref()).unwrap_err()), "cancelled");
        assert!(worker.pid().is_none());
        player.join().unwrap();
    }

    #[test]
    fn validates_bundle_names_and_source_budgets() {
        let valid = BTreeMap::from([("orders".into(), "export function handle() {}".into())]);
        assert!(validate_bundles(&valid).is_ok());
        let oversized = BTreeMap::from([("orders".into(), "x".repeat(1024 * 1024 + 1))]);
        assert_eq!(error_code(&validate_bundles(&oversized).unwrap_err()), "bundle_too_large");
        let total_oversized =
            (0..9).map(|index| (format!("function-{index}"), "x".repeat(1024 * 1024))).collect::<BTreeMap<_, _>>();
        assert_eq!(error_code(&validate_bundles(&total_oversized).unwrap_err()), "bundle_too_large");
        let invalid_name = BTreeMap::from([("orders/1".into(), "x".into())]);
        assert_eq!(error_code(&validate_bundles(&invalid_name).unwrap_err()), "invalid_function_name");
    }

    #[test]
    fn bounds_worker_error_detail_to_four_kibibytes() {
        let error = WorkerError::with_detail("handler_error", Some("x".repeat(4097))).to_string();
        assert_eq!(error, "handler_error");
        let error: anyhow::Error = WorkerError::with_detail("handler_error", Some("x".repeat(4097))).into();
        assert_eq!(error_detail(&error).unwrap().len(), 4096);
    }

    #[test]
    fn classifies_only_a_new_cgroup_oom_as_memory_limit() {
        assert!(oom_kill_confirmed(Some(0), Some(1)));
        assert!(!oom_kill_confirmed(Some(1), Some(1)));
        assert!(!oom_kill_confirmed(Some(1), Some(0)));
        assert!(!oom_kill_confirmed(None, Some(1)));
        assert!(!oom_kill_confirmed(Some(1), None));
    }
}
