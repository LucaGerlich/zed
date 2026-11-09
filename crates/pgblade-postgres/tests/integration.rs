//! Integration tests for pgblade-postgres.
//!
//! These tests require a running Postgres instance.
//! Start with: script/pgblade-test-db start
//!
//! Connection: localhost:15432, user=pgblade_test, password=pgblade_test, db=pgblade_test
//!
//! Set PGBLADE_REQUIRE_TEST_DB=1 to fail instead of skipping when the database is unreachable.

use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use pgblade_core::connection::{ConnectionId, ConnectionProfile, Environment, SshConfig, SslMode};
use pgblade_core::data_edit::PlannedStatement;
use pgblade_core::driver::{ApplyErrorKind, DatabaseDriver, DatabaseSession};
use pgblade_core::error::{ConnectionError, PostgresErrorDetails, QueryError};
use pgblade_core::result::{CellValue, CursorToken, ExecutionOutcome, ResultSet};
use pgblade_core::schema::ConstraintKind;
use pgblade_postgres::PostgresDriver;
use pgblade_postgres::introspection::{
    PartitionRole, TableStructureRows, fetch_table_structure, function_definition_sql,
};
use tokio::runtime::Runtime;

fn test_runtime() -> Arc<Runtime> {
    Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    )
}

fn test_profile() -> ConnectionProfile {
    ConnectionProfile {
        id: ConnectionId::new(),
        name: "test".to_string(),
        host: "localhost".to_string(),
        port: 15432,
        database: "pgblade_test".to_string(),
        username: "pgblade_test".to_string(),
        environment: Environment::Local,
        ssl_mode: SslMode::Disable,
        ssl_root_cert: None,
        read_only_default: false,
        ssh: SshConfig::default(),
    }
}

fn test_password() -> &'static str {
    "pgblade_test"
}

/// Returns whether the test database is reachable.
///
/// Skips tests when it is not, unless `PGBLADE_REQUIRE_TEST_DB` is set, in which case
/// an unreachable database fails the test so CI cannot silently pass without coverage.
fn require_test_db(runtime: &Arc<Runtime>) -> bool {
    let profile = test_profile();
    let driver = PostgresDriver::new(runtime.clone());

    let result = runtime.block_on(async { driver.connect(&profile, test_password()).await });

    let Err(error) = result else {
        return true;
    };

    let require_test_db =
        std::env::var("PGBLADE_REQUIRE_TEST_DB").is_ok_and(|value| !value.is_empty());
    if require_test_db {
        panic!(
            "test database is required (PGBLADE_REQUIRE_TEST_DB is set) but unreachable: {error:?}. \
             Start it with: script/pgblade-test-db start"
        );
    }

    eprintln!("SKIPPING: test database not available. Run: script/pgblade-test-db start");
    false
}

#[test]
fn connects_with_valid_credentials() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = test_profile();

    let result = runtime.block_on(async { driver.connect(&profile, test_password()).await });

    let session = result.expect("should connect successfully");
    assert!(
        session.server_version().contains("PostgreSQL"),
        "server version should contain 'PostgreSQL', got: {}",
        session.server_version()
    );
}

#[test]
fn fails_with_wrong_password() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = test_profile();

    let result = runtime.block_on(async { driver.connect(&profile, "wrong_password").await });

    let err = result.err().expect("should fail with wrong password");
    assert!(
        matches!(err, ConnectionError::Authentication { .. }),
        "expected Authentication error, got: {err:?}"
    );
}

#[test]
fn fails_with_nonexistent_database() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let mut profile = test_profile();
    profile.database = "nonexistent_db_xyz".to_string();

    let result = runtime.block_on(async { driver.connect(&profile, test_password()).await });

    let err = result.err().expect("should fail with nonexistent database");
    assert!(
        matches!(err, ConnectionError::DatabaseNotFound { .. }),
        "expected DatabaseNotFound error, got: {err:?}"
    );
}

#[test]
fn executes_select_query() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = test_profile();

    let result = runtime.block_on(async {
        let session = driver.connect(&profile, test_password()).await?;
        session
            .execute("SELECT 42 AS answer, 'hello' AS greeting")
            .await
            .map_err(|e| ConnectionError::Other {
                message: e.to_string(),
            })
    });

    let result_set = result.expect("query should succeed");

    assert_eq!(result_set.columns.len(), 2);
    assert_eq!(result_set.columns[0].name, "answer");
    assert_eq!(result_set.columns[1].name, "greeting");
    assert_eq!(result_set.total_rows, 1);
    assert_eq!(result_set.rows.len(), 1);

    match &result_set.rows[0][0] {
        CellValue::Integer(v) => assert_eq!(*v, 42),
        other => panic!("expected Integer(42), got: {other:?}"),
    }

    match &result_set.rows[0][1] {
        CellValue::Text(v) => assert_eq!(v, "hello"),
        other => panic!("expected Text(\"hello\"), got: {other:?}"),
    }
}

#[test]
fn returns_structured_error_on_invalid_sql() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = test_profile();

    let result = runtime.block_on(async {
        let session = driver.connect(&profile, test_password()).await.unwrap();
        session.execute("SELECT * FROM nonexistent_table_xyz").await
    });

    let err = result.expect_err("query should fail");
    match err {
        QueryError::Postgres(details) => {
            let PostgresErrorDetails {
                code,
                severity,
                message,
                ..
            } = *details;
            assert_eq!(code, "42P01", "should be 'undefined_table' error code");
            assert_eq!(severity, "ERROR");
            assert!(
                message.contains("nonexistent_table_xyz"),
                "message should mention the table name: {message}"
            );
        }
        other => panic!("expected Postgres error, got: {other:?}"),
    }
}

#[test]
fn cancels_long_running_query() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = test_profile();

    let result = runtime.block_on(async {
        let session: Arc<dyn DatabaseSession> =
            Arc::from(driver.connect(&profile, test_password()).await.unwrap());

        let session_for_cancel = session.clone();

        // Spawn a task that cancels after 500ms
        let cancel_handle = tokio::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            session_for_cancel.cancel().await
        });

        // Execute a query that takes 10 seconds
        let query_result = session.execute_user("SELECT pg_sleep(10)", 500).await;

        // Wait for the cancel task to complete
        let _ = cancel_handle.await;

        query_result
    });

    // The query should have been cancelled
    let err = result.expect_err("query should be cancelled");
    assert!(
        matches!(err, QueryError::Cancelled),
        "expected Cancelled, got: {err:?}"
    );
}

#[test]
fn read_only_mode_blocks_writes() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let mut profile = test_profile();
    profile.read_only_default = true;

    let result = runtime.block_on(async {
        let session = driver
            .connect(&profile, test_password())
            .await
            .expect("should connect");

        // First create a test table (this should fail in read-only mode)
        session
            .execute("CREATE TABLE IF NOT EXISTS test_readonly (id int)")
            .await
    });

    let err = result.expect_err("write should be blocked in read-only mode");
    match &err {
        QueryError::Postgres(details) => {
            // 25006 = read_only_sql_transaction
            assert_eq!(
                details.code, "25006",
                "should be 'read_only_sql_transaction' error: {err:?}"
            );
        }
        other => panic!("expected Postgres read-only error, got: {other:?}"),
    }
}

#[test]
fn handles_multiple_result_rows() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = test_profile();

    let result = runtime.block_on(async {
        let session = driver.connect(&profile, test_password()).await.unwrap();
        session
            .execute("SELECT generate_series(1, 100) AS num")
            .await
    });

    let result_set = result.expect("query should succeed");
    assert_eq!(result_set.total_rows, 100);
    assert_eq!(result_set.rows.len(), 100);

    // First row should be 1, last should be 100
    match &result_set.rows[0][0] {
        CellValue::Integer(v) => assert_eq!(*v, 1),
        other => panic!("expected Integer(1), got: {other:?}"),
    }
    match &result_set.rows[99][0] {
        CellValue::Integer(v) => assert_eq!(*v, 100),
        other => panic!("expected Integer(100), got: {other:?}"),
    }
}

#[test]
fn typed_values_decode() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = test_profile();

    let (result_set, seeded) = runtime
        .block_on(async {
            let session = driver.connect(&profile, test_password()).await?;
            let to_error = |e: QueryError| ConnectionError::Other {
                message: e.to_string(),
            };
            let typed = session
                .execute(
                    "SELECT \
					12.50::numeric(12,2), 'NaN'::numeric, NULL::numeric, ''::text, \
					'2026-01-15'::date, '2026-01-15 10:23:45.123+01'::timestamptz, \
					'2026-01-15 10:23:45'::timestamp, 'infinity'::timestamp, \
					'04:05:06.5'::time, '1 year 2 mons 3 days 04:05:06.5'::interval, \
					'192.168.0.1/24'::inet, '10.0.0.0/8'::cidr, '08:00:2b:01:02:03'::macaddr, \
					12.34::money, ARRAY[1,NULL,3], '{{1,2},{3,4}}'::int[], \
					'paid'::sales.order_status, '[1,10)'::int4range, 'a b'::tsvector, \
					'{\"a\":1}'::jsonb",
                )
                .await
                .map_err(to_error)?;
            let seeded = session
                .execute(
                    "SELECT balance, created_at, last_login, tags, born_on FROM public.users \
					WHERE balance IS NOT NULL AND last_login IS NOT NULL AND tags IS NOT NULL \
					AND born_on IS NOT NULL LIMIT 1",
                )
                .await
                .map_err(to_error)?;
            Ok::<_, ConnectionError>((typed, seeded))
        })
        .expect("queries should succeed");

    let row = &result_set.rows[0];
    let text = |index: usize| match &row[index] {
        CellValue::Text(v)
        | CellValue::Numeric(v)
        | CellValue::Date(v)
        | CellValue::Timestamp(v)
        | CellValue::Time(v)
        | CellValue::Interval(v) => v.clone(),
        other => panic!("column {index}: unexpected {other:?}"),
    };

    assert_eq!(text(0), "12.50");
    assert!(matches!(row[0], CellValue::Numeric(_)));
    assert_eq!(text(1), "NaN");
    assert!(matches!(row[2], CellValue::Null));
    assert!(matches!(&row[3], CellValue::Text(v) if v.is_empty()));
    assert!(matches!(row[4], CellValue::Date(_)));
    assert_eq!(text(4), "2026-01-15");
    assert!(matches!(row[5], CellValue::Timestamp(_)));
    assert_eq!(text(5), "2026-01-15 09:23:45.123+00");
    assert!(matches!(row[6], CellValue::Timestamp(_)));
    assert_eq!(text(6), "2026-01-15 10:23:45");
    assert!(matches!(row[7], CellValue::Text(_)));
    assert_eq!(text(7), "infinity");
    assert!(matches!(row[8], CellValue::Time(_)));
    assert_eq!(text(8), "04:05:06.5");
    assert!(matches!(row[9], CellValue::Interval(_)));
    assert_eq!(text(9), "1 year 2 mons 3 days 04:05:06.5");
    assert_eq!(text(10), "192.168.0.1/24");
    assert_eq!(text(11), "10.0.0.0/8");
    assert_eq!(text(12), "08:00:2b:01:02:03");
    assert!(matches!(row[13], CellValue::Numeric(_)));
    assert_eq!(text(13), "12.34");
    match &row[14] {
        CellValue::Array(items) => {
            assert_eq!(items.len(), 3);
            assert!(matches!(items[0], CellValue::Integer(1)));
            assert!(items[1].is_null());
            assert!(matches!(items[2], CellValue::Integer(3)));
        }
        other => panic!("expected array, got {other:?}"),
    }
    match &row[15] {
        CellValue::Array(rows) => {
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].display(), "{1,2}");
            assert_eq!(rows[1].display(), "{3,4}");
            assert!(rows.iter().all(|r| matches!(r, CellValue::Array(_))));
        }
        other => panic!("expected nested array, got {other:?}"),
    }
    assert_eq!(text(16), "paid");
    assert_eq!(text(17), "[1,10)");
    assert!(matches!(&row[18], CellValue::Unsupported { type_name } if type_name == "tsvector"));
    assert_eq!(row[18].display(), "<tsvector>");
    assert!(matches!(&row[19], CellValue::Json(v) if v.replace(' ', "") == "{\"a\":1}"));

    assert_eq!(
        seeded.rows.len(),
        1,
        "seed data needs a fully populated user"
    );
    for cell in &seeded.rows[0] {
        assert!(
            !cell.is_null(),
            "non-NULL column decoded as NULL: {seeded:?}"
        );
    }
}

