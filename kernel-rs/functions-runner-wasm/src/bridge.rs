use anyhow::{Result, bail};
#[cfg(feature = "starling-runner")]
use konae_functions_executor::protocol::ResourceRequest;
use konae_functions_executor::protocol::{
    self, BODY_CHUNK_BYTES, Capability, ChildMessage, ParentMessage,
};
use serde_json::Value;
#[cfg(feature = "quickjs-runner")]
use std::sync::OnceLock;
use std::{
    collections::HashMap,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use wasmtime::StoreLimits;
#[cfg(feature = "quickjs-runner")]
use wasmtime::{Caller, Linker, Memory};

const RUNNER_WATCHDOG: Duration = Duration::from_secs(300);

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

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub struct Bridge {
    pub limits: StoreLimits,
    watchdog_deadline: Instant,
    clock_origin: Instant,
    wall_origin: SystemTime,
    next_pollable: u32,
    pollables: HashMap<u32, Instant>,
    pub request: Option<Arc<Request>>,
    #[cfg(feature = "starling-runner")]
    pub crypto: crate::crypto::Keys,
    replies: Arc<Receiver<ParentMessage>>,
    max_operations: usize,
    operations: u64,
    body_reads: u64,
    #[cfg(feature = "starling-runner")]
    resource_sequence: u64,
    response_limit: usize,
    response_bytes: Vec<u8>,
    #[cfg(feature = "quickjs-runner")]
    action_result: Option<Vec<u8>>,
    pub failure: Option<String>,
    pub failure_detail: Option<String>,
}

impl Bridge {
    pub fn new(
        limits: StoreLimits,
        request: Option<Arc<Request>>,
        replies: Arc<Receiver<ParentMessage>>,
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
            #[cfg(feature = "starling-runner")]
            crypto: crate::crypto::Keys::default(),
            replies,
            max_operations,
            operations: 0,
            body_reads: 0,
            #[cfg(feature = "starling-runner")]
            resource_sequence: 0,
            response_limit,
            response_bytes: Vec::new(),
            #[cfg(feature = "quickjs-runner")]
            action_result: None,
            failure: None,
            failure_detail: None,
        }
    }

    pub fn check(&self) -> Result<()> {
        if self
            .request
            .as_ref()
            .is_some_and(|active| active.cancelled.load(Ordering::Acquire))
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
            .ok_or_else(|| anyhow::anyhow!("wall clock overflow"))
    }

    pub(crate) fn wall_ms(&self) -> Result<f64> {
        Ok(self.wall_time()?.duration_since(UNIX_EPOCH)?.as_millis() as f64)
    }

    pub(crate) fn add_pollable(&mut self, deadline: Instant) -> Result<u32> {
        let id = self.next_pollable;
        self.next_pollable = self
            .next_pollable
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("pollable id overflow"))?;
        self.pollables.insert(id, deadline);
        Ok(id)
    }

    pub(crate) fn pollable_deadline(&self, id: u32) -> Result<Instant> {
        self.pollables
            .get(&id)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("expired pollable"))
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
        protocol::write_child(&mut io::stdout(), &message)?;
        loop {
            self.check()?;
            match self.replies.recv_timeout(Duration::from_millis(1)) {
                Ok(message @ ParentMessage::OperationResult { .. })
                | Ok(message @ ParentMessage::BodyChunk { .. })
                | Ok(message @ ParentMessage::ResourceChunk { .. }) => {
                    let received = match &message {
                        ParentMessage::OperationResult { capability, .. }
                        | ParentMessage::BodyChunk { capability, .. }
                        | ParentMessage::ResourceChunk { capability, .. } => capability,
                        _ => unreachable!(),
                    };
                    if received == capability {
                        self.check()?;
                        return Ok(message);
                    }
                    if received.generation != capability.generation
                        || received.request >= capability.request
                    {
                        bail!("worker_protocol_error");
                    }
                }
                Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("worker_protocol_error")
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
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
        let message = ChildMessage::Operation {
            capability: capability.clone(),
            sequence,
            operation: operation.into(),
            args,
        };
        match self.exchange(message, &capability)? {
            ParentMessage::OperationResult {
                sequence: received,
                result,
                ..
            } if received == sequence => {
                if let Err(code) = &result {
                    self.failure(code.clone());
                }
                Ok(serde_json::to_vec(&result)?)
            }
            _ => bail!("worker_protocol_error"),
        }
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
        match self.exchange(message, &capability)? {
            ParentMessage::BodyChunk {
                sequence: received,
                bytes,
                done,
                ..
            } if received == sequence && bytes.len() <= maximum && (done || !bytes.is_empty()) => {
                Ok(protocol::BodyChunk { bytes, done })
            }
            _ => bail!("worker_protocol_error"),
        }
    }

    pub(crate) fn response_chunk(&mut self, bytes: Vec<u8>) -> Result<bool> {
        self.check()?;
        if bytes.len() > BODY_CHUNK_BYTES
            || self.response_bytes.len().saturating_add(bytes.len()) > self.response_limit
        {
            self.failure("response_too_large");
            return Ok(false);
        }
        self.response_bytes.extend_from_slice(&bytes);
        Ok(true)
    }

    #[cfg(feature = "starling-runner")]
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
        match self.exchange(message, &capability)? {
            ParentMessage::ResourceChunk {
                sequence: received,
                handle: received_handle,
                bytes,
                done,
                ..
            } if received == sequence
                && received_handle == handle
                && request.validates_reply(&bytes, done) =>
            {
                Ok(protocol::BodyChunk { bytes, done })
            }
            _ => bail!("worker_protocol_error"),
        }
    }

    pub(crate) fn take_response(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.response_bytes)
    }
}

