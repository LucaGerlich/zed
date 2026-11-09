use async_trait::async_trait;

use crate::connection::ConnectionProfile;
use crate::data_edit::PlannedStatement;
use crate::error::{ConnectionError, QueryError};
use crate::result::{CursorToken, ExecutionOutcome, ResultSet};
use crate::schema::{DatabaseInfo, SchemaTree};

/// Trait boundary for database drivers.
///
/// PgBlade ships only a Postgres driver in v1, but this boundary keeps
/// future drivers (SQLite, MySQL) possible without an external plugin system.
///
/// The application controller depends on this trait, not concrete Postgres types.
#[async_trait]
pub trait DatabaseDriver: Send + Sync + 'static {
    /// Establish a connection to the database.
    async fn connect(
        &self,
        profile: &ConnectionProfile,
        password: &str,
    ) -> Result<Box<dyn DatabaseSession>, ConnectionError>;
}

/// A failed `apply_changes` batch. `statement_index` points at the failing edit statement.
/// `None` means a transaction control statement (BEGIN, SAVEPOINT, COMMIT, RELEASE or the
/// rollback paths) failed, and `statement` holds that control SQL.
#[derive(Debug, Clone)]
pub struct ApplyError {
    pub statement_index: Option<usize>,
    pub statement: String,
    pub kind: ApplyErrorKind,
}

impl ApplyError {
    /// Keeps the original failure and records that rolling it back also failed, so the
    /// caller knows the transaction state is uncertain.
    pub fn with_rollback_failure(self, rollback: QueryError) -> Self {
        Self {
            statement_index: self.statement_index,
            statement: self.statement,
            kind: ApplyErrorKind::RollbackFailed {
                cause: Box::new(self.kind),
                rollback,
            },
        }
    }
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.statement_index {
            Some(index) => write!(formatter, "statement {} failed: {}", index + 1, self.kind),
            None => write!(
                formatter,
                "starting or finishing the transaction failed ({}): {}",
                self.statement, self.kind
            ),
        }
    }
}

impl std::error::Error for ApplyError {}

#[derive(Debug, Clone, thiserror::Error)]
pub enum ApplyErrorKind {
    #[error("{0}")]
    Query(QueryError),

    #[error("expected {expected} affected row(s) but {actual} were affected")]
    RowCountMismatch { expected: u64, actual: u64 },

    #[error("only INSERT, UPDATE and DELETE can be applied")]
    UnsupportedStatement,

    #[error(
        "changes were not applied, and rolling back also failed ({rollback}); \
         the transaction state is uncertain. Original error: {cause}"
    )]
    RollbackFailed {
        cause: Box<ApplyErrorKind>,
        rollback: QueryError,
    },
}

/// A live session with a database.
///
/// Owns the connection resources and provides query execution.
/// Dropping the session closes the underlying connection.
#[async_trait]
pub trait DatabaseSession: Send + Sync {
    /// Execute a SQL statement on the metadata connection and return the
    /// result set (capped at 5,000 rows).
    async fn execute(&self, sql: &str) -> Result<ResultSet, QueryError>;

    /// Execute a user statement on the user connection. Plain queries are
    /// paged through a server-side cursor; use `fetch_more` for further pages.
    async fn execute_user(
        &self,
        sql: &str,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError>;

    /// Apply planned edit statements on the user connection, in one transaction.
    ///
    /// Outside an explicit user transaction the statements run inside their own
    /// `BEGIN`/`COMMIT`. Inside one, they run inside a savepoint so the user's
    /// transaction stays open. In manual commit mode the user's transaction is opened first
    /// when none is open, and stays open afterwards. Any failure, including an UPDATE or DELETE that does
    /// not affect exactly `expected_rows`, undoes every statement of the batch.
    /// Returns the affected row count of each statement.
    async fn apply_changes(
        &self,
        statements: Vec<PlannedStatement>,
    ) -> Result<Vec<u64>, ApplyError>;

    /// Fetch the next page of the result cursor named by `cursor`. Fails when another
    /// query has replaced that cursor, so a stale holder never reads another query's rows.
    async fn fetch_more(
        &self,
        cursor: CursorToken,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError>;

    /// Close the result cursor named by `cursor`. A no-op when it was already replaced or closed.
    async fn close_cursor(&self, cursor: CursorToken) -> Result<(), QueryError>;

    /// Whether the user connection is inside an explicit transaction.
    fn in_transaction(&self) -> bool;

    /// Whether a statement failed inside the open user transaction. Every statement is refused
    /// until the transaction ends, and COMMIT ends it as a rollback. Sessions that do not track
    /// this report false.
    fn transaction_aborted(&self) -> bool {
        false
    }

    /// Switches the user connection between auto-commit (each statement is its own
    /// transaction, the initial mode) and manual commit (statements accumulate in one
    /// open transaction until `commit` or `rollback`). Switching does not end an open
    /// transaction.
    fn set_auto_commit(&self, enabled: bool);

    /// Commits the open user transaction. Closes an open result cursor first. A no-op
    /// when no transaction is open.
    async fn commit(&self) -> Result<(), QueryError>;

    /// Rolls back the open user transaction. Closes an open result cursor first. A no-op
    /// when no transaction is open.
    async fn rollback(&self) -> Result<(), QueryError>;

    /// Check that the metadata connection responds.
    async fn ping(&self) -> Result<(), QueryError>;

    /// Whether either underlying connection has closed.
    fn is_closed(&self) -> bool;

    /// Cancel the query currently running on the user connection.
    async fn cancel(&self) -> Result<(), QueryError>;

    /// The server version string (e.g., "PostgreSQL 16.2").
    fn server_version(&self) -> &str;

    /// List the databases on this server that accept connections, ordered by name.
    async fn list_databases(&self) -> Result<Vec<DatabaseInfo>, QueryError>;

    /// Load the whole schema tree of every user schema in one pass. The number
    /// of catalog queries does not depend on how many objects the database has.
    async fn load_schema_tree(&self) -> Result<SchemaTree, QueryError>;
}