// --- Session execution model (metadata + user connections) ---

fn connect_with(runtime: &Arc<Runtime>, profile: &ConnectionProfile) -> Arc<dyn DatabaseSession> {
    let driver = PostgresDriver::new(runtime.clone());
    let session = runtime
        .block_on(async { driver.connect(profile, test_password()).await })
        .expect("should connect");
    Arc::from(session)
}

fn unique_table(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!(
        "{prefix}_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    )
}

fn rows_of(outcome: ExecutionOutcome) -> (Vec<Vec<CellValue>>, bool, bool) {
    match outcome {
        ExecutionOutcome::Rows {
            rows,
            has_more,
            truncated,
            ..
        } => (rows, has_more, truncated),
        other => panic!("expected rows, got: {other:?}"),
    }
}

fn integers(rows: &[Vec<CellValue>]) -> Vec<i64> {
    rows.iter()
        .map(|row| match row.first() {
            Some(CellValue::Integer(value)) => *value,
            other => panic!("expected integer cell, got: {other:?}"),
        })
        .collect()
}

fn rows_affected(outcome: ExecutionOutcome) -> Option<u64> {
    match outcome {
        ExecutionOutcome::Command { rows_affected } => rows_affected,
        other => panic!("expected command, got: {other:?}"),
    }
}

#[test]
fn execute_user_reports_rows_affected_for_commands() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let table = unique_table("t_cmd");

    runtime.block_on(async {
        let create = session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .unwrap();
        assert_eq!(rows_affected(create), None);
        let insert = session
            .execute_user(&format!("INSERT INTO {table} VALUES (1),(2),(3)"), 500)
            .await
            .unwrap();
        assert_eq!(rows_affected(insert), Some(3));
        let update = session
            .execute_user(
                &format!("UPDATE {table} SET id = id + 10 WHERE id < 3"),
                500,
            )
            .await
            .unwrap();
        assert_eq!(rows_affected(update), Some(2));
        let delete = session
            .execute_user(&format!("DELETE FROM {table} WHERE id = 3"), 500)
            .await
            .unwrap();
        assert_eq!(rows_affected(delete), Some(1));
        let drop = session
            .execute_user(&format!("DROP TABLE {table}"), 500)
            .await
            .unwrap();
        assert_eq!(rows_affected(drop), None);
    });
}

#[test]
fn cursor_pages_through_large_table() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let first = session
            .execute_user("SELECT id FROM public.big_table ORDER BY id", 500)
            .await
            .unwrap();
        let token = cursor_token_of(&first).expect("cursor is open");
        let (rows, has_more, truncated) = rows_of(first);
        assert_eq!(integers(&rows), (1..=500).collect::<Vec<i64>>());
        assert!(has_more);
        assert!(!truncated);

        let second = session.fetch_more(token, 500).await.unwrap();
        let (rows, has_more, _) = rows_of(second);
        assert_eq!(integers(&rows), (501..=1000).collect::<Vec<i64>>());
        assert!(has_more);

        let next = session.execute_user("SELECT 1", 500).await.unwrap();
        let (rows, has_more, _) = rows_of(next);
        assert_eq!(integers(&rows), vec![1]);
        assert!(!has_more);
        assert!(!session.in_transaction());
    });
}

fn cursor_token_of(outcome: &ExecutionOutcome) -> Option<CursorToken> {
    match outcome {
        ExecutionOutcome::Rows { cursor, .. } => *cursor,
        other => panic!("expected rows, got: {other:?}"),
    }
}

#[test]
fn stale_cursor_token_cannot_read_another_querys_rows() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let first_a = session
            .execute_user("SELECT id FROM public.big_table ORDER BY id", 500)
            .await
            .unwrap();
        let token_a = cursor_token_of(&first_a).expect("cursor A is open");

        let first_b = session
            .execute_user("SELECT id FROM public.big_table ORDER BY id DESC", 500)
            .await
            .unwrap();
        let token_b = cursor_token_of(&first_b).expect("cursor B is open");
        assert_ne!(token_a, token_b);
        let (rows_b_first, _, _) = rows_of(first_b);
        let last_of_first_b = *integers(&rows_b_first).last().expect("page B has rows");

        let stale = session.fetch_more(token_a, 500).await;
        match stale {
            Err(QueryError::Other { message }) => assert!(message.contains("replaced")),
            other => panic!("stale fetch must fail, got: {other:?}"),
        }

        session.close_cursor(token_a).await.unwrap();
        let (rows_b_second, _, _) = rows_of(session.fetch_more(token_b, 500).await.unwrap());
        assert_eq!(integers(&rows_b_second)[0], last_of_first_b - 1);

        session.close_cursor(token_b).await.unwrap();
        assert!(session.fetch_more(token_b, 500).await.is_err());
        assert!(!session.in_transaction());
    });
}

#[test]
fn cursor_tokens_are_unique_across_sessions() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let first = connect_with(&runtime, &test_profile());
    let second = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let outcome_a = first
            .execute_user("SELECT id FROM public.big_table ORDER BY id", 500)
            .await
            .unwrap();
        let token_a = cursor_token_of(&outcome_a).expect("cursor A is open");
        let outcome_b = second
            .execute_user("SELECT id FROM public.big_table ORDER BY id", 500)
            .await
            .unwrap();
        let token_b = cursor_token_of(&outcome_b).expect("cursor B is open");
        assert_ne!(token_a, token_b);

        assert!(second.fetch_more(token_a, 500).await.is_err());
        let (rows, _, _) = rows_of(first.fetch_more(token_a, 500).await.unwrap());
        assert_eq!(integers(&rows)[0], 501);
        first.close_cursor(token_a).await.unwrap();
        second.close_cursor(token_b).await.unwrap();
    });
}

#[test]
fn cursor_reports_exact_has_more_at_page_boundary() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let first = session
            .execute_user("SELECT generate_series(1, 6)", 3)
            .await
            .unwrap();
        let token = cursor_token_of(&first).expect("cursor is open");
        let (rows, has_more, _) = rows_of(first);
        assert_eq!(integers(&rows), vec![1, 2, 3]);
        assert!(has_more);

        let second = session.fetch_more(token, 3).await.unwrap();
        let (rows, has_more, _) = rows_of(second);
        assert_eq!(integers(&rows), vec![4, 5, 6]);
        assert!(!has_more);

        let err = session
            .fetch_more(token, 3)
            .await
            .expect_err("cursor is closed");
        assert!(
            matches!(&err, QueryError::Other { message } if message == "no open result cursor"),
            "unexpected error: {err:?}"
        );
        assert!(!session.in_transaction());
    });
}

#[test]
fn simple_select_leaves_no_transaction() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let outcome = session.execute_user("SELECT 1", 500).await.unwrap();
        let (rows, has_more, _) = rows_of(outcome);
        assert_eq!(integers(&rows), vec![1]);
        assert!(!has_more);
        assert!(!session.in_transaction());
    });
}

#[test]
fn explicit_transaction_is_tracked_and_visible_to_cursor() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let table = unique_table("t_txn");

    runtime.block_on(async {
        session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .unwrap();

        session.execute_user("BEGIN", 500).await.unwrap();
        assert!(session.in_transaction());
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (42)"), 500)
            .await
            .unwrap();
        let inside = session
            .execute_user(&format!("SELECT id FROM {table}"), 500)
            .await
            .unwrap();
        assert_eq!(integers(&rows_of(inside).0), vec![42]);
        assert!(session.in_transaction());

        session.execute_user("ROLLBACK", 500).await.unwrap();
        assert!(!session.in_transaction());
        let after = session
            .execute_user(&format!("SELECT id FROM {table}"), 500)
            .await
            .unwrap();
        assert!(rows_of(after).0.is_empty());

        session
            .execute_user(&format!("DROP TABLE {table}"), 500)
            .await
            .unwrap();
    });
}

#[test]
fn update_returning_streams_rows_and_persists() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let table = unique_table("t_ret");

    runtime.block_on(async {
        session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .unwrap();
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (1)"), 500)
            .await
            .unwrap();

        let updated = session
            .execute_user(&format!("UPDATE {table} SET id = 2 RETURNING id"), 500)
            .await
            .unwrap();
        let (rows, has_more, truncated) = rows_of(updated);
        assert_eq!(integers(&rows), vec![2]);
        assert!(!has_more);
        assert!(!truncated);

        let check = session
            .execute_user(&format!("SELECT id FROM {table}"), 500)
            .await
            .unwrap();
        assert_eq!(integers(&rows_of(check).0), vec![2]);

        session
            .execute_user(&format!("DROP TABLE {table}"), 500)
            .await
            .unwrap();
    });
}

#[test]
fn streamed_statement_truncates_at_row_cap() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let table = unique_table("t_cap");

    runtime.block_on(async {
        session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .unwrap();
        let outcome = session
            .execute_user(
                &format!("INSERT INTO {table} SELECT generate_series(1, 10050) RETURNING id"),
                500,
            )
            .await
            .unwrap();
        let (rows, has_more, truncated) = rows_of(outcome);
        assert_eq!(rows.len(), 10_000);
        assert!(!has_more);
        assert!(truncated);

        let count = session
            .execute_user(&format!("SELECT count(*) FROM {table}"), 500)
            .await
            .unwrap();
        assert_eq!(integers(&rows_of(count).0), vec![10_050]);

        session
            .execute_user(&format!("DROP TABLE {table}"), 500)
            .await
            .unwrap();
    });
}

