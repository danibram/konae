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

pub(crate) fn database_unavailable(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode;

    error.downcast_ref::<rusqlite::Error>().and_then(rusqlite::Error::sqlite_error_code).is_some_and(|code| {
        matches!(
            code,
            ErrorCode::DiskFull
                | ErrorCode::SystemIoFailure
                | ErrorCode::DatabaseCorrupt
                | ErrorCode::NotADatabase
                | ErrorCode::CannotOpen
                | ErrorCode::OutOfMemory
                | ErrorCode::DatabaseBusy
        )
    })
}

impl ActionFailure {
    pub(crate) fn from_execution(error: anyhow::Error) -> Self {
        if error.is::<tokio::task::JoinError>() || database_unavailable(&error) {
            eprintln!("An action could not use its database: {error:#}");
            return Self::Unavailable("The app's data is unavailable. Try again.".into());
        }
        Self::Invalid(error.to_string())
    }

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
            Self::Busy(wait) => crate::limits::Busy(Duration::from_secs(wait.as_secs().max(1))).into(),
            Self::CallQueueFull(_) => crate::limits::Busy(Duration::from_secs(1)).into(),
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        matches!(self, Self::Busy(_) | Self::CallQueueFull(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_database_is_not_reported_as_invalid_input() {
        let path = std::env::temp_dir().join(format!("konae-damaged-{}.sqlite", uuid::Uuid::new_v4()));
        std::fs::write(&path, [b'x'; 8192]).unwrap();
        let read = |sql: &str| -> anyhow::Error {
            let database = rusqlite::Connection::open(&path).unwrap();
            database.query_row(sql, [], |_| Ok(())).unwrap_err().into()
        };
        assert!(matches!(ActionFailure::from_execution(read("SELECT * FROM notes")), ActionFailure::Unavailable(_)));
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(ActionFailure::from_execution(read("SELECT * FROM notes")), ActionFailure::Invalid(_)));
        std::fs::remove_file(&path).unwrap();
    }
}
