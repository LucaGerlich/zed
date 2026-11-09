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

    /// The user connection was lost mid-operation (a task panic or a dropped server connection).
    /// The next user operation reconnects.
    #[error("{}", reset_message(*transaction_rolled_back))]
    ConnectionReset { transaction_rolled_back: bool },

    #[error("{message}")]
    Other { message: String },
}

fn reset_message(transaction_rolled_back: bool) -> &'static str {
    if transaction_rolled_back {
        "Connection was reset \u{2014} the open transaction was rolled back"
    } else {
        "Connection was reset"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_message_names_the_rolled_back_transaction_only_when_one_was_open() {
        let with_transaction = QueryError::ConnectionReset {
            transaction_rolled_back: true,
        };
        let without_transaction = QueryError::ConnectionReset {
            transaction_rolled_back: false,
        };
        assert_eq!(
            with_transaction.to_string(),
            "Connection was reset \u{2014} the open transaction was rolled back"
        );
        assert_eq!(without_transaction.to_string(), "Connection was reset");
    }
}
