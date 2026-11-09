use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use async_trait::async_trait;
use gpui::{TestAppContext, VisualTestContext};
use project::{FakeFs, Project};
use workspace::{AppState, Workspace};

use pgblade_core::connection::{ConnectionId, Environment};
use pgblade_core::data_edit::{CellEdit, CellTarget, PlannedStatement, RowKey};
use pgblade_core::driver::{ApplyError, ApplyErrorKind, DatabaseSession};
use pgblade_core::error::QueryError;
use pgblade_core::result::{CellValue, ColumnMeta, CursorToken, ExecutionOutcome, ResultSet};
use pgblade_core::schema::{
    ColumnInfo, ConstraintInfo, ConstraintKind, DatabaseInfo, SchemaEntry, SchemaInfo, SchemaTree,
    TableEntry, TableInfo, TableKind,
};

use super::*;

const SCHEMA: &str = "public";
const TABLE: &str = "orders";

/// Scripted session that honors cursor tokens like the real connection: each statement replaces
/// the open cursor, and a token that is no longer open cannot fetch.
struct FakeSession {
    has_more: bool,
    executed: Mutex<Vec<String>>,
    cursor: Mutex<Option<CursorToken>>,
    next_token: AtomicU64,
    closes: AtomicUsize,
    applied: Mutex<Vec<Vec<String>>>,
    /// When set, `apply_changes` fails its first statement with this kind.
    apply_failure: Mutex<Option<ApplyErrorKind>>,
    /// Rows the next page returns instead of the default two, then cleared.
    queued_rows: Mutex<Option<Vec<Vec<CellValue>>>>,
}

impl FakeSession {
    fn new(has_more: bool) -> Arc<Self> {
        Arc::new(Self {
            has_more,
            executed: Mutex::new(Vec::new()),
            cursor: Mutex::new(None),
            next_token: AtomicU64::new(1),
            closes: AtomicUsize::new(0),
            applied: Mutex::new(Vec::new()),
            apply_failure: Mutex::new(None),
            queued_rows: Mutex::new(None),
        })
    }

    fn queue_rows(&self, rows: Vec<Vec<CellValue>>) {
        *self.queued_rows.lock().expect("queued lock") = Some(rows);
    }

    fn fail_apply_with(&self, kind: ApplyErrorKind) {
        *self.apply_failure.lock().expect("failure lock") = Some(kind);
    }

    fn executed(&self) -> Vec<String> {
        self.executed.lock().expect("executed lock").clone()
    }

    fn applied(&self) -> Vec<Vec<String>> {
        self.applied.lock().expect("applied lock").clone()
    }

    fn closes(&self) -> usize {
        self.closes.load(Ordering::SeqCst)
    }

    fn issue_token(&self) -> CursorToken {
        CursorToken::new(self.next_token.fetch_add(1, Ordering::SeqCst))
    }
}

fn columns() -> Vec<ColumnMeta> {
    vec![
        ColumnMeta {
            name: "id".to_string(),
            type_name: "int4".to_string(),
            nullable: false,
        },
        ColumnMeta {
            name: "status".to_string(),
            type_name: "text".to_string(),
            nullable: true,
        },
    ]
}

