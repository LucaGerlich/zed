use async_trait::async_trait;

use crate::connection::ConnectionProfile;
use crate::error::{ConnectionError, QueryError};
use crate::result::{ExecutionOutcome, ResultSet};
use crate::schema::{
    ColumnInfo, ConstraintInfo, ForeignKeyInfo, FunctionInfo, IndexInfo, SchemaInfo, SchemaTree,
    SequenceInfo, TableInfo, TriggerInfo,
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