#[test]
fn metadata_query_keeps_capped_rows_and_counts_every_row() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    let capped = runtime
        .block_on(session.execute("SELECT generate_series(1, 5001)"))
        .unwrap();
    assert_eq!(capped.rows.len(), 5_000);
    assert_eq!(capped.total_rows, 5_001);
    assert!(capped.truncated);

    let small = runtime
        .block_on(session.execute("SELECT generate_series(1, 3)"))
        .unwrap();
    assert_eq!(small.rows.len(), 3);
    assert_eq!(small.total_rows, 3);
    assert!(!small.truncated);
}

#[test]
fn vacuum_runs_as_command() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let outcome = session
            .execute_user("VACUUM public.no_pk_log", 500)
            .await
            .unwrap();
        assert!(matches!(outcome, ExecutionOutcome::Command { .. }));
    });
}

#[test]
fn cancel_interrupts_user_query_and_connection_stays_usable() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let running = session.clone();
        let query =
            tokio::spawn(async move { running.execute_user("SELECT pg_sleep(10)", 500).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        session.cancel().await.unwrap();

        let result = tokio::time::timeout(std::time::Duration::from_secs(3), query)
            .await
            .expect("cancel should finish the query within 3s")
            .unwrap();
        let err = result.expect_err("query should be cancelled");
        assert!(matches!(err, QueryError::Cancelled), "got: {err:?}");
        assert!(!session.in_transaction());

        let next = session.execute_user("SELECT 1", 500).await.unwrap();
        assert_eq!(integers(&rows_of(next).0), vec![1]);
    });
}

#[test]
fn rollback_after_the_backend_is_killed_resets_the_connection() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let observer = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let outcome = session
            .execute_user("SELECT pg_backend_pid()::text", 500)
            .await
            .unwrap();
        let pid = match &rows_of(outcome).0[0][0] {
            CellValue::Text(text) => text.clone(),
            other => panic!("expected the pid as text, got {other:?}"),
        };
        session.set_auto_commit(false);
        session.execute_user("SELECT 1", 500).await.unwrap();
        assert!(session.in_transaction());

        observer
            .execute_user(&format!("SELECT pg_terminate_backend({pid})"), 500)
            .await
            .unwrap();

        let error = session
            .rollback()
            .await
            .expect_err("rollback on a dead connection should fail");
        assert!(
            matches!(error, QueryError::ConnectionReset { .. }),
            "got: {error:?}"
        );
        assert!(!session.in_transaction());
    });
}

#[test]
fn cancel_without_a_running_statement_is_a_no_op() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        session
            .cancel()
            .await
            .expect("cancel with nothing running should succeed");

        let next = session.execute_user("SELECT 2", 500).await.unwrap();
        assert_eq!(integers(&rows_of(next).0), vec![2]);
    });
}

#[test]
fn cancel_during_pg_sleep_cancels_that_statement_only() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let running = session.clone();
        let query =
            tokio::spawn(async move { running.execute_user("SELECT pg_sleep(5)", 500).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        session.cancel().await.unwrap();

        let result = tokio::time::timeout(std::time::Duration::from_secs(3), query)
            .await
            .expect("cancel should finish the sleep well before 5s")
            .unwrap();
        assert!(
            matches!(result, Err(QueryError::Cancelled)),
            "got: {result:?}"
        );

        let next = session.execute_user("SELECT 3", 500).await.unwrap();
        assert_eq!(integers(&rows_of(next).0), vec![3]);
    });
}

#[test]
fn cancel_over_tls_interrupts_a_statement_on_a_tls_session() {
    let runtime = test_runtime();
    if !require_ssl_test_db() {
        return;
    }
    let session = connect_with(&runtime, &ssl_profile(SslMode::Require, None));

    runtime.block_on(async {
        let running = session.clone();
        let query =
            tokio::spawn(async move { running.execute_user("SELECT pg_sleep(5)", 500).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        session.cancel().await.unwrap();

        let result = tokio::time::timeout(std::time::Duration::from_secs(3), query)
            .await
            .expect("TLS cancel should finish the sleep well before 5s")
            .unwrap();
        assert!(
            matches!(result, Err(QueryError::Cancelled)),
            "got: {result:?}"
        );
    });
}

#[test]
fn metadata_connection_works_while_cursor_is_open() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let first = session
            .execute_user("SELECT id FROM public.big_table ORDER BY id", 100)
            .await
            .unwrap();
        let token = cursor_token_of(&first).expect("cursor is open");
        assert!(rows_of(first).1);

        let tree = session.load_schema_tree().await.unwrap();
        assert!(tree.schemas.iter().any(|entry| {
            entry.info.name == "public"
                && entry
                    .tables
                    .iter()
                    .any(|table| table.info.name == "big_table")
        }));
        session.ping().await.unwrap();

        let second = session.fetch_more(token, 100).await.unwrap();
        assert_eq!(
            integers(&rows_of(second).0),
            (101..=200).collect::<Vec<i64>>()
        );
        session.close_cursor(token).await.unwrap();
        assert!(!session.in_transaction());
    });
}

#[test]
fn read_only_profile_blocks_user_writes() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let mut profile = test_profile();
    profile.read_only_default = true;
    let session = connect_with(&runtime, &profile);
    let table = unique_table("t_ro");

    runtime.block_on(async {
        let err = session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .expect_err("write should be blocked");
        assert!(
            matches!(&err, QueryError::Postgres(details) if details.code == "25006"),
            "got: {err:?}"
        );
    });
}

#[test]
fn read_only_profile_refuses_select_into() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let mut profile = test_profile();
    profile.read_only_default = true;
    let session = connect_with(&runtime, &profile);

    runtime.block_on(async {
        let err = session
            .execute_user("SELECT 1 AS x INTO pgblade_tmp_select_into", 500)
            .await
            .expect_err("SELECT INTO should be refused on a read-only connection");
        assert!(
            matches!(&err, QueryError::Postgres(details) if details.code == "25006"),
            "got: {err:?}"
        );
    });
}

#[test]
fn locking_select_returns_its_rows_on_a_normal_connection() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    let outcome = runtime
        .block_on(session.execute_user(
            "SELECT id FROM public.big_table WHERE id = 1 FOR UPDATE",
            500,
        ))
        .expect("a locking select runs");
    let (rows, _, _) = rows_of(outcome);
    assert_eq!(integers(&rows), vec![1]);
}

#[test]
fn failed_statement_leaves_session_usable() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let err = session
            .execute_user("SELECT * FROM missing_table_xyz", 500)
            .await
            .expect_err("missing table should fail");
        assert!(
            matches!(&err, QueryError::Postgres(details) if details.code == "42P01"),
            "got: {err:?}"
        );
        assert!(!session.in_transaction());

        let next = session.execute_user("SELECT 1", 500).await.unwrap();
        assert_eq!(integers(&rows_of(next).0), vec![1]);
    });
}

#[test]
fn error_position_is_relative_to_user_text_on_cursor_path() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let sql = "SELECT nope FROM users";
        let err = session
            .execute_user(sql, 500)
            .await
            .expect_err("unknown column should fail");
        assert!(
            matches!(&err, QueryError::Postgres(details) if details.position == Some(8)),
            "cursor path should report the position in the user's text, got: {err:?}"
        );
    });
}

#[test]
fn error_position_is_relative_to_user_text_on_direct_path() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        let sql = "UPDATE users SET nope = 1 WHERE id = 1";
        let err = session
            .execute_user(sql, 500)
            .await
            .expect_err("unknown column should fail");
        assert!(
            matches!(&err, QueryError::Postgres(details) if details.position == Some(18)),
            "direct path should report its own position, got: {err:?}"
        );
    });
}

#[test]
fn with_queries_use_cursor_unless_data_modifying() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let table = unique_table("t_with");

    runtime.block_on(async {
        let plain = session
            .execute_user("WITH x AS (SELECT 1 AS a) SELECT * FROM x", 500)
            .await
            .unwrap();
        assert_eq!(integers(&rows_of(plain).0), vec![1]);

        session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .unwrap();
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (7)"), 500)
            .await
            .unwrap();

        let deleted = session
            .execute_user(
                &format!("WITH d AS (DELETE FROM {table} RETURNING *) SELECT * FROM d"),
                500,
            )
            .await
            .unwrap();
        assert_eq!(integers(&rows_of(deleted).0), vec![7]);

        let remaining = session
            .execute_user(&format!("SELECT count(*) FROM {table}"), 500)
            .await
            .unwrap();
        assert_eq!(integers(&rows_of(remaining).0), vec![0]);

        session
            .execute_user(&format!("DROP TABLE {table}"), 500)
            .await
            .unwrap();
    });
}

#[test]
fn stacked_statements_are_rejected_on_cursor_path() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let table = unique_table("t_stack");

    runtime.block_on(async {
        session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .unwrap();
        session.execute_user("BEGIN", 500).await.unwrap();
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (5)"), 500)
            .await
            .unwrap();

        session
            .execute_user("SELECT 1; COMMIT", 500)
            .await
            .expect_err("stacked statements must be rejected");
        assert!(session.in_transaction());

        let inside = session
            .execute_user(&format!("SELECT id FROM {table}"), 500)
            .await
            .unwrap();
        assert_eq!(integers(&rows_of(inside).0), vec![5]);

        session.execute_user("ROLLBACK", 500).await.unwrap();
        assert!(!session.in_transaction());
        let after = session
            .execute_user(&format!("SELECT id FROM {table}"), 500)
            .await
            .unwrap();
        assert!(rows_of(after).0.is_empty());
        session
            .execute_user(&format!("DROP TABLE {table}"), 500)
            .await
            .unwrap();
    });
}

#[test]
fn dropping_execute_user_future_does_not_orphan_state() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        session.execute_user("BEGIN", 500).await.unwrap();
        let timed_out = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            session.execute_user("SELECT pg_sleep(2), 1", 500),
        )
        .await;
        assert!(timed_out.is_err(), "outer future should have been dropped");

        let next = session.execute_user("SELECT 1", 500).await.unwrap();
        assert_eq!(integers(&rows_of(next).0), vec![1]);
        assert!(session.in_transaction());
        session.execute_user("ROLLBACK", 500).await.unwrap();
        assert!(!session.in_transaction());
    });
}