fn rows(values: &[i64]) -> Vec<Vec<CellValue>> {
    values
        .iter()
        .map(|&value| {
            vec![
                CellValue::Integer(value),
                CellValue::Text("open".to_string()),
            ]
        })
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
        let cursor = self.has_more.then(|| self.issue_token());
        *self.cursor.lock().expect("cursor lock") = cursor;
        let page = self
            .queued_rows
            .lock()
            .expect("queued lock")
            .take()
            .unwrap_or_else(|| rows(&[1, 2]));
        Ok(ExecutionOutcome::Rows {
            columns: columns(),
            rows: page,
            has_more: self.has_more,
            cursor,
            truncated: false,
        })
    }

    async fn apply_changes(
        &self,
        statements: Vec<PlannedStatement>,
    ) -> Result<Vec<u64>, ApplyError> {
        self.applied.lock().expect("applied lock").push(
            statements
                .iter()
                .map(|statement| statement.sql.clone())
                .collect(),
        );
        let failure = self.apply_failure.lock().expect("failure lock").clone();
        if let Some(kind) = failure {
            let first = statements.first().map(|statement| statement.sql.clone());
            return Err(ApplyError {
                statement_index: Some(0),
                statement: first.unwrap_or_default(),
                kind,
            });
        }
        Ok(statements
            .iter()
            .map(|statement| statement.expected_rows.unwrap_or(1))
            .collect())
    }

    async fn fetch_more(
        &self,
        token: CursorToken,
        _page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let mut cursor = self.cursor.lock().expect("cursor lock");
        if *cursor != Some(token) {
            return Err(QueryError::Other {
                message: "This result's cursor was replaced by another query".to_string(),
            });
        }
        *cursor = None;
        Ok(ExecutionOutcome::Rows {
            columns: columns(),
            rows: rows(&[3]),
            has_more: false,
            cursor: None,
            truncated: false,
        })
    }

    async fn close_cursor(&self, token: CursorToken) -> Result<(), QueryError> {
        let mut cursor = self.cursor.lock().expect("cursor lock");
        if *cursor != Some(token) {
            return Ok(());
        }
        *cursor = None;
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

fn tree_with_constraints(
    columns: Vec<ColumnInfo>,
    kind: TableKind,
    constraints: Vec<ConstraintInfo>,
) -> SchemaTree {
    let table = TableEntry {
        info: TableInfo {
            schema: SCHEMA.to_string(),
            name: TABLE.to_string(),
            kind,
            row_estimate: None,
        },
        columns,
        constraints,
        foreign_keys: Vec::new(),
        indexes: Vec::new(),
        triggers: Vec::new(),
    };
    let (tables, views, materialized_views) = match kind {
        TableKind::Table => (vec![table], Vec::new(), Vec::new()),
        TableKind::View => (Vec::new(), vec![table], Vec::new()),
        TableKind::MaterializedView => (Vec::new(), Vec::new(), vec![table]),
    };
    SchemaTree {
        schemas: vec![SchemaEntry {
            info: SchemaInfo {
                name: SCHEMA.to_string(),
                is_default: true,
            },
            tables,
            views,
            materialized_views,
            functions: Vec::new(),
            sequences: Vec::new(),
        }],
    }
}

fn tree_with_table(columns: Vec<ColumnInfo>, kind: TableKind) -> SchemaTree {
    tree_with_constraints(columns, kind, Vec::new())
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
        environment: Environment::Local,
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
fn composite_key_follows_the_constraint_order_not_the_column_order() {
    let tree = tree_with_constraints(
        vec![column("a", true, 1), column("b", true, 2)],
        TableKind::Table,
        vec![ConstraintInfo {
            name: "orders_pkey".to_string(),
            kind: ConstraintKind::PrimaryKey,
            columns: vec!["b".to_string(), "a".to_string()],
        }],
    );
    let meta = TableMeta::for_table(Some(&tree), SCHEMA, TABLE);
    assert_eq!(meta.primary_key, vec!["b".to_string(), "a".to_string()]);
    assert_eq!(meta.read_only_reason, None);
}

#[test]
fn views_are_read_only_even_with_a_key() {
    let tree = tree_with_table(vec![column("id", true, 1)], TableKind::View);
    let meta = TableMeta::for_table(Some(&tree), SCHEMA, TABLE);
    assert_eq!(meta.read_only_reason, Some(VIEW_READ_ONLY));
}

#[test]
fn materialized_views_are_read_only_even_with_a_key() {
    let tree = tree_with_table(vec![column("id", true, 1)], TableKind::MaterializedView);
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
async fn another_query_on_the_connection_makes_load_more_fail_with_a_clear_message(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    let session = FakeSession::new(true);
    let tree = keyed_tree();
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        TableDataEditor::new(source(shared, Some(&tree)), None, window, cx)
    });
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    cx.run_until_parked();

    // Another query on the same user connection replaces the editor's cursor.
    futures::executor::block_on(session.execute_user("SELECT 1", 500)).expect("other query");
    editor.update_in(cx, |editor, _window, cx| editor.load_next_page(cx));
    cx.run_until_parked();

    editor.read_with(cx, |editor, _| {
        let error = editor.error.clone().expect("load more reports an error");
        assert!(error.contains("replaced by another query"), "{error}");
        assert!(editor.cursor.get().is_none());
    });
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
async fn a_page_landing_after_the_tab_is_dropped_closes_its_cursor(cx: &mut TestAppContext) {
    init_test(cx);
    let session = FakeSession::new(true);
    let tree = keyed_tree();
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        TableDataEditor::new(source(shared, Some(&tree)), None, window, cx)
    });
    // The page is still in flight when the window, and with it the tab, goes away.
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    editor.update_in(cx, |_editor, window, _cx| window.remove_window());
    drop(editor);
    cx.run_until_parked();

    assert_eq!(session.executed().len(), 1);
    assert_eq!(session.closes(), 1);
}

