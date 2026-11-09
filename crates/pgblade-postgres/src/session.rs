use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures::StreamExt;
use tokio::runtime::Runtime;
use tokio::sync::Mutex;
use tokio_postgres::types::ToSql;
use tokio_postgres::{CancelToken, Client, NoTls, Statement};

use pgblade_core::classifier::{TransactionEffect, is_cursor_eligible, transaction_effect};
use pgblade_core::data_edit::PlannedStatement;
use pgblade_core::driver::{ApplyError, ApplyErrorKind, DatabaseSession};
use pgblade_core::error::QueryError;
use pgblade_core::result::{CellValue, ExecutionOutcome, METADATA_ROW_CAP, ResultSet};
use pgblade_core::sql_split::{leading_keyword, split_statements};

use crate::error_map::map_query_error;
use crate::row_convert::{convert_row, extract_columns};

const STREAMED_MAX_ROWS: usize = 10_000;
const CURSOR_NAME: &str = "pgblade_cursor";
const APPLY_SAVEPOINT_OPEN: &str = "SAVEPOINT pgblade_apply";
const APPLY_SAVEPOINT_ROLLBACK: &str = "ROLLBACK TO SAVEPOINT pgblade_apply";
const APPLY_SAVEPOINT_RELEASE: &str = "RELEASE SAVEPOINT pgblade_apply";

type NoParams = Vec<&'static (dyn ToSql + Sync)>;

/// A live PostgreSQL session.
///
/// Introspection and `execute` run on the metadata connection so they stay
/// responsive while the user connection holds a transaction or open cursor.
pub struct PostgresSession {
    metadata: Client,
    user: Arc<UserConnection>,
    user_cancel_token: CancelToken,
    runtime: Arc<Runtime>,
    server_version: String,
}

/// The user connection and its cursor state.
///
/// Operations on it run inside tasks spawned on the tokio runtime, so a caller
/// dropping its future cannot interrupt a multi-step protocol sequence
/// (BEGIN/DECLARE/FETCH/CLOSE/COMMIT) and leave a cursor or transaction orphaned.
struct UserConnection {
    user: Client,
    user_state: Mutex<UserState>,
    in_transaction: AtomicBool,
}

#[derive(Default)]
struct UserState {
    cursor: Option<OpenCursor>,
}

struct OpenCursor {
    /// Whether the `DECLARE` succeeded; a cursor can be recorded before that
    /// so an interrupted `execute_user` still gets cleaned up by the next call.
    declared: bool,
    /// The cursor lives in a transaction this session opened, not the user's.
    owns_transaction: bool,
    /// Rows fetched ahead of the page that was returned, so `has_more` is exact.
    lookahead: Vec<Vec<CellValue>>,
}

struct CollectedRows {
    rows: Vec<Vec<CellValue>>,
    truncated: bool,
}

impl PostgresSession {
    pub fn new(
        metadata: Client,
        user: Client,
        runtime: Arc<Runtime>,
        server_version: String,
    ) -> Self {
        let user_cancel_token = user.cancel_token();
        Self {
            metadata,
            user: Arc::new(UserConnection {
                user,
                user_state: Mutex::new(UserState::default()),
                in_transaction: AtomicBool::new(false),
            }),
            user_cancel_token,
            runtime,
            server_version,
        }
    }

    async fn run_on_runtime<T, F>(&self, future: F) -> Result<T, QueryError>
    where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T, QueryError>> + Send + 'static,
    {
        self.runtime
            .spawn(future)
            .await
            .map_err(|e| QueryError::Other {
                message: format!("runtime error: {e}"),
            })?
    }
}

impl UserConnection {
    async fn execute_user(
        &self,
        sql: &str,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        // Rejected before touching the server: a protocol-level rejection inside
        // the user's transaction would abort it.
        if split_statements(sql).len() > 1 {
            return Err(QueryError::Other {
                message: "Multiple statements in one execution are not supported — run them one at a time".to_string(),
            });
        }

        let mut state = self.user_state.lock().await;
        self.close_cursor_locked(&mut state, false).await?;

        if is_cursor_eligible(sql) {
            return self.execute_cursor(&mut state, sql, page_size).await;
        }

        let result = self.execute_direct(sql).await;
        self.apply_transaction_effect(transaction_effect(sql), result.is_ok());
        result
    }

