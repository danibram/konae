use crate::{
    ExecutionBudget, Input, InvocationResources, MemoryPolicy, Output, WorkerLimits,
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
    io::{self, BufReader, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const CANCEL_GRACE: Duration = Duration::from_millis(100);
#[cfg(target_os = "linux")]
const WASM_ADDRESS_SPACE_LIMIT: i64 = 24 * 1024 * 1024 * 1024;

enum WorkerInit {
    Sources(BTreeMap<String, String>),
    Prepared(BTreeMap<String, std::fs::File>),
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
        Self {
            code: code.into(),
            detail: None,
        }
    }
    pub fn with_detail(code: impl Into<String>, detail: Option<String>) -> Self {
        Self {
            code: code.into(),
            detail: detail.map(|text| bounded_detail(&text)),
        }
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
    error
        .downcast_ref::<WorkerError>()
        .map_or("worker_failed", WorkerError::code)
}
pub fn error_detail(error: &anyhow::Error) -> Option<&str> {
    error
        .downcast_ref::<WorkerError>()
        .and_then(WorkerError::detail)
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
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| fail("entropy_unavailable"))?;
    Ok(encode_nonce(&bytes))
}

fn encode_nonce(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 15) as usize] as char);
    }
    encoded
}

fn remaining(budget: &impl ExecutionBudget) -> Result<Duration> {
    let left = budget.deadline().saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(fail("deadline_exceeded"));
    }
    if budget.is_cancelled() {
        return Err(fail("cancelled"));
    }
    Ok(left) } struct Until(Instant);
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
    SPAWNER.get_or_init(|| { let (sender, requests) = mpsc::channel::<SpawnRequest>();
            thread::Builder::new()
                .name("konae-function-spawner".into())
                .spawn(move || {
                    while let Ok(mut request) = requests.recv() {
                        let result = request.command.spawn();
                        let _ = request.reply.send(result);
                    }
                }).map_err(|_| ())?;
            Ok(sender)
        })
        .as_ref()
        .map_err(|_| std::io::Error::other("worker_spawner_failed"))
}