#[test]
fn decodes_extended_builtin_types() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = test_profile();

    let result = runtime.block_on(async {
        let session = driver.connect(&profile, test_password()).await?;
        session
            .execute(
                "SELECT 'a'::\"char\" AS single_char, \
                 'pg_class'::regclass AS class_oid, \
                 '0/16B3748'::pg_lsn AS lsn, \
                 B'1011'::bit(4) AS bits, \
                 0.1::float4 AS float_value, \
                 '0044-03-15 10:00:00 BC'::timestamp AS bc_timestamp, \
                 '0044-03-15 BC'::date AS bc_date, \
                 '7'::xid8 AS xid8_value",
            )
            .await
            .map_err(|e| ConnectionError::Other {
                message: e.to_string(),
            })
    });

    let result_set = result.expect("query should succeed");
    let row = &result_set.rows[0];

    match &row[0] {
        CellValue::Text(v) => assert_eq!(v, "a"),
        other => panic!("expected Text(\"a\"), got: {other:?}"),
    }
    match &row[1] {
        CellValue::Integer(v) => assert!(*v > 0, "pg_class oid should be positive"),
        other => panic!("expected Integer for regclass, got: {other:?}"),
    }
    match &row[2] {
        CellValue::Text(v) => assert_eq!(v, "0/16B3748"),
        other => panic!("expected Text for pg_lsn, got: {other:?}"),
    }
    match &row[3] {
        CellValue::Text(v) => assert_eq!(v, "1011"),
        other => panic!("expected Text for bit(4), got: {other:?}"),
    }
    match &row[4] {
        CellValue::Float(v) => assert_eq!(v.to_string(), "0.1"),
        other => panic!("expected Float(0.1), got: {other:?}"),
    }
    match &row[5] {
        CellValue::Timestamp(v) => assert_eq!(v, "0044-03-15 10:00:00 BC"),
        other => panic!("expected Timestamp, got: {other:?}"),
    }
    match &row[6] {
        CellValue::Date(v) => assert_eq!(v, "0044-03-15 BC"),
        other => panic!("expected Date, got: {other:?}"),
    }
    match &row[7] {
        CellValue::Integer(v) => assert_eq!(*v, 7),
        other => panic!("expected Integer(7) for xid8, got: {other:?}"),
    }
}

const PLAIN_PORT: u16 = 15432;
const SSL_PORT: u16 = 15433;

/// Returns whether the TLS test container (`script/pgblade-test-db start-ssl`) accepts connections.
///
/// Skips like `require_test_db`, failing instead when `PGBLADE_REQUIRE_TEST_DB` is set.
fn require_ssl_test_db() -> bool {
    let address = SocketAddr::from(([127, 0, 0, 1], SSL_PORT));
    if TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_ok() {
        return true;
    }

    let require_test_db =
        std::env::var("PGBLADE_REQUIRE_TEST_DB").is_ok_and(|value| !value.is_empty());
    if require_test_db {
        panic!(
            "TLS test database is required (PGBLADE_REQUIRE_TEST_DB is set) but unreachable on \
             127.0.0.1:{SSL_PORT}. Start it with: script/pgblade-test-db start-ssl"
        );
    }

    eprintln!("SKIPPING: TLS test database not available. Run: script/pgblade-test-db start-ssl");
    false
}

fn ssl_test_dir_file(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/pgblade-test-ssl")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn ssl_root_cert_path() -> String {
    ssl_test_dir_file("ca.crt")
}

fn unrelated_ca_path() -> String {
    ssl_test_dir_file("other-ca.crt")
}

fn ssl_profile(ssl_mode: SslMode, ssl_root_cert: Option<String>) -> ConnectionProfile {
    ConnectionProfile {
        host: "127.0.0.1".to_string(),
        port: SSL_PORT,
        ssl_mode,
        ssl_root_cert,
        ..test_profile()
    }
}

/// Runs admin SQL against the plain test database with a direct tokio-postgres connection.
fn run_admin_sql(runtime: &Arc<Runtime>, sql: &str) {
    let connection_string = format!(
        "host=127.0.0.1 port={PLAIN_PORT} user=pgblade_test password=pgblade_test dbname=pgblade_test"
    );
    runtime.block_on(async {
        let (client, connection) =
            tokio_postgres::connect(&connection_string, tokio_postgres::NoTls)
                .await
                .expect("admin connection should open");
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                eprintln!("admin connection error: {error}");
            }
        });
        client
            .batch_execute(sql)
            .await
            .expect("admin SQL should succeed");
    });
}

fn query_tls_flag(runtime: &Arc<Runtime>, session: &dyn DatabaseSession) -> bool {
    let result_set: ResultSet = runtime
        .block_on(async {
            session
                .execute("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
                .await
        })
        .expect("pg_stat_ssl query should succeed");
    match &result_set.rows[0][0] {
        CellValue::Boolean(value) => *value,
        other => panic!("expected boolean ssl flag, got {other:?}"),
    }
}

#[test]
fn password_with_quote_and_backslash_connects() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let role = "pgblade_quote_test";
    let password = r"it's a \ test";
    let escaped_password = password.replace('\'', "''");
    run_admin_sql(&runtime, &format!("DROP ROLE IF EXISTS {role}"));
    run_admin_sql(
        &runtime,
        &format!("CREATE ROLE {role} LOGIN PASSWORD '{escaped_password}'"),
    );

    let driver = PostgresDriver::new(runtime.clone());
    let mut profile = test_profile();
    profile.username = role.to_string();
    let result = runtime.block_on(async { driver.connect(&profile, password).await });

    run_admin_sql(&runtime, &format!("DROP ROLE IF EXISTS {role}"));
    result.expect("password containing quote and backslash should connect");
}

#[test]
fn ssl_require_connects_over_tls() {
    let runtime = test_runtime();
    if !require_ssl_test_db() {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = ssl_profile(SslMode::Require, None);
    let session = runtime
        .block_on(async { driver.connect(&profile, test_password()).await })
        .expect("require should connect to the TLS server without verification");

    assert!(
        query_tls_flag(&runtime, session.as_ref()),
        "session should use TLS"
    );
}

#[test]
fn ssl_verify_ca_with_root_cert_connects() {
    let runtime = test_runtime();
    if !require_ssl_test_db() {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = ssl_profile(SslMode::VerifyCa, Some(ssl_root_cert_path()));
    let session = runtime
        .block_on(async { driver.connect(&profile, test_password()).await })
        .expect("verify-ca with the generated CA should connect");

    assert!(
        query_tls_flag(&runtime, session.as_ref()),
        "session should use TLS"
    );
}

#[test]
fn ssl_verify_full_with_root_cert_connects() {
    let runtime = test_runtime();
    if !require_ssl_test_db() {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let mut profile = ssl_profile(SslMode::VerifyFull, Some(ssl_root_cert_path()));
    profile.host = "localhost".to_string();
    runtime
        .block_on(async { driver.connect(&profile, test_password()).await })
        .expect("verify-full with the generated CA should connect (SAN covers localhost)");
}

/// The server certificate covers only `localhost`, so reaching it as `127.0.0.1` must fail the
/// hostname check even though the chain is trusted.
#[test]
fn ssl_verify_full_rejects_a_host_missing_from_the_certificate() {
    let runtime = test_runtime();
    if !require_ssl_test_db() {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = ssl_profile(SslMode::VerifyFull, Some(ssl_root_cert_path()));
    let result = runtime.block_on(async { driver.connect(&profile, test_password()).await });

    match result
        .err()
        .expect("verify-full must reject 127.0.0.1 when the certificate only names localhost")
    {
        // The wording comes from the platform TLS library ("host name mismatch" on macOS).
        ConnectionError::Ssl { reason } => assert!(
            reason.to_lowercase().contains("mismatch"),
            "expected a host name mismatch, got: {reason}"
        ),
        other => panic!("expected Ssl error, got: {other:?}"),
    }
}

#[test]
fn ssl_prefer_with_unreadable_root_cert_fails_instead_of_falling_back() {
    let runtime = test_runtime();
    if !require_ssl_test_db() {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = ssl_profile(
        SslMode::Prefer,
        Some("/nonexistent/pgblade-ca.pem".to_string()),
    );
    let result = runtime.block_on(async { driver.connect(&profile, test_password()).await });

    match result
        .err()
        .expect("prefer must not connect when its root certificate cannot be read")
    {
        ConnectionError::Ssl { reason } => assert!(
            reason.contains("failed to read root certificate"),
            "expected a root certificate read error, got: {reason}"
        ),
        other => panic!("expected Ssl error, got: {other:?}"),
    }
}

#[test]
fn ssl_verify_full_without_root_cert_fails_with_ssl_error() {
    let runtime = test_runtime();
    if !require_ssl_test_db() {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = ssl_profile(SslMode::VerifyFull, None);
    let result = runtime.block_on(async { driver.connect(&profile, test_password()).await });

    let err = result
        .err()
        .expect("verify-full must reject the self-signed chain");
    assert_ssl_certificate_error(&err);
}

#[test]
fn ssl_verify_ca_without_root_cert_fails_closed() {
    let runtime = test_runtime();
    if !require_ssl_test_db() {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = ssl_profile(SslMode::VerifyCa, None);
    let result = runtime.block_on(async { driver.connect(&profile, test_password()).await });

    match result
        .err()
        .expect("verify-ca without a root certificate must fail")
    {
        ConnectionError::Ssl { reason } => assert_eq!(
            reason, "verify-ca requires a root certificate (ssl_root_cert)",
            "verify-ca must refuse to fall back to public roots"
        ),
        other => panic!("expected Ssl error, got: {other:?}"),
    }
}

#[test]
fn ssl_verify_full_with_unrelated_ca_fails() {
    let runtime = test_runtime();
    if !require_ssl_test_db() {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let profile = ssl_profile(SslMode::VerifyFull, Some(unrelated_ca_path()));
    let result = runtime.block_on(async { driver.connect(&profile, test_password()).await });

    let err = result
        .err()
        .expect("a configured root must be the only trust anchor");
    assert_ssl_certificate_error(&err);
}

/// Asserts a TLS failure caused by certificate validation, not by transport errors.
fn assert_ssl_certificate_error(err: &ConnectionError) {
    match err {
        ConnectionError::Ssl { reason } => assert!(
            reason.to_lowercase().contains("certificate"),
            "expected a certificate validation error, got: {reason}"
        ),
        other => panic!("expected Ssl error, got: {other:?}"),
    }
}

#[test]
fn ssl_require_against_plain_server_fails_with_tls_error() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let driver = PostgresDriver::new(runtime.clone());
    let mut profile = test_profile();
    profile.ssl_mode = SslMode::Require;
    let result = runtime.block_on(async { driver.connect(&profile, test_password()).await });

    match result
        .err()
        .expect("require must fail against a server without TLS")
    {
        ConnectionError::Ssl { reason } => assert!(
            reason.contains("does not support TLS"),
            "expected a 'does not support TLS' reason, got: {reason}"
        ),
        other => panic!("expected Ssl error, got: {other:?}"),
    }
}

fn find_table<'tree>(
    tree: &'tree pgblade_core::schema::SchemaTree,
    schema: &str,
    table: &str,
) -> &'tree pgblade_core::schema::TableEntry {
    let schema_entry = tree
        .schemas
        .iter()
        .find(|entry| entry.info.name == schema)
        .unwrap_or_else(|| panic!("schema {schema} missing from tree"));
    schema_entry
        .tables
        .iter()
        .chain(&schema_entry.views)
        .chain(&schema_entry.materialized_views)
        .find(|entry| entry.info.name == table)
        .unwrap_or_else(|| panic!("{schema}.{table} missing from tree"))
}

#[test]
fn schema_tree_shows_expression_index_by_its_expression() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let table = unique_table("t_expr_idx");
    let index = format!("{table}_lower_email");
    run_admin_sql(
        &runtime,
        &format!("CREATE TABLE public.{table} (email text, note text)"),
    );
    run_admin_sql(
        &runtime,
        &format!("CREATE INDEX {index} ON public.{table} (lower(email), note)"),
    );

    let tree = runtime.block_on(async { session.load_schema_tree().await });
    run_admin_sql(&runtime, &format!("DROP TABLE public.{table}"));
    let tree = tree.expect("schema tree should load");

    let entry = find_table(&tree, "public", &table);
    let shown = entry
        .indexes
        .iter()
        .find(|candidate| candidate.name == index)
        .expect("expression index should be listed");
    assert_eq!(
        shown.columns,
        vec!["lower(email)".to_string(), "note".to_string()]
    );
}

#[test]
fn schema_tree_lists_only_key_columns_of_an_index() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let table = unique_table("t_include_idx");
    let index = format!("{table}_email_key");
    run_admin_sql(
        &runtime,
        &format!("CREATE TABLE public.{table} (email text, note text)"),
    );
    run_admin_sql(
        &runtime,
        &format!("CREATE INDEX {index} ON public.{table} (email) INCLUDE (note)"),
    );

    let tree = runtime.block_on(async { session.load_schema_tree().await });
    run_admin_sql(&runtime, &format!("DROP TABLE public.{table}"));
    let tree = tree.expect("schema tree should load");

    let entry = find_table(&tree, "public", &table);
    let shown = entry
        .indexes
        .iter()
        .find(|candidate| candidate.name == index)
        .expect("covering index should be listed");
    assert_eq!(shown.columns, vec!["email".to_string()]);
}

#[test]
fn schema_load_leaves_metadata_connection_outside_its_snapshot() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        session
            .load_schema_tree()
            .await
            .expect("schema tree should load");
        let after = session
            .execute("SHOW transaction_isolation")
            .await
            .expect("metadata query should run");
        assert_ne!(
            after.rows[0][0],
            CellValue::Text("repeatable read".to_string()),
            "the snapshot transaction must end with the load"
        );

        assert!(
            session
                .execute("SELECT * FROM pgblade_no_such_table_for_snapshot_test")
                .await
                .is_err(),
            "the bad query should fail"
        );
        let usable = session
            .execute("SELECT current_setting('transaction_isolation')")
            .await
            .expect("metadata connection should stay usable after a failed query");
        assert_ne!(
            usable.rows[0][0],
            CellValue::Text("repeatable read".to_string()),
            "a failed query must not leave a snapshot transaction open"
        );
    });
}