    async fn fetch_more(&self, page_size: usize) -> Result<ExecutionOutcome, QueryError> {
        let mut state = self.user_state.lock().await;
        let result = self.read_page(&mut state, page_size).await;
        if result.is_err() {
            self.abort_cursor(&mut state).await;
        }
        result
    }

    async fn close_cursor(&self) -> Result<(), QueryError> {
        let mut state = self.user_state.lock().await;
        self.close_cursor_locked(&mut state, true).await
    }

    async fn collect_rows(
        client: &Client,
        statement: &Statement,
        max_rows: Option<usize>,
    ) -> Result<CollectedRows, QueryError> {
        let no_params: NoParams = Vec::new();
        let stream = client
            .query_raw(statement, no_params)
            .await
            .map_err(map_query_error)?;
        let mut stream = pin!(stream);

        let mut rows = Vec::new();
        let mut truncated = false;
        while let Some(result) = stream.next().await {
            let row = result.map_err(map_query_error)?;
            if max_rows.is_some_and(|max| rows.len() >= max) {
                truncated = true;
                continue;
            }
            rows.push(convert_row(&row));
        }
        Ok(CollectedRows { rows, truncated })
    }

    async fn batch(&self, sql: &str) -> Result<(), QueryError> {
        self.user.batch_execute(sql).await.map_err(map_query_error)
    }

    /// Closes the open cursor and commits the transaction this session opened for it.
    ///
    /// With `strict` false, failures are logged instead of returned; used before
    /// running the next statement, which must not fail because of an old cursor
    /// (for example when the user's own transaction was aborted).
    async fn close_cursor_locked(
        &self,
        state: &mut UserState,
        strict: bool,
    ) -> Result<(), QueryError> {
        let Some(cursor) = state.cursor.take() else {
            return Ok(());
        };
        let result = self.finish_cursor(&cursor).await;
        match result {
            Ok(()) => Ok(()),
            Err(error) if strict => Err(error),
            Err(error) => {
                tracing::warn!(%error, "failed to close result cursor");
                Ok(())
            }
        }
    }

    async fn finish_cursor(&self, cursor: &OpenCursor) -> Result<(), QueryError> {
        let result = async {
            if cursor.declared {
                self.batch(&format!("CLOSE {CURSOR_NAME}")).await?;
            }
            if cursor.owns_transaction {
                self.batch("COMMIT").await?;
            }
            Ok(())
        }
        .await;
        if result.is_err() {
            self.rollback_owned(cursor).await;
        }
        result
    }

    async fn rollback_owned(&self, cursor: &OpenCursor) {
        if !cursor.owns_transaction {
            return;
        }
        if let Err(error) = self.batch("ROLLBACK").await {
            tracing::warn!(%error, "failed to roll back cursor transaction");
        }
    }

    /// Drops the cursor after a failure, rolling back a transaction this session opened.
    async fn abort_cursor(&self, state: &mut UserState) {
        if let Some(cursor) = state.cursor.take() {
            self.rollback_owned(&cursor).await;
        }
    }

    async fn execute_cursor(
        &self,
        state: &mut UserState,
        sql: &str,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let owns_transaction = !self.in_transaction.load(Ordering::SeqCst);
        if owns_transaction {
            self.batch("BEGIN").await?;
        }
        state.cursor = Some(OpenCursor {
            declared: false,
            owns_transaction,
            lookahead: Vec::new(),
        });

        let result = self.declare_and_read(state, sql, page_size).await;
        if result.is_err() {
            self.abort_cursor(state).await;
        }
        result
    }

    async fn declare_and_read(
        &self,
        state: &mut UserState,
        sql: &str,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let statement = sql.trim_end_matches(|c: char| c.is_whitespace() || c == ';');
        // Extended protocol: unlike a simple query it rejects stacked statements
        // such as `SELECT 1; COMMIT`.
        self.user
            .execute(
                &format!("DECLARE {CURSOR_NAME} NO SCROLL CURSOR FOR {statement}"),
                &[],
            )
            .await
            .map_err(map_query_error)?;
        if let Some(cursor) = state.cursor.as_mut() {
            cursor.declared = true;
        }
        self.read_page(state, page_size).await
    }

