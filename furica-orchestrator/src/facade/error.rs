#[derive(Debug, thiserror::Error, serde::Serialize)]
#[error("{message}")]
pub struct Error {
    pub code: &'static str,
    pub message: &'static str,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

impl Error {
    pub const fn new(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            message,
            retryable: false,
            field: None,
        }
    }
    pub(crate) const fn retryable(code: &'static str, message: &'static str) -> Self {
        let mut error = Self::new(code, message);
        error.retryable = true;
        error
    }
    pub fn configuration(field: impl Into<String>, message: &'static str) -> Self {
        Self {
            field: Some(field.into()),
            ..Self::new("invalid_configuration", message)
        }
    }
    pub fn with_field(mut self, field: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self
    }
    pub const fn storage() -> Self {
        Self::retryable("storage_failed", "persistent storage is unavailable")
    }
    pub const fn config() -> Self {
        Self::new(
            "invalid_configuration",
            "configuration is invalid or incomplete",
        )
    }
    pub const fn conflict() -> Self {
        Self::new(
            "interaction_conflict",
            "interaction is occupied or task state has changed",
        )
    }
}

impl From<furica_executor::Error> for Error {
    fn from(error: furica_executor::Error) -> Self {
        use furica_executor::Error::*;
        match error {
            NotFound(_) => Self::new("not_found", "resource does not exist"),
            Busy(_) => Self::retryable("backpressure", "bounded input queue or resource is full"),
            Timeout(_) => Self::new("runtime_timeout", "runtime operation timed out"),
            Config(_) | Audio(_) | Json(_) => {
                Self::new("invalid_input", "input violates the capability contract")
            }
            State(_) => Self::conflict(),
            _ => Self::retryable("runtime_failed", "capability operation failed"),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