#[test]
fn schema_tree_has_users_columns_keys_and_indexes() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    let tree = runtime
        .block_on(async { session.load_schema_tree().await })
        .expect("schema tree should load");

    let users = find_table(&tree, "public", "users");
    let id = users
        .columns
        .iter()
        .find(|column| column.name == "id")
        .expect("users.id column");
    assert!(id.is_primary_key);
    assert!(!id.nullable);
    assert_eq!(id.data_type, "bigint");
    let email = users
        .columns
        .iter()
        .find(|column| column.name == "email")
        .expect("users.email column");
    assert!(!email.nullable);
    assert!(
        users
            .columns
            .iter()
            .any(|column| column.name == "phone" && column.nullable)
    );
    assert!(
        users
            .constraints
            .iter()
            .any(|constraint| constraint.name == "users_pkey")
    );
    let index_names: Vec<&str> = users
        .indexes
        .iter()
        .map(|index| index.name.as_str())
        .collect();
    assert!(
        index_names.contains(&"users_pkey"),
        "indexes: {index_names:?}"
    );
    assert!(
        index_names.contains(&"users_email_key"),
        "indexes: {index_names:?}"
    );
}

#[test]
fn schema_tree_has_orders_foreign_key_to_users() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    let tree = runtime
        .block_on(async { session.load_schema_tree().await })
        .expect("schema tree should load");

    let orders = find_table(&tree, "sales", "orders");
    let foreign_key = orders
        .foreign_keys
        .iter()
        .find(|key| key.name == "orders_user_id_fkey")
        .expect("orders_user_id_fkey");
    assert_eq!(foreign_key.columns, vec!["user_id".to_string()]);
    assert_eq!(foreign_key.referenced_table, "users");
    assert_eq!(foreign_key.referenced_columns, vec!["id".to_string()]);
}

#[test]
fn schema_tree_has_partitions_views_functions_and_sequences() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    let tree = runtime
        .block_on(async { session.load_schema_tree().await })
        .expect("schema tree should load");

    let sales = tree
        .schemas
        .iter()
        .find(|entry| entry.info.name == "sales")
        .expect("sales schema");
    let table_names: Vec<&str> = sales
        .tables
        .iter()
        .map(|table| table.info.name.as_str())
        .collect();
    assert!(table_names.contains(&"events"), "tables: {table_names:?}");
    assert!(
        table_names.contains(&"events_2026_01"),
        "tables: {table_names:?}"
    );
    assert!(
        sales
            .views
            .iter()
            .any(|view| view.info.name == "order_summary")
    );
    assert!(
        sales
            .materialized_views
            .iter()
            .any(|view| view.info.name == "daily_revenue")
    );
    assert!(
        sales
            .functions
            .iter()
            .any(|function| function.name == "order_total_for_user")
    );
    assert!(
        sales
            .sequences
            .iter()
            .any(|sequence| sequence.name == "orders_id_seq")
    );

    let public = tree
        .schemas
        .iter()
        .find(|entry| entry.info.name == "public")
        .expect("public schema");
    assert!(public.info.is_default);
    assert!(
        public
            .functions
            .iter()
            .any(|function| function.name == "touch_updated_at")
    );
}

#[test]
fn schema_tree_has_columns_for_materialized_views() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    let tree = runtime
        .block_on(async { session.load_schema_tree().await })
        .expect("schema tree should load");

    let daily_revenue = find_table(&tree, "sales", "daily_revenue");
    assert!(!daily_revenue.columns.is_empty(), "matview has no columns");
}

#[test]
fn schema_tree_leaves_out_other_sessions_temporary_objects() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let owner = connect_with(&runtime, &test_profile());
    let observer = connect_with(&runtime, &test_profile());
    runtime.block_on(async {
        owner
            .execute("CREATE TEMP TABLE pgblade_temp_probe (id int)")
            .await
            .expect("temp table should be created");
    });

    let temp_schemas = runtime
        .block_on(async {
            owner
                .execute(
                    "SELECT nspname::text FROM pg_namespace WHERE nspname LIKE 'pg\\_temp\\_%'",
                )
                .await
        })
        .expect("pg_namespace should be readable");
    assert!(
        !temp_schemas.rows.is_empty(),
        "the owner's temporary schema should exist in pg_namespace, so the exclusion is exercised"
    );

    let tree = runtime
        .block_on(async { observer.load_schema_tree().await })
        .expect("schema tree should load");

    assert!(
        tree.schemas
            .iter()
            .all(|entry| !entry.info.name.starts_with("pg_temp")
                && !entry.info.name.starts_with("pg_toast_temp")),
        "temporary schema leaked into the tree"
    );
    assert!(tree.schemas.iter().all(|entry| {
        entry
            .tables
            .iter()
            .all(|table| table.info.name != "pgblade_temp_probe")
    }));
    drop(owner);
}

// --- Transactional apply ---

fn planned(sql: &str, expected_rows: Option<u64>) -> PlannedStatement {
    PlannedStatement {
        sql: sql.to_string(),
        expected_rows,
    }
}

/// Drops its table when the test ends, including when an assertion panics. It drops through
/// a fresh connection, so a user transaction left open by the test cannot block the drop.
struct ScratchTable {
    runtime: Arc<Runtime>,
    name: String,
}

impl Drop for ScratchTable {
    fn drop(&mut self) {
        let driver = PostgresDriver::new(self.runtime.clone());
        let sql = format!("DROP TABLE IF EXISTS {}", self.name);
        let result: Result<(), String> = self.runtime.block_on(async {
            let session = driver
                .connect(&test_profile(), test_password())
                .await
                .map_err(|error| format!("{error:?}"))?;
            session
                .execute_user(&sql, 500)
                .await
                .map(|_| ())
                .map_err(|error| format!("{error:?}"))
        });
        if let Err(message) = result {
            eprintln!("failed to drop scratch table {}: {message}", self.name);
        }
    }
}

async fn create_apply_table(session: &dyn DatabaseSession, table: &str) {
    session
        .execute_user(
            &format!(
                "CREATE TABLE {table} (a int NOT NULL, b int NOT NULL, v text, PRIMARY KEY (a, b))"
            ),
            500,
        )
        .await
        .expect("create table");
    session
        .execute_user(
            &format!("INSERT INTO {table} VALUES (1, 1, 'x'), (1, 2, 'y'), (2, 1, 'z')"),
            500,
        )
        .await
        .expect("seed table");
}

async fn apply_snapshot(session: &dyn DatabaseSession, table: &str) -> String {
    let sql = format!(
        "SELECT COALESCE(string_agg(concat(a, ':', b, '=', v), ',' ORDER BY a, b), '') FROM {table}"
    );
    let outcome = session
        .execute_user(&sql, 500)
        .await
        .expect("snapshot should query");
    match rows_of(outcome).0.first().and_then(|row| row.first()) {
        Some(CellValue::Text(text)) => text.clone(),
        other => panic!("expected text snapshot, got: {other:?}"),
    }
}

/// Polls the observer until the sleeping UPDATE of `table` shows up, and returns its backend
/// pid. Matches on the table name, because other tests run `pg_sleep` in parallel.
async fn wait_for_sleeping_update(observer: &dyn DatabaseSession, table: &str) -> i32 {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let result = observer
            .execute(&format!(
                "SELECT pid::text FROM pg_stat_activity \
                     WHERE state = 'active' AND position('{table}' IN query) > 0 \
                     AND position('pg_sleep' IN query) > 0 \
                     AND pid <> pg_backend_pid()"
            ))
            .await
            .expect("pg_stat_activity should query");
        if let Some(CellValue::Text(pid)) = result.rows.first().and_then(|row| row.first()) {
            return pid.parse().expect("pid should be an integer");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "pg_sleep never became active"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn sleeping_and_updating_batch(table: &str) -> Vec<PlannedStatement> {
    vec![
        planned(
            &format!("UPDATE {table} SET v = 'u' WHERE a = 1 AND b = 1"),
            Some(1),
        ),
        planned(
            &format!(
                "UPDATE {table} SET v = 's' WHERE a = 2 AND b = 1 AND EXISTS (SELECT 1 FROM pg_sleep(10))"
            ),
            Some(1),
        ),
    ]
}

#[test]
fn apply_changes_commits_update_insert_and_delete() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let table = unique_table("t_apply_commit");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        create_apply_table(&*session, &table).await;

        let affected = session
            .apply_changes(vec![
                planned(
                    &format!("UPDATE {table} SET v = 'u' WHERE a = 1 AND b = 1"),
                    Some(1),
                ),
                planned(
                    &format!("INSERT INTO {table} (a, b, v) VALUES (3, 3, 'new')"),
                    None,
                ),
                planned(
                    &format!("DELETE FROM {table} WHERE a = 2 AND b = 1"),
                    Some(1),
                ),
            ])
            .await
            .expect("batch should apply");

        assert_eq!(affected, vec![1, 1, 1]);
        assert!(!session.in_transaction());
        assert_eq!(
            apply_snapshot(&*session, &table).await,
            "1:1=u,1:2=y,3:3=new"
        );
    });
}