fn spawn_child(mut command: Command) -> std::io::Result<Child> {
    command.process_group(0);
    let (reply, result) = mpsc::sync_channel(1);
    child_spawner()?
.send(SpawnRequest { command, reply }).map_err(|_| std::io::Error::other("worker_spawner_failed"))?;
    result
        .recv()
        .map_err(|_| std::io::Error::other("worker_spawner_failed"))?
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
    let fd = unsafe {
        libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let written = unsafe { libc::write(fd, b"0".as_ptr().cast(), 1) };
    let result = if written == 1 {
        Ok(()) } else { Err(std::io::Error::last_os_error()) };
    unsafe { libc::close(fd) };
    result
}

pub struct Worker {
    child: Option<Child>,
    input: Option<ChildStdin>,
    replies: Option<io::PipeWriter>,
    direct_commands: bool,
    output: Option<BufReader<ChildStdout>>,
    frame: protocol::FrameReader,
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
    #[cfg(target_os = "linux")]
    statm: Option<Statm>,
}
impl Worker {
    pub fn spawn_with_policy(
        executable: &Path,
        bundles: &BTreeMap<String, String>,
        budget: &impl ExecutionBudget,
        limits: WorkerLimits,
        policy: MemoryPolicy,
    ) -> Result<Self> {
        Self::spawn_with_expected_engine(
            executable,
            bundles,
            budget,
            limits,
            policy,
            crate::protocol::EngineKind::Deno,
        )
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
                            && name
.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'), fail("invalid_init"));
                    let fd = file.as_raw_fd();
                    anyhow::ensure!(fd > 2 && fds.insert(fd), fail("invalid_init"));
                    let metadata = file.metadata()?;
                    anyhow::ensure!(
                        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
                        fail("invalid_init"));
                    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                    anyhow::ensure!(flags >= 0 && flags & libc::O_ACCMODE == libc::O_RDONLY, fail("invalid_init"));
                }
                components.keys().cloned().collect() } };
        remaining(budget)?;
        let generation = nonce()?;
        let strict_linux = matches!(policy, MemoryPolicy::LinuxCgroup { .. });
        let wasm_linux = matches!(policy, MemoryPolicy::Wasm);
        #[cfg(target_os = "linux")]
        let worker_identity = if strict_linux || wasm_linux {
            Some(worker_identity()?) } else { None };
        let mut containment = Containment::prepare(policy, limits.rss_bytes, &generation)?;
        let oom_kills_at_spawn = containment.oom_kill_count();
        remaining(budget)?;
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
).current_dir("/").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut reply_reader: Option<io::PipeReader> = None;
        let mut replies = None;
        if let WorkerInit::Prepared(components) = &init {
            let mut inherited: Vec<RawFd> = components.values().map(AsRawFd::as_raw_fd).collect();
            if cfg!(target_os = "linux") {
                let (reader, writer) = io::pipe()?;
                let fd = reader.as_raw_fd();
                anyhow::ensure!(fd > 2, fail("worker_pipe_failed"));
                set_nonblocking(fd)?;
                set_nonblocking(writer.as_raw_fd())?;
                child_command.env(protocol::REPLY_FD, fd.to_string());
                child_command.env(protocol::COMMAND_PIPE, "1");
                inherited.push(fd);
                reply_reader = Some(reader);
                replies = Some(writer);
            }
            inherited.sort_unstable();
            unsafe {
                child_command.pre_exec(move || {
                    for fd in &inherited {
                        let flags = libc::fcntl(*fd, libc::F_GETFD);
                        if flags < 0
                            || libc::fcntl(*fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    let close_from = |start: u32, end: u32| -> std::io::Result<()> {
                        if start > end {
                            return Ok(());
                        }
                        #[cfg(target_os = "linux")]
                        if libc::syscall(
                            libc::SYS_close_range,
                            start,
                            end,
                            libc::CLOSE_RANGE_CLOEXEC,
) == 0 { return Ok(());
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
                        Ok(()) };
                    let mut start = 3u32;
                    for fd in &inherited {
                        let fd = *fd as u32;
                        close_from(start, fd.saturating_sub(1))?;
                        start = fd.saturating_add(1);
                    }
                    close_from(start, u32::MAX)?;
                    Ok(()) });
            }
        }
        #[cfg(target_os = "linux")]
        if let Some((uid, gid)) = worker_identity {
            if !wasm_linux {
                child_command
.env("KONAE_INTERNAL_FUNCTIONS_UID", uid.to_string()).env("KONAE_INTERNAL_FUNCTIONS_GID", gid.to_string());
            }
            let supervisor_pid = std::process::id() as i32;
            let network_filter = wasm_linux.then(crate::sandbox::network_filter);
            unsafe {
                child_command.pre_exec(move || {
                    reset_worker_oom_score()?;
                    if let Some(network_filter) = &network_filter {
                        if libc::setgroups(0, std::ptr::null()) != 0
                            || libc::setresgid(gid, gid, gid) != 0
                            || libc::setresuid(uid, uid, uid) != 0 { return Err(std::io::Error::last_os_error());
                        }
                        crate::sandbox::drop_privileges()?;
                        network_filter()?;
                        for (resource, soft, hard) in [
                            (libc::RLIMIT_CORE, 0, 0),
                            (libc::RLIMIT_NOFILE, 64, 64),
                            (libc::RLIMIT_NPROC, 64, 64),
                            (libc::RLIMIT_FSIZE, 0, 0),
                            (
                                libc::RLIMIT_AS,
                                WASM_ADDRESS_SPACE_LIMIT,
                                WASM_ADDRESS_SPACE_LIMIT,
                            ),
                        ] {
                            let limit = libc::rlimit {
                                rlim_cur: soft as libc::rlim_t,
                                rlim_max: hard as libc::rlim_t,
                            };
                            if libc::setrlimit(resource, &limit) != 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                        }
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                            || libc::getppid() != supervisor_pid { return Err(std::io::Error::last_os_error());
                        }
                    } else if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                        || libc::getppid() != supervisor_pid { return Err(std::io::Error::last_os_error());
                    }
                    Ok(()) });
            }
        }
        let mut child = spawn_child(child_command)?;
        drop(reply_reader);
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
        let stdout = child.stdout.take().unwrap();
        let mut stderr_pipe = child.stderr.take().unwrap();
        if set_nonblocking(input.as_raw_fd()).is_err()
            || set_nonblocking(stdout.as_raw_fd()).is_err()
        {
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
            #[cfg(target_os = "linux")]
            statm: Statm::open(child.id()),
            child: Some(child),
            input: Some(input),
            replies,
            direct_commands: false,
            output: Some(BufReader::with_capacity(16 * 1024, stdout)),
            frame: protocol::FrameReader::default(),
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
                WorkerInit::Sources(bundles) => ParentMessage::Init {
                    abi: protocol::ABI.into(),
                    bundles: bundles.clone(),
                    generation,
                    limits,
                },
                WorkerInit::Prepared(components) => ParentMessage::InitPrepared {
                    abi: protocol::ABI.into(),
                    generation,
                    limits,
                    components: components
.iter().map(|(name, file)| (name.clone(), file.as_raw_fd() as u32)).collect(), }, };
            worker.send(&init_message, budget)?;
            let ready = match worker.receive(budget) {
                Ok(message) => message,
                Err(error) => {
                    worker.stop();
                    let stderr = worker.stderr.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if stderr
                        .windows(b"invalid_init".len())
.any(|window| window == b"invalid_init") { return Err(fail("worker_protocol_mismatch"));
                    }
                    return Err(error);
                }
            };
            match ready {
                ChildMessage::Ready {
                    abi,
                    generation,
                    engine,
                    direct_replies,
                    direct_commands,
                } if abi == protocol::ABI
                    && generation == worker.generation
                    && engine.is_some()
                    && expected_engine.is_none_or(|expected| engine == Some(expected)) =>
                {
                    if direct_commands && !direct_replies {
                        return Err(fail("worker_protocol_mismatch"));
                    }
                    worker.direct_commands = direct_commands;
                    if direct_replies {
                        anyhow::ensure!(worker.replies.is_some(), fail("worker_protocol_mismatch"));
                    } else {
                        worker.replies = None;
                    }
                    Ok(())
                }
                ChildMessage::Failure {
                    capability: None,
                    code,
                    detail,
                } => Err(WorkerError::with_detail(code, detail).into()),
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
    fn memory_check(&self) -> Result<()> {
        let pid = self.pid().ok_or_else(|| self.crash_error("worker_failed"))?;
        #[cfg(target_os = "linux")]
        let sample = self.statm.as_ref().and_then(Statm::resident_bytes).or_else(|| resident_bytes(pid));
        #[cfg(not(target_os = "linux"))]
        let sample = resident_bytes(pid);
        if let Some(rss) = sample {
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
        let direct = message.reply_capability().is_some()
            || (self.direct_commands
                && matches!(message, ParentMessage::Invoke { .. } | ParentMessage::Spin { .. }));
        let mut offset = 0;
        while offset < frame.len() {
            remaining(budget)?;
            self.memory_check()?;
            let (write_result, fd) = if let Some(pipe) = self.replies.as_mut().filter(|_| direct) {
                (pipe.write(&frame[offset..]), pipe.as_raw_fd())
            } else if let Some(input) = self.input.as_mut() {
                (input.write(&frame[offset..]), input.as_raw_fd())
            } else {
                return Err(self.crash_error("worker_failed"));
            };
            match write_result {
                Ok(0) => return Err(self.crash_error("worker_failed")),
                Ok(n) => offset += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Err(error) = poll_writable(fd, budget) {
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
            let left = remaining(budget)?;
            self.memory_check()?;
            let pipe = self.output.as_mut().ok_or_else(|| fail("worker_failed"))?;
            match poll_child(pipe, &mut self.frame, left) {
                Ok(Some(message)) => return Ok(message),
                Ok(None) => continue,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                    continue;
                }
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
.request.checked_add(1).filter(|x| *x < (1u64 << 53)).ok_or_else(|| fail("worker_generation_exhausted"))?;
        Ok(Capability {
            generation: self.generation.clone(),
            request: self.request,
            token: nonce()?,
        })
    }
    pub fn invoke_with(
        &mut self,
        function: &str,
        mut input: Input,
        budget: &impl ExecutionBudget,
        callback: &mut dyn FnMut(&str, Value) -> std::result::Result<Value, String>,
    ) -> Result<Output> {
        let body = std::mem::take(&mut input.body);
        let (message, capability) = self.request(function, input, Some(body.len()))?;
        self.execute(message, capability, buffered_request(body), None, budget, &mut |op, args| callback(op, args).map(Into::into))
    }
    pub fn invoke_with_body(
        &mut self,
        function: &str,
        input: Input,
        body: Arc<dyn crate::RequestBody>,
        budget: &impl ExecutionBudget,
        callback: &mut dyn FnMut(&str, Value) -> std::result::Result<Value, String>,
    ) -> Result<Output> {
        self.invoke_streaming(function, input, body, None, budget, &mut |op, args| callback(op, args).map(Into::into))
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
        self.invoke_streaming(function, input, body, Some(resources), budget, &mut |op, args| callback(op, args).map(Into::into))
    }
    pub fn invoke_streaming(
        &mut self,
        function: &str,
        input: Input,
        body: Arc<dyn crate::RequestBody>,
        resources: Option<&dyn InvocationResources>,
        budget: &impl ExecutionBudget,
        callback: &mut dyn FnMut(&str, Value) -> std::result::Result<crate::OperationOutput, String>,
    ) -> Result<Output> {
        let (message, capability) = self.request(function, input, None)?;
        self.execute(message, capability, body, resources, budget, callback)
    }
    fn request(
        &mut self,
        function: &str,
        input: Input,
        buffered_length: Option<usize>,
    ) -> Result<(ParentMessage, Capability)> {
        if !self.functions.contains(function) {
            return Err(fail("invalid_function_name"));
        }
        if buffered_length.is_some_and(|length| length != input.body_len)
            || !input.body.is_empty()
            || input.body_len > 100_000_000
            || header_bytes(&input.headers) > protocol::MAX_HEADER_BYTES
            || input.url.len() > 8192 || input.actor.len() > 4096 { return Err(fail("invalid_input"));
        }
        let capability = self.capability()?;
        let message = ParentMessage::Invoke {
            capability: capability.clone(),
            function: function.to_owned(),
            input,
        };
        Ok((message, capability))
    }
    pub fn spin(&mut self, budget: &impl ExecutionBudget) -> Result<Output> {
        let capability = self.capability()?;
        self.execute(
            ParentMessage::Spin {
                capability: capability.clone(),
            },
            capability,
            buffered_request(Vec::new()),
            None,
            budget,
            &mut |_, _| Err("forbidden".into()),
        )
    }
    fn execute(
        &mut self,
        message: ParentMessage,
        capability: Capability,
        body: Arc<dyn crate::RequestBody>,
        resources: Option<&dyn InvocationResources>,
        budget: &impl ExecutionBudget,
        callback: &mut dyn FnMut(&str, Value) -> std::result::Result<crate::OperationOutput, String>,
    ) -> Result<Output> {
        if self.busy {
            return Err(fail("worker_busy"));
        }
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
            }) });
        let mut can_resynchronize = false;
        let mut sequence = 0u64;
        let result = (|| {
            self.send_at_frame_boundary(&message, budget, &mut can_resynchronize)?;
            let mut body_sequence = 0u64;
            let mut native_error: Option<String> = None;
            loop {
                let response = match self.receive(budget)? {
                    ChildMessage::Operation {
                        capability: received,
                        sequence: seq,
                        operation,
                        args,
                    } => {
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
                                operation if (operation == protocol::FILES_OPEN && files_open)
                                    || (operation == protocol::DOCUMENTS_RENDER && documents_render) => {
                                    callback(operation, args).and_then(|value| {
                                        let resource = value.resource()?;
                                        if operation == protocol::DOCUMENTS_RENDER || !resource.is_null() {
                                            streams.opened(resource)?;
                                        }
                                        Ok(value)
                                    })
                                }
                                protocol::FILES_SAVE_BEGIN if files_save => {
                                    callback(&operation, args).and_then(|value| {
                                        streams.began(value.resource()?)?;
                                        Ok(value)
                                    })
                                }
                                protocol::FILES_SAVE_FINISH if files_save => {
                                    streams.writer(&args).and_then(|handle| {
                                        let value = callback(&operation, args)?;
                                        streams.finished(handle);
                                        Ok(value) }) } _ => Err("function.operation-forbidden".into()), } };
                        if interrupted.is_none() {
                            interrupted = remaining(budget).err();
                        }
                        if let Some(error) = &interrupted {
                            reply = Err(error_code(error).to_owned());
                        }
                        if let Err(code) = &reply {
                            native_error.get_or_insert_with(|| code.clone());
                        }
                        let response = ParentMessage::OperationResult {
                            capability: capability.clone(),
                            sequence,
                            result: reply,
                        };
                        if let Some(error) = interrupted {
                            let emergency = Until(Instant::now() + CANCEL_GRACE);
                            self.send_at_frame_boundary(&response, &emergency, &mut can_resynchronize)?;
                            return Err(error);
                        }
                        response
                    }
                    ChildMessage::BodyRead {
                        capability: received,
                        sequence: seq,
                        maximum,
                    } => {
                        if received != capability
                            || seq != body_sequence + 1
                            || maximum == 0 || maximum > protocol::BODY_CHUNK_BYTES { can_resynchronize = false;
                            return Err(fail("worker_protocol_error"));
                        }
                        body_sequence = seq;
                        remaining(budget)?;
                        let chunk = body.read_chunk(maximum).map_err(|code| fail(&code))?;
                        ParentMessage::BodyChunk {
                            capability: capability.clone(),
                            sequence: body_sequence,
                            body_len: chunk.bytes.len(),
                            done: chunk.done,
                            bytes: chunk.bytes,
                        }
                    }
                    ChildMessage::Resource {
                        capability: received,
                        sequence,
                        handle,
                        request,
                        bytes,
                    } => {
                        if received != capability || !(files_open || files_save || documents_render)
                        {
                            can_resynchronize = false;
                            return Err(fail("worker_protocol_error"));
                        }
                        if let Some(code) = &native_error {
                            can_resynchronize = false;
                            return Err(fail(code));
                        }
                        remaining(budget)?;
                        let chunk = streams.exchange(sequence, handle, request, &bytes)
                            .map_err(|code| fail(&code))?;
                        ParentMessage::ResourceChunk {
                            capability: capability.clone(),
                            sequence,
                            handle,
                            body_len: chunk.bytes.len(),
                            done: chunk.done,
                            bytes: chunk.bytes,
                        }
                    }
                    ChildMessage::Reply {
                        capability: received,
                        output,
                    } => {
                        if received != capability {
                            return Err(fail("capability_expired"));
                        }
                        self.synchronized = true;
                        if let Some(code) = native_error { return Err(fail(&code)); }
                        remaining(budget)?;
                        validate_output(&output, &self.limits)?;
                        return Ok(output);
                    }
                    ChildMessage::Failure {
                        capability: Some(received),
                        code,
                        detail,
                    } if received == capability => {
                        self.synchronized = true;
                        let code = native_error.as_deref().unwrap_or(&code);
                        let code = if code == "cancelled"
                            && !budget.is_cancelled()
                            && budget.deadline() <= Instant::now() { "deadline_exceeded" } else { code };
                        return Err(WorkerError::with_detail(code, detail).into());
                    }
                    _ => return Err(fail("worker_protocol_error")),
                };
                self.send_at_frame_boundary(&response, budget, &mut can_resynchronize)?;
            }
        })();
        drop(streams);
        let should_stop = if let Err(error) = &result {
            let code = error_code(error);
            let interrupted = matches!(code, "deadline_exceeded" | "cancelled");
            let reusable_handler_error = code == "handler_error" && self.synchronized;
            if interrupted && can_resynchronize && !self.synchronized {
                let next_action = (self.direct_commands
                    && matches!(message, ParentMessage::Invoke { .. })
                    && sequence < self.limits.operation_limit as u64)
                    .then_some(sequence + 1);
                self.synchronized = self.cancel_and_resynchronize(capability, next_action);
            }
            (!interrupted && !reusable_handler_error) || !self.synchronized } else { false };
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
    fn cancel_and_resynchronize(&mut self, capability: Capability, next_action: Option<u64>) -> bool {
        let grace = Until(Instant::now() + CANCEL_GRACE);
        let message = ParentMessage::Cancel {
            capability: capability.clone(),
        };
        if self.send(&message, &grace).is_err() {
            return false;
        }
        let limits = self.limits.clone();
        cancellation_complete(capability, next_action, &limits, || self.receive(&grace))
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
        self.replies.take();
        self.output.take();
        if let Some(reader) = self.stderr_reader.take() {
            let _ = reader.join();
        }
        self.containment.cleanup()
    }
}

fn cancellation_complete(
    capability: Capability,
    next_action: Option<u64>,
    limits: &WorkerLimits,
    mut receive: impl FnMut() -> Result<ChildMessage>,
) -> bool {
    match receive() {
        Ok(ChildMessage::Failure { capability: Some(received), .. }) => received == capability,
        Ok(ChildMessage::Reply { capability: received, output }) => {
            received == capability && validate_output(&output, limits).is_ok()
        }
        // Cancel travels on a separate pipe. A synchronous action can already
        // be waiting on stdout. Never dispatch it or restart the grace period.
        Ok(ChildMessage::Operation { capability: received, sequence, operation, args })
            if received == capability && Some(sequence) == next_action
                && operation == "action" && protocol::operation_fits(&operation, &args) =>
        {
            matches!(receive(), Ok(ChildMessage::Failure {
                capability: Some(ack), code, ..
            }) if ack == capability && code == "cancelled")
        }
        _ => false,
    }
}

fn poll_child(
    pipe: &mut BufReader<impl Read + AsRawFd>,
    frame: &mut protocol::FrameReader,
    left: Duration,
) -> io::Result<Option<ChildMessage>> {
    // A previous read can include the next frame, even after the writer closes.
    if !pipe.buffer().is_empty() {
        return frame.try_read_child(pipe);
    }
    let mut descriptor = libc::pollfd {
        fd: pipe.get_ref().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = left.min(Duration::from_millis(5)).as_millis().max(1) as i32;
    match unsafe { libc::poll(&mut descriptor, 1, ms) } {
        -1 => Err(io::Error::last_os_error()),
        0 => Ok(None),
        _ if descriptor.revents & libc::POLLIN != 0 => frame.try_read_child(pipe),
        _ => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

fn poll_writable(fd: std::os::fd::RawFd, budget: &impl ExecutionBudget) -> Result<()> {
    loop {
        let left = remaining(budget)?;
        let milliseconds = left.min(Duration::from_millis(5)).as_millis().max(1) as i32;
        let mut descriptor = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut descriptor, 1, milliseconds) };
        if result > 0 {
            if descriptor.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Err(fail("worker_failed"));
            }
            return Ok(());
        }
        if result == 0 {
            remaining(budget)?;
            continue;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(fail("worker_failed"));
        }
    }
}
#[cfg(target_os = "linux")]
pub fn validate_linux_worker_identity() -> Result<()> {
    worker_identity().map(|_| ())
}

pub fn validate_linux_worker_containment(root: &Path) -> Result<()> {
    let generation = nonce()?;
    let mut containment = Containment::prepare(
        MemoryPolicy::LinuxCgroup {
            delegated_root: root.to_owned(),
        },
        1024 * 1024,
        &generation,
    )?;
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
.filter(|uid| *uid != 0 && *uid != u32::MAX && *uid != unsafe { libc::geteuid() }).ok_or_else(unavailable)?;
    let gid = std::env::var("KONAE_FUNCTIONS_GID")
        .ok()
        .and_then(|value| value.parse::<libc::gid_t>().ok())
.filter(|gid| *gid != 0 && *gid != u32::MAX && *gid != unsafe { libc::getegid() }).ok_or_else(unavailable)?;
    let status = std::fs::read_to_string("/proc/self/status").map_err(|_| unavailable())?;
    let effective = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:\t"))
.and_then(|value| u64::from_str_radix(value, 16).ok()).ok_or_else(unavailable)?;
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
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn cancellation_only_drains_one_matching_action_and_its_acknowledgement() {
        let cap = Capability { generation: "g".into(), request: 7, token: "current".into() };
        let other = Capability { token: "different".into(), ..cap.clone() };
        let action = |owner: &Capability, sequence| ChildMessage::Operation {
            capability: owner.clone(),
            sequence,
            operation: "action".into(),
            args: serde_json::json!({}),
        };
        let ack = |owner: &Capability, code: &str| ChildMessage::Failure {
            capability: Some(owner.clone()),
            code: code.into(),
            detail: None,
        };
        let drain = |next, frames: Vec<ChildMessage>| {
            let mut frames = frames.into_iter();
            cancellation_complete(cap.clone(), next, &WorkerLimits::default(), || {
                frames.next().ok_or_else(|| fail("deadline_exceeded"))
            })
        };
        let allowed = Some(2);
        assert!(drain(allowed, vec![action(&cap, 2), ack(&cap, "cancelled")]));
        assert!(!drain(None, vec![action(&cap, 2), ack(&cap, "cancelled")]));
        assert!(!drain(allowed, vec![action(&other, 2), ack(&cap, "cancelled")]));
        assert!(!drain(allowed, vec![action(&cap, 1), ack(&cap, "cancelled")]));
        assert!(!drain(allowed, vec![action(&cap, 2), ack(&other, "cancelled")]));
        assert!(!drain(allowed, vec![action(&cap, 2), ack(&cap, "worker_failed")]));
        assert!(!drain(allowed, vec![action(&cap, 2)]));
        assert!(!drain(allowed, vec![action(&cap, 2), action(&cap, 3), ack(&cap, "cancelled")]));
    }

    #[test]
    fn nonce_encoding_preserves_every_byte_in_lowercase_hex() {
        for block in 0..8 {
            let bytes = std::array::from_fn(|i| (block * 32 + i) as u8);
            let expected: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            assert_eq!(encode_nonce(&bytes), expected);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn statm_counts_resident_pages_and_rejects_incomplete_samples() {
        let line = b"100 17 10 1 0 5 0\n";
        assert_eq!(Statm::parse(line, 4096), Some(17 * 4096));
        assert_eq!(Statm::parse(line, 65536), Some(17 * 65536));
        assert_eq!(Statm::parse(line, usize::MAX), None);
        for bad in [b"100 1".as_slice(), b"100\n", b"100 x 0\n", b"0 0 0 0 0 0 0\n"] {
            assert_eq!(Statm::parse(bad, 4096), None);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn statm_tracks_a_live_worker_only() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let statm = Statm::open(child.id()).unwrap();
        let first = statm.resident_bytes();
        let second = statm.resident_bytes();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(first.is_some() && second.is_some());
        assert_eq!(statm.resident_bytes(), None);
    }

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
        let output = Output { status: 200, headers: vec![("content-length".into(), "1".into())], body: "x".into(), };
        assert!(validate_output(&output, &WorkerLimits::default()).is_ok());
    }

    #[test]
    fn partial_response_yields_until_readable_and_drains_before_hangup() {
        let (reader, mut writer) = io::pipe().unwrap();
        set_nonblocking(reader.as_raw_fd()).unwrap();
        let mut output = BufReader::new(reader);
        let mut frame = protocol::FrameReader::default();
        let wait = Duration::from_secs(2);
        let message = ChildMessage::Ready {
            abi: protocol::ABI.into(),
            generation: "worker-1".into(),
            engine: None,
            direct_replies: false,
            direct_commands: false,
        };
        let bytes = protocol::encode(&message).unwrap();
        writer.write_all(&bytes[..7]).unwrap();
        assert!(poll_child(&mut output, &mut frame, wait).unwrap().is_none());
        let start = Instant::now();
        assert!(poll_child(&mut output, &mut frame, wait).unwrap().is_none());
        assert!(start.elapsed() < Duration::from_millis(500));
        writer.write_all(&bytes[7..]).unwrap();
        drop(writer);
        let received = poll_child(&mut output, &mut frame, wait).unwrap().unwrap();
        assert_eq!(protocol::encode(&received).unwrap(), bytes);
        assert!(poll_child(&mut output, &mut frame, wait).is_err());
    }

    #[test]
    fn buffered_child_frames_survive_a_split_header_and_hangup() {
        let (reader, mut writer) = io::pipe().unwrap();
        set_nonblocking(reader.as_raw_fd()).unwrap();
        let mut output = BufReader::new(reader);
        let mut frame = protocol::FrameReader::default();
        let wait = Duration::from_secs(1);
        let ready = |generation: &str| {
            protocol::encode(&ChildMessage::Ready {
                abi: protocol::ABI.into(),
                generation: generation.into(),
                engine: None,
                direct_replies: false,
                direct_commands: false,
            })
            .unwrap()
        };
        let first = ready("first");
        let second = ready("second");
        let third = ready("third");
        writer
            .write_all(&[&first[..], &second, &third[..3]].concat())
            .unwrap();
        for expected in [first, second] {
            let message = poll_child(&mut output, &mut frame, wait).unwrap().unwrap();
            assert_eq!(protocol::encode(&message).unwrap(), expected);
        }
        assert!(poll_child(&mut output, &mut frame, wait).unwrap().is_none());
        writer.write_all(&third[3..]).unwrap();
        drop(writer);
        let message = poll_child(&mut output, &mut frame, wait).unwrap().unwrap();
        assert_eq!(protocol::encode(&message).unwrap(), third);
        assert!(poll_child(&mut output, &mut frame, wait).is_err());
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

    #[test]
    fn validates_bundle_names_and_source_budgets() {
        let valid = BTreeMap::from([("orders".into(), "export function handle() {}".into())]);
        assert!(validate_bundles(&valid).is_ok());
        let oversized = BTreeMap::from([("orders".into(), "x".repeat(1024 * 1024 + 1))]);
        assert_eq!(error_code(&validate_bundles(&oversized).unwrap_err()), "bundle_too_large");
        let total_oversized = (0..9).map(|index| (format!("function-{index}"), "x".repeat(1024 * 1024))).collect::<BTreeMap<_, _>>();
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
fn header_bytes(headers: &[(String, String)]) -> usize {
    headers.iter().fold(0usize, |sum, (k, v)| {
        sum.saturating_add(k.len()).saturating_add(v.len())
    })
}
fn validate_output(output: &Output, limits: &WorkerLimits) -> Result<()> {
    if output.body.len() > limits.response_bytes
        || header_bytes(&output.headers) > protocol::MAX_HEADER_BYTES { return Err(fail("response_too_large"));
    }
    if !(200..=599).contains(&output.status) || output.headers.len() > 128 {
        return Err(fail("invalid_response"));
    }
    for (name, value) in &output.headers {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) { return Err(fail("invalid_response"));
        }
    }
    Ok(())
}
#[cfg(target_os = "macos")]
fn resident_bytes(pid: u32) -> Option<usize> {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_taskinfo>();
    let read = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDTASKINFO, 0, info.as_mut_ptr().cast(), size as i32) };
    (read == size as i32).then(|| unsafe { info.assume_init().pti_resident_size as usize })
}
#[cfg(target_os = "linux")]
struct Statm {
    file: std::fs::File,
    page_bytes: usize,
}

#[cfg(target_os = "linux")]
impl Statm {
    fn open(pid: u32) -> Option<Self> {
        let page_bytes = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        if page_bytes == 0 {
            return None;
        }
        let file = std::fs::File::open(format!("/proc/{pid}/statm")).ok()?;
        Some(Self { file, page_bytes })
    }

    fn resident_bytes(&self) -> Option<usize> {
        use std::os::unix::fs::FileExt;
        // Linux reports VmRSS in pages here. Read from offset zero for a fresh sample.
        let mut buf = [0; 160];
        let n = self.file.read_at(&mut buf, 0).ok()?;
        Self::parse(&buf[..n], self.page_bytes)
    }

    fn parse(sample: &[u8], page_bytes: usize) -> Option<usize> {
        let line = std::str::from_utf8(sample).ok()?.strip_suffix('\n')?;
        let mut fields = line.split_ascii_whitespace();
        if fields.next()?.parse::<usize>().ok()? == 0 {
            return None;
        }
        fields.next()?.parse::<usize>().ok()?.checked_mul(page_bytes)
    }
}

#[cfg(target_os = "linux")]
fn resident_bytes(pid: u32) -> Option<usize> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("VmRSS:")
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.parse::<usize>().ok())
            .map(|kib| kib.saturating_mul(1024))
    })
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn resident_bytes(_: u32) -> Option<usize> {
    None
}
