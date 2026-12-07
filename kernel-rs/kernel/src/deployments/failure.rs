use crate::refusal::Refusal;

pub(super) enum FailureKind {
    Invalid,
    Conflict,
    Unavailable,
    Internal,
}

pub(super) enum ReleaseFailure {
    Message(FailureKind, String),
    Refused(Refusal),
}

impl ReleaseFailure {
    pub(super) fn invalid_candidate(error: anyhow::Error) -> Self {
        match crate::refusal::of(&error) {
            Some(refusal) => Self::Refused(refusal.clone()),
            None => Self::Message(FailureKind::Invalid, error.to_string()),
        }
    }

    pub(super) fn into_error(self) -> anyhow::Error {
        match self {
            Self::Message(_, message) => anyhow::Error::msg(message),
            Self::Refused(refused) => refused.into(),
        }
    }
}

pub(super) fn failed<T>(kind: FailureKind, message: &str) -> Result<T, ReleaseFailure> {
    Err(ReleaseFailure::Message(kind, message.to_owned()))
}

pub(super) fn refused<T>(refusal: &Refusal) -> Result<T, ReleaseFailure> {
    Err(ReleaseFailure::Refused(refusal.clone()))
}
