use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use tokio::runtime::Runtime;
use tokio::sync::Mutex;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, NoTls, Statement};

use pgblade_core::classifier::{
    TransactionEffect, is_cursor_eligible, non_transactional_command, transaction_effect,
};
use pgblade_core::data_edit::PlannedStatement;
use pgblade_core::driver::{ApplyError, ApplyErrorKind, DatabaseSession};
use pgblade_core::error::QueryError;
use pgblade_core::result::{CellValue, CursorToken, ExecutionOutcome, METADATA_ROW_CAP, ResultSet};
use pgblade_core::sql_split::{leading_keyword, split_statements};

use crate::driver::UserConnector;
use crate::error_map::{map_query_error, position_within_user_text};
use crate::row_convert::{convert_row, extract_columns};

const STREAMED_MAX_ROWS: usize = 10_000;
const CURSOR_NAME: &str = "pgblade_cursor";
/// Prefixed to the user text when a cursor is declared. Server positions are rebased past it.
pub(crate) const CURSOR_DECLARE_PREFIX: &str = "DECLARE pgblade_cursor NO SCROLL CURSOR FOR ";
const APPLY_SAVEPOINT_OPEN: &str = "SAVEPOINT pgblade_apply";
const APPLY_SAVEPOINT_ROLLBACK: &str = "ROLLBACK TO SAVEPOINT pgblade_apply";
const APPLY_SAVEPOINT_RELEASE: &str = "RELEASE SAVEPOINT pgblade_apply";
/// COMMIT on a failed transaction succeeds at the protocol level and ends it as a ROLLBACK,
/// so the caller must be told that nothing was committed.
const FAILED_TRANSACTION_ROLLED_BACK: &str =
    "The transaction had failed and was rolled back \u{2014} nothing was committed";

type NoParams = Vec<&'static (dyn ToSql + Sync)>;

/// A live PostgreSQL session.
///
/// Introspection and `execute` run on the metadata connection so they stay
/// responsive while the user connection holds a transaction or open cursor.
pub struct PostgresSession {
    metadata: Arc<MetadataConnection>,
    user: Arc<UserConnection>,
    runtime: Arc<Runtime>,
    server_version: String,
}

/// Waits between retries of a schema load that raced a concurrent DROP.
const CATALOG_RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(50), Duration::from_millis(150)];

/// The metadata connection. Its gate is held by every operation on it, so no operation can run
/// inside another's snapshot transaction.
///
/// A snapshot that did not end cleanly leaves `snapshot_open` set. The next operation then
/// replaces the connection, which ends any transaction the server still holds.
struct MetadataConnection {
    gate: Arc<Mutex<()>>,
    client: std::sync::Mutex<Option<Arc<Client>>>,
    snapshot_open: AtomicBool,
    connector: UserConnector,
    runtime: Arc<Runtime>,
}

/// One metadata operation: the gate is held for as long as this value lives.
struct MetadataTurn {
    _gate: tokio::sync::OwnedMutexGuard<()>,
    client: Arc<Client>,
}

impl MetadataConnection {
    fn new(client: Client, connector: UserConnector, runtime: Arc<Runtime>) -> Self {
        Self {
            gate: Arc::new(Mutex::new(())),
            client: std::sync::Mutex::new(Some(Arc::new(client))),
            snapshot_open: AtomicBool::new(false),
            connector,
            runtime,
        }
    }