    /// Reads one page from the open cursor, closing the cursor once it is exhausted.
    async fn read_page(
        &self,
        state: &mut UserState,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let page_size = page_size.max(1);
        let Some(cursor) = state.cursor.as_mut() else {
            return Err(QueryError::Other {
                message: "no open result cursor".to_string(),
            });
        };

        let wanted = page_size + 1 - cursor.lookahead.len().min(page_size);
        let statement = self
            .user
            .prepare(&format!("FETCH FORWARD {wanted} FROM {CURSOR_NAME}"))
            .await
            .map_err(map_query_error)?;
        let columns = extract_columns(statement.columns());
        let fetched = Self::collect_rows(&self.user, &statement, None).await?;

        let mut rows = std::mem::take(&mut cursor.lookahead);
        rows.extend(fetched.rows);
        let has_more = rows.len() > page_size;
        if has_more {
            cursor.lookahead = rows.split_off(page_size);
        } else {
            self.close_cursor_locked(state, true).await?;
        }

        Ok(ExecutionOutcome::Rows {
            columns,
            rows,
            has_more,
            truncated: false,
        })
    }

    async fn execute_direct(&self, sql: &str) -> Result<ExecutionOutcome, QueryError> {
        let statement = self.user.prepare(sql).await.map_err(map_query_error)?;

        if statement.columns().is_empty() {
            let no_params: NoParams = Vec::new();
            let affected = self
                .user
                .execute_raw(&statement, no_params)
                .await
                .map_err(map_query_error)?;
            let reports_rows = matches!(
                leading_keyword(sql).as_deref(),
                Some("INSERT" | "UPDATE" | "DELETE" | "MERGE" | "COPY")
            );
            return Ok(ExecutionOutcome::Command {
                rows_affected: reports_rows.then_some(affected),
            });
        }

        let collected = Self::collect_rows(&self.user, &statement, Some(STREAMED_MAX_ROWS)).await?;
        Ok(ExecutionOutcome::Rows {
            columns: extract_columns(statement.columns()),
            rows: collected.rows,
            has_more: false,
            truncated: collected.truncated,
        })
    }

    /// Applies the batch in its own transaction, or in a savepoint when the user is
    /// already inside one. The caller holds the user state lock.
    async fn apply_changes(&self, statements: &[PlannedStatement]) -> Result<Vec<u64>, ApplyError> {
        if statements.is_empty() {
            return Ok(Vec::new());
        }
        validate_apply_statements(statements)?;

        let mut state = self.user_state.lock().await;
        // Never fails: a non-strict close only logs. The server side of the cursor is
        // cleaned up by the rollback paths below.
        self.close_cursor_locked(&mut state, false).await.ok();

        if self.in_transaction.load(Ordering::SeqCst) {
            self.apply_in_savepoint(statements).await
        } else {
            self.apply_in_transaction(statements).await
        }
    }

    async fn apply_in_transaction(
        &self,
        statements: &[PlannedStatement],
    ) -> Result<Vec<u64>, ApplyError> {
        self.batch("BEGIN")
            .await
            .map_err(|error| control_error("BEGIN", ApplyErrorKind::Query(error)))?;
        self.in_transaction.store(true, Ordering::SeqCst);

        let affected = match self.run_apply_statements(statements).await {
            Ok(affected) => affected,
            Err(error) => return Err(self.rollback_apply_transaction(error).await),
        };

        match self.batch("COMMIT").await {
            Ok(()) => {
                self.in_transaction.store(false, Ordering::SeqCst);
                Ok(affected)
            }
            Err(error) => Err(self
                .rollback_apply_transaction(control_error("COMMIT", ApplyErrorKind::Query(error)))
                .await),
        }
    }

    /// Returns `error`, with the rollback failure attached when ROLLBACK fails. The
    /// transaction flag stays set in that case, because the server may still hold the
    /// transaction open.
    async fn rollback_apply_transaction(&self, error: ApplyError) -> ApplyError {
        match self.batch("ROLLBACK").await {
            Ok(()) => {
                self.in_transaction.store(false, Ordering::SeqCst);
                error
            }
            Err(rollback_error) => error.with_rollback_failure(rollback_error),
        }
    }

    async fn apply_in_savepoint(
        &self,
        statements: &[PlannedStatement],
    ) -> Result<Vec<u64>, ApplyError> {
        self.batch(APPLY_SAVEPOINT_OPEN)
            .await
            .map_err(|error| control_error(APPLY_SAVEPOINT_OPEN, ApplyErrorKind::Query(error)))?;

        let affected = match self.run_apply_statements(statements).await {
            Ok(affected) => affected,
            Err(error) => return Err(self.rollback_apply_savepoint(error).await),
        };

        match self.batch(APPLY_SAVEPOINT_RELEASE).await {
            Ok(()) => Ok(affected),
            Err(error) => Err(self
                .rollback_apply_savepoint(control_error(
                    APPLY_SAVEPOINT_RELEASE,
                    ApplyErrorKind::Query(error),
                ))
                .await),
        }
    }

