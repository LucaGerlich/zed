use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use gpui::TestAppContext;
use project::{FakeFs, Project};
use workspace::{AppState, Workspace};

use pgblade_core::connection::ConnectionId;
use pgblade_core::data_edit::PlannedStatement;
use pgblade_core::driver::{ApplyError, ApplyErrorKind, DatabaseSession};
use pgblade_core::error::QueryError;
use pgblade_core::result::{CellValue, ColumnMeta, CursorToken, ExecutionOutcome, ResultSet};
use pgblade_core::schema::{
    ColumnInfo, DatabaseInfo, SchemaEntry, SchemaInfo, SchemaTree, TableEntry, TableInfo, TableKind,
};

use super::*;

const SCHEMA: &str = "public";
const TABLE: &str = "orders";

/// Scripted session for the editor. Each read returns two rows, and `has_more` says whether the
/// first page leaves a cursor open.
struct FakeSession {
    has_more: bool,
    executed: Mutex<Vec<String>>,
    closes: AtomicUsize,
}

impl FakeSession {
    fn new(has_more: bool) -> Arc<Self> {
        Arc::new(Self {
            has_more,
            executed: Mutex::new(Vec::new()),
            closes: AtomicUsize::new(0),
        })
    }

    fn executed(&self) -> Vec<String> {
        self.executed.lock().expect("executed lock").clone()
    }

    fn closes(&self) -> usize {
        self.closes.load(Ordering::SeqCst)
    }
}

fn columns() -> Vec<ColumnMeta> {
    vec![ColumnMeta {
        name: "id".to_string(),
        type_name: "int4".to_string(),
        nullable: false,
    }]
}

fn rows(values: &[i64]) -> Vec<Vec<CellValue>> {
    values
        .iter()
        .map(|&value| vec![CellValue::Integer(value)])
        .collect()
}

// Mirrors the trait's error type, which is large by design in pgblade-core.
#[allow(clippy::result_large_err)]
fn unsupported<T>() -> Result<T, QueryError> {
    Err(QueryError::Other {
        message: "not used by table data editor tests".to_string(),
    })
}

#[async_trait]
impl DatabaseSession for FakeSession {
    async fn execute(&self, _sql: &str) -> Result<ResultSet, QueryError> {
        unsupported()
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
        Ok(ExecutionOutcome::Rows {
            columns: columns(),
            rows: rows(&[1, 2]),
            has_more: self.has_more,
            cursor: self.has_more.then_some(CursorToken::new(7)),
            truncated: false,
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
                message: "not used by table data editor tests".to_string(),
            }),
        })
    }

    async fn fetch_more(
        &self,
        _cursor: CursorToken,
        _page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        Ok(ExecutionOutcome::Rows {
            columns: columns(),
            rows: rows(&[3]),
            has_more: false,
            cursor: None,
            truncated: false,
        })
    }

    async fn close_cursor(&self, _cursor: CursorToken) -> Result<(), QueryError> {
        self.closes.fetch_add(1, Ordering::SeqCst);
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
        unsupported()
    }

    fn server_version(&self) -> &str {
        "PostgreSQL 16 (fake)"
    }

    async fn list_databases(&self) -> Result<Vec<DatabaseInfo>, QueryError> {
        unsupported()
    }

    async fn load_schema_tree(&self) -> Result<SchemaTree, QueryError> {
        unsupported()
    }
}

fn column(name: &str, is_primary_key: bool, ordinal_position: i32) -> ColumnInfo {
    ColumnInfo {
        name: name.to_string(),
        data_type: "int4".to_string(),
        nullable: !is_primary_key,
        is_primary_key,
        default_value: None,
        ordinal_position,
    }
}