    fn current_client(&self) -> Option<Arc<Client>> {
        self.client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn is_closed(&self) -> bool {
        self.current_client()
            .is_none_or(|client| client.is_closed())
    }

    async fn turn(&self) -> Result<MetadataTurn, QueryError> {
        let gate = Arc::clone(&self.gate).lock_owned().await;
        let client = self.usable_client().await?;
        Ok(MetadataTurn {
            _gate: gate,
            client,
        })
    }

    /// Must be called with the gate held.
    async fn usable_client(&self) -> Result<Arc<Client>, QueryError> {
        if let Some(client) = self.current_client()
            && !client.is_closed()
            && !self.snapshot_open.load(Ordering::SeqCst)
        {
            return Ok(client);
        }
        let connector = self.connector.clone();
        let reopened = self
            .runtime
            .spawn(async move { connector.open().await })
            .await
            .map_err(|join_error| QueryError::Other {
                message: format!("runtime error while reconnecting metadata: {join_error}"),
            })?
            .map_err(map_query_error)?;
        let client = Arc::new(reopened);
        *self.client.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&client));
        self.snapshot_open.store(false, Ordering::SeqCst);
        Ok(client)
    }

    /// Retries only the concurrent-DDL race, with a bounded backoff.
    async fn load_schema_tree(&self) -> Result<pgblade_core::schema::SchemaTree, QueryError> {
        let _gate = Arc::clone(&self.gate).lock_owned().await;
        let mut retry_delays = CATALOG_RETRY_DELAYS.iter();
        loop {
            let client = self.usable_client().await?;
            match crate::introspection::fetch_schema_tree(&client, &self.snapshot_open).await {
                Err(error) if crate::introspection::is_concurrent_catalog_change(&error) => {
                    match retry_delays.next() {
                        Some(delay) => tokio::time::sleep(*delay).await,
                        None => return Err(error),
                    }
                }
                other => return other,
            }
        }
    }
}

/// The user connection and its cursor state.
///
/// Operations on it run inside tasks spawned on the tokio runtime, so a caller
/// dropping its future cannot interrupt a multi-step protocol sequence
/// (BEGIN/DECLARE/FETCH/CLOSE/COMMIT) and leave a cursor or transaction orphaned.
struct UserConnection {
    /// `None` while the connection is lost. Readers clone the `Arc` and drop the lock before
    /// awaiting, so no guard is held across an await point.
    client: RwLock<Option<Arc<Client>>>,
    connector: UserConnector,
    runtime: Arc<Runtime>,
    broken: AtomicBool,
    user_state: Mutex<UserState>,
    in_transaction: AtomicBool,
    /// When false, statements accumulate in one transaction until commit or rollback.
    auto_commit: AtomicBool,
    /// A statement failed inside the open transaction, so the server refuses every statement
    /// until the transaction ends. Only meaningful while `in_transaction` is set.
    transaction_failed: AtomicBool,
}

/// Shared by every connection, so a token names one cursor in the whole process: a token from one
/// session can never match another session's cursor.
static NEXT_CURSOR_GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct UserState {
    cursor: Option<OpenCursor>,
}

struct OpenCursor {
    token: CursorToken,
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
    pub(crate) fn new(
        metadata: Client,
        user: Client,
        runtime: Arc<Runtime>,
        server_version: String,
        connector: UserConnector,
    ) -> Self {
        Self {
            metadata: Arc::new(MetadataConnection::new(
                metadata,
                connector.clone(),
                runtime.clone(),
            )),
            user: Arc::new(UserConnection {
                client: RwLock::new(Some(Arc::new(user))),
                connector,
                runtime: runtime.clone(),
                broken: AtomicBool::new(false),
                user_state: Mutex::new(UserState::default()),
                in_transaction: AtomicBool::new(false),
                auto_commit: AtomicBool::new(true),
                transaction_failed: AtomicBool::new(false),
            }),
            runtime,
            server_version,
        }
    }

    /// A panicked task or a closed connection is reported as a reset, not as the error text,
    /// because the server has already rolled back the transaction.
    async fn run_user_operation<T, F, Fut>(&self, operation: F) -> Result<T, QueryError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<UserConnection>) -> Fut,
        Fut: Future<Output = Result<T, QueryError>> + Send + 'static,
    {
        let user = self.user.clone();
        user.reconnect_if_broken().await?;
        let future = operation(user.clone());
        match self.runtime.spawn(future).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) if user.is_closed() => {
                tracing::warn!(%error, "user connection closed during an operation");
                Err(user.reset_after_loss())
            }
            Ok(Err(error)) => Err(error),
            Err(join_error) => {
                tracing::error!(%join_error, "user operation task failed");
                Err(user.reset_after_loss())
            }
        }
    }
}