    /// Rolls back to the apply savepoint and releases it, leaving the user's transaction
    /// usable. If that fails, the user's transaction may stay aborted, which the
    /// returned error reports.
    async fn rollback_apply_savepoint(&self, error: ApplyError) -> ApplyError {
        let rollback = match self.batch(APPLY_SAVEPOINT_ROLLBACK).await {
            Ok(()) => self.batch(APPLY_SAVEPOINT_RELEASE).await,
            Err(rollback_error) => Err(rollback_error),
        };
        match rollback {
            Ok(()) => error,
            Err(rollback_error) => error.with_rollback_failure(rollback_error),
        }
    }

    /// Runs the statements over the extended protocol, which rejects stacked statements.
    async fn run_apply_statements(
        &self,
        statements: &[PlannedStatement],
    ) -> Result<Vec<u64>, ApplyError> {
        let mut affected_rows = Vec::with_capacity(statements.len());
        for (statement_index, planned) in statements.iter().enumerate() {
            let actual = self
                .user
                .execute(planned.sql.as_str(), &[])
                .await
                .map_err(|error| {
                    statement_error(
                        statement_index,
                        &planned.sql,
                        ApplyErrorKind::Query(map_query_error(error)),
                    )
                })?;
            if let Some(expected) = planned.expected_rows.filter(|expected| *expected != actual) {
                return Err(statement_error(
                    statement_index,
                    &planned.sql,
                    ApplyErrorKind::RowCountMismatch { expected, actual },
                ));
            }
            affected_rows.push(actual);
        }
        Ok(affected_rows)
    }

    fn apply_transaction_effect(&self, effect: TransactionEffect, succeeded: bool) {
        match effect {
            TransactionEffect::Begin if succeeded => {
                self.in_transaction.store(true, Ordering::SeqCst)
            }
            TransactionEffect::End => self.in_transaction.store(false, Ordering::SeqCst),
            TransactionEffect::EndOnSuccess if succeeded => {
                self.in_transaction.store(false, Ordering::SeqCst)
            }
            _ => {}
        }
    }
}

#[async_trait]
impl DatabaseSession for PostgresSession {
    async fn execute(&self, sql: &str) -> Result<ResultSet, QueryError> {
        // Prepare the statement to get column metadata
        let stmt = self.metadata.prepare(sql).await.map_err(map_query_error)?;
        let columns = extract_columns(stmt.columns());

        let no_params: NoParams = Vec::new();
        let stream = self
            .metadata
            .query_raw(&stmt, no_params)
            .await
            .map_err(map_query_error)?;
        let mut stream = pin!(stream);

        // Rows past the cap are still counted, so `total_rows` is the real total.
        let mut rows = Vec::new();
        let mut total_rows: u64 = 0;
        while let Some(result) = stream.next().await {
            let row = result.map_err(map_query_error)?;
            total_rows += 1;
            if rows.len() < METADATA_ROW_CAP {
                rows.push(convert_row(&row));
            }
        }

        let truncated = total_rows > rows.len() as u64;
        if truncated {
            tracing::warn!(
                max_rows = METADATA_ROW_CAP,
                total_rows,
                "metadata result truncated for display"
            );
        }

        Ok(ResultSet {
            columns,
            rows,
            total_rows,
            truncated,
        })
    }

    async fn execute_user(
        &self,
        sql: &str,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let user = self.user.clone();
        let sql = sql.to_string();
        self.run_on_runtime(async move { user.execute_user(&sql, page_size).await })
            .await
    }

    async fn fetch_more(&self, page_size: usize) -> Result<ExecutionOutcome, QueryError> {
        let user = self.user.clone();
        self.run_on_runtime(async move { user.fetch_more(page_size).await })
            .await
    }

    async fn close_cursor(&self) -> Result<(), QueryError> {
        let user = self.user.clone();
        self.run_on_runtime(async move { user.close_cursor().await })
            .await
    }

    async fn apply_changes(
        &self,
        statements: Vec<PlannedStatement>,
    ) -> Result<Vec<u64>, ApplyError> {
        let user = self.user.clone();
        // A runtime task failure (panic or runtime shutdown) leaves the transaction state
        // unknown, so it is reported as a transaction-level error.
        self.runtime
            .spawn(async move { user.apply_changes(&statements).await })
            .await
            .map_err(|error| {
                control_error(
                    "runtime task",
                    ApplyErrorKind::Query(QueryError::Other {
                        message: format!("runtime error: {error}"),
                    }),
                )
            })?
    }

