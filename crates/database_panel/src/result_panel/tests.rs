use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::channel::oneshot;
use gpui::{AppContext as _, Entity, TestAppContext};
use pgblade_core::data_edit::PlannedStatement;
use pgblade_core::driver::{ApplyError, ApplyErrorKind, DatabaseSession};
use pgblade_core::error::{PostgresErrorDetails, QueryError};
use pgblade_core::result::{CellValue, ColumnMeta, CursorToken, ExecutionOutcome, ResultSet};
use pgblade_core::schema::DatabaseInfo;

use crate::sql_error_position::ExplainMode;

use std::sync::Arc;

use pgblade_core::sql_split::leading_keyword;
use tokio::runtime::Runtime;

use super::apply_row_cap;
use super::generators::{delete_row_sql, row_predicate, table_name_sql, update_row_sql};
use super::{PAGE_SIZE, ResultPanel, ResultPanelEvent, ResultState};
use crate::copy_formats::sql_literal;
use crate::error_highlight::EditorRun;
use crate::{RunMode, statements_to_run};
use editor::{Editor, HighlightKey, MultiBufferOffset};
use gpui::Focusable as _;
use language::Buffer;
use ui::ActiveTheme as _;
use workspace::AppState;

const BIG_TABLE_ROWS: usize = 1_200;

/// Scripted session: `SELECT ... big` pages through a cursor, `INSERT`/`CREATE` return commands,
/// anything else fails with a syntax error.
#[derive(Default)]
struct FakeSession {
    executed: Mutex<Vec<String>>,
    /// Rows already delivered by the open cursor, or None when no cursor is open.
    cursor: Mutex<Option<usize>>,
    /// Token of the open cursor. Any other statement replaces it, as on the real connection.
    cursor_token: Mutex<Option<CursorToken>>,
    next_token: AtomicU64,
    /// Holds the next `execute_user` for this statement until the sender fires.
    execute_gate: Mutex<Option<(String, oneshot::Receiver<()>)>>,
    /// Holds the next `fetch_more` until the sender fires.
    fetch_gate: Mutex<Option<oneshot::Receiver<()>>>,
    closes: AtomicUsize,
}

impl FakeSession {
    fn executed(&self) -> Vec<String> {
        self.executed.lock().expect("executed lock").clone()
    }

    fn gate_execute(&self, sql: &str, gate: oneshot::Receiver<()>) {
        *self.execute_gate.lock().expect("execute gate lock") = Some((sql.to_string(), gate));
    }

    fn gate_fetch(&self, gate: oneshot::Receiver<()>) {
        *self.fetch_gate.lock().expect("fetch gate lock") = Some(gate);
    }

    fn closes(&self) -> usize {
        self.closes.load(Ordering::SeqCst)
    }

