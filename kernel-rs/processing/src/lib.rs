use std::{future::Future, pin::Pin};

mod child;
pub mod ocr;
mod scratch;
pub mod sidecar;
pub mod typst;

pub type ProcessingFuture<'a, T, E = ProcessingError> =
    Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

pub trait Operation: Send + Sync + 'static {
    const ID: &'static str;
    type Input: Send + 'static;
    type Output: Send + 'static;
    type Error: Send + 'static;
}

pub trait Adapter<O: Operation>: Send + Sync {
    fn check(&self) -> ProcessingFuture<'_, (), O::Error> {
        Box::pin(async { Ok(()) })
    }

    fn execute(
        &self,
        input: O::Input,
        deadline: tokio::time::Instant,
    ) -> ProcessingFuture<'_, O::Output, O::Error>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessingError {
    Invalid,
    Limit,
    Unavailable,
    Deadline,
}
