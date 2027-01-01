use konae_functions_executor::protocol::ResourceRequest;
use konae_functions_executor::protocol::{self, BODY_CHUNK_BYTES, Capability, ChildMessage, ParentMessage};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufReader},
    os::fd::{AsFd, AsRawFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use wasmtime::{Result, StoreLimits, bail};

pub(crate) const RUNNER_WATCHDOG: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct Cancellations {
    newest: AtomicU64,
}

impl Cancellations {
    pub fn cancel(&self, request: u64) {
        self.newest.fetch_max(request, Ordering::Release);
    }

    fn covers(&self, request: u64) -> bool {
        request <= self.newest.load(Ordering::Acquire)
    }
}

pub struct Request {
    pub capability: Capability,
    pub cancellations: Arc<Cancellations>,
}

impl Request {
    fn cancelled(&self) -> bool {
        self.cancellations.covers(self.capability.request)
    }
}

pub struct Channel {
    incoming: BufReader<File>,
    outgoing: File,
}

impl Channel {
    pub fn standard_streams() -> io::Result<Self> {
        Ok(Self {
            incoming: BufReader::with_capacity(16 * 1024, io::stdin().as_fd().try_clone_to_owned()?.into()),
            outgoing: io::stdout().as_fd().try_clone_to_owned()?.into(),
        })
    }

    pub fn send(&mut self, message: &ChildMessage) -> io::Result<()> {
        protocol::write_child(&mut self.outgoing, message)
    }

    pub fn receive(&mut self) -> io::Result<ParentMessage> {
        protocol::read_parent(&mut self.incoming)
    }

    fn receive_before(&mut self, deadline: Instant) -> io::Result<ParentMessage> {
        while self.incoming.buffer().is_empty() {
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut descriptor =
                libc::pollfd { fd: self.incoming.get_ref().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let milliseconds = wait.as_millis().clamp(1, i32::MAX as u128) as i32;
            match unsafe { libc::poll(&mut descriptor, 1, milliseconds) } {
                0 => {}
                ready if ready > 0 => break,
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
        }
        self.receive()
    }
}

pub struct Bridge {
    pub limits: StoreLimits,
    pub(crate) watchdog_deadline: Instant,
    clock_origin: Instant,
    wall_origin: SystemTime,
    next_pollable: u32,
    pollables: HashMap<u32, Instant>,
    pub request: Option<Request>,
    pub crypto: crate::crypto::Keys,
    channel: Arc<Mutex<Channel>>,
    arrived: Option<protocol::BodyChunk>,
    max_operations: usize,
    operations: u64,
    body_reads: u64,
    resource_sequence: u64,
    response_limit: usize,
    response_bytes: Vec<u8>,
    pub failure: Option<String>,
    pub failure_detail: Option<String>,
}

impl Bridge {
    pub fn new(
        limits: StoreLimits,
        request: Option<Request>,
        channel: Arc<Mutex<Channel>>,
        arrived: Option<protocol::BodyChunk>,
        max_operations: usize,
        response_limit: usize,
    ) -> Self {
        let clock_origin = Instant::now();
        Self {
            limits,
            watchdog_deadline: clock_origin + RUNNER_WATCHDOG,
            clock_origin,
            wall_origin: SystemTime::now(),
            next_pollable: 1,
            pollables: HashMap::new(),
            request,
            crypto: crate::crypto::Keys::default(),
            channel,
            arrived,
            max_operations,
            operations: 0,
            body_reads: 0,
            resource_sequence: 0,
            response_limit,
            response_bytes: Vec::new(),
            failure: None,
            failure_detail: None,
        }
    }

    pub fn check(&self) -> Result<()> {
        if self.request.as_ref().is_some_and(|active| active.cancelled()) {
            return Err(konae_functions_executor::WorkerError::new("cancelled").into());
        }
        if Instant::now() >= self.watchdog_deadline {
            return Err(konae_functions_executor::WorkerError::new("deadline_exceeded").into());
        }
        Ok(())
    }

    pub(crate) fn monotonic_ns(&self) -> u64 {
        self.clock_origin.elapsed().as_nanos().min(u64::MAX as u128) as u64
    }

    pub(crate) fn wall_time(&self) -> Result<SystemTime> {
        self.wall_origin
            .checked_add(self.clock_origin.elapsed())
            .ok_or_else(|| wasmtime::format_err!("wall clock overflow"))
    }

    pub(crate) fn wall_ms(&self) -> Result<f64> {
        Ok(self.wall_time()?.duration_since(UNIX_EPOCH)?.as_millis() as f64)
    }

    pub(crate) fn add_pollable(&mut self, deadline: Instant) -> Result<u32> {
        let id = self.next_pollable;
        self.next_pollable =
            self.next_pollable.checked_add(1).ok_or_else(|| wasmtime::format_err!("pollable id overflow"))?;
        self.pollables.insert(id, deadline);
        Ok(id)
    }

    pub(crate) fn pollable_deadline(&self, id: u32) -> Result<Instant> {
        self.pollables.get(&id).copied().ok_or_else(|| wasmtime::format_err!("expired pollable"))
    }

    pub(crate) fn remove_pollable(&mut self, id: u32) {
        self.pollables.remove(&id);
    }

    pub(crate) fn clear_pollables(&mut self) {
        self.pollables.clear();
    }

    pub(crate) fn failure(&mut self, code: impl Into<String>) {
        self.failure.get_or_insert_with(|| code.into());
    }

    pub(crate) fn failure_with_detail(&mut self, code: impl Into<String>, detail: Option<String>) {
        if self.failure.is_none() {
            self.failure = Some(code.into());
            self.failure_detail = detail;
        }
    }

    fn capability(&self) -> Result<Capability> {
        self.check()?;
        self.request
            .as_ref()
            .map(|request| request.capability.clone())
            .ok_or_else(|| konae_functions_executor::WorkerError::new("capability_expired").into())
    }

    fn exchange(&self, message: ChildMessage, capability: &Capability) -> Result<ParentMessage> {
        let mut channel = self.channel.lock().unwrap();
        channel.send(&message)?;
        loop {
            self.check()?;
            let message = match channel.receive_before(self.watchdog_deadline) {
                Ok(message) => message,
                Err(error) if error.kind() == io::ErrorKind::TimedOut => continue,
                Err(_) => bail!("worker_protocol_error"),
            };
            let (received, interrupted) = match &message {
                ParentMessage::Cancel { capability } => (capability, true),
                ParentMessage::OperationResult { capability, result: Err(code), .. } => {
                    (capability, code == "cancelled" || code == "deadline_exceeded")
                }
                message => match message.reply_capability() {
                    Some(capability) => (capability, false),
                    None => bail!("worker_protocol_error"),
                },
            };
            if received == capability {
                if interrupted && let Some(request) = &self.request {
                    request.cancellations.cancel(capability.request);
                }
                self.check()?;
                return Ok(message);
            }
            if received.generation != capability.generation || received.request >= capability.request {
                bail!("worker_protocol_error");
            }
        }
    }

    pub(crate) fn call(&mut self, operation: &str, args: Value) -> Result<Vec<u8>> {
        let capability = self.capability()?;
        self.operations += 1;
        let sequence = self.operations;
        if sequence > self.max_operations as u64 {
            self.failure("operation_limit");
        }
        if !protocol::operation_fits(operation, &args) {
            self.failure("operation_too_large");
        }
        if let Some(code) = &self.failure {
            return Ok(serde_json::to_vec(&Err::<Value, _>(code))?);
        }
        let message =
            ChildMessage::Operation { capability: capability.clone(), sequence, operation: operation.into(), args };
        let result = self
            .exchange(message, &capability)?
            .operation_result(&capability, sequence)
            .ok_or_else(|| wasmtime::format_err!("worker_protocol_error"))?;
        if let Err(code) = &result {
            self.failure(code.clone());
        }
        Ok(serde_json::to_vec(&result)?)
    }

    pub(crate) fn body(&mut self, maximum: usize) -> Result<protocol::BodyChunk> {
        let capability = self.capability()?;
        if maximum == 0 || maximum > protocol::BODY_CHUNK_BYTES {
            bail!("worker_protocol_error");
        }
        if let Some(chunk) = self.arrived.take() {
            return Ok(chunk);
        }
        self.body_reads += 1;
        let sequence = self.body_reads;
        let message = ChildMessage::BodyRead { capability: capability.clone(), sequence, maximum };
        self.exchange(message, &capability)?
            .body_reply(&capability, sequence, maximum)
            .filter(|(_, chunk)| chunk.done || !chunk.bytes.is_empty())
            .map(|(_, chunk)| chunk)
            .ok_or_else(|| wasmtime::format_err!("worker_protocol_error"))
    }

    pub(crate) fn response_chunk(&mut self, bytes: Vec<u8>) -> Result<bool> {
        self.check()?;
        if bytes.len() > BODY_CHUNK_BYTES || self.response_bytes.len().saturating_add(bytes.len()) > self.response_limit
        {
            self.failure("response_too_large");
            return Ok(false);
        }
        if self.response_bytes.is_empty() {
            self.response_bytes = bytes;
        } else {
            self.response_bytes.extend_from_slice(&bytes);
        }
        Ok(true)
    }

    pub(crate) fn resource(
        &mut self,
        handle: u32,
        request: ResourceRequest,
        bytes: Vec<u8>,
    ) -> Result<protocol::BodyChunk> {
        let capability = self.capability()?;
        if let Some(code) = &self.failure {
            bail!("{code}");
        }
        self.resource_sequence += 1;
        let sequence = self.resource_sequence;
        let message = ChildMessage::Resource { capability: capability.clone(), sequence, handle, request, bytes };
        self.exchange(message, &capability)?
            .resource_reply(&capability, sequence, handle, request)
            .ok_or_else(|| wasmtime::format_err!("worker_protocol_error"))
    }

    pub(crate) fn take_response(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.response_bytes)
    }
}