#[gpui::test]
async fn a_second_apply_while_a_page_is_in_flight_is_ignored(cx: &mut TestAppContext) {
    init_test(cx);
    let session = FakeSession::new(false);
    let tree = keyed_tree();
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        TableDataEditor::new(source(shared, Some(&tree)), None, window, cx)
    });
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    cx.run_until_parked();

    assert_eq!(session.executed().len(), 1);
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
async fn the_same_table_on_two_connections_keeps_two_tabs(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project.clone(), window, cx));
    let session: Arc<dyn DatabaseSession> = FakeSession::new(false);
    let tree = keyed_tree();

    for _ in 0..2 {
        let source = source(session.clone(), Some(&tree));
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
    assert_eq!(editors, 2);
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

#[gpui::test]
async fn enter_in_the_order_input_applies_it(cx: &mut TestAppContext) {
    init_test(cx);
    let session = FakeSession::new(false);
    let tree = keyed_tree();
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        TableDataEditor::new(source(shared, Some(&tree)), None, window, cx)
    });
    editor.update_in(cx, |editor, window, cx| {
        let input = editor.order_editor.clone();
        input.update(cx, |input, cx| input.set_text("id DESC", window, cx));
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(
        session.executed().last().cloned(),
        Some(select_sql(&qualified(), "", "id DESC"))
    );
}

fn keyless_tree() -> SchemaTree {
    tree_with_table(
        vec![column("id", false, 1), column("status", false, 2)],
        TableKind::Table,
    )
}

fn orders_key(id: i64) -> RowKey {
    RowKey(vec![CellValue::Integer(id)])
}

async fn loaded_editor<'a>(
    cx: &'a mut TestAppContext,
    session: Arc<FakeSession>,
    tree: &SchemaTree,
    environment: Environment,
) -> (Entity<TableDataEditor>, &'a mut VisualTestContext) {
    init_test(cx);
    let shared: Arc<dyn DatabaseSession> = session;
    let mut source = source(shared, Some(tree));
    source.environment = environment;
    let (editor, cx) =
        cx.add_window_view(|window, cx| TableDataEditor::new(source, None, window, cx));
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    cx.run_until_parked();
    (editor, cx)
}

fn type_into_inline_edit(
    editor: &mut TableDataEditor,
    text: &str,
    window: &mut Window,
    cx: &mut Context<TableDataEditor>,
) {
    let input = editor.inline_edit_input().expect("an inline edit is open");
    input.update(cx, |input, cx| input.set_text(text, window, cx));
}