    fn in_transaction(&self) -> bool {
        self.user.in_transaction.load(Ordering::SeqCst)
    }

    async fn ping(&self) -> Result<(), QueryError> {
        self.metadata
            .simple_query("SELECT 1")
            .await
            .map(|_| ())
            .map_err(map_query_error)
    }

    fn is_closed(&self) -> bool {
        self.metadata.is_closed() || self.user.user.is_closed()
    }

    async fn cancel(&self) -> Result<(), QueryError> {
        // Cancel must run on the tokio runtime because it opens
        // a new TCP connection to send the cancel signal.
        let token = self.user_cancel_token.clone();
        self.runtime
            .spawn(async move { token.cancel_query(NoTls).await })
            .await
            .map_err(|e| QueryError::Other {
                message: format!("runtime error during cancel: {e}"),
            })?
            .map_err(|e| QueryError::Other {
                message: format!("cancel failed: {e}"),
            })?;

        Ok(())
    }

    fn server_version(&self) -> &str {
        &self.server_version
    }

    async fn list_databases(&self) -> Result<Vec<pgblade_core::schema::DatabaseInfo>, QueryError> {
        crate::introspection::fetch_databases(&self.metadata).await
    }

    async fn list_schemas(&self) -> Result<Vec<pgblade_core::schema::SchemaInfo>, QueryError> {
        crate::introspection::fetch_schemas(&self.metadata).await
    }

    async fn list_tables(
        &self,
        schema: &str,
    ) -> Result<Vec<pgblade_core::schema::TableInfo>, QueryError> {
        crate::introspection::fetch_tables(&self.metadata, schema).await
    }

    async fn list_columns(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<Vec<pgblade_core::schema::ColumnInfo>, QueryError> {
        crate::introspection::fetch_columns(&self.metadata, schema, table).await
    }

    async fn list_constraints(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<Vec<pgblade_core::schema::ConstraintInfo>, QueryError> {
        crate::introspection::fetch_constraints(&self.metadata, schema, table).await
    }

    async fn list_foreign_keys(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<Vec<pgblade_core::schema::ForeignKeyInfo>, QueryError> {
        crate::introspection::fetch_foreign_keys(&self.metadata, schema, table).await
    }

    async fn list_indexes(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<Vec<pgblade_core::schema::IndexInfo>, QueryError> {
        crate::introspection::fetch_indexes(&self.metadata, schema, table).await
    }

    async fn list_triggers(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<Vec<pgblade_core::schema::TriggerInfo>, QueryError> {
        crate::introspection::fetch_triggers(&self.metadata, schema, table).await
    }

    async fn list_functions(
        &self,
        schema: &str,
    ) -> Result<Vec<pgblade_core::schema::FunctionInfo>, QueryError> {
        crate::introspection::fetch_functions(&self.metadata, schema).await
    }

    async fn list_sequences(
        &self,
        schema: &str,
    ) -> Result<Vec<pgblade_core::schema::SequenceInfo>, QueryError> {
        crate::introspection::fetch_sequences(&self.metadata, schema).await
    }

    async fn load_schema_tree(&self) -> Result<pgblade_core::schema::SchemaTree, QueryError> {
        crate::introspection::fetch_schema_tree(&self.metadata).await
    }
}

fn statement_error(statement_index: usize, statement: &str, kind: ApplyErrorKind) -> ApplyError {
    ApplyError {
        statement_index: Some(statement_index),
        statement: statement.to_string(),
        kind,
    }
}

fn control_error(statement: &str, kind: ApplyErrorKind) -> ApplyError {
    ApplyError {
        statement_index: None,
        statement: statement.to_string(),
        kind,
    }
}

/// Only edit statements may run through `apply_changes`; a planner bug must not reach
/// the server in a transaction.
fn validate_apply_statements(statements: &[PlannedStatement]) -> Result<(), ApplyError> {
    for (statement_index, planned) in statements.iter().enumerate() {
        match leading_keyword(&planned.sql).as_deref() {
            Some("INSERT" | "UPDATE" | "DELETE") => {}
            _ => {
                return Err(statement_error(
                    statement_index,
                    &planned.sql,
                    ApplyErrorKind::UnsupportedStatement,
                ));
            }
        }
    }
    Ok(())
}
