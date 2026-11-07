#[derive(Debug, thiserror::Error, serde::Serialize)]
#[error("{message}")]
pub struct Error {
    #[serde(skip)]
    pub status: u16,
    pub code: &'static str,
    pub message: &'static str,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

impl Error {
    pub const fn new(status: u16, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
            retryable: status == 429 || status == 503,
            field: None,
        }
    }
    pub fn configuration(field: impl Into<String>, message: &'static str) -> Self {
        Self {
            field: Some(field.into()),
            ..Self::new(400, "invalid_configuration", message)
        }
    }
    pub fn with_field(mut self, field: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self
    }
    pub const fn storage() -> Self {
        Self::new(503, "storage_failed", "persistent storage is unavailable")
    }
    pub const fn config() -> Self {
        Self::new(
            400,
            "invalid_configuration",
            "configuration is invalid or incomplete",
        )
    }
    pub const fn conflict() -> Self {
        Self::new(
            409,
            "interaction_conflict",
            "interaction is occupied or task state has changed",
        )
    }
}

impl From<furica_executor::Error> for Error {
    fn from(error: furica_executor::Error) -> Self {
        use furica_executor::Error::*;
        match error {
            NotFound(_) => Self::new(404, "not_found", "resource does not exist"),
            Busy(_) => Self::new(
                429,
                "backpressure",
                "bounded input queue or resource is full",
            ),
            Timeout(_) => Self::new(504, "runtime_timeout", "runtime operation timed out"),
            Config(_) | Audio(_) | Json(_) => Self::new(
                400,
                "invalid_input",
                "input violates the capability contract",
            ),
            State(_) => Self::conflict(),
            _ => Self::new(503, "runtime_failed", "capability operation failed"),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