#[cfg(feature = "quickjs-runner")]
fn memory(caller: &mut Caller<'_, Bridge>) -> Result<Memory> {
    caller
        .get_export("memory")
        .and_then(wasmtime::Extern::into_memory)
        .ok_or_else(|| anyhow::anyhow!("guest memory missing"))
}

#[cfg(feature = "quickjs-runner")]
fn input<'a>(
    memory: Memory,
    caller: &'a Caller<'_, Bridge>,
    offset: u32,
    length: u32,
) -> Result<&'a [u8]> {
    let end = offset as usize + length as usize;
    memory
        .data(caller)
        .get(offset as usize..end)
        .ok_or_else(|| anyhow::anyhow!("guest buffer out of bounds"))
}

#[cfg(feature = "quickjs-runner")]
pub fn link(linker: &mut Linker<Bridge>) -> Result<()> {
    linker.func_wrap(
        "konae",
        "op_worker_call",
        |mut caller: Caller<'_, Bridge>,
         offset: u32,
         length: u32,
         out: u32,
         capacity: u32|
         -> Result<i32> {
            let memory = memory(&mut caller)?;
            if length == 0 {
                let Some(bytes) = caller.data_mut().action_result.take() else {
                    bail!("missing action result");
                };
                if bytes.len() != capacity as usize {
                    bail!("invalid action result length");
                }
                memory.write(&mut caller, out as usize, &bytes)?;
                return Ok(capacity as i32);
            }
            let bytes = if length as usize > protocol::MAX_OPERATION_BYTES {
                caller.data_mut().failure("operation_too_large");
                serde_json::to_vec(&Err::<Value, _>("operation_too_large"))?
            } else {
                let args = serde_json::from_slice(input(memory, &caller, offset, length)?)?;
                caller.data_mut().call("action", args)?
            };
            let count = i32::try_from(bytes.len())?;
            caller.data_mut().action_result = Some(bytes);
            Ok(count)
        },
    )?;
    linker.func_wrap(
        "konae",
        "op_worker_body_read",
        |mut caller: Caller<'_, Bridge>, offset: u32, capacity: u32| -> Result<i32> {
            let memory = memory(&mut caller)?;
            let chunk = caller.data_mut().body(capacity as usize)?;
            memory.write(&mut caller, offset as usize, &chunk.bytes)?;
            Ok(chunk.bytes.len() as i32)
        },
    )?;
    linker.func_wrap(
        "konae",
        "op_worker_failure",
        |mut caller: Caller<'_, Bridge>, offset: u32, length: u32| -> Result<()> {
            let memory = memory(&mut caller)?;
            if length > 64 {
                bail!("invalid failure code");
            }
            let code = std::str::from_utf8(input(memory, &caller, offset, length)?)?;
            let code = match code {
                "unsupported_runtime_api" => "unsupported_runtime_api",
                "response_too_large" => "response_too_large",
                _ => "invalid_response",
            };
            caller.data_mut().failure(code);
            Ok(())
        },
    )?;
    link_clock_and_refuse_file_descriptors(linker)
}

#[cfg(feature = "quickjs-runner")]
fn link_clock_and_refuse_file_descriptors(linker: &mut Linker<Bridge>) -> Result<()> {
    const WASI_BADF: i32 = 8;
    let wasi = "wasi_snapshot_preview1";
    linker.func_wrap(
        wasi,
        "clock_time_get",
        |mut caller: Caller<'_, Bridge>, clock: i32, _precision: i64, out: u32| -> Result<i32> {
            static STARTED: OnceLock<Instant> = OnceLock::new();
            let duration = match clock {
                0 => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?,
                1 => STARTED.get_or_init(Instant::now).elapsed(),
                _ => return Ok(28),
            };
            let nanos = duration.as_nanos() as u64;
            memory(&mut caller)?.write(&mut caller, out as usize, &nanos.to_le_bytes())?;
            Ok(0)
        },
    )?;
    linker.func_wrap(wasi, "fd_close", |_fd: u32| -> i32 { WASI_BADF })?;
    linker.func_wrap(wasi, "fd_fdstat_get", |_fd: u32, _out: u32| -> i32 {
        WASI_BADF
    })?;
    linker.func_wrap(
        wasi,
        "fd_seek",
        |_fd: u32, _offset: i64, _whence: i32, _out: u32| -> i32 { WASI_BADF },
    )?;
    linker.func_wrap(
        wasi,
        "fd_write",
        |_fd: u32, _iov: u32, _len: u32, _out: u32| -> i32 { WASI_BADF },
    )?;
    Ok(())
}
