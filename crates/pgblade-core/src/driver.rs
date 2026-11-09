use async_trait::async_trait;

use crate::connection::ConnectionProfile;
use crate::data_edit::PlannedStatement;
use crate::error::{ConnectionError, QueryError};
use crate::result::{ExecutionOutcome, ResultSet};
use crate::schema::{
    ColumnInfo, ConstraintInfo, DatabaseInfo, ForeignKeyInfo, FunctionInfo, IndexInfo, SchemaInfo,
    SchemaTree, SequenceInfo, TableInfo, TriggerInfo,
};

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
    /// transaction stays open. Any failure, including an UPDATE or DELETE that does
    /// not affect exactly `expected_rows`, undoes every statement of the batch.
    /// Returns the affected row count of each statement.
    async fn apply_changes(
        &self,
        statements: Vec<PlannedStatement>,
    ) -> Result<Vec<u64>, ApplyError>;

    /// Fetch the next page of the open result cursor.
    async fn fetch_more(&self, page_size: usize) -> Result<ExecutionOutcome, QueryError>;

    /// Close the open result cursor, if any.
    async fn close_cursor(&self) -> Result<(), QueryError>;

    /// Whether the user connection is inside an explicit transaction.
    fn in_transaction(&self) -> bool;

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

    /// List all user-visible schemas.
    async fn list_schemas(&self) -> Result<Vec<SchemaInfo>, QueryError>;

    /// List tables and views in a schema.
    async fn list_tables(&self, schema: &str) -> Result<Vec<TableInfo>, QueryError>;

    /// List columns for a table.
    async fn list_columns(&self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>, QueryError>;

    /// List constraints for a table.
    async fn list_constraints(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ConstraintInfo>, QueryError>;

    /// List foreign keys for a table.
    async fn list_foreign_keys(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ForeignKeyInfo>, QueryError>;

    /// List indexes for a table.
    async fn list_indexes(&self, schema: &str, table: &str) -> Result<Vec<IndexInfo>, QueryError>;

    /// List triggers for a table.
    async fn list_triggers(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<Vec<TriggerInfo>, QueryError>;

    /// List functions and procedures in a schema.
    async fn list_functions(&self, schema: &str) -> Result<Vec<FunctionInfo>, QueryError>;

    /// List sequences in a schema.
    async fn list_sequences(&self, schema: &str) -> Result<Vec<SequenceInfo>, QueryError>;

    /// Load the whole schema tree of every user schema in one pass. The number
    /// of catalog queries does not depend on how many objects the database has.
    async fn load_schema_tree(&self) -> Result<SchemaTree, QueryError>;
}
