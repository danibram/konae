pub mod budget;
pub mod protocol;
mod resources;
#[cfg(target_os = "linux")]
mod sandbox;
mod supervisor;
#[cfg(feature = "webcrypto")]
pub mod webcrypto;

pub use budget::{Budget, BudgetError, MutationOutcomeState};
pub use protocol::{Input, Output, WorkerLimits};
#[cfg(target_os = "linux")]
pub use sandbox::drop_privileges;
use std::{sync::Arc, time::Instant};
pub use supervisor::{Worker, WorkerError, WorkerPolicy, error_code, error_detail, validate_linux_worker_identity};

pub struct RequestBodyChunk {
    pub bytes: Vec<u8>,
    pub done: bool,
    pub(crate) retained: Option<Box<dyn Send>>,
}
impl RequestBodyChunk {
    pub fn new(bytes: Vec<u8>, done: bool) -> Self {
        Self { bytes, done, retained: None }
    }
    pub fn retaining(bytes: Vec<u8>, done: bool, retained: Box<dyn Send>) -> Self {
        Self { bytes, done, retained: Some(retained) }
    }
}

pub trait RequestBody: Send + Sync {
    fn read_chunk(&self, maximum: usize) -> Result<RequestBodyChunk, String>;
    fn arrived_chunk(&self, _maximum: usize) -> Result<Option<RequestBodyChunk>, String> {
        Ok(None)
    }
    fn complete(&self) -> bool;
}

pub trait InvocationResources {
    fn read(&self, handle: u32, maximum: usize) -> Result<RequestBodyChunk, String>;
    fn write(&self, _handle: u32, _bytes: &[u8]) -> Result<(), String> {
        Err("function.operation-forbidden".into())
    }
    fn close(&self, handle: u32);
}

pub trait ExecutionBudget {
    fn deadline(&self) -> Instant;
    fn is_cancelled(&self) -> bool;
    fn register_abort_handler(&self, _handler: Arc<dyn Fn() + Send + Sync>) {}
    fn clear_abort_handler(&self) {}
}
