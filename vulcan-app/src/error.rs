use std::fmt::{Display, Formatter};
use std::io;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppError {
    message: String,
    code: Option<String>,
    sync_error: Option<vulcan_sync::SyncError>,
}

impl AppError {
    #[must_use]
    pub fn operation(error: impl Display) -> Self {
        Self {
            message: error.to_string(),
            code: None,
            sync_error: None,
        }
    }

    #[must_use]
    pub fn operation_with_code(code: impl Into<String>, error: impl Display) -> Self {
        Self {
            message: error.to_string(),
            code: Some(code.into()),
            sync_error: None,
        }
    }

    #[must_use]
    pub fn sync(error: vulcan_sync::SyncError) -> Self {
        Self {
            message: error.message.clone(),
            code: None,
            sync_error: Some(error),
        }
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    #[must_use]
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    #[must_use]
    pub fn sync_error(&self) -> Option<&vulcan_sync::SyncError> {
        self.sync_error.as_ref()
    }
}

impl Display for AppError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AppError {}

impl From<io::Error> for AppError {
    fn from(error: io::Error) -> Self {
        Self::operation(error)
    }
}

/// Keep the first canonical diagnostic code (`invalid_query`,
/// `context_not_found`, `view_not_found`, ...) machine-readable for callers.
impl From<vulcan_core::mdbase::MdbaseQueryError> for AppError {
    fn from(error: vulcan_core::mdbase::MdbaseQueryError) -> Self {
        match error.diagnostics.first() {
            Some(diagnostic) => Self::operation_with_code(diagnostic.code.clone(), error),
            None => Self::operation(error),
        }
    }
}

impl From<vulcan_sync::RepositoryLockError> for AppError {
    fn from(error: vulcan_sync::RepositoryLockError) -> Self {
        match error {
            vulcan_sync::RepositoryLockError::Locked => {
                Self::operation("another synchronization operation holds the repository lock")
            }
            vulcan_sync::RepositoryLockError::Io(error) => Self::operation(error),
        }
    }
}

impl From<vulcan_core::pim::replica::ReplicaError> for AppError {
    fn from(error: vulcan_core::pim::replica::ReplicaError) -> Self {
        Self::operation(error)
    }
}
