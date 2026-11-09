use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use tokio::runtime::Runtime;
use tokio::sync::Mutex;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, NoTls};

use pgblade_core::data_edit::PlannedStatement;
use pgblade_core::driver::{ApplyError, ApplyErrorKind, DatabaseSession};
use pgblade_core::error::QueryError;
use pgblade_core::result::{CellValue, CursorToken, ExecutionOutcome, METADATA_ROW_CAP, ResultSet};

use pgblade_core::sql_split::leading_keyword;

use crate::driver::UserConnector;
use crate::error_map::map_query_error;
use crate::row_convert::{convert_row, extract_columns};

mod apply;
mod cursor;
mod metadata;
mod user_connection;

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
    operations: Arc<OperationTracker>,
    in_transaction: AtomicBool,
    /// When false, statements accumulate in one transaction until commit or rollback.
    auto_commit: AtomicBool,
    /// A statement failed inside the open transaction, so the server refuses every statement
    /// until the transaction ends. Only meaningful while `in_transaction` is set.
    transaction_failed: AtomicBool,
}

/// Numbers user operations so `cancel` can tell the statement it targeted from a later one.
#[derive(Default)]
struct OperationTracker {
    last_generation: AtomicU64,
    /// The generation of the running operation, or 0 while idle.
    running: AtomicU64,
}

impl OperationTracker {
    fn start(self: Arc<Self>) -> RunningOperation {
        let generation = self.last_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.running.store(generation, Ordering::SeqCst);
        RunningOperation {
            tracker: self,
            generation,
        }
    }

    fn running_generation(&self) -> Option<u64> {
        match self.running.load(Ordering::SeqCst) {
            0 => None,
            generation => Some(generation),
        }
    }

    fn is_running(&self, generation: u64) -> bool {
        self.running.load(Ordering::SeqCst) == generation
    }

    fn finish(&self, generation: u64) {
        // An operation that started after this one owns `running` now, so it is left alone.
        self.running
            .compare_exchange(generation, 0, Ordering::SeqCst, Ordering::SeqCst)
            .ok();
    }
}

/// Marks one user operation as running until it is dropped, including on panic or cancellation.
struct RunningOperation {
    tracker: Arc<OperationTracker>,
    generation: u64,
}

impl Drop for RunningOperation {
    fn drop(&mut self) {
        self.tracker.finish(self.generation);
    }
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
                operations: Arc::new(OperationTracker::default()),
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
        let started_on = user.client()?;
        let running = Arc::clone(&user.operations).start();
        let operation = operation(user.clone());
        let future = async move {
            let _running = running;
            operation.await
        };
        match self.runtime.spawn(future).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) if user.is_closed() => {
                tracing::warn!(%error, "user connection closed during an operation");
                Err(user.reset_if_current(&started_on).unwrap_or(error))
            }
            Ok(Err(error)) => Err(error),
            Err(join_error) => {
                tracing::error!(%join_error, "user operation task failed");
                Err(user
                    .reset_if_current(&started_on)
                    .unwrap_or(QueryError::ConnectionReset {
                        transaction_rolled_back: false,
                    }))
            }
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
        let started_on = user
            .client()
            .map_err(|error| control_error("reconnect", ApplyErrorKind::Query(error)))?;

        let task_user = user.clone();
        let running = Arc::clone(&user.operations).start();
        match self
            .runtime
            .spawn(async move {
                let _running = running;
                task_user.apply_changes(&statements).await
            })
            .await
        {
            Ok(Ok(affected)) => Ok(affected),
            Ok(Err(error)) if user.is_closed() => {
                tracing::warn!(%error, "user connection closed during a change batch");
                match user.reset_if_current(&started_on) {
                    Some(reset) => Err(reset_batch_error(error, reset)),
                    None => Err(surface_inner_reset(error)),
                }
            }
            Ok(Err(error)) => Err(error),
            Err(join_error) => {
                tracing::error!(%join_error, "change batch task failed");
                Err(control_error(
                    "runtime task",
                    ApplyErrorKind::Query(user.reset_if_current(&started_on).unwrap_or(
                        QueryError::ConnectionReset {
                            transaction_rolled_back: false,
                        },
                    )),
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
        // Deliberately lock-free: this is called from the UI thread, which cannot wait on
        // user_state. Each statement reads the mode once when it starts, under that lock, so a
        // change applies from the next statement and never splits one statement's decision.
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
        let Some(generation) = self.user.operations.running_generation() else {
            return Ok(());
        };
        let token = self.user.client()?.cancel_token();
        let tls = self.user.connector.tls_connector();
        let operations = self.user.operations.clone();
        // Cancel must run on the tokio runtime because it opens
        // a new TCP connection to send the cancel signal.
        self.runtime
            .spawn(async move {
                // Checked as late as possible: the server applies a cancel to whatever is
                // running when the signal arrives, and the protocol cannot name a statement,
                // so a small window remains between this check and the signal landing.
                if !operations.is_running(generation) {
                    return Ok(());
                }
                match tls {
                    Some(connector) => token.cancel_query(connector).await,
                    None => token.cancel_query(NoTls).await,
                }
            })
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

// The batch already reset the connection itself (a failed rollback); that reset knows whether
// a transaction was lost, so it is reported as the batch's error.
fn surface_inner_reset(error: ApplyError) -> ApplyError {
    let reset = match &error.kind {
        ApplyErrorKind::Query(reset @ QueryError::ConnectionReset { .. })
        | ApplyErrorKind::RollbackFailed {
            rollback: reset @ QueryError::ConnectionReset { .. },
            ..
        } => reset.clone(),
        _ => return error,
    };
    reset_batch_error(error, reset)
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
    fn cancel_target_is_no_longer_current_once_its_statement_finishes() {
        let tracker = Arc::new(OperationTracker::default());
        assert_eq!(tracker.running_generation(), None);

        let first = Arc::clone(&tracker).start();
        let captured = tracker
            .running_generation()
            .expect("the first operation should be running");
        drop(first);
        assert_eq!(tracker.running_generation(), None);

        let second = Arc::clone(&tracker).start();
        assert!(!tracker.is_running(captured));
        assert!(
            tracker
                .running_generation()
                .is_some_and(|generation| generation != captured)
        );
        drop(second);
    }

    #[test]
    fn late_failure_from_a_replaced_client_leaves_the_fresh_connection_alone() {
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
        let fresh = runtime
            .block_on(open_client(&config))
            .expect("second user client");
        let session = PostgresSession::new(
            metadata,
            user,
            runtime.clone(),
            String::new(),
            UserConnector::new(config, None, false),
        );
        let stale = session.user.client().expect("initial client");
        *session.user.client.write().expect("client lock") = Some(Arc::new(fresh));

        let reset = session.user.reset_if_current(&stale);

        assert!(reset.is_none());
        assert!(!session.user.is_closed());
        assert!(!session.user.broken.load(Ordering::SeqCst));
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
