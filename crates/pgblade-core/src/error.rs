#[derive(Debug, Clone, thiserror::Error)]
pub enum ConnectionError {
    #[error("host resolution failed: {host}")]
    HostResolution { host: String },

    #[error("authentication failed for user '{user}'")]
    Authentication { user: String },

    #[error("SSL negotiation failed: {reason}")]
    Ssl { reason: String },

    #[error("database '{database}' does not exist")]
    DatabaseNotFound { database: String },

    #[error("connection refused: {reason}")]
    Refused { reason: String },

    #[error("connection timed out after {timeout_secs}s")]
    Timeout { timeout_secs: u64 },

    #[error("{message}")]
    Other { message: String },
}

/// Boxed inside `QueryError::Postgres` so the error stays small in every `Result`.
#[derive(Debug, Clone)]
pub struct PostgresErrorDetails {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
    pub position: Option<u32>,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum QueryError {
    #[error("{}: {} ({})", .0.severity, .0.message, .0.code)]
    Postgres(Box<PostgresErrorDetails>),

    #[error("query cancelled")]
    Cancelled,

    #[error("not connected to a database")]
    NotConnected,

    #[error("write blocked: connection is in read-only mode")]
    ReadOnlyViolation,

    #[error("{message}")]
    Other { message: String },
}