#[test]
fn apply_changes_rolls_back_on_row_count_mismatch() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let table = unique_table("t_apply_mismatch");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        create_apply_table(&*session, &table).await;

        let error = session
            .apply_changes(vec![
                planned(
                    &format!("UPDATE {table} SET v = 'u' WHERE a = 1 AND b = 1"),
                    Some(1),
                ),
                planned(
                    &format!("UPDATE {table} SET v = 'm' WHERE a = 9 AND b = 9"),
                    Some(1),
                ),
            ])
            .await
            .expect_err("a zero-row UPDATE should fail the batch");

        assert_eq!(error.statement_index, Some(1));
        assert!(
            matches!(
                error.kind,
                ApplyErrorKind::RowCountMismatch {
                    expected: 1,
                    actual: 0
                }
            ),
            "got: {error:?}"
        );
        assert!(!session.in_transaction());
        assert_eq!(apply_snapshot(&*session, &table).await, "1:1=x,1:2=y,2:1=z");
    });
}

#[test]
fn apply_changes_rolls_back_on_failing_insert() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let table = unique_table("t_apply_constraint");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        create_apply_table(&*session, &table).await;

        let error = session
            .apply_changes(vec![
                planned(
                    &format!("UPDATE {table} SET v = 'u' WHERE a = 1 AND b = 1"),
                    Some(1),
                ),
                planned(
                    &format!("INSERT INTO {table} (a, b, v) VALUES (1, 2, 'dup')"),
                    None,
                ),
                planned(
                    &format!("DELETE FROM {table} WHERE a = 2 AND b = 1"),
                    Some(1),
                ),
            ])
            .await
            .expect_err("duplicate primary key should fail the batch");

        assert_eq!(error.statement_index, Some(1));
        match &error.kind {
            ApplyErrorKind::Query(QueryError::Postgres(details)) => {
                assert_eq!(details.code, "23505");
            }
            other => panic!("expected unique violation, got: {other:?}"),
        }
        assert!(!session.in_transaction());
        assert_eq!(apply_snapshot(&*session, &table).await, "1:1=x,1:2=y,2:1=z");
    });
}

#[test]
fn apply_changes_rejects_non_edit_statements_before_starting() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let table = unique_table("t_apply_guard");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        create_apply_table(&*session, &table).await;

        let error = session
            .apply_changes(vec![
                planned(
                    &format!("UPDATE {table} SET v = 'u' WHERE a = 1 AND b = 1"),
                    Some(1),
                ),
                planned(&format!("DROP TABLE {table}"), None),
            ])
            .await
            .expect_err("DDL must not be applied");

        assert_eq!(error.statement_index, Some(1));
        assert!(
            matches!(error.kind, ApplyErrorKind::UnsupportedStatement),
            "got: {error:?}"
        );
        assert!(!session.in_transaction());
        assert_eq!(apply_snapshot(&*session, &table).await, "1:1=x,1:2=y,2:1=z");
    });
}

#[test]
fn apply_changes_inside_user_transaction_uses_savepoint() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let table = unique_table("t_apply_savepoint");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        create_apply_table(&*session, &table).await;
        session.execute_user("BEGIN", 500).await.unwrap();

        let affected = session
            .apply_changes(vec![
                planned(
                    &format!("UPDATE {table} SET v = 'u' WHERE a = 1 AND b = 1"),
                    Some(1),
                ),
                planned(
                    &format!("INSERT INTO {table} (a, b, v) VALUES (3, 3, 'new')"),
                    None,
                ),
            ])
            .await
            .expect("batch should apply inside the user transaction");
        assert_eq!(affected, vec![1, 1]);
        assert!(session.in_transaction());

        let failed = session
            .apply_changes(vec![
                planned(
                    &format!("UPDATE {table} SET v = 'w' WHERE a = 1 AND b = 2"),
                    Some(1),
                ),
                planned(
                    &format!("UPDATE {table} SET v = 'm' WHERE a = 9 AND b = 9"),
                    Some(1),
                ),
            ])
            .await
            .expect_err("zero-row UPDATE should fail the batch");
        assert_eq!(failed.statement_index, Some(1));
        assert!(matches!(
            failed.kind,
            ApplyErrorKind::RowCountMismatch { .. }
        ));
        assert!(session.in_transaction());
        assert_eq!(
            apply_snapshot(&*session, &table).await,
            "1:1=u,1:2=y,2:1=z,3:3=new"
        );

        let next = session.execute_user("SELECT 1", 500).await.unwrap();
        assert_eq!(integers(&rows_of(next).0), vec![1]);

        session.execute_user("ROLLBACK", 500).await.unwrap();
        assert!(!session.in_transaction());
        assert_eq!(apply_snapshot(&*session, &table).await, "1:1=x,1:2=y,2:1=z");
    });
}

#[test]
fn apply_changes_cancel_applies_nothing() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let table = unique_table("t_apply_cancel");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    let observer = connect_with(&runtime, &test_profile());
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        create_apply_table(&*session, &table).await;

        let running = session.clone();
        let batch = sleeping_and_updating_batch(&table);
        let apply = tokio::spawn(async move { running.apply_changes(batch).await });
        wait_for_sleeping_update(&*observer, &table).await;
        session.cancel().await.unwrap();

        let result = tokio::time::timeout(Duration::from_secs(3), apply)
            .await
            .expect("cancel should finish the batch within 3s")
            .unwrap();
        let error = result.expect_err("batch should be cancelled");
        assert_eq!(error.statement_index, Some(1));
        assert!(
            matches!(error.kind, ApplyErrorKind::Query(QueryError::Cancelled)),
            "got: {error:?}"
        );
        assert!(!session.in_transaction());
        assert_eq!(apply_snapshot(&*session, &table).await, "1:1=x,1:2=y,2:1=z");
    });
}

#[test]
fn apply_changes_reports_reset_when_rollback_cannot_reach_the_server() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let table = unique_table("t_apply_rollback");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    let observer = connect_with(&runtime, &test_profile());
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        create_apply_table(&*session, &table).await;

        let running = session.clone();
        let batch = sleeping_and_updating_batch(&table);
        let apply = tokio::spawn(async move { running.apply_changes(batch).await });
        let pid = wait_for_sleeping_update(&*observer, &table).await;
        observer
            .execute(&format!("SELECT pg_terminate_backend({pid})"))
            .await
            .expect("terminate should run");

        let result = tokio::time::timeout(Duration::from_secs(3), apply)
            .await
            .expect("terminated batch should finish within 3s")
            .unwrap();
        let error = result.expect_err("batch should fail once its backend is gone");
        assert_eq!(error.statement_index, Some(1));
        assert!(
            matches!(
                error.kind,
                ApplyErrorKind::Query(QueryError::ConnectionReset {
                    transaction_rolled_back: true
                })
            ),
            "got: {error:?}"
        );
        assert!(!session.in_transaction());
    });
}

#[test]
fn apply_changes_reports_reset_inside_user_transaction_when_server_is_gone() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let table = unique_table("t_apply_rollback_sp");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    let observer = connect_with(&runtime, &test_profile());
    let session = connect_with(&runtime, &test_profile());

    runtime.block_on(async {
        create_apply_table(&*session, &table).await;
        session.execute_user("BEGIN", 500).await.unwrap();

        let running = session.clone();
        let batch = sleeping_and_updating_batch(&table);
        let apply = tokio::spawn(async move { running.apply_changes(batch).await });
        let pid = wait_for_sleeping_update(&*observer, &table).await;
        observer
            .execute(&format!("SELECT pg_terminate_backend({pid})"))
            .await
            .expect("terminate should run");

        let result = tokio::time::timeout(Duration::from_secs(3), apply)
            .await
            .expect("terminated batch should finish within 3s")
            .unwrap();
        let error = result.expect_err("batch should fail once its backend is gone");
        assert_eq!(error.statement_index, Some(1));
        assert!(
            matches!(
                error.kind,
                ApplyErrorKind::Query(QueryError::ConnectionReset {
                    transaction_rolled_back: true
                })
            ),
            "got: {error:?}"
        );
        assert!(!session.in_transaction());
    });
}

// --- Other databases on the same server ---

#[test]
fn list_databases_contains_the_seeded_database_and_marks_the_current_one() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let session = connect_with(&runtime, &test_profile());
    let databases = runtime
        .block_on(async { session.list_databases().await })
        .expect("listing databases should succeed");

    let names: Vec<&str> = databases
        .iter()
        .map(|database| database.name.as_str())
        .collect();
    assert!(names.contains(&"pgblade_test_2"), "got: {names:?}");
    assert!(
        !names.iter().any(|name| name.starts_with("template")),
        "templates must be excluded, got: {names:?}"
    );

    let current: Vec<&str> = databases
        .iter()
        .filter(|database| database.is_current)
        .map(|database| database.name.as_str())
        .collect();
    assert_eq!(current, vec!["pgblade_test"]);
    assert!(
        databases
            .iter()
            .filter(|database| database.name == "pgblade_test")
            .all(|database| database.can_connect),
        "the role connects to its own database"
    );
}

#[test]
fn derived_profile_connects_to_another_database_on_the_same_server() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }

    let mut profile = test_profile();
    profile.id = ConnectionId::new();
    profile.database = "pgblade_test_2".to_string();

    let session = connect_with(&runtime, &profile);
    let outcome = runtime
        .block_on(async {
            session
                .execute("SELECT current_database()::text AS db")
                .await
        })
        .expect("query should succeed");
    assert_eq!(outcome.rows.len(), 1);
    assert_eq!(
        outcome.rows[0][0],
        CellValue::Text("pgblade_test_2".to_string())
    );
}

/// DDL runs on an auto-commit connection: inside a manual transaction a rollback would drop it.
fn create_scratch_table(runtime: &Arc<Runtime>, table: &str) {
    let session = connect_with(runtime, &test_profile());
    runtime.block_on(async {
        session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .unwrap();
    });
}

fn manual_session(runtime: &Arc<Runtime>) -> Arc<dyn DatabaseSession> {
    let session = connect_with(runtime, &test_profile());
    session.set_auto_commit(false);
    session
}

/// Counts through the session itself, so it sees the rows of the session's open transaction.
/// Only valid while that transaction is open; a manual session's SELECT does not end it.
async fn count_in_transaction(session: &dyn DatabaseSession, table: &str) -> usize {
    let outcome = session
        .execute_user(&format!("SELECT id FROM {table}"), 500)
        .await
        .unwrap();
    rows_of(outcome).0.len()
}

