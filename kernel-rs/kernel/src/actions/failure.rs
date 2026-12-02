use std::time::Duration;

use crate::refusal::Refusal;

#[derive(Debug)]
pub(crate) enum ActionFailure {
    Missing(String),
    Invalid(String),
    Forbidden(String),
    Unauthorized(String),
    Conflict(String),
    Unavailable(String),
    Internal(String),
    Refused(Refusal),
    Busy(Duration),
    CallQueueFull(&'static str),
}

impl ActionFailure {
    pub(crate) fn into_tool_error(self) -> anyhow::Error {
        match self {
            Self::Missing(message)
            | Self::Invalid(message)
            | Self::Forbidden(message)
            | Self::Unauthorized(message)
            | Self::Conflict(message)
            | Self::Unavailable(message)
            | Self::Internal(message) => anyhow::Error::msg(message),
            Self::Refused(refused) => refused.into(),
            Self::Busy(wait) => {
                crate::limits::Busy(Duration::from_secs(wait.as_secs().max(1))).into()
            }
            Self::CallQueueFull(_) => crate::limits::Busy(Duration::from_secs(1)).into(),
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        matches!(self, Self::Busy(_) | Self::CallQueueFull(_))
    }
}
