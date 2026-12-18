use crate::replies::Replies;
use konae_functions_executor::protocol::ResourceRequest;
use konae_functions_executor::protocol::{
    self, BODY_CHUNK_BYTES, Capability, ChildMessage, ParentMessage,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use wasmtime::{Result, StoreLimits, bail};

pub(crate) const RUNNER_WATCHDOG: Duration = Duration::from_secs(300);

pub struct Request {
    pub capability: Capability,
    cancelled: AtomicBool,
}

impl Request {
    pub fn new(capability: Capability) -> Self {
        Self {
            capability,
            cancelled: AtomicBool::new(false),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub struct Bridge {
    pub limits: StoreLimits,
    pub(crate) watchdog_deadline: Instant,
    clock_origin: Instant,
    wall_origin: SystemTime,
    next_pollable: u32,
    pollables: HashMap<u32, Instant>,
    pub request: Option<Arc<Request>>,
    pub crypto: crate::crypto::Keys,
    replies: Arc<Replies>,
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
        request: Option<Arc<Request>>,
        replies: Arc<Replies>,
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
            replies,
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
        if self
            .request
            .as_ref()
            .is_some_and(|active| active.is_cancelled())
        {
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
        self.next_pollable = self
            .next_pollable
            .checked_add(1)
            .ok_or_else(|| wasmtime::format_err!("pollable id overflow"))?;
        self.pollables.insert(id, deadline);
        Ok(id)
    }

    pub(crate) fn pollable_deadline(&self, id: u32) -> Result<Instant> {
        self.pollables
            .get(&id)
            .copied()
            .ok_or_else(|| wasmtime::format_err!("expired pollable"))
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

    fn exchange(&mut self, message: ChildMessage, capability: &Capability) -> Result<ParentMessage> {
        protocol::write_child(&mut io::stdout(), &message)?;
        loop {
            self.check()?;
            let reply = match self.replies.receive() {
                Ok(Some(reply)) => reply,
                Ok(None) => continue,
                Err(_) => {
                    self.failure("worker_protocol_error");
                    bail!("worker_protocol_error");
                }
            };
            let Some(received) = reply.reply_capability() else {
                self.failure("worker_protocol_error");
                bail!("worker_protocol_error");
            };
            if received == capability {
                if matches!(&reply, ParentMessage::OperationResult { result: Err(code), .. }
                    if code == "cancelled" || code == "deadline_exceeded")
                {
                    if let Some(request) = &self.request {
                        request.cancel();
                    }
                }
                self.check()?;
                return Ok(reply);
            }
            if received.generation != capability.generation || received.request >= capability.request {
                self.failure("worker_protocol_error");
                bail!("worker_protocol_error");
            }
        }
    }

    pub(crate) fn call(&mut self, operation: &str, args: Value) -> Result<String> {
        let capability = self.capability()?;
        self.operations += 1;
        let sequence = self.operations;
        if sequence > self.max_operations as u64 {
            self.failure("operation_limit");
        }
        if !protocol::operation_fits(operation, &args) {
            self.failure("operation_too_large");
        }
        if let Some(code) = &self.failure { return Ok(serde_json::to_string(&Err::<Value, _>(code))?); }
        let message = ChildMessage::Operation {
            capability: capability.clone(),
            sequence,
            operation: operation.into(),
            args,
        };
        let reply = self.exchange(message, &capability)?;
        if let ParentMessage::OperationJson { capability: received, sequence: seq, json } = reply {
            if received != capability || seq != sequence {
                bail!("worker_protocol_error");
            }
            return Ok(json);
        }
        let result = reply.operation_result(&capability, sequence)
            .ok_or_else(|| wasmtime::format_err!("worker_protocol_error"))?;
        if let Err(code) = &result {
            self.failure(code.clone());
        }
        Ok(serde_json::to_string(&result)?)
    }

    pub(crate) fn body(&mut self, maximum: usize) -> Result<protocol::BodyChunk> {
        let capability = self.capability()?;
        if maximum == 0 || maximum > protocol::BODY_CHUNK_BYTES {
            bail!("worker_protocol_error");
        }
        self.body_reads += 1;
        let sequence = self.body_reads;
        let message = ChildMessage::BodyRead {
            capability: capability.clone(),
            sequence,
            maximum,
        };
        self.exchange(message, &capability)?.body_reply(&capability, sequence, maximum)
            .filter(|(_, chunk)| chunk.done || !chunk.bytes.is_empty())
            .map(|(_, chunk)| chunk)
            .ok_or_else(|| wasmtime::format_err!("worker_protocol_error"))
    }

    pub(crate) fn response_chunk(&mut self, bytes: Vec<u8>) -> Result<bool> {
        self.check()?;
        if bytes.len() > BODY_CHUNK_BYTES
            || self.response_bytes.len().saturating_add(bytes.len()) > self.response_limit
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
        let message = ChildMessage::Resource {
            capability: capability.clone(),
            sequence,
            handle,
            request,
            bytes,
        };
        self.exchange(message, &capability)?.resource_reply(&capability, sequence, handle, request)
            .ok_or_else(|| wasmtime::format_err!("worker_protocol_error"))
    }

    pub(crate) fn take_response(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.response_bytes)
    }
}