    fn issue_token(&self) -> CursorToken {
        CursorToken::new(self.next_token.fetch_add(1, Ordering::SeqCst))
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

/// Rows `delivered..` of the big table, at most `page_size`, and whether more follow.
fn big_table_page(delivered: usize, page_size: usize) -> (Vec<Vec<CellValue>>, bool) {
    let end = (delivered + page_size).min(BIG_TABLE_ROWS);
    let rows = (delivered..end).map(|value| row(value as i64)).collect();
    (rows, end < BIG_TABLE_ROWS)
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
    async fn execute(&self, sql: &str) -> Result<ResultSet, QueryError> {
        Ok(ResultSet {
            columns: column(),
            rows: vec![row(7)],
            total_rows: 1,
            truncated: sql.contains("capped"),
        })
    }

    async fn apply_changes(
        &self,
        _statements: Vec<PlannedStatement>,
    ) -> Result<Vec<u64>, ApplyError> {
        Err(ApplyError {
            statement_index: None,
            statement: String::new(),
            kind: ApplyErrorKind::Query(QueryError::Other {
                message: "not used by result panel tests".to_string(),
            }),
        })
    }

    async fn execute_user(
        &self,
        sql: &str,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        self.executed
            .lock()
            .expect("executed lock")
            .push(sql.to_string());
        // Any statement on the user connection replaces the open cursor.
        *self.cursor.lock().expect("cursor lock") = None;
        *self.cursor_token.lock().expect("token lock") = None;
        let gate = {
            let mut gate = self.execute_gate.lock().expect("execute gate lock");
            match gate.take() {
                Some((gated_sql, receiver)) if gated_sql == sql => Some(receiver),
                other => {
                    *gate = other;
                    None
                }
            }
        };
        if let Some(receiver) = gate {
            receiver.await.ok();
        }
        match leading_keyword(sql).unwrap_or_default().as_str() {
            "EXPLAIN" => Ok(ExecutionOutcome::Rows {
                columns: vec![ColumnMeta {
                    name: "QUERY PLAN".to_string(),
                    type_name: "text".to_string(),
                    nullable: true,
                }],
                rows: vec![vec![CellValue::Text("[]".to_string())]],
                has_more: false,
                cursor: None,
                truncated: false,
            }),
            "SELECT" if sql.contains("big") => {
                let (rows, has_more) = big_table_page(0, page_size);
                *self.cursor.lock().expect("cursor lock") = has_more.then_some(rows.len());
                let cursor = has_more.then(|| self.issue_token());
                *self.cursor_token.lock().expect("token lock") = cursor;
                Ok(ExecutionOutcome::Rows {
                    columns: column(),
                    rows,
                    has_more,
                    cursor,
                    truncated: false,
                })
            }
            "SELECT" => Ok(ExecutionOutcome::Rows {
                columns: column(),
                rows: vec![row(1)],
                has_more: false,
                cursor: None,
                truncated: false,
            }),
            "INSERT" => Ok(ExecutionOutcome::Command {
                rows_affected: Some(1),
            }),
            "UPDATE" => Ok(ExecutionOutcome::Rows {
                columns: column(),
                rows: vec![row(2)],
                has_more: false,
                cursor: None,
                truncated: false,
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

    async fn fetch_more(
        &self,
        token: CursorToken,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let gate = self.fetch_gate.lock().expect("fetch gate lock").take();
        if let Some(receiver) = gate {
            receiver.await.ok();
        }
        if *self.cursor_token.lock().expect("token lock") != Some(token) {
            return Err(QueryError::Other {
                message: "This result's cursor was replaced by another query".to_string(),
            });
        }
        let delivered = self.cursor.lock().expect("cursor lock").take();
        let Some(delivered) = delivered else {
            return Err(QueryError::Other {
                message: "no open result cursor".to_string(),
            });
        };
        let (rows, has_more) = big_table_page(delivered, page_size);
        *self.cursor.lock().expect("cursor lock") = has_more.then_some(delivered + rows.len());
        if !has_more {
            *self.cursor_token.lock().expect("token lock") = None;
        }
        Ok(ExecutionOutcome::Rows {
            columns: column(),
            rows,
            has_more,
            cursor: has_more.then_some(token),
            truncated: false,
        })
    }

    async fn close_cursor(&self, token: CursorToken) -> Result<(), QueryError> {
        let mut current = self.cursor_token.lock().expect("token lock");
        if *current != Some(token) {
            return Ok(());
        }
        *current = None;
        *self.cursor.lock().expect("cursor lock") = None;
        self.closes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn in_transaction(&self) -> bool {
        false
    }

    fn set_auto_commit(&self, _enabled: bool) {}

    async fn commit(&self) -> Result<(), QueryError> {
        Ok(())
    }

    async fn rollback(&self) -> Result<(), QueryError> {
        Ok(())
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

    async fn list_databases(&self) -> Result<Vec<DatabaseInfo>, QueryError> {
        unsupported()
    }

    async fn load_schema_tree(&self) -> Result<pgblade_core::schema::SchemaTree, QueryError> {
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
async fn second_script_run_replaces_the_output_tab(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);

    panel.update(cx, |panel, cx| {
        panel.run_statements(
            vec![
                "INSERT INTO alpha VALUES (1)".to_string(),
                "SELECT * FROM alpha".to_string(),
            ],
            session.clone(),
            runtime.clone(),
            None,
            cx,
        );
    });
    wait_until(cx, &panel, |panel| idle(panel) && panel.tabs.len() == 2);

    panel.update(cx, |panel, cx| {
        panel.run_statements(
            vec![
                "INSERT INTO beta VALUES (2)".to_string(),
                "INSERT INTO beta VALUES (3)".to_string(),
            ],
            session.clone(),
            runtime.clone(),
            None,
            cx,
        );
    });
    wait_until(cx, &panel, |panel| {
        idle(panel) && output_text(panel).is_some_and(|text| text.contains("beta"))
    });

    panel.read_with(cx, |panel, _| {
        let output_tabs: Vec<&super::ResultTab> = panel
            .tabs
            .iter()
            .filter(|tab| tab.label == "Output")
            .collect();
        assert_eq!(output_tabs.len(), 1, "expected a single Output tab");
        let text = output_text(panel).unwrap_or_default();
        assert!(!text.contains("alpha"), "output kept the first run: {text}");
        assert_eq!(panel.tabs[panel.active_tab].label, "Output");
    });
}

fn output_text(panel: &ResultPanel) -> Option<String> {
    panel.tabs.iter().find_map(|tab| match &tab.state {
        ResultState::Output(text) if tab.label == "Output" => Some(text.clone()),
        _ => None,
    })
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
async fn load_more_appends_next_page(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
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
        ResultState::Success { grid, .. } => assert_eq!(grid.row_count(), 2 * PAGE_SIZE),
        ResultState::Error(message) => panic!("load more failed: {message}"),
        _ => panic!("expected the result grid after load more"),
    });
    assert!(panel.read_with(cx, |panel, _| panel.cursor_owner.is_some()));
    assert_eq!(session.closes(), 0);
}

#[gpui::test]
async fn load_more_stops_at_row_cap_and_closes_cursor(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);
    panel.update(cx, |panel, _| panel.grid_row_cap = 700);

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
    wait_until(cx, &panel, |panel| idle(panel) && session.closes() == 1);
    cx.run_until_parked();
    assert_eq!(session.closes(), 1);

    panel.read_with(cx, |panel, _| {
        let tab = &panel.tabs[0];
        assert!(!tab.has_more);
        assert!(tab.grid_truncated);
        assert!(panel.cursor_owner.is_none());
        match &tab.state {
            ResultState::Success { grid, .. } => assert_eq!(grid.row_count(), 700),
            _ => panic!("expected the truncated result grid"),
        }
    });
}

#[gpui::test]
async fn load_all_stops_at_row_cap_when_the_server_is_exhausted(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);
    panel.update(cx, |panel, _| panel.grid_row_cap = 600);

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

    panel.update(cx, |panel, cx| panel.load_all(cx));
    // The fake's last chunk exhausts the table, so there is no open cursor to close.
    wait_until(cx, &panel, |panel| {
        idle(panel) && panel.tabs[0].grid_truncated
    });
    cx.run_until_parked();
    assert_eq!(session.closes(), 0);

    panel.read_with(cx, |panel, _| {
        let tab = &panel.tabs[0];
        assert!(!tab.has_more);
        match &tab.state {
            ResultState::Success { grid, .. } => assert_eq!(grid.row_count(), 600),
            _ => panic!("expected the truncated result grid"),
        }
    });
}

#[test]
fn apply_row_cap_reports_only_dropped_or_remaining_rows() {
    let mut rows = vec![row(1), row(2)];
    assert!(!apply_row_cap(&mut rows, 3, false));
    assert_eq!(rows.len(), 2);

    let mut rows = vec![row(1), row(2)];
    assert!(!apply_row_cap(&mut rows, 2, false));

    let mut rows = vec![row(1), row(2)];
    assert!(apply_row_cap(&mut rows, 2, true));

    let mut rows = vec![row(1), row(2), row(3)];
    assert!(apply_row_cap(&mut rows, 2, false));
    assert_eq!(rows.len(), 2);
}

#[gpui::test]
async fn performance_analysis_blocks_other_runs_until_it_finishes(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let (release, gate) = oneshot::channel();
    session.gate_execute("SELECT * FROM alpha", gate);
    let panel = cx.new(ResultPanel::new);

    panel.update(cx, |panel, cx| {
        panel.start_performance_analysis(
            "SELECT * FROM alpha".to_string(),
            session.clone(),
            runtime.clone(),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(panel.read_with(cx, |panel, _| panel.operation.is_some()));

    panel.update(cx, |panel, cx| {
        panel.run_statements(
            vec!["SELECT * FROM beta".to_string()],
            session.clone(),
            runtime.clone(),
            None,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(
        !session
            .executed()
            .contains(&"SELECT * FROM beta".to_string())
    );
    panel.read_with(cx, |panel, _| {
        let last = panel.tabs.last().expect("a busy tab");
        assert_eq!(last.label, "Busy");
    });

    release.send(()).ok();
    wait_until(cx, &panel, idle);
    panel.read_with(cx, |panel, _| {
        let analysis = panel
            .tabs
            .iter()
            .find(|tab| tab.label == "Perf Analysis")
            .expect("the analysis tab");
        assert!(matches!(analysis.state, ResultState::Ddl(_)));
    });

    panel.update(cx, |panel, cx| {
        panel.run_statements(
            vec!["SELECT * FROM beta".to_string()],
            session.clone(),
            runtime.clone(),
            None,
            cx,
        );
    });
    wait_until(cx, &panel, |panel| {
        idle(panel) && panel.tabs.iter().any(|tab| tab.label == "SELECT beta")
    });
    assert!(
        session
            .executed()
            .contains(&"SELECT * FROM beta".to_string())
    );
}

#[gpui::test]
async fn performance_analysis_is_refused_while_a_cursor_is_open(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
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

    panel.update(cx, |panel, cx| {
        panel.start_performance_analysis(
            "SELECT * FROM alpha".to_string(),
            session.clone(),
            runtime.clone(),
            cx,
        );
    });
    cx.run_until_parked();

    assert!(
        !session
            .executed()
            .contains(&"SELECT * FROM alpha".to_string())
    );
    assert_eq!(session.closes(), 0);
    panel.read_with(cx, |panel, _| {
        assert!(panel.operation.is_none());
        assert!(panel.cursor.is_some());
        assert!(panel.cursor_owner.is_some());
        assert_eq!(panel.tabs.last().expect("a busy tab").label, "Busy");
        assert!(!panel.tabs.iter().any(|tab| tab.label == "Perf Analysis"));
    });
}

#[gpui::test]
async fn cancel_between_samples_stops_the_remaining_samples(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let (release, gate) = oneshot::channel();
    session.gate_execute("SELECT * FROM alpha", gate);
    let panel = cx.new(ResultPanel::new);

    panel.update(cx, |panel, cx| {
        panel.start_performance_analysis(
            "SELECT * FROM alpha".to_string(),
            session.clone(),
            runtime.clone(),
            cx,
        );
    });
    // Sample 1 is held inside execute_user while the cancel arrives.
    cx.run_until_parked();
    panel.update(cx, |panel, cx| panel.cancel_active(cx));
    release.send(()).ok();
    wait_until(cx, &panel, idle);
    cx.run_until_parked();

    let samples_run = session
        .executed()
        .iter()
        .filter(|sql| sql.as_str() == "SELECT * FROM alpha")
        .count();
    assert_eq!(samples_run, 1);
    panel.read_with(cx, |panel, _| {
        let analysis = panel
            .tabs
            .iter()
            .find(|tab| tab.label == "Perf Analysis")
            .expect("the analysis tab");
        match &analysis.state {
            ResultState::Ddl(report) => {
                assert!(
                    report.contains("cancelled after 1 of 3 samples"),
                    "report was: {report}"
                )
            }
            _ => panic!("expected the analysis report"),
        }
    });
}

#[gpui::test]
async fn load_more_after_refresh_keeps_cursor_open(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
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

    panel.update(cx, |panel, cx| panel.refresh_current_tab(cx));
    wait_until(cx, &panel, |panel| {
        idle(panel) && panel.cursor_owner.is_some()
    });
    let closes_after_refresh = session.closes();

    panel.update(cx, |panel, cx| panel.load_more(cx));
    wait_until(cx, &panel, idle);

    assert_eq!(session.closes(), closes_after_refresh);
    panel.read_with(cx, |panel, _| match &panel.tabs[0].state {
        ResultState::Success { grid, .. } => assert_eq!(grid.row_count(), 2 * PAGE_SIZE),
        ResultState::Error(message) => panic!("load more failed: {message}"),
        _ => panic!("expected the result grid after load more"),
    });
}

#[gpui::test]
async fn refresh_of_write_statement_executes_nothing(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);

    panel.update(cx, |panel, cx| {
        panel.run_statements(
            vec!["UPDATE alpha SET id = 2 RETURNING id".to_string()],
            session.clone(),
            runtime.clone(),
            None,
            cx,
        );
    });
    wait_until(cx, &panel, idle);
    let executions_before_refresh = session.executed().len();

    panel.update(cx, |panel, cx| panel.refresh_current_tab(cx));
    wait_until(cx, &panel, idle);

    assert_eq!(session.executed().len(), executions_before_refresh);
    panel.read_with(cx, |panel, _| {
        let tab = panel
            .tabs
            .iter()
            .find(|tab| tab.label == "UPDATE")
            .expect("the update result tab");
        match &tab.state {
            ResultState::Output(message) => {
                assert_eq!(message, "Re-run this statement from the editor")
            }
            _ => panic!("expected the re-run notice"),
        }
    });
}

#[gpui::test]
async fn metadata_tab_marks_capped_results_as_truncated(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);

    panel.update(cx, |panel, cx| {
        panel.run_metadata_query(
            "SELECT capped".to_string(),
            None,
            session.clone(),
            runtime.clone(),
            cx,
        );
    });
    wait_until(cx, &panel, idle);
    panel.read_with(cx, |panel, _| assert!(panel.tabs[0].grid_truncated));

    panel.update(cx, |panel, cx| {
        panel.run_metadata_query(
            "SELECT small".to_string(),
            None,
            session.clone(),
            runtime.clone(),
            cx,
        );
    });
    wait_until(cx, &panel, idle);
    panel.read_with(cx, |panel, _| assert!(!panel.tabs[1].grid_truncated));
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
            if matches!(event, ResultPanelEvent::SchemaChanged(_)) {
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

#[gpui::test]
async fn cancel_stops_script_before_next_statement(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let (release, gate) = oneshot::channel();
    session.gate_execute("SELECT * FROM alpha", gate);
    let panel = cx.new(ResultPanel::new);
    let statements = vec![
        "SELECT * FROM alpha".to_string(),
        "SELECT * FROM beta".to_string(),
        "SELECT * FROM gamma".to_string(),
    ];

    panel.update(cx, |panel, cx| {
        panel.run_statements(statements, session.clone(), runtime.clone(), None, cx);
    });
    cx.run_until_parked();
    // Cancel is requested while statement 1 is still running.
    panel.update(cx, |panel, cx| panel.cancel_active(cx));
    release.send(()).ok();
    wait_until(cx, &panel, idle);

    assert_eq!(session.executed(), vec!["SELECT * FROM alpha".to_string()]);
    panel.read_with(cx, |panel, _| {
        assert!(panel.tabs.iter().any(|tab| {
            matches!(&tab.state, ResultState::Error(message) if message.contains("cancelled"))
        }));
    });
}

#[gpui::test]
async fn open_cursor_keeps_panel_busy_until_closed(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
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
    assert!(panel.read_with(cx, |panel, _| panel.is_busy_or_owns_cursor()));

    panel.update(cx, |panel, cx| panel.close_tab(0, cx));
    wait_until(cx, &panel, |_| session.closes() == 1);
    cx.run_until_parked();
    assert_eq!(session.closes(), 1);
    assert!(!panel.read_with(cx, |panel, _| panel.is_busy_or_owns_cursor()));
}

#[gpui::test]
async fn closing_owner_tab_closes_open_cursor(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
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

    panel.update(cx, |panel, cx| panel.close_tab(0, cx));
    wait_until(cx, &panel, |_| session.closes() == 1);
}

#[gpui::test]
async fn closing_owner_tab_during_load_more_closes_cursor(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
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

    let (release, gate) = oneshot::channel();
    session.gate_fetch(gate);
    panel.update(cx, |panel, cx| panel.load_more(cx));
    cx.run_until_parked();
    // The owning tab goes away while its page is still being fetched.
    panel.update(cx, |panel, cx| panel.close_tab(0, cx));
    release.send(()).ok();
    wait_until(cx, &panel, idle);
    wait_until(cx, &panel, |_| session.closes() == 1);
    cx.run_until_parked();
    assert_eq!(session.closes(), 1);
    panel.read_with(cx, |panel, _| assert!(panel.cursor_owner.is_none()));
}

#[gpui::test]
async fn explain_runs_on_user_connection(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let panel = cx.new(ResultPanel::new);
    let explain = "EXPLAIN (ANALYZE, FORMAT JSON) SELECT 1".to_string();

    panel.update(cx, |panel, cx| {
        panel.execute_explain(
            ExplainMode::Analyze,
            explain.clone(),
            session.clone(),
            runtime.clone(),
            None,
            cx,
        );
    });
    wait_until(cx, &panel, |panel| idle(panel) && panel.tabs.len() == 1);

    assert_eq!(session.executed(), vec![explain]);
    // No cursor was open before EXPLAIN, so nothing needed closing.
    assert_eq!(session.closes(), 0);
    panel.read_with(cx, |panel, _| {
        assert!(matches!(panel.tabs[0].state, ResultState::Explain(_)));
    });
}

#[gpui::test]
async fn cancel_after_paged_statement_closes_its_cursor(cx: &mut TestAppContext) {
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let (release, gate) = oneshot::channel();
    session.gate_execute("SELECT * FROM big_table", gate);
    let panel = cx.new(ResultPanel::new);
    let statements = vec![
        "SELECT * FROM big_table".to_string(),
        "SELECT * FROM beta".to_string(),
        "SELECT * FROM gamma".to_string(),
    ];

    panel.update(cx, |panel, cx| {
        panel.run_statements(statements, session.clone(), runtime.clone(), None, cx);
    });
    cx.run_until_parked();
    // Statement 1 returns a cursor with more rows; cancel is requested before statement 2 begins.
    panel.update(cx, |panel, cx| panel.cancel_active(cx));
    release.send(()).ok();
    wait_until(cx, &panel, idle);
    wait_until(cx, &panel, |_| session.closes() == 1);
    cx.run_until_parked();

    assert_eq!(
        session.executed(),
        vec!["SELECT * FROM big_table".to_string()]
    );
    assert_eq!(session.closes(), 1);
}

fn text_column(name: &str) -> ColumnMeta {
    ColumnMeta {
        name: name.to_string(),
        type_name: "text".to_string(),
        nullable: true,
    }
}

#[test]
fn text_with_quotes_and_comment_markers_is_one_safe_literal() {
    let value = "it's */ -- still text";
    let literal = sql_literal(&CellValue::Text(value.to_string()));
    assert_eq!(literal, "'it''s */ -- still text'");
    let inner = literal
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .expect("literal is single-quoted");
    assert_eq!(inner.replace("''", "'"), value);
}

#[test]
fn unsupported_values_become_bare_null_without_the_type_name() {
    let cell = CellValue::Unsupported {
        type_name: "evil */ DROP TABLE x; --".to_string(),
    };
    assert_eq!(sql_literal(&cell), "NULL");
}

#[test]
fn numeric_and_float_literals_are_quoted_only_when_needed() {
    assert_eq!(sql_literal(&CellValue::Integer(-7)), "-7");
    assert_eq!(sql_literal(&CellValue::Float(1.5)), "1.5");
    assert_eq!(sql_literal(&CellValue::Float(f64::NAN)), "'NaN'");
    assert_eq!(sql_literal(&CellValue::Float(f64::INFINITY)), "'Infinity'");
    assert_eq!(
        sql_literal(&CellValue::Float(f64::NEG_INFINITY)),
        "'-Infinity'"
    );
    assert_eq!(
        sql_literal(&CellValue::Numeric("-12.50".to_string())),
        "-12.50"
    );
    assert_eq!(sql_literal(&CellValue::Numeric("NaN".to_string())), "'NaN'");
    assert_eq!(sql_literal(&CellValue::Numeric("1e5".to_string())), "'1e5'");
}

#[test]
fn bytes_json_and_array_literals_are_escaped() {
    assert_eq!(
        sql_literal(&CellValue::Bytes(vec![0x0a, 0xff])),
        r"E'\\x0aff'::bytea"
    );
    assert_eq!(
        sql_literal(&CellValue::Json(r#"{"a":"it's"}"#.to_string())),
        r#"'{"a":"it''s"}'::jsonb"#
    );
    let items = vec![
        CellValue::Text("a\"b\\c".to_string()),
        CellValue::Null,
        CellValue::Integer(3),
        CellValue::Array(vec![CellValue::Boolean(true)]),
    ];
    assert_eq!(
        sql_literal(&CellValue::Array(items)),
        r#"E'{"a\\"b\\\\c",NULL,"3",{"true"}}'"#
    );
}

#[test]
fn where_clause_matches_json_and_bytes_and_notes_skipped_columns() {
    let columns = vec![
        text_column("id"),
        text_column("payload"),
        text_column("blob"),
        text_column("geo"),
    ];
    let row = vec![
        CellValue::Integer(1),
        CellValue::Json("{}".to_string()),
        CellValue::Bytes(vec![1]),
        CellValue::Unsupported {
            type_name: "geometry".to_string(),
        },
    ];
    assert_eq!(
        row_predicate(&columns, &row),
        r#"-- note: columns "geo" could not be matched exactly
    "id" = 1
    AND "payload"::text = '{}'
    AND "blob" = E'\\x01'::bytea"#
    );
}

#[test]
fn where_clause_leaves_out_column_names_that_contain_line_breaks() {
    let columns = vec![text_column("id"), text_column("bad\nDROP TABLE x; --")];
    let row = vec![
        CellValue::Integer(1),
        CellValue::Unsupported {
            type_name: "geometry".to_string(),
        },
    ];
    let predicate = row_predicate(&columns, &row);
    assert_eq!(
        predicate,
        "-- note: some columns could not be matched exactly\n    \"id\" = 1"
    );
    assert!(!predicate.contains("DROP"));
}

#[test]
fn where_clause_quotes_identifiers_and_matches_nulls() {
    let columns = vec![text_column("we\"ird"), text_column("empty")];
    let row = vec![CellValue::Text("x".to_string()), CellValue::Null];
    assert_eq!(
        row_predicate(&columns, &row),
        r#""we""ird" = 'x'
    AND "empty" IS NULL"#
    );
}

#[test]
fn where_clause_round_trips_hostile_values() {
    let columns = vec![text_column("name")];
    let row = vec![CellValue::Text("x' */ --".to_string())];
    assert_eq!(row_predicate(&columns, &row), r#""name" = 'x'' */ --'"#);
}

#[test]
fn row_without_identifying_columns_matches_nothing() {
    let columns = vec![text_column("geo")];
    let row = vec![CellValue::Unsupported {
        type_name: "geometry".to_string(),
    }];
    let sql = delete_row_sql("your_table", &columns, &row);
    assert!(sql.starts_with("DELETE FROM your_table"));
    assert!(sql.contains("FALSE"));
    assert!(!sql.contains("IS NULL"));
}

#[test]
fn generated_update_uses_quoted_identifiers_and_literals() {
    let columns = vec![text_column("id"), text_column("note")];
    let row = vec![CellValue::Integer(7), CellValue::Text("it's".to_string())];
    let table = table_name_sql(Some(&("pub".to_string(), "we\"ird".to_string())));
    assert_eq!(table, r#""pub"."we""ird""#);
    assert_eq!(
        update_row_sql(&table, &columns, &row),
        "UPDATE \"pub\".\"we\"\"ird\"\nSET\n    \"id\" = 7,\n    \"note\" = 'it''s'\nWHERE\n    \"id\" = 7\n    AND \"note\" = 'it''s';"
    );
}

#[test]
fn backslash_before_quote_cannot_close_the_literal() {
    let value = r"\' OR 1=1 --";
    assert_eq!(
        sql_literal(&CellValue::Text(value.to_string())),
        r"E'\\'' OR 1=1 --'"
    );
    assert_eq!(
        row_predicate(
            &[text_column("name")],
            &[CellValue::Text(value.to_string())]
        ),
        r#""name" = E'\\'' OR 1=1 --'"#
    );
}

#[test]
fn update_leaves_unsupported_columns_out_of_set() {
    let columns = vec![text_column("id"), text_column("geo")];
    let row = vec![
        CellValue::Integer(1),
        CellValue::Unsupported {
            type_name: "geometry".to_string(),
        },
    ];
    assert_eq!(
        update_row_sql("t", &columns, &row),
        "UPDATE t\nSET\n    \"id\" = 1\nWHERE\n    -- note: columns \"geo\" could not be matched exactly\n    \"id\" = 1;"
    );
}

#[test]
fn update_without_settable_columns_is_a_comment_only() {
    let columns = vec![text_column("geo")];
    let row = vec![CellValue::Unsupported {
        type_name: "geometry".to_string(),
    }];
    let sql = update_row_sql("t", &columns, &row);
    assert!(sql.starts_with("--"));
    assert!(!sql.contains("SET"));
}

#[test]
fn smart_label_names_the_table_after_multibyte_text() {
    assert_eq!(
        ResultPanel::smart_label("SELECT * FROM ǰtable"),
        "SELECT ǰtable"
    );
}

#[test]
fn smart_label_survives_emoji_before_from() {
    assert_eq!(
        ResultPanel::smart_label("select '😀' from 😀t"),
        "SELECT 😀t"
    );
}

#[test]
fn where_clause_matches_json_by_exact_text() {
    let columns = vec![text_column("payload")];
    let row = vec![CellValue::Json(r#"{"a": 1, "a": 1}"#.to_string())];
    assert_eq!(
        row_predicate(&columns, &row),
        r#""payload"::text = '{"a": 1, "a": 1}'"#
    );
}

fn integer_result_panel(cx: &mut TestAppContext, values: &[i64]) -> Entity<ResultPanel> {
    let panel = cx.new(ResultPanel::new);
    let rows: Vec<Vec<CellValue>> = values
        .iter()
        .map(|&value| vec![CellValue::Integer(value)])
        .collect();
    let columns = vec![ColumnMeta {
        name: "id".to_string(),
        type_name: "int4".to_string(),
        nullable: false,
    }];
    panel.update(cx, |panel, cx| panel.show_results(columns, rows, cx));
    panel
}

fn clipboard_text(cx: &mut TestAppContext) -> Option<String> {
    cx.read_from_clipboard().and_then(|item| item.text())
}

#[gpui::test]
fn cmd_c_copies_a_shift_click_range_in_sorted_order(cx: &mut TestAppContext) {
    let panel = integer_result_panel(cx, &[3, 1, 2, 9]);
    panel.update(cx, |panel, cx| {
        panel.sort_active_column(0, cx);
        panel.click_cell(0, 0, false, cx);
        panel.click_cell(1, 0, true, cx);
        panel.copy_selection(cx);
    });
    assert_eq!(clipboard_text(cx).as_deref(), Some("id\n1\n2\n3\n"));
}

#[gpui::test]
fn cmd_c_copies_only_the_value_of_a_single_cell(cx: &mut TestAppContext) {
    let panel = integer_result_panel(cx, &[3, 1, 2, 9]);
    panel.update(cx, |panel, cx| {
        panel.sort_active_column(0, cx);
        panel.click_cell(2, 0, false, cx);
        panel.copy_selection(cx);
    });
    assert_eq!(clipboard_text(cx).as_deref(), Some("2"));
}

#[gpui::test]
async fn failed_editor_statement_highlights_the_error_until_an_edit_or_next_run(
    cx: &mut TestAppContext,
) {
    init_editor_test(cx);
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let text = "SELECT 1;\nBOGUS nope;";
    let buffer = cx.new(|cx| Buffer::local(text, cx));
    let editor_window = cx.add_window({
        let buffer = buffer.clone();
        move |window, cx| Editor::for_buffer(buffer, None, window, cx)
    });
    let editor = editor_window.root(cx).expect("editor window has a root");
    let run = cx
        .update(|cx| EditorRun::new(&editor, cx))
        .expect("editor shows a single buffer");
    let panel = cx.new(ResultPanel::new);

    let failing = statements_to_run(text, None, 0, RunMode::Script, true);
    panel.update(cx, |panel, cx| {
        panel.run_editor_statements(failing, run.clone(), session.clone(), runtime.clone(), cx);
    });
    wait_until(cx, &panel, idle);

    // "BOGUS" starts at byte 10 of the buffer and the server reports position 1.
    let highlighted = editor.update(cx, |editor, cx| {
        let whole_buffer = editor.buffer().read(cx).snapshot(cx);
        let whole = whole_buffer.anchor_before(MultiBufferOffset(0))
            ..whole_buffer.anchor_after(MultiBufferOffset(text.len()));
        let snapshot = editor.display_snapshot(cx);
        let theme = cx.theme().clone();
        editor.background_highlights_in_range(whole, &snapshot, &theme)
    });
    assert_eq!(highlighted.len(), 1);
    let (range, _) = &highlighted[0];
    assert_eq!(range.start.row().0, 1);
    assert_eq!(range.start.column(), 0);
    assert_eq!(range.end.column(), "BOGUS".len() as u32);
    assert!(panel.read_with(cx, |panel, cx| {
        panel
            .error_highlight
            .as_ref()
            .is_some_and(|highlight| highlight.is_current(cx))
    }));

    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "-")], None, cx);
    });
    cx.run_until_parked();
    editor.read_with(cx, |editor, _| {
        assert!(!editor.has_background_highlights(HighlightKey::SqlErrorPosition));
    });
    panel.read_with(cx, |panel, _| assert!(panel.error_highlight.is_none()));
}

#[gpui::test]
async fn next_editor_run_clears_the_error_highlight(cx: &mut TestAppContext) {
    init_editor_test(cx);
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let text = "BOGUS nope;";
    let buffer = cx.new(|cx| Buffer::local(text, cx));
    let editor_window = cx.add_window({
        let buffer = buffer.clone();
        move |window, cx| Editor::for_buffer(buffer, None, window, cx)
    });
    let editor = editor_window.root(cx).expect("editor window has a root");
    let run = cx
        .update(|cx| EditorRun::new(&editor, cx))
        .expect("editor shows a single buffer");
    let panel = cx.new(ResultPanel::new);

    panel.update(cx, |panel, cx| {
        panel.run_editor_statements(
            statements_to_run(text, None, 0, RunMode::Script, true),
            run.clone(),
            session.clone(),
            runtime.clone(),
            cx,
        );
    });
    wait_until(cx, &panel, idle);
    editor.read_with(cx, |editor, _| {
        assert!(editor.has_background_highlights(HighlightKey::SqlErrorPosition));
    });

    panel.update(cx, |panel, cx| {
        panel.run_editor_statements(
            statements_to_run("SELECT 1", None, 0, RunMode::Script, true),
            run.clone(),
            session.clone(),
            runtime.clone(),
            cx,
        );
    });
    wait_until(cx, &panel, idle);
    cx.run_until_parked();
    editor.read_with(cx, |editor, _| {
        assert!(!editor.has_background_highlights(HighlightKey::SqlErrorPosition));
    });
}

fn init_editor_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        AppState::test(cx);
        editor::init(cx);
    });
}

#[gpui::test]
async fn go_to_error_selects_the_highlighted_range_until_the_buffer_changes(
    cx: &mut TestAppContext,
) {
    init_editor_test(cx);
    let runtime = new_runtime();
    let session = Arc::new(FakeSession::default());
    let text = "SELECT 1;\nBOGUS nope;";
    let buffer = cx.new(|cx| Buffer::local(text, cx));
    let editor_window = cx.add_window({
        let buffer = buffer.clone();
        move |window, cx| Editor::for_buffer(buffer, None, window, cx)
    });
    let editor = editor_window.root(cx).expect("editor window has a root");
    let run = cx
        .update(|cx| EditorRun::new(&editor, cx))
        .expect("editor shows a single buffer");
    let panel = cx.new(ResultPanel::new);
    panel.update(cx, |panel, cx| {
        panel.run_editor_statements(
            statements_to_run(text, None, 0, RunMode::Script, true),
            run.clone(),
            session.clone(),
            runtime.clone(),
            cx,
        );
    });
    wait_until(cx, &panel, idle);

    cx.update_window(editor_window.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| panel.go_to_error(window, cx));
    })
    .expect("editor window is open");
    let selected = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        let newest = editor.selections.newest::<language::Point>(&snapshot);
        (newest.start, newest.end)
    });
    assert_eq!(
        selected,
        (language::Point::new(1, 0), language::Point::new(1, 5))
    );
    let focused = cx
        .update_window(editor_window.into(), |_, window, cx| {
            editor.read(cx).focus_handle(cx).is_focused(window)
        })
        .expect("editor window is open");
    assert!(focused);

    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "-")], None, cx);
    });
    cx.run_until_parked();
    let before = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor
            .selections
            .newest::<language::Point>(&snapshot)
            .range()
    });
    cx.update_window(editor_window.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| panel.go_to_error(window, cx));
    })
    .expect("editor window is open");
    let after = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor
            .selections
            .newest::<language::Point>(&snapshot)
            .range()
    });
    assert_eq!(before, after);
}
