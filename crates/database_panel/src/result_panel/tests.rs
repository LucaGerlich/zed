use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use gpui::{AppContext as _, Entity, TestAppContext};
use pgblade_core::driver::DatabaseSession;
use pgblade_core::error::{PostgresErrorDetails, QueryError};
use pgblade_core::result::{CellValue, ColumnMeta, ExecutionOutcome, ResultSet};
use pgblade_core::schema::{
    ColumnInfo, ConstraintInfo, ForeignKeyInfo, FunctionInfo, IndexInfo, SchemaInfo, SequenceInfo,
    TableInfo, TriggerInfo,
};

use std::sync::Arc;

use pgblade_core::sql_split::leading_keyword;
use tokio::runtime::Runtime;

use super::{ResultPanel, ResultPanelEvent, ResultState};

/// Scripted session: `SELECT ... big` pages through a cursor, `INSERT`/`CREATE` return commands,
/// anything else fails with a syntax error.
#[derive(Default)]
struct FakeSession {
    executed: Mutex<Vec<String>>,
    fetch_pages: Mutex<Vec<Vec<Vec<CellValue>>>>,
}

impl FakeSession {
    fn executed(&self) -> Vec<String> {
        self.executed.lock().expect("executed lock").clone()
    }

    fn queue_fetch_page(&self, rows: Vec<Vec<CellValue>>) {
        self.fetch_pages.lock().expect("fetch lock").push(rows);
    }
}

fn column() -> Vec<ColumnMeta> {
    vec![ColumnMeta {
        name: "id".to_string(),
        type_name: "int4".to_string(),
        nullable: false,
    }]
}

fn row(value: i64) -> Vec<CellValue> {
    vec![CellValue::Integer(value)]
}

// Mirrors the trait's error type, which is large by design in pgblade-core.
#[allow(clippy::result_large_err)]
fn unsupported<T>() -> Result<T, QueryError> {
    Err(QueryError::Other {
        message: "not used by result panel tests".to_string(),
    })
}

#[async_trait]
impl DatabaseSession for FakeSession {
    async fn execute(&self, _sql: &str) -> Result<ResultSet, QueryError> {
        Ok(ResultSet {
            columns: column(),
            rows: vec![row(7)],
            total_rows: 1,
        })
    }

    async fn execute_user(
        &self,
        sql: &str,
        _page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        self.executed
            .lock()
            .expect("executed lock")
            .push(sql.to_string());
        match leading_keyword(sql).unwrap_or_default().as_str() {
            "SELECT" if sql.contains("big") => Ok(ExecutionOutcome::Rows {
                columns: column(),
                rows: vec![row(1)],
                has_more: true,
                truncated: false,
            }),
            "SELECT" => Ok(ExecutionOutcome::Rows {
                columns: column(),
                rows: vec![row(1)],
                has_more: false,
                truncated: false,
            }),
            "INSERT" => Ok(ExecutionOutcome::Command {
                rows_affected: Some(1),
            }),
            "CREATE" => Ok(ExecutionOutcome::Command {
                rows_affected: None,
            }),
            _ => Err(QueryError::Postgres(Box::new(PostgresErrorDetails {
                code: "42601".to_string(),
                severity: "ERROR".to_string(),
                message: "syntax error".to_string(),
                detail: None,
                hint: Some("check the statement".to_string()),
                position: Some(1),
            }))),
        }
    }

    async fn fetch_more(&self, _page_size: usize) -> Result<ExecutionOutcome, QueryError> {
        let page = self
            .fetch_pages
            .lock()
            .expect("fetch lock")
            .pop()
            .unwrap_or_default();
        Ok(ExecutionOutcome::Rows {
            columns: column(),
            rows: page,
            has_more: false,
            truncated: false,
        })
    }

    async fn close_cursor(&self) -> Result<(), QueryError> {
        Ok(())
    }

    fn in_transaction(&self) -> bool {
        false
    }

    async fn ping(&self) -> Result<(), QueryError> {
        Ok(())
    }

    fn is_closed(&self) -> bool {
        false
    }

    async fn cancel(&self) -> Result<(), QueryError> {
        Ok(())
    }

    fn server_version(&self) -> &str {
        "PostgreSQL test"
    }

    async fn list_schemas(&self) -> Result<Vec<SchemaInfo>, QueryError> {
        unsupported()
    }

    async fn list_tables(&self, _schema: &str) -> Result<Vec<TableInfo>, QueryError> {
        unsupported()
    }

    async fn list_columns(
        &self,
        _schema: &str,
        _table: &str,
    ) -> Result<Vec<ColumnInfo>, QueryError> {
        unsupported()
    }

    async fn list_constraints(
        &self,
        _schema: &str,
        _table: &str,
    ) -> Result<Vec<ConstraintInfo>, QueryError> {
        unsupported()
    }

    async fn list_foreign_keys(
        &self,
        _schema: &str,
        _table: &str,
    ) -> Result<Vec<ForeignKeyInfo>, QueryError> {
        unsupported()
    }

    async fn list_indexes(
        &self,
        _schema: &str,
        _table: &str,
    ) -> Result<Vec<IndexInfo>, QueryError> {
        unsupported()
    }

    async fn list_triggers(
        &self,
        _schema: &str,
        _table: &str,
    ) -> Result<Vec<TriggerInfo>, QueryError> {
        unsupported()
    }