fn tree_with_table(columns: Vec<ColumnInfo>, kind: TableKind) -> SchemaTree {
    let table = TableEntry {
        info: TableInfo {
            schema: SCHEMA.to_string(),
            name: TABLE.to_string(),
            kind,
            row_estimate: None,
        },
        columns,
        constraints: Vec::new(),
        foreign_keys: Vec::new(),
        indexes: Vec::new(),
        triggers: Vec::new(),
    };
    let (tables, views) = match kind {
        TableKind::Table => (vec![table], Vec::new()),
        TableKind::View | TableKind::MaterializedView => (Vec::new(), vec![table]),
    };
    SchemaTree {
        schemas: vec![SchemaEntry {
            info: SchemaInfo {
                name: SCHEMA.to_string(),
                is_default: true,
            },
            tables,
            views,
            materialized_views: Vec::new(),
            functions: Vec::new(),
            sequences: Vec::new(),
        }],
    }
}

fn keyed_tree() -> SchemaTree {
    tree_with_table(
        vec![column("id", true, 1), column("status", false, 2)],
        TableKind::Table,
    )
}

fn qualified() -> String {
    qualified_table_name(SCHEMA, TABLE)
}

fn source(session: Arc<dyn DatabaseSession>, tree: Option<&SchemaTree>) -> EditorSource {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("tokio runtime"),
    );
    EditorSource {
        target: TableTarget {
            connection_id: ConnectionId::new(),
            schema: SCHEMA.to_string(),
            table: TABLE.to_string(),
        },
        connection_name: "local".to_string(),
        session,
        runtime,
        meta: TableMeta::for_table(tree, SCHEMA, TABLE),
    }
}

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        AppState::test(cx);
        editor::init(cx);
    });
}

#[test]
fn select_sql_wraps_the_filter_and_appends_the_order() {
    assert_eq!(
        select_sql("\"public\".\"orders\"", "status = 'open'", "id DESC"),
        "SELECT * FROM \"public\".\"orders\" WHERE (status = 'open') ORDER BY id DESC"
    );
}

#[test]
fn select_sql_drops_blank_filter_and_order() {
    assert_eq!(
        select_sql("\"public\".\"orders\"", "   ", ""),
        "SELECT * FROM \"public\".\"orders\""
    );
}

#[test]
fn table_without_primary_key_is_read_only() {
    let tree = tree_with_table(vec![column("status", false, 1)], TableKind::Table);
    let meta = TableMeta::for_table(Some(&tree), SCHEMA, TABLE);
    assert_eq!(meta.read_only_reason, Some(NO_PRIMARY_KEY));
    assert!(meta.primary_key.is_empty());
}

#[test]
fn table_with_primary_key_is_editable() {
    let meta = TableMeta::for_table(Some(&keyed_tree()), SCHEMA, TABLE);
    assert_eq!(meta.read_only_reason, None);
    assert_eq!(meta.primary_key, vec!["id".to_string()]);
    assert_eq!(meta.columns.len(), 2);
}

#[test]
fn views_are_read_only_even_with_a_key() {
    let tree = tree_with_table(vec![column("id", true, 1)], TableKind::View);
    let meta = TableMeta::for_table(Some(&tree), SCHEMA, TABLE);
    assert_eq!(meta.read_only_reason, Some(VIEW_READ_ONLY));
}

#[test]
fn missing_table_details_are_read_only() {
    let meta = TableMeta::for_table(None, SCHEMA, TABLE);
    assert_eq!(meta.read_only_reason, Some(DETAILS_MISSING));
}

#[test]
fn a_session_is_held_only_while_the_panel_returns_that_same_session() {
    let session: Arc<dyn DatabaseSession> = FakeSession::new(false);
    let other: Arc<dyn DatabaseSession> = FakeSession::new(false);
    assert!(holds_session(Some(&session), &session));
    assert!(!holds_session(Some(&other), &session));
    assert!(!holds_session(None, &session));
}