/// Counts through a fresh auto-commit connection. Counting on the manual session would open a
/// transaction that holds a lock on the table and blocks the scratch table's drop.
fn count_rows(runtime: &Arc<Runtime>, table: &str) -> usize {
    let session = connect_with(runtime, &test_profile());
    runtime.block_on(async {
        let outcome = session
            .execute_user(&format!("SELECT id FROM {table}"), 500)
            .await
            .unwrap();
        rows_of(outcome).0.len()
    })
}

#[test]
fn discard_all_runs_outside_the_implicit_transaction_in_manual_mode() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);

    runtime.block_on(async {
        session
            .execute_user("DISCARD ALL", 500)
            .await
            .expect("DISCARD ALL should not be refused by an implicit BEGIN");
    });

    assert!(!session.in_transaction());
    assert!(!session.transaction_aborted());
    runtime.block_on(async {
        session
            .execute_user("SELECT 1", 500)
            .await
            .expect("the session should accept statements after DISCARD ALL");
    });
}

#[test]
fn manual_mode_rollback_discards_statements_of_the_open_transaction() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_rollback");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (1)"), 500)
            .await
            .unwrap();
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (2)"), 500)
            .await
            .unwrap();
        assert!(session.in_transaction());
        assert_eq!(count_in_transaction(session.as_ref(), &table).await, 2);
    });

    runtime.block_on(session.rollback()).unwrap();
    assert!(!session.in_transaction());
    assert_eq!(count_rows(&runtime, &table), 0);
}

#[test]
fn manual_mode_commit_persists_the_open_transaction() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_commit");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (7)"), 500)
            .await
            .unwrap();
    });
    runtime.block_on(session.commit()).unwrap();
    assert!(!session.in_transaction());

    assert_eq!(count_rows(&runtime, &table), 1);
}

#[test]
fn manual_mode_commit_closes_an_open_cursor_first() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_cursor_commit");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (1), (2), (3)"), 500)
            .await
            .unwrap();
        let page = session
            .execute_user(&format!("SELECT id FROM {table} ORDER BY id"), 1)
            .await
            .unwrap();
        assert!(cursor_token_of(&page).is_some());
    });
    runtime.block_on(session.commit()).unwrap();
    assert!(!session.in_transaction());
    assert_eq!(count_rows(&runtime, &table), 3);
}

#[test]
fn manual_mode_cursor_does_not_commit_the_users_transaction() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_cursor_keeps");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (1)"), 500)
            .await
            .unwrap();
        // A select that runs to exhaustion closes its cursor; the transaction must stay open.
        session
            .execute_user(&format!("SELECT id FROM {table}"), 500)
            .await
            .unwrap();
        assert!(session.in_transaction());
    });
    runtime.block_on(session.rollback()).unwrap();
    assert_eq!(count_rows(&runtime, &table), 0);
}

#[test]
fn manual_mode_typed_commit_and_rollback_update_tracked_state() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_typed");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (1)"), 500)
            .await
            .unwrap();
        assert!(session.in_transaction());
        session.execute_user("COMMIT", 500).await.unwrap();
        assert!(!session.in_transaction());

        session
            .execute_user(&format!("INSERT INTO {table} VALUES (2)"), 500)
            .await
            .unwrap();
        assert!(session.in_transaction());
        session.execute_user("ROLLBACK", 500).await.unwrap();
        assert!(!session.in_transaction());
    });
    assert_eq!(count_rows(&runtime, &table), 1);
}

#[test]
fn manual_mode_apply_changes_uses_savepoint_and_keeps_transaction_open() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_apply");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        let affected = session
            .apply_changes(vec![planned(
                &format!("INSERT INTO {table} VALUES (5)"),
                None,
            )])
            .await
            .unwrap();
        assert_eq!(affected, vec![1]);
        assert!(session.in_transaction());
        assert_eq!(count_in_transaction(session.as_ref(), &table).await, 1);
    });
    runtime.block_on(session.rollback()).unwrap();
    assert_eq!(count_rows(&runtime, &table), 0);
}

#[test]
fn commit_of_a_failed_transaction_reports_rollback_and_persists_nothing() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_failed_commit");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (9)"), 500)
            .await
            .unwrap();
        assert!(session.execute_user("SELECT 1/0", 500).await.is_err());
    });

    let result = runtime.block_on(session.commit());
    assert!(
        result.is_err(),
        "commit of a failed transaction must not report success"
    );
    assert!(!session.in_transaction());
    assert_eq!(count_rows(&runtime, &table), 0);
}

#[test]
fn typed_commit_of_a_failed_transaction_reports_rollback_and_persists_nothing() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_failed_typed_commit");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (9)"), 500)
            .await
            .unwrap();
        assert!(session.execute_user("SELECT 1/0", 500).await.is_err());
        assert!(session.execute_user("COMMIT", 500).await.is_err());
        assert!(!session.in_transaction());
    });
    assert_eq!(count_rows(&runtime, &table), 0);
}

#[test]
fn manual_mode_runs_vacuum_without_a_transaction_and_refuses_it_inside_one() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_vacuum");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session
            .execute_user(&format!("VACUUM {table}"), 500)
            .await
            .unwrap();
        assert!(!session.in_transaction());

        session
            .execute_user(&format!("INSERT INTO {table} VALUES (1)"), 500)
            .await
            .unwrap();
        let refused = session
            .execute_user(&format!("VACUUM {table}"), 500)
            .await
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("VACUUM can't run inside a transaction"),
            "unexpected message: {refused}"
        );
        assert!(session.in_transaction());
        assert!(!session.transaction_aborted());
    });
    runtime.block_on(session.rollback()).unwrap();
    assert_eq!(count_rows(&runtime, &table), 0);
}

#[test]
fn failed_statement_marks_the_open_transaction_aborted_until_it_ends() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    runtime.block_on(async {
        session.execute_user("SELECT 1", 500).await.unwrap();
        assert!(!session.transaction_aborted());
        session
            .execute_user("INSERT INTO pgblade_missing_table VALUES (1)", 500)
            .await
            .unwrap_err();
        assert!(session.in_transaction());
        assert!(session.transaction_aborted());
    });
    runtime.block_on(session.rollback()).unwrap();
    assert!(!session.transaction_aborted());
}

#[test]
fn schema_tree_flags_identity_and_generated_columns() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let table = unique_table("pgblade_identity_flags");
    run_admin_sql(
        &runtime,
        &format!(
            "CREATE TABLE public.{table} (\
                always_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
                default_id bigint GENERATED BY DEFAULT AS IDENTITY, \
                base integer NOT NULL, \
                doubled integer GENERATED ALWAYS AS (base * 2) STORED, \
                plain text)"
        ),
    );
    let session = connect_with(&runtime, &test_profile());
    let tree = runtime
        .block_on(async { session.load_schema_tree().await })
        .expect("schema tree should load");
    run_admin_sql(&runtime, &format!("DROP TABLE public.{table}"));

    let entry = find_table(&tree, "public", &table);
    let column = |name: &str| {
        entry
            .columns
            .iter()
            .find(|column| column.name == name)
            .unwrap_or_else(|| panic!("{name} column"))
    };

    let always = column("always_id");
    assert!(always.identity);
    assert!(always.identity_always);
    assert!(!always.generated);

    let by_default = column("default_id");
    assert!(by_default.identity);
    assert!(!by_default.identity_always);
    assert!(!by_default.generated);

    let stored = column("doubled");
    assert!(!stored.identity);
    assert!(!stored.identity_always);
    assert!(stored.generated);

    let plain = column("plain");
    assert!(!plain.identity);
    assert!(!plain.identity_always);
    assert!(!plain.generated);
}

#[test]
fn rollback_to_savepoint_clears_the_aborted_state_and_commit_persists() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_savepoint");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session.execute_user("BEGIN", 500).await.unwrap();
        session.execute_user("SAVEPOINT s", 500).await.unwrap();
        assert!(session.execute_user("SELECT 1/0", 500).await.is_err());
        assert!(session.transaction_aborted());

        session
            .execute_user("ROLLBACK TO SAVEPOINT s", 500)
            .await
            .unwrap();
        assert!(session.in_transaction());
        assert!(!session.transaction_aborted());

        session
            .execute_user(&format!("INSERT INTO {table} VALUES (4)"), 500)
            .await
            .unwrap();
    });
    runtime.block_on(session.commit()).unwrap();
    assert!(!session.in_transaction());
    assert_eq!(count_rows(&runtime, &table), 1);
}

#[test]
fn chained_commit_and_rollback_keep_a_transaction_open() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_chain");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    create_scratch_table(&runtime, &table);
    runtime.block_on(async {
        session.execute_user("BEGIN", 500).await.unwrap();
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (1)"), 500)
            .await
            .unwrap();
        assert!(session.execute_user("SELECT 1/0", 500).await.is_err());
        assert!(session.transaction_aborted());

        // The server turns the failed commit into a rollback and starts the chained transaction
        let refused = session
            .execute_user("COMMIT AND CHAIN", 500)
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("nothing was committed"),
            "unexpected message: {refused}"
        );
        assert!(session.in_transaction());
        assert!(!session.transaction_aborted());

        session
            .execute_user(&format!("INSERT INTO {table} VALUES (2)"), 500)
            .await
            .unwrap();
        session
            .execute_user("ROLLBACK AND CHAIN", 500)
            .await
            .unwrap();
        assert!(session.in_transaction());
        assert!(!session.transaction_aborted());

        session
            .execute_user(&format!("INSERT INTO {table} VALUES (3)"), 500)
            .await
            .unwrap();
    });
    runtime.block_on(session.commit()).unwrap();
    assert!(!session.in_transaction());
    assert_eq!(count_rows(&runtime, &table), 1);
}

#[test]
fn failed_chained_commit_leaves_no_transaction_open() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = manual_session(&runtime);
    let table = unique_table("t_manual_deferred_chain");
    let _scratch = ScratchTable {
        runtime: runtime.clone(),
        name: table.clone(),
    };
    let admin = connect_with(&runtime, &test_profile());
    runtime.block_on(async {
        admin
            .execute_user(
                &format!(
                    "CREATE TABLE {table} (id int CONSTRAINT {table}_uq UNIQUE DEFERRABLE INITIALLY DEFERRED)"
                ),
                500,
            )
            .await
            .unwrap();
    });
    runtime.block_on(async {
        session.execute_user("BEGIN", 500).await.unwrap();
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (1)"), 500)
            .await
            .unwrap();
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (1)"), 500)
            .await
            .unwrap();

        // The deferred unique check fails inside COMMIT; Postgres rolls back and starts no chain.
        assert!(session.execute_user("COMMIT AND CHAIN", 500).await.is_err());
        assert!(!session.in_transaction());
        assert!(!session.transaction_aborted());

        // Statements run normally afterwards, in manual mode a fresh transaction.
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (2)"), 500)
            .await
            .unwrap();
    });
    runtime.block_on(session.commit()).unwrap();
    assert_eq!(count_rows(&runtime, &table), 1);
}