#[gpui::test]
async fn editing_a_cell_and_saving_sends_the_update(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        assert_eq!(editor.pending.change_count(), 1);
        editor.save(window, cx);
    });
    cx.run_until_parked();

    let applied = session.applied();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].len(), 1);
    assert!(applied[0][0].starts_with("UPDATE \"public\".\"orders\" SET \"status\" = 'closed'"));
    editor.read_with(cx, |editor, _| {
        assert!(editor.pending.is_empty());
        assert!(editor.failed_target.is_none());
    });
}

#[gpui::test]
async fn row_count_mismatch_keeps_changes_and_highlights_the_row(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.fail_apply_with(ApplyErrorKind::RowCountMismatch {
        expected: 1,
        actual: 0,
    });
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.save(window, cx);
    });
    cx.run_until_parked();

    editor.read_with(cx, |editor, _| {
        assert_eq!(editor.pending.change_count(), 1);
        assert_eq!(
            editor.failed_target,
            Some(CellTarget::Existing(orders_key(1)))
        );
        let message = editor.save_error.as_deref().expect("a save error");
        assert!(message.contains("refresh and retry"), "{message}");
    });
}

#[gpui::test]
async fn revert_all_clears_pending_changes(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.revert_all(cx);
        assert!(editor.pending.is_empty());
    });
    cx.run_until_parked();
    assert!(session.applied().is_empty());
}

#[gpui::test]
async fn deleting_a_row_and_saving_sends_the_delete(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_row(1, cx);
        editor.delete_selected_row(cx);
        assert_eq!(editor.pending.change_count(), 1);
        editor.save(window, cx);
    });
    cx.run_until_parked();

    let applied = session.applied();
    assert_eq!(applied.len(), 1);
    assert!(applied[0][0].starts_with("DELETE FROM \"public\".\"orders\""));
}

#[gpui::test]
async fn saving_on_a_production_connection_waits_for_confirmation(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) =
        loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Production).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.save(window, cx);
    });
    cx.run_until_parked();
    assert!(session.applied().is_empty());

    cx.simulate_prompt_answer("Execute");
    cx.run_until_parked();
    assert_eq!(session.applied().len(), 1);
}

#[gpui::test]
async fn cancelling_an_inline_edit_records_nothing(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.cancel_inline_edit(cx);
        assert!(editor.inline_edit.is_none());
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn editing_a_primary_key_shows_the_model_error_inline(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 0, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "9", window, cx);
        editor.commit_inline_edit(window, cx);
        assert!(editor.pending.is_empty());
        let message = editor.edit_message.as_deref().expect("an inline message");
        assert!(message.contains("Primary key"), "{message}");
    });
}

#[gpui::test]
async fn added_row_is_inserted_on_save(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.add_row(cx);
        assert_eq!(editor.grid.as_ref().map(DataGrid::row_count), Some(3));
        editor.select_cell(2, 0, cx);
        editor.edit_active_cell(CellEdit::Value("7".to_string()), cx);
        editor.select_cell(2, 1, cx);
        editor.edit_active_cell(CellEdit::Value("new".to_string()), cx);
        editor.save(window, cx);
    });
    cx.run_until_parked();

    let applied = session.applied();
    assert_eq!(applied.len(), 1);
    assert!(applied[0][0].starts_with("INSERT INTO \"public\".\"orders\""));
}

#[gpui::test]
async fn tables_without_a_primary_key_cannot_be_edited(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) =
        loaded_editor(cx, session.clone(), &keyless_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        assert!(editor.inline_edit.is_none());
        editor.add_row(cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn preview_shows_the_statements_without_running_them(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.preview_sql(window, cx);
        let preview = editor.preview_text(cx).expect("the preview is open");
        assert!(
            preview.contains("UPDATE \"public\".\"orders\""),
            "{preview}"
        );
    });
    cx.run_until_parked();
    assert!(session.applied().is_empty());
}

fn status_rows(status: CellValue) -> Vec<Vec<CellValue>> {
    vec![
        vec![CellValue::Integer(1), status],
        vec![CellValue::Integer(2), CellValue::Text("open".to_string())],
    ]
}