impl UserConnection {
    fn current_client(&self) -> Option<Arc<Client>> {
        self.client
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn client(&self) -> Result<Arc<Client>, QueryError> {
        self.current_client().ok_or(QueryError::NotConnected)
    }

    fn is_closed(&self) -> bool {
        self.current_client()
            .is_none_or(|client| client.is_closed())
    }

    /// The server rolls back an open transaction when its connection drops, so the reset
    /// reports it.
    fn reset_after_loss(&self) -> QueryError {
        let transaction_rolled_back = self.in_transaction.swap(false, Ordering::SeqCst);
        self.transaction_failed.store(false, Ordering::SeqCst);
        self.broken.store(true, Ordering::SeqCst);
        // Dropping the last handle closes the socket, so the server ends the backend and rolls
        // back now rather than when the next operation reconnects.
        *self.client.write().unwrap_or_else(PoisonError::into_inner) = None;
        QueryError::ConnectionReset {
            transaction_rolled_back,
        }
    }

    /// Cursor state belonged to the lost connection and is discarded.
    async fn reconnect_if_broken(&self) -> Result<(), QueryError> {
        if !self.broken.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut state = self.user_state.lock().await;
        if !self.broken.load(Ordering::SeqCst) {
            return Ok(());
        }
        state.cursor = None;

        let connector = self.connector.clone();
        let client = self
            .runtime
            .spawn(async move { connector.open().await })
            .await
            .map_err(|error| QueryError::Other {
                message: format!("runtime error while reconnecting: {error}"),
            })?
            .map_err(map_query_error)?;

        *self.client.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(client));
        self.broken.store(false, Ordering::SeqCst);
        Ok(())
    }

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

        if self.in_transaction.load(Ordering::SeqCst)
            && matches!(leading_keyword(sql).as_deref(), Some("COMMIT" | "END"))
            && self.transaction_failed_on_server().await?
        {
            self.roll_back_failed_transaction().await;
            // A chained commit still leaves the session in a new transaction
            if matches!(transaction_effect(sql), TransactionEffect::Chain) {
                self.open_user_transaction().await?;
            }
            return Err(failed_transaction_error());
        }