#[test]
fn identity_arguments_leave_out_default_values() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    run_admin_sql(
        &runtime,
        "DROP FUNCTION IF EXISTS public.pgblade_tmp_defaults(integer, text); \
         CREATE FUNCTION public.pgblade_tmp_defaults(a integer, b text DEFAULT 'x') \
             RETURNS integer LANGUAGE sql AS $$ SELECT a $$;",
    );
    let session = connect_with(&runtime, &test_profile());

    let tree = runtime
        .block_on(async { session.load_schema_tree().await })
        .expect("schema tree should load");
    let public = tree
        .schemas
        .iter()
        .find(|entry| entry.info.name == "public")
        .expect("public schema");
    let arguments: Vec<String> = public
        .functions
        .iter()
        .filter(|function| function.name == "pgblade_tmp_defaults")
        .map(|function| function.arguments.clone())
        .collect();
    run_admin_sql(
        &runtime,
        "DROP FUNCTION IF EXISTS public.pgblade_tmp_defaults(integer, text);",
    );
    assert_eq!(arguments, vec!["a integer, b text".to_string()]);
}

#[test]
fn function_definition_returns_only_the_chosen_overload() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    run_admin_sql(
        &runtime,
        "DROP FUNCTION IF EXISTS public.pgblade_tmp_overload(integer); \
         DROP FUNCTION IF EXISTS public.pgblade_tmp_overload(text); \
         CREATE FUNCTION public.pgblade_tmp_overload(integer) RETURNS text \
             LANGUAGE sql AS $$ SELECT 'int overload' $$; \
         CREATE FUNCTION public.pgblade_tmp_overload(text) RETURNS text \
             LANGUAGE sql AS $$ SELECT 'text overload' $$;",
    );
    let session = connect_with(&runtime, &test_profile());

    let cases = [
        ("integer", "int overload", "text overload"),
        ("text", "text overload", "int overload"),
    ];
    let mut outcomes = Vec::new();
    for (arguments, own, other) in cases {
        let sql = function_definition_sql("public", "pgblade_tmp_overload", arguments);
        let result = runtime
            .block_on(async { session.execute(&sql).await })
            .expect("definition query should run");
        let definitions: Vec<String> = result
            .rows
            .iter()
            .filter_map(|row| row.first().map(|cell| cell.display()))
            .collect();
        outcomes.push((arguments, definitions, own, other));
    }
    run_admin_sql(
        &runtime,
        "DROP FUNCTION IF EXISTS public.pgblade_tmp_overload(integer); \
         DROP FUNCTION IF EXISTS public.pgblade_tmp_overload(text);",
    );

    for (arguments, definitions, own, other) in outcomes {
        assert_eq!(definitions.len(), 1, "one overload for ({arguments})");
        assert!(
            definitions[0].contains(own),
            "({arguments}) got {definitions:?}"
        );
        assert!(
            !definitions[0].contains(other),
            "({arguments}) got {definitions:?}"
        );
    }
}

#[test]
fn function_definition_quotes_names_with_quotes_and_backslashes() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    run_admin_sql(
        &runtime,
        "DROP FUNCTION IF EXISTS public.\"pgblade_tmp'q\\x\"(integer); \
         CREATE FUNCTION public.\"pgblade_tmp'q\\x\"(integer) RETURNS text \
             LANGUAGE sql AS $$ SELECT 'quoted' $$;",
    );
    let session = connect_with(&runtime, &test_profile());

    let sql = function_definition_sql("public", "pgblade_tmp'q\\x", "integer");
    let result = runtime
        .block_on(async { session.execute(&sql).await })
        .expect("definition query should run");
    run_admin_sql(
        &runtime,
        "DROP FUNCTION IF EXISTS public.\"pgblade_tmp'q\\x\"(integer);",
    );

    assert_eq!(result.rows.len(), 1);
    assert!(result.rows[0][0].display().contains("quoted"));
}

fn fetch_structure(
    runtime: &Arc<Runtime>,
    session: &dyn DatabaseSession,
    schema: &str,
    table: &str,
) -> TableStructureRows {
    runtime
        .block_on(async { fetch_table_structure(session, schema, table).await })
        .expect("table structure should load")
}

#[test]
fn table_structure_describes_columns_constraints_and_indexes() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let parent = unique_table("structure_parent");
    let child = unique_table("structure_child");
    run_admin_sql(
        &runtime,
        &format!(
            "CREATE TABLE public.{parent} (\
                id integer PRIMARY KEY, \
                email text NOT NULL CONSTRAINT {parent}_email_check CHECK (email <> '')); \
             CREATE INDEX {parent}_lower_email ON public.{parent} (lower(email)); \
             COMMENT ON COLUMN public.{parent}.email IS 'login address'; \
             CREATE TABLE public.{child} (\
                id integer PRIMARY KEY, \
                parent_id integer NOT NULL REFERENCES public.{parent} (id) ON DELETE CASCADE);"
        ),
    );

    let parent_structure = fetch_structure(&runtime, session.as_ref(), "public", &parent);
    let email = parent_structure
        .columns
        .iter()
        .find(|column| column.name == "email")
        .expect("email column should be listed");
    assert!(!email.nullable);
    assert_eq!(email.comment.as_deref(), Some("login address"));
    assert_eq!(email.ordinal, 2);
    let id = parent_structure
        .columns
        .iter()
        .find(|column| column.name == "id")
        .expect("id column should be listed");
    assert!(id.is_primary_key);

    assert!(parent_structure.constraints.iter().any(|constraint| {
        constraint.kind == ConstraintKind::Check && constraint.definition.contains("CHECK")
    }));
    let lower = parent_structure
        .indexes
        .iter()
        .find(|index| index.name == format!("{parent}_lower_email"))
        .expect("expression index should be listed");
    assert!(lower.definition.contains("lower(email)"));
    assert!(lower.is_valid);
    assert!(!lower.is_unique && !lower.is_primary);

    let child_structure = fetch_structure(&runtime, session.as_ref(), "public", &child);
    let foreign_key = child_structure
        .constraints
        .iter()
        .find(|constraint| constraint.kind == ConstraintKind::ForeignKey)
        .expect("foreign key should be listed");
    assert!(foreign_key.definition.contains("REFERENCES"));
    assert!(foreign_key.definition.contains("ON DELETE CASCADE"));

    run_admin_sql(
        &runtime,
        &format!("DROP TABLE public.{child}; DROP TABLE public.{parent};"),
    );
}

#[test]
fn table_structure_lists_partitions_with_bounds() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    let events = fetch_structure(&runtime, session.as_ref(), "sales", "events");
    assert!(
        events
            .partitions
            .iter()
            .all(|partition| partition.role == PartitionRole::Child)
    );
    let january = events
        .partitions
        .iter()
        .find(|partition| partition.name == "events_2026_01")
        .expect("January partition should be listed");
    assert_eq!(january.schema, "sales");
    assert!(
        january
            .bound
            .as_deref()
            .is_some_and(|bound| bound.starts_with("FOR VALUES FROM"))
    );
    let default = events
        .partitions
        .iter()
        .find(|partition| partition.name == "events_default")
        .expect("default partition should be listed");
    assert_eq!(default.bound.as_deref(), Some("DEFAULT"));

    let january_structure = fetch_structure(&runtime, session.as_ref(), "sales", "events_2026_01");
    let parent = january_structure
        .partitions
        .iter()
        .find(|partition| partition.role == PartitionRole::Parent)
        .expect("a partition should name its parent");
    assert_eq!(parent.schema, "sales");
    assert_eq!(parent.name, "events");
    assert!(parent.bound.is_some());
}

#[test]
fn table_structure_of_a_missing_table_is_empty() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());

    let structure = fetch_structure(
        &runtime,
        session.as_ref(),
        "public",
        "no_such_table_for_structure_test",
    );
    assert!(structure.columns.is_empty());
    assert!(structure.constraints.is_empty());
    assert!(structure.indexes.is_empty());
    assert!(structure.triggers.is_empty());
    assert!(structure.partitions.is_empty());
}

#[test]
fn killed_user_connection_reports_reset_and_reconnects() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let table = unique_table("t_reset");

    runtime.block_on(async {
        session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .unwrap();
        session.execute_user("BEGIN", 500).await.unwrap();
        session
            .execute_user(&format!("INSERT INTO {table} VALUES (7)"), 500)
            .await
            .unwrap();
        let pid_outcome = session
            .execute_user("SELECT pg_backend_pid()", 500)
            .await
            .unwrap();
        let pid = *integers(&rows_of(pid_outcome).0)
            .first()
            .expect("backend pid row");

        session
            .execute(&format!("SELECT pg_terminate_backend({pid})"))
            .await
            .unwrap();
        for _ in 0..50 {
            if session.is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(session.is_closed(), "the user backend should have exited");

        let error = session
            .execute_user("SELECT 1", 500)
            .await
            .expect_err("the first operation after the kill must report the reset");
        assert!(
            matches!(
                error,
                QueryError::ConnectionReset {
                    transaction_rolled_back: true
                }
            ),
            "unexpected error: {error:?}"
        );
        assert!(!session.in_transaction());

        let after = session
            .execute_user(&format!("SELECT id FROM {table}"), 500)
            .await
            .unwrap();
        assert!(
            rows_of(after).0.is_empty(),
            "the insert must not survive the reset"
        );
        session
            .execute_user(&format!("DROP TABLE {table}"), 500)
            .await
            .unwrap();
    });
}

#[test]
fn apply_changes_after_killed_connection_reports_reset_and_recovers() {
    let runtime = test_runtime();
    if !require_test_db(&runtime) {
        return;
    }
    let session = connect_with(&runtime, &test_profile());
    let observer = connect_with(&runtime, &test_profile());
    let table = unique_table("t_apply_reset");

    runtime.block_on(async {
        session
            .execute_user(&format!("CREATE TABLE {table} (id int)"), 500)
            .await
            .unwrap();
        session.execute_user("BEGIN", 500).await.unwrap();
        let pid_outcome = session
            .execute_user("SELECT pg_backend_pid()", 500)
            .await
            .unwrap();
        let pid = *integers(&rows_of(pid_outcome).0)
            .first()
            .expect("backend pid row");
        observer
            .execute(&format!("SELECT pg_terminate_backend({pid})"))
            .await
            .unwrap();
        for _ in 0..50 {
            if session.is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(session.is_closed(), "the user backend should have exited");

        let error = session
            .apply_changes(vec![planned(
                &format!("INSERT INTO {table} VALUES (9)"),
                None,
            )])
            .await
            .expect_err("a batch on a killed connection must fail");
        assert!(
            matches!(
                error.kind,
                ApplyErrorKind::Query(QueryError::ConnectionReset {
                    transaction_rolled_back: true
                })
            ),
            "got: {error:?}"
        );
        assert!(!session.in_transaction());

        let after = session
            .execute_user(&format!("SELECT id FROM {table}"), 500)
            .await
            .unwrap();
        assert!(rows_of(after).0.is_empty(), "the batch must not persist");
        session
            .execute_user(&format!("DROP TABLE {table}"), 500)
            .await
            .unwrap();
    });
}
