//! Integration tests for pgblade-postgres.
//!
//! These tests require a running Postgres instance.
//! Start with: script/pgblade-test-db start
//!
//! Connection: localhost:15432, user=pgblade_test, password=pgblade_test, db=pgblade_test
//!
//! Set PGBLADE_REQUIRE_TEST_DB=1 to fail instead of skipping when the database is unreachable.

use std::sync::Arc;

use pgblade_core::connection::{ConnectionId, ConnectionProfile, Environment, SshConfig, SslMode};
use pgblade_core::driver::{DatabaseDriver, DatabaseSession};
use pgblade_core::error::{ConnectionError, QueryError};
use pgblade_core::result::CellValue;
use pgblade_postgres::PostgresDriver;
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
        QueryError::Postgres {
            code,
            severity,
            message,
            ..
        } => {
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
        let query_result = session.execute("SELECT pg_sleep(10)").await;

        // Wait for the cancel task to complete
        let _ = cancel_handle.await;

        query_result
    });

    // The query should have been cancelled
    let err = result.expect_err("query should be cancelled");
    match &err {
        QueryError::Postgres { code, .. } => {
            assert_eq!(code, "57014", "should be 'query_canceled' error code");
        }
        QueryError::Other { message } => {
            assert!(
                message.contains("cancel") || message.contains("closed"),
                "error should indicate cancellation: {message}"
            );
        }
        other => panic!("expected cancellation error, got: {other:?}"),
    }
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
        QueryError::Postgres { code, .. } => {
            // 25006 = read_only_sql_transaction
            assert_eq!(
                code, "25006",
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