        if is_cursor_eligible(sql) {
            self.execute_cursor(&mut state, sql, page_size).await
        } else {
            self.execute_statement(sql).await
        }
    }

    /// Runs an ordinary statement that does not open a cursor. Statements that cannot run in a
    /// transaction block are refused inside one and run without BEGIN outside one.
    async fn execute_statement(&self, sql: &str) -> Result<ExecutionOutcome, QueryError> {
        if let Some(command) = non_transactional_command(sql) {
            if self.in_transaction.load(Ordering::SeqCst) {
                return Err(QueryError::Other {
                    message: format!(
                        "{command} can't run inside a transaction \u{2014} commit or roll back first"
                    ),
                });
            }
            return self.execute_direct(sql).await;
        }

        let effect = transaction_effect(sql);
        if self.opens_manual_transaction_for(&effect) {
            self.open_user_transaction().await?;
        }
        let result = self.execute_direct(sql).await;
        self.note_failure(&result);
        self.apply_transaction_effect(effect, result.is_ok());
        result
    }

    /// Records that the server failed a statement inside the open transaction, which aborts
    /// it. Refusals made here, before anything is sent, must not call this: the transaction is
    /// still usable.
    fn note_failure<T>(&self, result: &Result<T, QueryError>) {
        if result.is_err() && self.in_transaction.load(Ordering::SeqCst) {
            self.transaction_failed.store(true, Ordering::SeqCst);
        }
    }

    /// Sets the transaction flag. Any change clears the aborted flag: a new transaction starts
    /// clean, and an ended one is no longer aborted.
    fn set_in_transaction(&self, open: bool) {
        self.in_transaction.store(open, Ordering::SeqCst);
        self.transaction_failed.store(false, Ordering::SeqCst);
    }

    /// Whether a statement with this effect must first open the user's transaction: manual
    /// commit mode outside a transaction. Transaction-control statements open or end the
    /// transaction themselves.
    fn opens_manual_transaction_for(&self, effect: &TransactionEffect) -> bool {
        !self.auto_commit.load(Ordering::SeqCst)
            && !self.in_transaction.load(Ordering::SeqCst)
            && matches!(effect, TransactionEffect::None)
    }

    /// Asks the server whether the open transaction is aborted by an earlier error. Any
    /// statement is refused in that state with SQLSTATE 25P02.
    async fn transaction_failed_on_server(&self) -> Result<bool, QueryError> {
        match self.client()?.simple_query("SELECT 1").await {
            Ok(_) => Ok(false),
            Err(error) if error.code() == Some(&SqlState::IN_FAILED_SQL_TRANSACTION) => Ok(true),
            Err(error) => Err(map_query_error(error)),
        }
    }

    /// Ends a transaction the server has already aborted. Its ROLLBACK is best effort: the
    /// caller reports the failure the user needs to see.
    async fn roll_back_failed_transaction(&self) {
        match self.batch("ROLLBACK").await {
            Ok(()) => self.set_in_transaction(false),
            Err(error) => tracing::warn!(%error, "failed to roll back an aborted transaction"),
        }
    }

    async fn open_user_transaction(&self) -> Result<(), QueryError> {
        self.batch("BEGIN").await?;
        self.set_in_transaction(true);
        Ok(())
    }

    /// Ends the user's transaction with `verb` (COMMIT or ROLLBACK). Closes an open cursor
    /// first. The transaction flag clears unless the end statement and its ROLLBACK both fail.
    async fn end_user_transaction(&self, verb: &str) -> Result<(), QueryError> {
        let mut state = self.user_state.lock().await;
        self.close_cursor_locked(&mut state, true).await?;
        if !self.in_transaction.load(Ordering::SeqCst) {
            return Ok(());
        }
        if verb == "COMMIT" && self.transaction_failed_on_server().await? {
            self.roll_back_failed_transaction().await;
            return Err(failed_transaction_error());
        }
        match self.batch(verb).await {
            Ok(()) => {
                self.set_in_transaction(false);
                Ok(())
            }
            Err(error) => {
                match self.batch("ROLLBACK").await {
                    Ok(()) => self.set_in_transaction(false),
                    Err(rollback_error) => {
                        tracing::warn!(%rollback_error, "failed to roll back after failed {verb}");
                    }
                }
                Err(error)
            }
        }
    }

    async fn fetch_more(
        &self,
        token: CursorToken,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let mut state = self.user_state.lock().await;
        match state.cursor.as_ref().map(|cursor| cursor.token) {
            Some(current) if current == token => {}
            Some(_) => return Err(replaced_cursor_error()),
            None => return Err(no_open_cursor_error()),
        }
        let result = self.read_page(&mut state, page_size).await;
        self.note_failure(&result);
        if result.is_err() {
            self.abort_cursor(&mut state).await;
        }
        result
    }

    /// Closes the cursor only when `token` still names it, so a stale holder cannot close
    /// the cursor of a query that replaced its own.
    async fn close_cursor(&self, token: CursorToken) -> Result<(), QueryError> {
        let mut state = self.user_state.lock().await;
        if state.cursor.as_ref().map(|cursor| cursor.token) != Some(token) {
            return Ok(());
        }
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
        self.client()?
            .batch_execute(sql)
            .await
            .map_err(map_query_error)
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
        let owns_transaction = if self.in_transaction.load(Ordering::SeqCst) {
            false
        } else if self.auto_commit.load(Ordering::SeqCst) {
            self.batch("BEGIN").await?;
            true
        } else {
            // Manual commit: the cursor runs in the user's transaction, which must outlive it.
            self.open_user_transaction().await?;
            false
        };
        let token = CursorToken::new(NEXT_CURSOR_GENERATION.fetch_add(1, Ordering::Relaxed));
        state.cursor = Some(OpenCursor {
            token,
            declared: false,
            owns_transaction,
            lookahead: Vec::new(),
        });

        let result = self.declare_and_read(state, sql, page_size).await;
        self.note_failure(&result);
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
        let wrapper_chars =
            u32::try_from(CURSOR_DECLARE_PREFIX.chars().count()).unwrap_or(u32::MAX);
        // Extended protocol: unlike a simple query it rejects stacked statements
        // such as `SELECT 1; COMMIT`.
        self.client()?
            .execute(&format!("{CURSOR_DECLARE_PREFIX}{statement}"), &[])
            .await
            .map_err(|error| position_within_user_text(map_query_error(error), wrapper_chars))?;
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
            return Err(no_open_cursor_error());
        };
        let token = cursor.token;

        let wanted = page_size + 1 - cursor.lookahead.len().min(page_size);
        let statement = self
            .client()?
            .prepare(&format!("FETCH FORWARD {wanted} FROM {CURSOR_NAME}"))
            .await
            .map_err(map_query_error)?;
        let columns = extract_columns(statement.columns());
        let client = self.client()?;
        let fetched = Self::collect_rows(&client, &statement, None).await?;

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
            cursor: has_more.then_some(token),
            truncated: false,
        })
    }

    async fn execute_direct(&self, sql: &str) -> Result<ExecutionOutcome, QueryError> {
        let statement = self.client()?.prepare(sql).await.map_err(map_query_error)?;

        if statement.columns().is_empty() {
            let no_params: NoParams = Vec::new();
            let affected = self
                .client()?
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

        let client = self.client()?;
        let collected = Self::collect_rows(&client, &statement, Some(STREAMED_MAX_ROWS)).await?;
        Ok(ExecutionOutcome::Rows {
            columns: extract_columns(statement.columns()),
            rows: collected.rows,
            has_more: false,
            cursor: None,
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

        if !self.auto_commit.load(Ordering::SeqCst) && !self.in_transaction.load(Ordering::SeqCst) {
            self.open_user_transaction()
                .await
                .map_err(|error| control_error("BEGIN", ApplyErrorKind::Query(error)))?;
        }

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
        self.set_in_transaction(true);

        let affected = match self.run_apply_statements(statements).await {
            Ok(affected) => affected,
            Err(error) => return Err(self.rollback_apply_transaction(error).await),
        };

        match self.batch("COMMIT").await {
            Ok(()) => {
                self.set_in_transaction(false);
                Ok(affected)
            }
            Err(error) => Err(self
                .rollback_apply_transaction(control_error("COMMIT", ApplyErrorKind::Query(error)))
                .await),
        }
    }

    /// The flag stays set when ROLLBACK fails: the server may still hold the transaction open.
    async fn rollback_apply_transaction(&self, error: ApplyError) -> ApplyError {
        match self.batch("ROLLBACK").await {
            Ok(()) => {
                self.set_in_transaction(false);
                error
            }
            Err(rollback_error) => error.with_rollback_failure(rollback_error),
        }
    }

    async fn apply_in_savepoint(
        &self,
        statements: &[PlannedStatement],
    ) -> Result<Vec<u64>, ApplyError> {
        if let Err(error) = self.batch(APPLY_SAVEPOINT_OPEN).await {
            self.transaction_failed.store(true, Ordering::SeqCst);
            return Err(control_error(
                APPLY_SAVEPOINT_OPEN,
                ApplyErrorKind::Query(error),
            ));
        }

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

    /// If the savepoint rollback fails, the user's transaction may stay aborted.
    async fn rollback_apply_savepoint(&self, error: ApplyError) -> ApplyError {
        let rollback = match self.batch(APPLY_SAVEPOINT_ROLLBACK).await {
            Ok(()) => self.batch(APPLY_SAVEPOINT_RELEASE).await,
            Err(rollback_error) => Err(rollback_error),
        };
        match rollback {
            Ok(()) => {
                self.transaction_failed.store(false, Ordering::SeqCst);
                error
            }
            Err(rollback_error) => {
                self.transaction_failed.store(true, Ordering::SeqCst);
                error.with_rollback_failure(rollback_error)
            }
        }
    }

    /// Runs the statements over the extended protocol, which rejects stacked statements.
    async fn run_apply_statements(
        &self,
        statements: &[PlannedStatement],
    ) -> Result<Vec<u64>, ApplyError> {
        let mut affected_rows = Vec::with_capacity(statements.len());
        for (statement_index, planned) in statements.iter().enumerate() {
            let client = self.client().map_err(|error| {
                statement_error(statement_index, &planned.sql, ApplyErrorKind::Query(error))
            })?;
            let actual = client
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
            TransactionEffect::Begin if succeeded => self.set_in_transaction(true),
            TransactionEffect::End => self.set_in_transaction(false),
            TransactionEffect::EndOnSuccess if succeeded => self.set_in_transaction(false),
            TransactionEffect::RollbackToSavepoint | TransactionEffect::Chain if succeeded => {
                self.transaction_failed.store(false, Ordering::SeqCst)
            }
            // A failed chained commit is rolled back by the server and starts no new transaction
            TransactionEffect::Chain => self.set_in_transaction(false),
            _ => {}
        }
    }
}

#[async_trait]
impl DatabaseSession for PostgresSession {
    async fn execute(&self, sql: &str) -> Result<ResultSet, QueryError> {
        let metadata = self.metadata.turn().await?;
        // Prepare the statement to get column metadata
        let stmt = metadata
            .client
            .prepare(sql)
            .await
            .map_err(map_query_error)?;
        let columns = extract_columns(stmt.columns());

        let no_params: NoParams = Vec::new();
        let stream = metadata
            .client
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
        let sql = sql.to_string();
        self.run_user_operation(move |user| async move { user.execute_user(&sql, page_size).await })
            .await
    }

    async fn fetch_more(
        &self,
        token: CursorToken,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        self.run_user_operation(move |user| async move { user.fetch_more(token, page_size).await })
            .await
    }

    async fn close_cursor(&self, token: CursorToken) -> Result<(), QueryError> {
        self.run_user_operation(move |user| async move { user.close_cursor(token).await })
            .await
    }

    async fn apply_changes(
        &self,
        statements: Vec<PlannedStatement>,
    ) -> Result<Vec<u64>, ApplyError> {
        let user = self.user.clone();
        user.reconnect_if_broken()
            .await
            .map_err(|error| control_error("reconnect", ApplyErrorKind::Query(error)))?;

        let task_user = user.clone();
        match self
            .runtime
            .spawn(async move { task_user.apply_changes(&statements).await })
            .await
        {
            Ok(Ok(affected)) => Ok(affected),
            Ok(Err(error)) if user.is_closed() => {
                tracing::warn!(%error, "user connection closed during a change batch");
                Err(reset_batch_error(error, user.reset_after_loss()))
            }
            Ok(Err(error)) => Err(error),
            Err(join_error) => {
                tracing::error!(%join_error, "change batch task failed");
                Err(control_error(
                    "runtime task",
                    ApplyErrorKind::Query(user.reset_after_loss()),
                ))
            }
        }
    }

    fn in_transaction(&self) -> bool {
        self.user.in_transaction.load(Ordering::SeqCst)
    }

    fn transaction_aborted(&self) -> bool {
        self.user.transaction_failed.load(Ordering::SeqCst)
    }

    fn set_auto_commit(&self, enabled: bool) {
        self.user.auto_commit.store(enabled, Ordering::SeqCst);
    }

    async fn commit(&self) -> Result<(), QueryError> {
        self.run_user_operation(|user| async move { user.end_user_transaction("COMMIT").await })
            .await
    }

    async fn rollback(&self) -> Result<(), QueryError> {
        self.run_user_operation(|user| async move { user.end_user_transaction("ROLLBACK").await })
            .await
    }

    async fn ping(&self) -> Result<(), QueryError> {
        let metadata = self.metadata.turn().await?;
        metadata
            .client
            .simple_query("SELECT 1")
            .await
            .map(|_| ())
            .map_err(map_query_error)
    }

    fn is_closed(&self) -> bool {
        self.metadata.is_closed() || self.user.is_closed()
    }

    async fn cancel(&self) -> Result<(), QueryError> {
        // Cancel must run on the tokio runtime because it opens
        // a new TCP connection to send the cancel signal.
        let token = self.user.client()?.cancel_token();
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
        let metadata = self.metadata.turn().await?;
        crate::introspection::fetch_databases(&metadata.client).await
    }

    /// Runs on a spawned task so a dropped caller cannot leave the snapshot transaction open:
    /// the task keeps the gate until it has committed or rolled back.
    async fn load_schema_tree(&self) -> Result<pgblade_core::schema::SchemaTree, QueryError> {
        let metadata = Arc::clone(&self.metadata);
        let load = self
            .runtime
            .spawn(async move { metadata.load_schema_tree().await });
        match load.await {
            Ok(result) => result,
            Err(join_error) => {
                tracing::error!(%join_error, "schema load task failed");
                Err(QueryError::Other {
                    message: "loading the schema failed unexpectedly".to_string(),
                })
            }
        }
    }
}

fn failed_transaction_error() -> QueryError {
    QueryError::Other {
        message: FAILED_TRANSACTION_ROLLED_BACK.to_string(),
    }
}

/// Keeps the statement the batch failed at, because the reset replaces the error that caused it.
fn reset_batch_error(error: ApplyError, reset: QueryError) -> ApplyError {
    ApplyError {
        statement_index: error.statement_index,
        statement: error.statement,
        kind: ApplyErrorKind::Query(reset),
    }
}

fn no_open_cursor_error() -> QueryError {
    QueryError::Other {
        message: "no open result cursor".to_string(),
    }
}

fn replaced_cursor_error() -> QueryError {
    QueryError::Other {
        message: "This result's cursor was replaced by another query \u{2014} re-run to load more"
            .to_string(),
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::runtime::Builder;
    use tokio_postgres::{Config, NoTls};

    use super::*;

    fn test_config() -> Config {
        let mut config = Config::new();
        config
            .host("127.0.0.1")
            .port(15432)
            .user("pgblade_test")
            .password("pgblade_test")
            .dbname("pgblade_test");
        config
    }

    async fn open_client(config: &Config) -> Option<Client> {
        let (client, connection) = config.connect(NoTls).await.ok()?;
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                tracing::warn!(%error, "test connection ended with an error");
            }
        });
        Some(client)
    }

    #[test]
    fn reset_closes_the_lost_connection_at_once() {
        let runtime = Arc::new(
            Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("test runtime"),
        );
        let config = test_config();
        let clients = runtime.block_on(async {
            let metadata = open_client(&config).await?;
            let user = open_client(&config).await?;
            Some((metadata, user))
        });
        let Some((metadata, user)) = clients else {
            if std::env::var("PGBLADE_REQUIRE_TEST_DB").is_ok_and(|value| !value.is_empty()) {
                panic!("test database is required but unreachable");
            }
            eprintln!("SKIPPING: test database not available");
            return;
        };

        let user_pid: i32 = runtime
            .block_on(async { user.query_one("SELECT pg_backend_pid()", &[]).await })
            .expect("backend pid")
            .get(0);
        let session = PostgresSession::new(
            metadata,
            user,
            runtime.clone(),
            String::new(),
            UserConnector::new(config, None, false),
        );

        let reset = session.user.reset_after_loss();
        assert!(matches!(
            reset,
            QueryError::ConnectionReset {
                transaction_rolled_back: false
            }
        ));

        let backend_present = runtime.block_on(async {
            for _ in 0..50 {
                let row = session
                    .metadata
                    .current_client()
                    .expect("metadata client")
                    .query_one(
                        "SELECT count(*) FROM pg_stat_activity WHERE pid = $1",
                        &[&user_pid],
                    )
                    .await
                    .expect("pg_stat_activity query");
                if row.get::<_, i64>(0) == 0 {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            true
        });
        assert!(
            !backend_present,
            "the lost backend should end at the reset, not at the next operation"
        );
    }

    #[test]
    fn metadata_connection_is_replaced_when_a_snapshot_was_left_open() {
        let runtime = Arc::new(
            Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("test runtime"),
        );
        let config = test_config();
        let clients = runtime.block_on(async {
            let metadata = open_client(&config).await?;
            let user = open_client(&config).await?;
            Some((metadata, user))
        });
        let Some((metadata, user)) = clients else {
            if std::env::var("PGBLADE_REQUIRE_TEST_DB").is_ok_and(|value| !value.is_empty()) {
                panic!("test database is required but unreachable");
            }
            eprintln!("SKIPPING: test database not available");
            return;
        };
        let session = PostgresSession::new(
            metadata,
            user,
            runtime.clone(),
            String::new(),
            UserConnector::new(config, None, false),
        );

        let backend_before = runtime.block_on(async { backend_pid(&session).await });
        runtime.block_on(async {
            session
                .metadata
                .current_client()
                .expect("metadata client")
                .batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .await
                .expect("open a transaction on the metadata connection");
        });
        session.metadata.snapshot_open.store(true, Ordering::SeqCst);

        let (backend_after, isolation) = runtime.block_on(async {
            let pid = backend_pid(&session).await;
            let result = session
                .execute("SELECT current_setting('transaction_isolation')")
                .await
                .expect("metadata query after the left-open snapshot");
            (pid, result.rows[0][0].clone())
        });
        assert_ne!(backend_before, backend_after, "the connection is replaced");
        assert_ne!(
            isolation,
            CellValue::Text("repeatable read".to_string()),
            "the left-open transaction is gone"
        );
    }

    async fn backend_pid(session: &PostgresSession) -> i64 {
        match session
            .execute("SELECT pg_backend_pid()::bigint")
            .await
            .expect("pid query")
            .rows[0][0]
        {
            CellValue::Integer(pid) => pid,
            ref other => panic!("expected an integer pid, got {other:?}"),
        }
    }
}