    async fn list_functions(&self, _schema: &str) -> Result<Vec<FunctionInfo>, QueryError> {
        unsupported()
    }

    async fn list_sequences(&self, _schema: &str) -> Result<Vec<SequenceInfo>, QueryError> {
        unsupported()
    }
}

/// A runtime that never runs tasks: the tests await session futures inline.
fn new_runtime() -> Arc<Runtime> {
    Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("tokio runtime"),
    )
}

fn wait_until(
    cx: &mut TestAppContext,
    panel: &Entity<ResultPanel>,
    condition: impl Fn(&ResultPanel) -> bool,
) {
    for _ in 0..10 {
        cx.run_until_parked();
        if panel.read_with(&*cx, |panel, _| condition(panel)) {
            return;
        }
    }
    panic!("result panel did not reach the expected state");
}

fn idle(panel: &ResultPanel) -> bool {
    panel.operation.is_none()
}

#[gpui::test]
async fn two_selects_open_two_result_tabs(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);
    let statements = vec![
        "SELECT * FROM alpha".to_string(),
        "SELECT * FROM beta".to_string(),
    ];

    panel.update(cx, |panel, cx| {
        panel.run_statements(statements, session.clone(), runtime.clone(), None, cx);
    });
    // Two statements also add the Output tab, which lists both.
    wait_until(cx, &panel, |panel| idle(panel) && panel.tabs.len() == 3);

    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.tabs[0].label, "SELECT alpha");
        assert_eq!(panel.tabs[1].label, "SELECT beta");
        assert!(matches!(panel.tabs[0].state, ResultState::Success { .. }));
        assert!(matches!(panel.tabs[1].state, ResultState::Success { .. }));
        assert!(matches!(panel.tabs[2].state, ResultState::Output(_)));
    });
}

#[gpui::test]
async fn insert_and_select_open_output_and_result_tabs(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);
    let statements = vec![
        "INSERT INTO alpha VALUES (1)".to_string(),
        "SELECT * FROM alpha".to_string(),
    ];

    panel.update(cx, |panel, cx| {
        panel.run_statements(statements, session.clone(), runtime.clone(), None, cx);
    });
    wait_until(cx, &panel, |panel| idle(panel) && panel.tabs.len() == 2);

    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.tabs[0].label, "SELECT alpha");
        match &panel.tabs[1].state {
            ResultState::Output(text) => {
                assert!(text.contains("1 rows affected"), "output was: {text}");
                assert!(text.contains("SELECT * FROM alpha"), "output was: {text}");
            }
            _ => panic!("expected the Output tab after the result tab"),
        }
    });
}

#[gpui::test]
async fn script_stops_at_failing_statement(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);
    let statements = vec![
        "SELECT * FROM alpha".to_string(),
        "bogus statement".to_string(),
        "SELECT * FROM gamma".to_string(),
    ];

    panel.update(cx, |panel, cx| {
        panel.run_statements(statements, session.clone(), runtime.clone(), None, cx);
    });
    wait_until(cx, &panel, |panel| idle(panel) && panel.tabs.len() == 3);

    assert_eq!(
        session.executed(),
        vec![
            "SELECT * FROM alpha".to_string(),
            "bogus statement".to_string()
        ]
    );
    panel.read_with(cx, |panel, _| match &panel.tabs[1].state {
        ResultState::Error(message) => {
            assert!(
                message.contains("Statement 2 of 3 failed"),
                "error was: {message}"
            );
            assert!(
                message.contains("Hint: check the statement"),
                "error was: {message}"
            );
        }
        _ => panic!("expected an error tab for the failing statement"),
    });
}

#[gpui::test]
async fn load_more_appends_rows_from_the_open_cursor(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    session.queue_fetch_page(vec![row(2)]);
    let panel = cx.new(ResultPanel::new);

    panel.update(cx, |panel, cx| {
        panel.run_statements(
            vec!["SELECT * FROM big_table".to_string()],
            session.clone(),
            runtime.clone(),
            None,
            cx,
        );
    });
    wait_until(cx, &panel, |panel| {
        idle(panel) && panel.cursor_owner.is_some()
    });

    panel.update(cx, |panel, cx| panel.load_more(cx));
    wait_until(cx, &panel, idle);

    panel.read_with(cx, |panel, _| match &panel.tabs[0].state {
        ResultState::Success { rows, .. } => assert_eq!(rows.len(), 2),
        ResultState::Loading => panic!("load more still loading"),
        ResultState::Error(message) => panic!("load more failed: {message}"),
        _ => panic!("expected the result grid after load more"),
    });
    assert!(panel.read_with(cx, |panel, _| panel.cursor_owner.is_none()));
}

#[gpui::test]
async fn schema_change_emits_event_once_after_create(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);
    let events = Arc::new(AtomicUsize::new(0));

    cx.update(|cx| {
        let events = events.clone();
        cx.subscribe(&panel, move |_panel, event: &ResultPanelEvent, _cx| {
            if matches!(event, ResultPanelEvent::SchemaChanged) {
                events.fetch_add(1, Ordering::SeqCst);
            }
        })
        .detach();
    });

    panel.update(cx, |panel, cx| {
        panel.run_statements(
            vec!["CREATE TABLE t (id int)".to_string()],
            session.clone(),
            runtime.clone(),
            None,
            cx,
        );
    });
    wait_until(cx, &panel, idle);
    wait_until(cx, &panel, |_| events.load(Ordering::SeqCst) == 1);
}
