use pgblade_core::error::{ConnectionError, PostgresErrorDetails, QueryError};

/// Map a tokio-postgres error that occurred during query execution
/// into our domain QueryError type.
pub fn map_query_error(e: tokio_postgres::Error) -> QueryError {
    if let Some(db_err) = e.as_db_error() {
        if db_err.code() == &tokio_postgres::error::SqlState::QUERY_CANCELED {
            return QueryError::Cancelled;
        }
        QueryError::Postgres(Box::new(PostgresErrorDetails {
            code: db_err.code().code().to_string(),
            severity: db_err.severity().to_string(),
            message: db_err.message().to_string(),
            detail: db_err.detail().map(|s| s.to_string()),
            hint: db_err.hint().map(|s| s.to_string()),
            position: db_err.position().and_then(|p| match p {
                tokio_postgres::error::ErrorPosition::Original(pos) => Some(*pos),
                tokio_postgres::error::ErrorPosition::Internal { .. } => None,
            }),
        }))
    } else if e.is_closed() {
        QueryError::NotConnected
    } else {
        QueryError::Other {
            message: e.to_string(),
        }
    }
}

/// Map a tokio-postgres error that occurred during connection
/// into our domain ConnectionError type.
///
/// Uses heuristics on the error message to classify into specific
/// error variants that drive different UI guidance.
pub fn map_connection_error(
    e: tokio_postgres::Error,
    profile: &pgblade_core::connection::ConnectionProfile,
) -> ConnectionError {
    // If Postgres sent a structured DB error during connection (e.g., "database does not exist"),
    // extract it directly from the SQLSTATE code.
    if let Some(db_err) = e.as_db_error() {
        let code = db_err.code().code();
        return match code {
            // 28P01 = invalid_password, 28000 = invalid_authorization_specification
            "28P01" | "28000" => ConnectionError::Authentication {
                user: profile.username.clone(),
            },
            // 3D000 = invalid_catalog_name (database does not exist)
            "3D000" => ConnectionError::DatabaseNotFound {
                database: profile.database.clone(),
            },
            _ => ConnectionError::Other {
                message: db_err.message().to_string(),
            },
        };
    }

    // Fall back to string-matching on the raw error message. TLS failures only name
    // the cause in the source chain ("error performing TLS handshake" wraps the reason).
    let msg = error_chain_message(&e);
    let lower = msg.to_lowercase();

    if lower.contains("could not translate host name")
        || lower.contains("name or service not known")
        || lower.contains("nodename nor servname provided")
        || lower.contains("no address associated")
    {
        ConnectionError::HostResolution {
            host: profile.host.clone(),
        }
    } else if lower.contains("password authentication failed")
        || lower.contains("no pg_hba.conf entry")
        || lower.contains("authentication failed")
    {
        ConnectionError::Authentication {
            user: profile.username.clone(),
        }
    } else if lower.contains("ssl") || lower.contains("tls") {
        ConnectionError::Ssl {
            reason: msg.clone(),
        }
    } else if lower.contains("connection refused")
        || lower.contains("could not connect to server")
        || lower.contains("no route to host")
    {
        ConnectionError::Refused { reason: msg }
    } else if lower.contains("timeout") || lower.contains("timed out") {
        ConnectionError::Timeout {
            timeout_secs: crate::driver::CONNECT_TIMEOUT.as_secs(),
        }
    } else {
        ConnectionError::Other { message: msg }
    }
}

fn error_chain_message(error: &tokio_postgres::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// Rebases a server position from wrapped SQL onto the caller's text. A position that falls
/// inside the wrapper is dropped, since it points at text the user did not write.
pub fn position_within_user_text(error: QueryError, wrapper_chars: u32) -> QueryError {
    match error {
        QueryError::Postgres(mut details) => {
            details.position = details
                .position
                .and_then(|position| position.checked_sub(wrapper_chars))
                .filter(|position| *position >= 1);
            QueryError::Postgres(details)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::CURSOR_DECLARE_PREFIX;

    fn wrapper_chars() -> u32 {
        u32::try_from(CURSOR_DECLARE_PREFIX.chars().count()).expect("prefix fits in u32")
    }

    fn postgres_error(position: Option<u32>) -> QueryError {
        QueryError::Postgres(Box::new(PostgresErrorDetails {
            code: "42703".to_string(),
            severity: "ERROR".to_string(),
            message: "column does not exist".to_string(),
            detail: None,
            hint: None,
            position,
        }))
    }

    fn position_of(error: &QueryError) -> Option<u32> {
        match error {
            QueryError::Postgres(details) => details.position,
            _ => None,
        }
    }

    #[test]
    fn rebases_position_past_the_wrapper() {
        let rebased =
            position_within_user_text(postgres_error(Some(wrapper_chars() + 8)), wrapper_chars());
        assert_eq!(position_of(&rebased), Some(8));
    }

    #[test]
    fn drops_position_that_falls_inside_the_wrapper() {
        let inside = position_within_user_text(postgres_error(Some(10)), wrapper_chars());
        assert_eq!(position_of(&inside), None);
        let at_wrapper_end =
            position_within_user_text(postgres_error(Some(wrapper_chars())), wrapper_chars());
        assert_eq!(position_of(&at_wrapper_end), None);
    }

    #[test]
    fn keeps_errors_without_position() {
        let rebased = position_within_user_text(postgres_error(None), wrapper_chars());
        assert_eq!(position_of(&rebased), None);
        let other = position_within_user_text(QueryError::NotConnected, wrapper_chars());
        assert!(matches!(other, QueryError::NotConnected));
    }
}