#[gpui::test]
async fn opening_loads_the_first_page(cx: &mut TestAppContext) {
    init_test(cx);
    let session = FakeSession::new(false);
    let tree = keyed_tree();
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        TableDataEditor::new(source(shared, Some(&tree)), None, window, cx)
    });
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    cx.run_until_parked();

    editor.read_with(cx, |editor, _| {
        let grid = editor.grid.as_ref().expect("grid after the first page");
        assert_eq!(grid.row_count(), 2);
        assert!(!editor.has_more);
    });
    assert_eq!(
        session.executed(),
        vec![format!("SELECT * FROM {}", qualified())]
    );
}

#[gpui::test]
async fn filter_reruns_the_query_with_the_wrapped_where(cx: &mut TestAppContext) {
    init_test(cx);
    let session = FakeSession::new(false);
    let tree = keyed_tree();
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        TableDataEditor::new(source(shared, Some(&tree)), None, window, cx)
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.where_editor.update(cx, |input, cx| {
            input.set_text("status = 'open'", window, cx);
        });
        editor.apply_inputs(cx);
    });
    cx.run_until_parked();

    assert_eq!(
        session.executed().last().cloned(),
        Some(select_sql(&qualified(), "status = 'open'", ""))
    );
    assert!(
        session
            .executed()
            .last()
            .is_some_and(|sql| sql.contains("WHERE (status = 'open')"))
    );
}

#[gpui::test]
async fn load_more_appends_the_next_page(cx: &mut TestAppContext) {
    init_test(cx);
    let session = FakeSession::new(true);
    let tree = keyed_tree();
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        TableDataEditor::new(source(shared, Some(&tree)), None, window, cx)
    });
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    cx.run_until_parked();
    editor.update_in(cx, |editor, _window, cx| editor.load_next_page(cx));
    cx.run_until_parked();

    editor.read_with(cx, |editor, _| {
        let grid = editor.grid.as_ref().expect("grid after load more");
        assert_eq!(grid.row_count(), 3);
        assert!(!editor.has_more);
    });
    assert_eq!(session.closes(), 0);
}

#[gpui::test]
async fn removing_the_tab_closes_the_cursor_it_left_open(cx: &mut TestAppContext) {
    init_test(cx);
    let session = FakeSession::new(true);
    let tree = keyed_tree();
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        TableDataEditor::new(source(shared, Some(&tree)), None, window, cx)
    });
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    cx.run_until_parked();
    assert_eq!(session.closes(), 0);

    editor.update_in(cx, |editor, _window, cx| editor.on_removed(cx));
    cx.run_until_parked();
    assert_eq!(session.closes(), 1);
}

#[gpui::test]
async fn reopening_a_table_focuses_its_existing_tab(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project.clone(), window, cx));
    let session: Arc<dyn DatabaseSession> = FakeSession::new(false);
    let tree = keyed_tree();
    let connection_id = ConnectionId::new();

    for _ in 0..2 {
        let mut source = source(session.clone(), Some(&tree));
        source.target.connection_id = connection_id;
        window
            .update(cx, |workspace, window, cx| {
                open_table_data_editor(workspace, source, None, window, cx);
            })
            .expect("workspace window");
        cx.run_until_parked();
    }

    let editors = window
        .read_with(cx, |workspace, cx| {
            workspace.items_of_type::<TableDataEditor>(cx).count()
        })
        .expect("workspace window");
    assert_eq!(editors, 1);
}

#[gpui::test]
async fn enter_in_the_filter_applies_it(cx: &mut TestAppContext) {
    init_test(cx);
    let session = FakeSession::new(false);
    let tree = keyed_tree();
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        TableDataEditor::new(source(shared, Some(&tree)), None, window, cx)
    });
    editor.update_in(cx, |editor, window, cx| {
        let input = editor.where_editor.clone();
        input.update(cx, |input, cx| {
            input.set_text("status = 'open'", window, cx)
        });
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(
        session.executed().last().cloned(),
        Some(select_sql(&qualified(), "status = 'open'", ""))
    );
}