#[gpui::test]
async fn committing_an_untouched_null_cell_writes_nothing(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Null));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        editor.commit_inline_edit(window, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn an_array_cell_opens_as_its_array_literal_and_round_trips(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Array(vec![CellValue::Text(
        "a,b".to_string(),
    )])));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        let text = editor
            .inline_edit_input()
            .expect("an inline edit is open")
            .read(cx)
            .text(cx);
        assert_eq!(text, "{\"a,b\"}");
        editor.commit_inline_edit(window, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn restoring_the_original_text_leaves_no_pending_change(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        assert_eq!(editor.pending.change_count(), 1);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "open", window, cx);
        editor.commit_inline_edit(window, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn unsupported_cells_are_refused_inline(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Unsupported {
        type_name: "money".to_string(),
    }));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        assert!(editor.inline_edit.is_none());
        let message = editor.edit_message.as_deref().expect("a message");
        assert!(message.contains("cannot be edited"), "{message}");
    });
}

#[gpui::test]
async fn a_refresh_clears_the_selected_cell_instead_of_moving_the_edit(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    session.queue_rows(vec![
        vec![CellValue::Integer(2), CellValue::Text("open".to_string())],
        vec![CellValue::Integer(1), CellValue::Text("open".to_string())],
    ]);
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(1, 1, cx);
        editor.apply_inputs(cx);
    });
    cx.run_until_parked();
    editor.update_in(cx, |editor, _window, cx| {
        editor.edit_active_cell(CellEdit::Null, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn load_more_keeps_a_delete_on_the_same_row_key(cx: &mut TestAppContext) {
    let session = FakeSession::new(true);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_row(0, cx);
        editor.load_next_page(cx);
    });
    cx.run_until_parked();
    editor.update_in(cx, |editor, _window, cx| {
        editor.delete_selected_row(cx);
        assert_eq!(editor.pending.deletes(), &[orders_key(1)]);
    });
}

#[gpui::test]
async fn load_more_keeps_a_selected_insert_row(cx: &mut TestAppContext) {
    let session = FakeSession::new(true);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.add_row(cx);
        editor.load_next_page(cx);
    });
    cx.run_until_parked();
    editor.update_in(cx, |editor, _window, cx| {
        editor.delete_selected_row(cx);
        assert_eq!(editor.pending.inserts().count(), 0);
    });
}

#[gpui::test]
async fn a_save_reloads_the_page_and_keeps_edits_made_while_its_prompt_was_open(
    cx: &mut TestAppContext,
) {
    let session = FakeSession::new(false);
    let (editor, cx) =
        loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Production).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.save(window, cx);
    });
    cx.run_until_parked();
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(1, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "later", window, cx);
        editor.commit_inline_edit(window, cx);
    });
    cx.simulate_prompt_answer("Execute");
    cx.run_until_parked();

    assert_eq!(session.applied().len(), 1);
    assert!(
        session.executed().len() >= 2,
        "the page reloads after a save"
    );
    editor.read_with(cx, |editor, _| {
        assert_eq!(editor.pending.change_count(), 1);
        assert_eq!(
            editor.pending.updates().next().map(|(key, _)| key.clone()),
            Some(orders_key(2))
        );
    });
}

#[gpui::test]
async fn a_rolled_back_failure_blocks_saving_until_a_reload(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.fail_apply_with(ApplyErrorKind::RollbackFailed {
        cause: Box::new(ApplyErrorKind::RowCountMismatch {
            expected: 1,
            actual: 0,
        }),
        rollback: QueryError::Other {
            message: "connection lost".to_string(),
        },
    });
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.save(window, cx);
    });
    cx.run_until_parked();
    editor.update_in(cx, |editor, window, cx| {
        editor.save(window, cx);
    });
    cx.run_until_parked();

    assert_eq!(session.applied().len(), 1, "a second save must not run");
    editor.read_with(cx, |editor, _| {
        let message = editor.save_error.as_deref().expect("a save error");
        assert!(message.contains("uncertain"), "{message}");
        assert_eq!(editor.pending.change_count(), 1);
    });
}

#[gpui::test]
async fn reloading_with_pending_edits_asks_and_discard_drops_them(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.request_reload(window, cx);
    });
    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();

    assert_eq!(session.executed().len(), 2, "the page reloads");
    editor.read_with(cx, |editor, _| assert!(editor.pending.is_empty()));
}

#[gpui::test]
async fn cancelling_a_reload_keeps_pending_edits(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.request_reload(window, cx);
    });
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    assert_eq!(
        session.executed().len(),
        1,
        "a cancelled reload does not run"
    );
    editor.read_with(cx, |editor, _| assert_eq!(editor.pending.change_count(), 1));
}

#[gpui::test]
async fn deleting_a_row_with_cell_edits_says_they_were_dropped(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.delete_selected_row(cx);
        let message = editor.edit_message.as_deref().expect("a notice");
        assert!(message.contains("dropped"), "{message}");
    });
}

#[gpui::test]
async fn discarding_after_an_uncertain_save_reloads_and_clears_the_block(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.fail_apply_with(ApplyErrorKind::RollbackFailed {
        cause: Box::new(ApplyErrorKind::RowCountMismatch {
            expected: 1,
            actual: 0,
        }),
        rollback: QueryError::Other {
            message: "connection lost".to_string(),
        },
    });
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.save(window, cx);
    });
    cx.run_until_parked();
    editor.update_in(cx, |editor, window, cx| {
        editor.request_reload(window, cx);
    });
    // The prompt offers only Discard and Cancel, so the reload waits for Discard.
    cx.run_until_parked();
    assert_eq!(session.executed().len(), 1);
    editor.read_with(cx, |editor, _| assert_eq!(editor.pending.change_count(), 1));

    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();
    assert_eq!(session.executed().len(), 2, "Discard reloads the page");
    editor.read_with(cx, |editor, _| {
        assert!(editor.pending.is_empty());
        assert!(!editor.save_uncertain, "a reload clears the uncertainty");
    });
}

#[gpui::test]
async fn set_null_on_an_untouched_null_cell_changes_nothing(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Null));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Null, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn set_null_on_a_value_cell_records_null(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Null, cx);
        assert_eq!(editor.pending.change_count(), 1);
    });
}

#[gpui::test]
async fn set_null_on_an_original_null_clears_a_typed_edit(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Null));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "x", window, cx);
        editor.commit_inline_edit(window, cx);
        assert_eq!(editor.pending.change_count(), 1);
        editor.edit_active_cell(CellEdit::Null, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn set_null_on_an_unsupported_cell_is_refused(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Unsupported {
        type_name: "money".to_string(),
    }));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Null, cx);
        assert!(editor.pending.is_empty());
        let message = editor.edit_message.as_deref().expect("a message");
        assert!(message.contains("cannot be edited"), "{message}");
    });
}

#[gpui::test]
async fn set_default_on_an_untouched_added_cell_records_nothing(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.add_row(cx);
        editor.select_cell(2, 1, cx);
        editor.edit_active_cell(CellEdit::Default, cx);
        let id = editor
            .pending
            .inserts()
            .next()
            .map(|(id, _)| id)
            .expect("an insert row");
        assert!(
            editor
                .pending
                .edit_for(&CellTarget::Inserted(id), "status")
                .is_none()
        );
    });
}

#[gpui::test]
async fn edits_on_rows_that_left_the_page_are_counted(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        assert_eq!(editor.off_page_pending_rows(), 0);
    });
    session.queue_rows(vec![
        vec![CellValue::Integer(2), CellValue::Text("open".to_string())],
        vec![CellValue::Integer(3), CellValue::Text("open".to_string())],
    ]);
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    cx.run_until_parked();
    editor.read_with(cx, |editor, _| {
        assert_eq!(editor.pending.change_count(), 1);
        assert_eq!(editor.off_page_pending_rows(), 1);
    });
}
