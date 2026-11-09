use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt as _;

use gpui::*;
use tokio::runtime::Runtime;
use ui::prelude::*;
use ui::{
    Button, ButtonStyle, IconButton, IconName, IconSize, Label, LabelCommon, LabelSize,
    TableInteractionState, Tooltip,
};
use workspace::Workspace;
use workspace::dock::{DockPosition, Panel, PanelEvent};

use crate::cell_viewer::{CellViewerRequest, grid_cell_request};
use crate::copy_formats::{CopyFormat, sql_literal};
use crate::data_grid::{
    CellCallback, CellClick, CellMenuAction, CellMenuCallback, ColumnPointerCallback, DataGrid,
    GridCallback, SortSpec, TableOptions, copy_as_popover, render_table,
};
use crate::error_highlight::{self, EditorRun, ErrorHighlight};
use crate::export::{
    ExportFormat, ExportOutcome, ExportRequest, default_export_directory, export_popover,
    export_refusal, export_rows, suggested_file_name,
};
use crate::sql_error_position::{error_range, explain_error_in_user_text};
use crate::{
    CopySelection, PERFORMANCE_ITERATIONS, PERFORMANCE_PAGE_SIZE, PerformanceSample,
    StatementToRun, ViewCell, performance_report,
};
use pgblade_core::classifier::classify_sql;
use pgblade_core::driver::DatabaseSession;
use pgblade_core::error::QueryError;
use pgblade_core::query::QueryClassification;
use pgblade_core::result::{
    CellValue, ColumnMeta, CursorToken, ExecutionOutcome, METADATA_ROW_CAP, ResultSet,
};
use pgblade_core::sql_quote::{quote_identifier, string_literal};
use pgblade_core::sql_split::leading_keyword;

/// Rows requested per round trip for the first page and each "Load more".
pub(crate) const PAGE_SIZE: usize = 500;
/// Rows requested per round trip while "Load all" drains the cursor.
const LOAD_ALL_CHUNK_SIZE: usize = 5_000;
/// The grid holds at most this many rows; "Load all" stops here.
const MAX_GRID_ROWS: usize = 1_000_000;
const STATEMENT_PREVIEW_CHARS: usize = 80;
const OUTPUT_TAB_LABEL: &str = "Output";

actions!(database_result_panel, [ToggleFocus, ToggleDataMasking]);

/// Events emitted by the ResultPanel for cross-panel communication.
#[derive(Clone)]
pub enum ResultPanelEvent {
    /// A DDL query (CREATE, ALTER, DROP, TRUNCATE) completed successfully on
    /// this session, so the schema tree of its connection should be refreshed.
    SchemaChanged(Arc<dyn DatabaseSession>),
    /// The user asked to edit the source table of a result tab in its data editor.
    OpenDataEditor {
        session: Arc<dyn DatabaseSession>,
        schema: String,
        table: String,
    },
}

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<ResultPanel>(window, cx);
    });
}

#[derive(Clone)]
pub(crate) enum ResultState {
    Loading,
    Success {
        /// Shared rows and view state. Rendering and "Load more" never copy cell data.
        grid: DataGrid,
        duration_ms: u128,
    },
    Ddl(String),
    Output(String),
    Explain(String),
    Error(String),
    /// A finished export. The path is revealed in the file manager on request.
    Exported {
        rows: u64,
        path: PathBuf,
    },
}

/// Which connection a tab's query ran on, so a refresh re-runs it the same way.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueryOrigin {
    /// The user connection, paged through a server-side cursor.
    User,
    /// The metadata connection, capped at 5,000 rows and never paged.
    Metadata,
}

/// What an export needs from the connection, statement and table it starts from.
pub(crate) struct ExportJob {
    pub(crate) session: Arc<dyn DatabaseSession>,
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) sql: String,
    pub(crate) format: ExportFormat,
    pub(crate) source_table: Option<(String, String)>,
    pub(crate) directory: PathBuf,
}

/// The connection and table context shared by the statements of one run.
#[derive(Clone)]
struct QueryContext {
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    source_table: Option<(String, String)>,
    origin: QueryOrigin,
}

#[derive(Clone)]
pub(crate) struct ResultTab {
    pub(crate) id: u64,
    pub(crate) label: String,
    pub(crate) state: ResultState,
    /// The source table (schema, table_name) for row editing.
    source_table: Option<(String, String)>,
    /// The SQL that produced this tab's results (for refresh).
    sql: Option<String>,
    /// The session used to execute the query (for refresh).
    session: Option<Arc<dyn DatabaseSession>>,
    /// The runtime used to execute the query (for refresh).
    runtime: Option<Arc<Runtime>>,
    origin: QueryOrigin,
    /// The server holds rows beyond those in the grid.
    has_more: bool,
    /// The cursor that pages the rows beyond the grid, while `has_more` is set.
    cursor: Option<CursorToken>,
    /// The grid stopped at MAX_GRID_ROWS, so later rows were dropped.
    grid_truncated: bool,
    /// When true, this tab is pinned and won't be auto-closed or cleared.
    pinned: bool,
}

impl ResultTab {
    fn new(id: u64, label: String, state: ResultState) -> Self {
        Self {
            id,
            label,
            state,
            source_table: None,
            sql: None,
            session: None,
            runtime: None,
            origin: QueryOrigin::User,
            has_more: false,
            cursor: None,
            grid_truncated: false,
            pinned: false,
        }
    }

    fn with_query(mut self, sql: String, context: &QueryContext) -> Self {
        self.sql = Some(sql);
        self.session = Some(context.session.clone());
        self.runtime = Some(context.runtime.clone());
        self.source_table = context.source_table.clone();
        self.origin = context.origin;
        self
    }

    fn query_context(&self) -> Option<QueryContext> {
        Some(QueryContext {
            session: self.session.clone()?,
            runtime: self.runtime.clone()?,
            source_table: self.source_table.clone(),
            origin: self.origin,
        })
    }
}

/// The query holding the result panel. Only one runs at a time, so the open
/// cursor and the tab it feeds stay unambiguous.
struct ActiveOperation {
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    /// Only user-connection work can be cancelled through `DatabaseSession::cancel`.
    cancellable: bool,
    /// Set by `cancel_active`; a script checks it before starting each statement.
    cancel_requested: bool,
    /// Set by `cancel_active`; an export checks it between chunks.
    export_cancel: Option<Arc<AtomicBool>>,
    status: String,
}

pub struct ResultPanel {
    focus_handle: FocusHandle,
    active: bool,
    pub(crate) tabs: Vec<ResultTab>,
    active_tab: usize,
    /// The most rows a tab may hold. Tests lower it to exercise truncation.
    grid_row_cap: usize,
    /// Table interaction state for the ui::Table component.
    table_interaction: Entity<TableInteractionState>,
    /// Filter text for live row filtering.
    filter_text: String,
    /// When true, sensitive-looking columns are masked in the display.
    data_masking_enabled: bool,
    tab_id_counter: u64,
    /// The tab whose rows the open user-connection cursor feeds.
    cursor_owner: Option<u64>,
    /// The cursor this panel opened on the user connection and has not closed, if any.
    cursor: Option<CursorToken>,
    operation: Option<ActiveOperation>,
    /// Why the last copy or save did not produce text, shown in the footer.
    copy_error: Option<String>,
    /// Where the save dialog opens for an export from a result tab.
    export_directory: PathBuf,
    /// The server error most recently shown in an editor, cleared by the next run or edit.
    pub(crate) error_highlight: Option<ErrorHighlight>,
}

/// One statement of a script run, with the output log accumulated so far.
#[derive(Default)]
struct ScriptLog {
    lines: Vec<String>,
    ran_command: bool,
    schema_changed: bool,
}

struct Script {
    statements: Vec<StatementToRun>,
    context: QueryContext,
    editor_run: Option<EditorRun>,
}

/// Rows pulled from the cursor by "Load All", plus how the pull ended.
struct DrainedRows {
    rows: Vec<Vec<CellValue>>,
    has_more: bool,
    truncated: bool,
    error: Option<QueryError>,
}

impl ResultPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let table_interaction = cx.new(|cx| TableInteractionState::new(cx));
        Self {
            focus_handle: cx.focus_handle(),
            active: false,
            tabs: Vec::new(),
            active_tab: 0,
            grid_row_cap: MAX_GRID_ROWS,
            table_interaction,
            filter_text: String::new(),
            data_masking_enabled: false,
            tab_id_counter: 0,
            cursor_owner: None,
            cursor: None,
            operation: None,
            copy_error: None,
            export_directory: default_export_directory(None),
            error_highlight: None,
        }
    }

    /// Execute a SQL query using the given session and display results in a new tab.
    pub fn execute_query(
        &mut self,
        sql: String,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        cx: &mut Context<Self>,
    ) {
        self.execute_query_with_source(sql, session, runtime, None, cx);
    }

    /// Execute one statement on the user connection with an optional source table for inline editing.
    pub fn execute_query_with_source(
        &mut self,
        sql: String,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        source_table: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        self.run_statements(vec![sql], session, runtime, source_table, cx);
    }

    /// Run statements one after another on the user connection, stopping at the first failure.
    pub fn run_statements(
        &mut self,
        statements: Vec<String>,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        source_table: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        let statements = statements
            .into_iter()
            .map(|text| StatementToRun {
                text,
                buffer_range: None,
            })
            .collect();
        self.start_script(statements, None, session, runtime, source_table, cx);
    }

    pub(crate) fn run_editor_statements(
        &mut self,
        statements: Vec<StatementToRun>,
        editor_run: EditorRun,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        cx: &mut Context<Self>,
    ) {
        self.start_script(statements, Some(editor_run), session, runtime, None, cx);
    }

    fn start_script(
        &mut self,
        statements: Vec<StatementToRun>,
        editor_run: Option<EditorRun>,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        source_table: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        if statements.is_empty() {
            return;
        }
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        self.dismiss_error_highlight(cx);
        let context = QueryContext {
            session,
            runtime,
            source_table,
            origin: QueryOrigin::User,
        };
        let total = statements.len();
        self.reset_view();
        self.begin_operation(&context, true, format!("Running statement 1 of {total}"));
        cx.notify();

        let script = Script {
            statements,
            context,
            editor_run,
        };
        cx.spawn(async move |this, cx| {
            run_script(this, cx, script).await;
        })
        .detach();
    }

    /// Run a catalog or admin query on the metadata connection and show it in a new tab.
    pub fn run_metadata_query(
        &mut self,
        sql: String,
        label: Option<String>,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        cx: &mut Context<Self>,
    ) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let label = label.unwrap_or_else(|| Self::smart_label(&sql));
        let context = QueryContext {
            session,
            runtime,
            source_table: None,
            origin: QueryOrigin::Metadata,
        };
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        let tab =
            ResultTab::new(tab_id, label, ResultState::Loading).with_query(sql.clone(), &context);
        self.push_tab(tab);
        cx.notify();
        self.start_metadata_fetch(tab_id, sql, None, &context, cx);
    }

    /// Request cancellation of the running user-connection statement, if any.
    pub fn cancel_active(&mut self, cx: &mut Context<Self>) {
        let Some(operation) = self.operation.as_mut() else {
            return;
        };
        if !operation.cancellable {
            return;
        }
        operation.cancel_requested = true;
        if let Some(export_cancel) = &operation.export_cancel {
            export_cancel.store(true, Ordering::SeqCst);
        }
        let session = operation.session.clone();
        let runtime = operation.runtime.clone();
        cx.spawn(async move |_this, _cx| {
            if let Err(error) =
                run_on_runtime(&runtime, async move { session.cancel().await }).await
            {
                tracing::warn!(%error, "failed to cancel the running query");
            }
        })
        .detach();
    }

    /// Display pre-built result data directly without executing a query.
    pub fn show_results(
        &mut self,
        columns: Vec<ColumnMeta>,
        rows: Vec<Vec<CellValue>>,
        cx: &mut Context<Self>,
    ) {
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        let state = ResultState::Success {
            grid: DataGrid::new(columns, rows).with_masking(self.data_masking_enabled),
            duration_ms: 0,
        };
        self.push_tab(ResultTab::new(tab_id, "Results".to_string(), state));
        cx.notify();
    }

    /// True while a statement runs or the user connection may still hold a cursor this panel
    /// opened. Another statement on the user connection would replace that cursor.
    fn cancel_requested(&self) -> bool {
        self.operation
            .as_ref()
            .is_some_and(|operation| operation.cancel_requested)
    }

    pub(crate) fn is_busy_or_owns_cursor(&self) -> bool {
        self.operation.is_some() || self.cursor.is_some()
    }

    /// Display DDL text in the result panel.
    pub fn show_ddl(&mut self, ddl: String, cx: &mut Context<Self>) {
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        self.push_tab(ResultTab::new(
            tab_id,
            "DDL".to_string(),
            ResultState::Ddl(ddl),
        ));
        cx.notify();
    }

    /// Runs the performance analysis as a cancellable operation, so other runs are rejected
    /// until it finishes. The caller checks that the panel is idle before asking for confirmation.
    pub fn start_performance_analysis(
        &mut self,
        sql: String,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy_or_owns_cursor() {
            self.reject_busy(cx);
            return;
        }
        let context = QueryContext {
            session,
            runtime,
            source_table: None,
            origin: QueryOrigin::User,
        };
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        self.push_tab(ResultTab::new(
            tab_id,
            "Perf Analysis".to_string(),
            ResultState::Loading,
        ));
        self.begin_operation(
            &context,
            true,
            format!("Running performance analysis ({PERFORMANCE_ITERATIONS} iterations)..."),
        );
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let mut samples = Vec::with_capacity(PERFORMANCE_ITERATIONS);
            let mut failure = None;
            let mut cancelled = false;
            for _ in 0..PERFORMANCE_ITERATIONS {
                // A cancel requested during the previous sample stops the rest.
                if this
                    .read_with(cx, |panel, _| panel.cancel_requested())
                    .unwrap_or(true)
                {
                    cancelled = true;
                    break;
                }
                let outcome = run_on_runtime(
                    &runtime,
                    time_read_query(session.clone(), sql.clone()),
                )
                .await;
                match outcome {
                    Ok(sample) => samples.push(sample),
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            let report = match failure {
                Some(error) => format!(
                    "Performance analysis failed: {}",
                    format_query_error(&error)
                ),
                None => {
                    let report = performance_report(&sql, &samples);
                    if cancelled {
                        format!(
                            "Performance analysis cancelled after {} of {PERFORMANCE_ITERATIONS} samples.\n\n{report}",
                            samples.len()
                        )
                    } else {
                        report
                    }
                }
            };
            this.update(cx, |panel, cx| {
                panel.finish_performance_analysis(tab_id, report, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_performance_analysis(&mut self, tab_id: u64, report: String, cx: &mut Context<Self>) {
        self.end_operation(cx);
        self.set_tab_state(tab_id, ResultState::Ddl(report));
        cx.notify();
    }

    /// Execute an EXPLAIN ANALYZE query and display the formatted plan.
    pub(crate) fn execute_explain(
        &mut self,
        sql: String,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        source: Option<(EditorRun, StatementToRun)>,
        cx: &mut Context<Self>,
    ) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        self.dismiss_error_highlight(cx);
        let context = QueryContext {
            session,
            runtime,
            source_table: None,
            origin: QueryOrigin::User,
        };
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        self.push_tab(ResultTab::new(
            tab_id,
            "Explain".to_string(),
            ResultState::Loading,
        ));
        // Executing a statement on the user connection replaces any open cursor.
        self.cursor_owner = None;
        self.cursor = None;
        self.begin_operation(&context, true, "Running EXPLAIN ANALYZE...".to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let outcome = run_on_runtime(&runtime, async move {
                session.execute_user(&sql, PAGE_SIZE).await
            })
            .await;
            this.update(cx, |panel, cx| {
                panel.finish_explain(tab_id, outcome, source, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_explain(
        &mut self,
        tab_id: u64,
        outcome: Result<ExecutionOutcome, QueryError>,
        source: Option<(EditorRun, StatementToRun)>,
        cx: &mut Context<Self>,
    ) {
        let state = match outcome {
            Ok(ExecutionOutcome::Rows { rows, .. }) => {
                // The JSON plan is in the first column of the first row
                let plan_text = rows
                    .first()
                    .and_then(|row| row.first())
                    .map(|cell| cell.display())
                    .unwrap_or_else(|| "No plan available".to_string());
                ResultState::Explain(format_explain_plan(&plan_text))
            }
            Ok(ExecutionOutcome::Command { .. }) => {
                ResultState::Error("EXPLAIN returned no plan.".to_string())
            }
            Err(error) => {
                let error = explain_error_in_user_text(error);
                if let Some((editor_run, statement)) = source.as_ref() {
                    self.show_error_position(tab_id, Some(editor_run), statement, &error, cx);
                }
                ResultState::Error(format_query_error(&error))
            }
        };
        self.end_operation(cx);
        self.set_tab_state(tab_id, state);
        cx.notify();
    }

    /// Generate a concise, meaningful tab label from a SQL statement.
    fn smart_label(sql: &str) -> String {
        let trimmed = sql.trim();
        // ASCII-only uppercasing keeps byte offsets aligned with `trimmed`; full Unicode
        // uppercasing can change byte lengths (e.g. `ǰ`) and make the slice below panic.
        let upper = trimmed.to_ascii_uppercase();

        if upper.starts_with("SELECT") {
            // Try to extract table name after FROM
            if let Some(from_pos) = upper.find(" FROM ") {
                let after_from = &trimmed[from_pos + 6..];
                let table: String = after_from
                    .split_whitespace()
                    .next()
                    .unwrap_or("?")
                    .trim_matches('"')
                    .to_string();
                return format!("SELECT {table}");
            }
            return "SELECT".to_string();
        }
        if upper.starts_with("INSERT") {
            return "INSERT".to_string();
        }
        if upper.starts_with("UPDATE") {
            return "UPDATE".to_string();
        }
        if upper.starts_with("DELETE") {
            return "DELETE".to_string();
        }
        if upper.starts_with("EXPLAIN") {
            return "EXPLAIN".to_string();
        }
        if upper.starts_with("CREATE") {
            return "CREATE".to_string();
        }

        trimmed.chars().take(25).collect()
    }

    fn allocate_tab_id(&mut self) -> u64 {
        let tab_id = self.tab_id_counter;
        self.tab_id_counter += 1;
        tab_id
    }

    fn push_tab(&mut self, tab: ResultTab) {
        self.clear_active_selection();
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
    }

    fn reset_view(&mut self) {
        self.clear_active_selection();
        self.filter_text.clear();
    }

    /// Selection belongs to the active grid, so it is dropped whenever the active tab changes.
    fn clear_active_selection(&mut self) {
        if let Some(grid) = self.active_grid_mut() {
            grid.clear_selection();
        }
    }

    /// Makes `index` the active tab, dropping the selection of the tab being left.
    fn activate_tab(&mut self, index: usize) {
        self.clear_active_selection();
        self.active_tab = index;
    }

    fn active_grid(&self) -> Option<&DataGrid> {
        match &self.tabs.get(self.active_tab)?.state {
            ResultState::Success { grid, .. } => Some(grid),
            _ => None,
        }
    }

    fn active_grid_mut(&mut self) -> Option<&mut DataGrid> {
        match &mut self.tabs.get_mut(self.active_tab)?.state {
            ResultState::Success { grid, .. } => Some(grid),
            _ => None,
        }
    }

    fn tab_mut(&mut self, tab_id: u64) -> Option<&mut ResultTab> {
        self.tabs.iter_mut().find(|tab| tab.id == tab_id)
    }

    fn set_tab_state(&mut self, tab_id: u64, mut state: ResultState) {
        let previous = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| &tab.state);
        if let (
            ResultState::Success { grid, .. },
            Some(ResultState::Success { grid: previous, .. }),
        ) = (&mut state, previous)
        {
            grid.keep_widths_from(previous);
        }
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.state = state;
        }
    }

    fn begin_column_drag(&mut self, column: usize, pointer_x: Pixels, cx: &mut Context<Self>) {
        if let Some(grid) = self.active_grid_mut() {
            grid.begin_column_drag(column, pointer_x);
            cx.notify();
        }
    }

    fn resize_column(&mut self, column: usize, pointer_x: Pixels, cx: &mut Context<Self>) {
        if let Some(grid) = self.active_grid_mut() {
            grid.drag_column(column, pointer_x);
            cx.notify();
        }
    }

    fn fit_column(&mut self, column: usize, cx: &mut Context<Self>) {
        let filter = self.filter_text.clone();
        if let Some(grid) = self.active_grid_mut() {
            grid.fit_column(column, &filter);
            cx.notify();
        }
    }

    fn cursor_tab(&self) -> Option<&ResultTab> {
        let owner = self.cursor_owner?;
        self.tabs.iter().find(|tab| tab.id == owner)
    }

    fn tab_exists(&self, tab_id: u64) -> bool {
        self.tabs.iter().any(|tab| tab.id == tab_id)
    }

    /// Ends the running operation. When no live tab owns the user cursor, the cursor is
    /// closed so no driver transaction is left open. Closing an idle cursor is a no-op.
    fn end_operation(&mut self, cx: &mut Context<Self>) {
        let Some(operation) = self.operation.take() else {
            return;
        };
        let owner_alive = self
            .cursor_owner
            .is_some_and(|tab_id| self.tab_exists(tab_id));
        if owner_alive {
            return;
        }
        self.cursor_owner = None;
        let cursor = self.cursor.take();
        let ActiveOperation {
            session,
            runtime,
            cancellable,
            ..
        } = operation;
        let Some(token) = cursor.filter(|_| cancellable) else {
            return;
        };
        cx.spawn(async move |_this, _cx| {
            close_cursor(session, token, &runtime).await;
        })
        .detach();
    }

    fn begin_operation(&mut self, context: &QueryContext, cancellable: bool, status: String) {
        self.operation = Some(ActiveOperation {
            session: context.session.clone(),
            runtime: context.runtime.clone(),
            cancellable,
            cancel_requested: false,
            export_cancel: None,
            status,
        });
    }

    fn set_operation_status(&mut self, status: String) {
        if let Some(operation) = self.operation.as_mut() {
            operation.status = status;
        }
    }

    /// Called before each script statement: the statement's execute closes any previous cursor.
    /// Returns false when cancellation was requested, after recording a Cancelled tab.
    fn begin_statement(&mut self, number: usize, total: usize, cx: &mut Context<Self>) -> bool {
        self.cursor_owner = None;
        if self
            .operation
            .as_ref()
            .is_some_and(|op| op.cancel_requested)
        {
            // The cursor from the previous statement stays flagged open so end_operation closes it.
            self.open_error_tab(
                "Cancelled",
                format!("Script cancelled before statement {number} of {total}. Later statements did not run."),
                None,
                cx,
            );
            return false;
        }
        // The statement about to run replaces any cursor from the previous one.
        self.cursor = None;
        self.set_operation_status(format!("Running statement {number} of {total}"));
        cx.notify();
        true
    }

    fn reject_busy(&mut self, cx: &mut Context<Self>) {
        self.open_error_tab(
            "Busy",
            "Another query is still running. Cancel it before starting a new one.".to_string(),
            None,
            cx,
        );
    }

    fn open_error_tab(
        &mut self,
        label: &str,
        message: String,
        sql: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.add_error_tab(label, message, sql, cx);
    }

    fn add_error_tab(
        &mut self,
        label: &str,
        message: String,
        sql: Option<String>,
        cx: &mut Context<Self>,
    ) -> u64 {
        let tab_id = self.allocate_tab_id();
        let mut tab = ResultTab::new(tab_id, label.to_string(), ResultState::Error(message));
        tab.sql = sql;
        self.push_tab(tab);
        cx.notify();
        tab_id
    }

    // Deferred because an edit that triggers this may be running inside the highlighted editor.
    pub(crate) fn dismiss_error_highlight(&mut self, cx: &mut Context<Self>) {
        if let Some(highlight) = self.error_highlight.take() {
            cx.defer(move |cx| highlight.clear(cx));
        }
    }

    fn show_error_position(
        &mut self,
        tab_id: u64,
        editor_run: Option<&EditorRun>,
        statement: &StatementToRun,
        error: &QueryError,
        cx: &mut Context<Self>,
    ) {
        let (Some(editor_run), Some(buffer_range), Some(position)) = (
            editor_run,
            statement.buffer_range.as_ref(),
            error_position(error),
        ) else {
            return;
        };
        let Some(within_statement) = error_range(&statement.text, position) else {
            return;
        };
        let start = buffer_range.start + within_statement.start;
        let end = buffer_range.start + within_statement.end;
        self.dismiss_error_highlight(cx);
        self.error_highlight = error_highlight::show(editor_run, start..end, tab_id, cx);
    }

    fn go_to_error(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(highlight) = self.error_highlight.as_ref() else {
            return;
        };
        if highlight.is_current(cx) {
            highlight.reveal(window, cx);
        }
    }

    fn open_rows_tab(&mut self, tab: ResultTab) {
        if tab.has_more {
            self.cursor_owner = Some(tab.id);
            self.cursor = tab.cursor;
        }
        self.push_tab(tab);
    }

    fn finish_script(
        &mut self,
        log: ScriptLog,
        total: usize,
        session: Arc<dyn DatabaseSession>,
        cx: &mut Context<Self>,
    ) {
        self.end_operation(cx);
        if log.ran_command || total > 1 {
            self.show_script_output(log.lines.join("\n"));
        }
        if log.schema_changed {
            cx.emit(ResultPanelEvent::SchemaChanged(session));
        }
        cx.notify();
    }

    /// Shows the script log in the single Output tab, reusing it when a previous run created it.
    fn show_script_output(&mut self, output: String) {
        let state = ResultState::Output(output);
        match self
            .tabs
            .iter()
            .position(|tab| tab.label == OUTPUT_TAB_LABEL)
        {
            Some(index) => {
                let tab_id = self.tabs[index].id;
                self.set_tab_state(tab_id, state);
                self.activate_tab(index);
            }
            None => {
                let tab_id = self.allocate_tab_id();
                self.push_tab(ResultTab::new(tab_id, OUTPUT_TAB_LABEL.to_string(), state));
            }
        }
    }

    /// Close a tab's cursor on the user connection when that tab owns it.
    fn release_cursor_of(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if self.cursor_owner != Some(tab_id) {
            return;
        }
        self.cursor_owner = None;
        if self.operation.is_some() {
            return;
        }
        let Some(token) = self.cursor.take() else {
            return;
        };
        let Some(context) = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(ResultTab::query_context)
        else {
            return;
        };
        let QueryContext {
            session, runtime, ..
        } = context;
        cx.spawn(async move |_this, _cx| {
            close_cursor(session, token, &runtime).await;
        })
        .detach();
    }

    fn start_metadata_fetch(
        &mut self,
        tab_id: u64,
        sql: String,
        sort: Option<SortSpec>,
        context: &QueryContext,
        cx: &mut Context<Self>,
    ) {
        self.set_tab_state(tab_id, ResultState::Loading);
        self.begin_operation(context, false, "Running query...".to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let result = run_on_runtime(&runtime, async move { session.execute(&sql).await }).await;
            let elapsed = started.elapsed().as_millis();
            this.update(cx, |panel, cx| {
                panel.finish_metadata_fetch(tab_id, sort, result, elapsed, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_metadata_fetch(
        &mut self,
        tab_id: u64,
        sort: Option<SortSpec>,
        result: Result<ResultSet, QueryError>,
        elapsed_ms: u128,
        cx: &mut Context<Self>,
    ) {
        self.end_operation(cx);
        let truncated = result.as_ref().is_ok_and(|result_set| result_set.truncated);
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.grid_truncated = truncated;
        }
        let state = match result {
            Ok(result_set) => ResultState::Success {
                grid: DataGrid::new(result_set.columns, result_set.rows)
                    .with_masking(self.data_masking_enabled)
                    .with_sort(sort),
                duration_ms: elapsed_ms,
            },
            Err(error) => ResultState::Error(format_query_error(&error)),
        };
        self.set_tab_state(tab_id, state);
        cx.notify();
    }

    /// Re-execute the query that produced the current tab's results.
    fn refresh_current_tab(&mut self, cx: &mut Context<Self>) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Some(sql) = tab.sql.clone() else {
            return;
        };
        let Some(context) = tab.query_context() else {
            return;
        };
        let tab_id = tab.id;
        let sort = match &tab.state {
            ResultState::Success { grid, .. } => grid.sort_spec(),
            _ => None,
        };
        self.filter_text.clear();
        match context.origin {
            QueryOrigin::Metadata => self.start_metadata_fetch(tab_id, sql, sort, &context, cx),
            QueryOrigin::User => self.start_user_refresh(tab_id, sql, &context, cx),
        }
    }

    fn start_user_refresh(
        &mut self,
        tab_id: u64,
        sql: String,
        context: &QueryContext,
        cx: &mut Context<Self>,
    ) {
        // Re-running a write would repeat its side effects, so only reads are refreshed.
        if classify_sql(&sql) != QueryClassification::Read {
            self.set_tab_state(
                tab_id,
                ResultState::Output("Re-run this statement from the editor".to_string()),
            );
            cx.notify();
            return;
        }
        // Executing a statement on the user connection replaces any open cursor.
        self.cursor_owner = None;
        self.cursor = None;
        self.set_tab_state(tab_id, ResultState::Loading);
        self.begin_operation(context, true, "Refreshing...".to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let outcome = run_on_runtime(&runtime, async move {
                session.execute_user(&sql, PAGE_SIZE).await
            })
            .await;
            let elapsed = started.elapsed().as_millis();
            this.update(cx, |panel, cx| {
                panel.finish_refresh(tab_id, outcome, elapsed, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_refresh(
        &mut self,
        tab_id: u64,
        outcome: Result<ExecutionOutcome, QueryError>,
        elapsed_ms: u128,
        cx: &mut Context<Self>,
    ) {
        self.cursor_owner = None;
        // Only a successful page can leave a cursor open: every error, cancel included, makes the
        // session abort its cursor.
        self.cursor = cursor_after(&outcome);
        let state = match outcome {
            Ok(ExecutionOutcome::Rows {
                columns,
                rows,
                has_more,
                truncated,
                ..
            }) => {
                if has_more && self.tab_exists(tab_id) {
                    self.cursor_owner = Some(tab_id);
                }
                if let Some(tab) = self.tab_mut(tab_id) {
                    tab.has_more = has_more;
                    tab.grid_truncated = truncated;
                }
                ResultState::Success {
                    grid: DataGrid::new(columns, rows).with_masking(self.data_masking_enabled),
                    duration_ms: elapsed_ms,
                }
            }
            Ok(ExecutionOutcome::Command { rows_affected }) => {
                ResultState::Output(command_summary(rows_affected))
            }
            Err(error) => ResultState::Error(format_query_error(&error)),
        };
        self.end_operation(cx);
        self.set_tab_state(tab_id, state);
        cx.notify();
    }

    /// Exports the active tab's statement, re-run in full, to a file chosen in the save dialog.
    pub(crate) fn export_current_tab(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let (Some(sql), Some(context)) = (tab.sql.clone(), tab.query_context()) else {
            self.open_error_tab(
                "Export",
                "This result has no statement to export.".to_string(),
                None,
                cx,
            );
            return;
        };
        let job = ExportJob {
            session: context.session,
            runtime: context.runtime,
            sql,
            format,
            source_table: context.source_table,
            directory: self.export_directory.clone(),
        };
        self.start_export(job, cx);
    }

    pub(crate) fn set_export_directory(&mut self, directory: PathBuf) {
        self.export_directory = directory;
    }

    /// Asks for a save path, then exports. Only read statements are exported: a write would
    /// run its side effects again.
    pub(crate) fn start_export(&mut self, job: ExportJob, cx: &mut Context<Self>) {
        if let Some(message) = export_refusal(&job.sql) {
            self.open_error_tab("Export", message.to_string(), Some(job.sql), cx);
            return;
        }
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let suggested_name = suggested_file_name(job.source_table.as_ref(), job.format);
        let chosen = cx.prompt_for_new_path(&job.directory, Some(&suggested_name));
        cx.spawn(async move |this, cx| {
            let path = match chosen.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) => return,
                Ok(Err(error)) => {
                    this.update(cx, |panel, cx| {
                        panel.open_error_tab(
                            "Export",
                            format!("The save dialog failed: {error:#}"),
                            None,
                            cx,
                        );
                    })
                    .ok();
                    return;
                }
                Err(_) => return,
            };
            this.update(cx, |panel, cx| panel.begin_export(job, path, cx))
                .ok();
        })
        .detach();
    }

    fn begin_export(&mut self, job: ExportJob, path: PathBuf, cx: &mut Context<Self>) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let path = if path.extension().is_some() {
            path
        } else {
            path.with_extension(job.format.extension())
        };
        let context = QueryContext {
            session: job.session.clone(),
            runtime: job.runtime.clone(),
            source_table: job.source_table.clone(),
            origin: QueryOrigin::User,
        };
        self.supersede_cursor(&context, cx);
        let cancel = Arc::new(AtomicBool::new(false));
        self.begin_operation(&context, true, "Exporting...".to_string());
        if let Some(operation) = self.operation.as_mut() {
            operation.export_cancel = Some(Arc::clone(&cancel));
        }
        cx.notify();

        // The progress sender moves into the export, so the progress loop ends when it finishes.
        let (progress_sender, mut progress_receiver) = futures::channel::mpsc::unbounded::<u64>();
        let request = ExportRequest {
            sql: job.sql,
            format: job.format,
            source_table: job.source_table,
            path: path.clone(),
        };
        let session = job.session;
        let runtime = job.runtime;
        cx.spawn(async move |this, cx| {
            while let Some(rows) = progress_receiver.next().await {
                this.update(cx, |panel, cx| panel.set_export_progress(rows, cx))
                    .ok();
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let outcome = match run_on_runtime(&runtime, async move {
                Ok::<_, QueryError>(export_rows(session, request, cancel, progress_sender).await)
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(error) => Err(anyhow::Error::from(error)),
            };
            this.update(cx, |panel, cx| panel.finish_export(outcome, path, cx))
                .ok();
        })
        .detach();
    }

    fn set_export_progress(&mut self, rows: u64, cx: &mut Context<Self>) {
        self.set_operation_status(format!("Exported {rows} rows..."));
        cx.notify();
    }

    fn finish_export(
        &mut self,
        outcome: anyhow::Result<ExportOutcome>,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.end_operation(cx);
        match outcome {
            Ok(ExportOutcome::Written { rows }) => {
                let tab_id = self.allocate_tab_id();
                self.push_tab(ResultTab::new(
                    tab_id,
                    "Export".to_string(),
                    ResultState::Exported { rows, path },
                ));
                cx.notify();
            }
            Ok(ExportOutcome::Cancelled) => self.open_error_tab(
                "Export",
                "The export was cancelled and its partial file was deleted.".to_string(),
                None,
                cx,
            ),
            Err(error) => {
                self.open_error_tab("Export", format!("{error:#}"), None, cx);
            }
        }
    }

    /// An export replaces the open cursor like any statement. The tab that owned it can no
    /// longer load more rows, so it shows as finished. The cursor is closed through its owner's
    /// connection, or through the export's own when the owner tab is gone.
    fn supersede_cursor(&mut self, fallback: &QueryContext, cx: &mut Context<Self>) {
        let owner_id = self.cursor_owner.take();
        let owner_context = owner_id
            .and_then(|tab_id| self.tabs.iter().find(|tab| tab.id == tab_id))
            .and_then(ResultTab::query_context);
        if let Some(tab) = owner_id.and_then(|tab_id| self.tab_mut(tab_id)) {
            tab.has_more = false;
        }
        let Some(token) = self.cursor.take() else {
            return;
        };
        let QueryContext {
            session, runtime, ..
        } = owner_context.unwrap_or_else(|| fallback.clone());
        cx.spawn(async move |_this, _cx| {
            close_cursor(session, token, &runtime).await;
        })
        .detach();
    }

    /// Fetch the next page into the tab that owns the open cursor.
    fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let Some(tab) = self.cursor_tab() else {
            return;
        };
        let Some(context) = tab.query_context() else {
            return;
        };
        let Some(token) = self.cursor else {
            return;
        };
        let tab_id = tab.id;
        let previous = tab.state.clone();
        if !matches!(previous, ResultState::Success { .. }) {
            return;
        }
        self.set_tab_state(tab_id, ResultState::Loading);
        self.begin_operation(&context, true, "Loading more rows...".to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let outcome = run_on_runtime(&runtime, async move {
                session.fetch_more(token, PAGE_SIZE).await
            })
            .await;
            this.update(cx, |panel, cx| {
                panel.finish_load_more(tab_id, previous, outcome, context, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_load_more(
        &mut self,
        tab_id: u64,
        previous: ResultState,
        outcome: Result<ExecutionOutcome, QueryError>,
        context: QueryContext,
        cx: &mut Context<Self>,
    ) {
        let cursor = cursor_after(&outcome);
        match outcome {
            Ok(ExecutionOutcome::Rows { rows, has_more, .. }) => {
                let (state, cut_short) =
                    append_to_grid(previous, rows, self.grid_row_cap, has_more);
                self.set_tab_state(tab_id, state);
                let server_has_more = has_more && !cut_short;
                if let Some(tab) = self.tab_mut(tab_id) {
                    tab.has_more = server_has_more;
                    tab.grid_truncated = cut_short;
                }
                self.cursor = if server_has_more { cursor } else { None };
                self.cursor_owner = (server_has_more && self.tab_exists(tab_id)).then_some(tab_id);
                if let Some(token) = cursor.filter(|_| cut_short && has_more) {
                    let QueryContext {
                        session, runtime, ..
                    } = context;
                    cx.spawn(async move |_this, _cx| {
                        close_cursor(session, token, &runtime).await;
                    })
                    .detach();
                }
            }
            Err(QueryError::Cancelled) => {
                // The cursor's position is unknown after a cancel, so the tab offers a re-run instead.
                self.set_tab_state(tab_id, previous);
                self.cursor_owner = None;
                self.cursor = None;
            }
            Ok(ExecutionOutcome::Command { .. }) => {
                self.cursor_owner = None;
                self.cursor = None;
                self.set_tab_state(
                    tab_id,
                    ResultState::Error(
                        "Unexpected command result while fetching rows.".to_string(),
                    ),
                );
            }
            Err(error) => {
                self.cursor_owner = None;
                self.cursor = None;
                self.set_tab_state(tab_id, ResultState::Error(format_query_error(&error)));
            }
        }
        self.end_operation(cx);
        cx.notify();
    }

    /// Drain the open cursor into the tab that owns it, up to MAX_GRID_ROWS.
    fn load_all(&mut self, cx: &mut Context<Self>) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let Some(tab) = self.cursor_tab() else {
            return;
        };
        let Some(context) = tab.query_context() else {
            return;
        };
        let tab_id = tab.id;
        let ResultState::Success {
            mut grid,
            duration_ms,
        } = tab.state.clone()
        else {
            return;
        };
        self.set_tab_state(tab_id, ResultState::Loading);
        // The tab no longer holds the rows, so this moves them out instead of copying.
        let rows = grid.take_rows();
        self.begin_operation(&context, true, "Loading all rows...".to_string());
        cx.notify();

        let Some(token) = self.cursor else {
            return;
        };
        let session = context.session.clone();
        let runtime = context.runtime.clone();
        let row_cap = self.grid_row_cap;
        cx.spawn(async move |this, cx| {
            let drained = drain_cursor(session, token, runtime, rows, row_cap).await;
            this.update(cx, |panel, cx| {
                panel.finish_load_all(tab_id, grid, duration_ms, drained, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_load_all(
        &mut self,
        tab_id: u64,
        mut grid: DataGrid,
        duration_ms: u128,
        drained: DrainedRows,
        cx: &mut Context<Self>,
    ) {
        // Draining ends with the cursor closed: the server closes it after its last page, and the
        // session aborts it on any error, cancel included.
        self.cursor_owner = None;
        self.cursor = None;
        let DrainedRows {
            rows,
            has_more,
            truncated,
            error,
        } = drained;
        let state = match error {
            Some(QueryError::Cancelled) | None => {
                grid.replace_rows(rows);
                ResultState::Success { grid, duration_ms }
            }
            Some(error) => ResultState::Error(format_query_error(&error)),
        };
        self.set_tab_state(tab_id, state);
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.has_more = has_more;
            tab.grid_truncated = truncated;
        }
        self.end_operation(cx);
        cx.notify();
    }

    /// Close a tab by index. Pinned tabs are skipped.
    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if tab.pinned {
            return;
        }
        let tab_id = tab.id;
        self.release_cursor_of(tab_id, cx);
        self.clear_active_selection();
        self.tabs.remove(index);
        self.filter_text.clear();
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        cx.notify();
    }

    /// Clear all unpinned result tabs. Pinned tabs are retained.
    fn clear_all(&mut self, cx: &mut Context<Self>) {
        let closing: Vec<u64> = self
            .tabs
            .iter()
            .filter(|tab| !tab.pinned)
            .map(|tab| tab.id)
            .collect();
        for tab_id in closing {
            self.release_cursor_of(tab_id, cx);
        }
        self.clear_active_selection();
        self.tabs.retain(|tab| tab.pinned);
        self.filter_text.clear();
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        cx.notify();
    }

    /// Toggle data masking for sensitive columns in query results.
    fn toggle_data_masking(&mut self, cx: &mut Context<Self>) {
        self.data_masking_enabled = !self.data_masking_enabled;
        let enabled = self.data_masking_enabled;
        for tab in &mut self.tabs {
            if let ResultState::Success { grid, .. } = &mut tab.state {
                grid.set_masking(enabled);
            }
        }
        cx.notify();
    }

    /// Select a row by index for inline editing.
    /// `row_index` indexes the grid's rows, so the selection survives sorting and filtering.
    fn select_row(&mut self, row_index: usize, cx: &mut Context<Self>) {
        if let Some(grid) = self.active_grid_mut() {
            grid.toggle_selection(row_index);
        }
        cx.notify();
    }

    /// The request for the selected cell of the active result, read from the grid's full values.
    pub(crate) fn cell_viewer_request(&self) -> Result<CellViewerRequest, String> {
        let grid = self
            .active_grid()
            .ok_or_else(|| "Open a query result to view a cell".to_string())?;
        let (row_index, column_index) = grid
            .visible_selected_cell(&self.filter_text)
            .ok_or_else(|| "Select a cell first".to_string())?;
        grid_cell_request(grid, row_index, column_index)
    }

    fn sort_active_column(&mut self, column: usize, cx: &mut Context<Self>) {
        if let Some(grid) = self.active_grid_mut() {
            grid.toggle_sort(column);
        }
        cx.notify();
    }

    /// Generate an UPDATE statement for the selected row and open it in a new DDL tab.
    fn edit_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(origin) = self.tabs.get(self.active_tab) else {
            return;
        };
        let ResultState::Success { grid, .. } = &origin.state else {
            return;
        };
        let Some(row_index) = grid.visible_selection(&self.filter_text) else {
            return;
        };
        let Some(row) = grid.rows().get(row_index) else {
            return;
        };
        let sql = update_row_sql(
            &table_name_sql(origin.source_table.as_ref()),
            grid.columns(),
            row,
        );
        let text = format!(
            "-- Edit the values below and execute with Cmd+Enter\n\
             -- Original row #{}\n\
             -- (Also copied to clipboard)\n\n{sql}",
            row_index + 1
        );
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
        self.open_generated_tab(format!("Edit Row {}", row_index + 1), text);
        cx.notify();
    }

    /// Generate a DELETE statement for the selected row and open it in a new DDL tab.
    fn delete_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(origin) = self.tabs.get(self.active_tab) else {
            return;
        };
        let ResultState::Success { grid, .. } = &origin.state else {
            return;
        };
        let Some(row_index) = grid.visible_selection(&self.filter_text) else {
            return;
        };
        let Some(row) = grid.rows().get(row_index) else {
            return;
        };
        let sql = delete_row_sql(
            &table_name_sql(origin.source_table.as_ref()),
            grid.columns(),
            row,
        );
        let text = format!(
            "-- Review the DELETE below and execute with Cmd+Enter\n\
             -- Original row #{}\n\
             -- (Also copied to clipboard)\n\n{sql}",
            row_index + 1
        );
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
        self.open_generated_tab(format!("Delete Row {}", row_index + 1), text);
        cx.notify();
    }

    /// Opens generated SQL in a new DDL tab that keeps the active tab's table and connection.
    fn open_generated_tab(&mut self, label: String, text: String) {
        let Some(origin) = self.tabs.get(self.active_tab) else {
            return;
        };
        let source_table = origin.source_table.clone();
        let session = origin.session.clone();
        let runtime = origin.runtime.clone();
        let tab_id = self.allocate_tab_id();
        let mut tab = ResultTab::new(tab_id, label, ResultState::Ddl(text));
        tab.source_table = source_table;
        tab.session = session;
        tab.runtime = runtime;
        self.push_tab(tab);
    }

    /// The active tab's visible row indices, cached on the tab and refreshed when stale.
    fn refresh_active_visible_rows(&mut self) -> Arc<Vec<usize>> {
        let filter_text = &self.filter_text;
        match self.tabs.get_mut(self.active_tab).map(|tab| &mut tab.state) {
            Some(ResultState::Success { grid, .. }) => grid.refresh_visible_indices(filter_text),
            _ => Arc::default(),
        }
    }

    /// Columns and the visible (filtered and sorted) rows of the active grid, for the UPDATE and
    /// DELETE generators.
    fn active_visible_grid(&self) -> Option<(&[ColumnMeta], Vec<&Vec<CellValue>>)> {
        let grid = self.active_grid()?;
        Some((grid.columns(), grid.visible_rows(&self.filter_text)))
    }

    /// Cmd+C: the selected rows as TSV with a header, or the raw value of a single selected cell.
    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let outcome = match self.active_grid() {
            Some(grid) => grid.copy_selection_text(&self.filter_text, grid.row_count()),
            None => return,
        };
        self.finish_copy(outcome, cx);
    }

    /// "Copy as": the selected rows, or every visible row when nothing is selected.
    fn copy_as(&mut self, format: CopyFormat, column: Option<usize>, cx: &mut Context<Self>) {
        let outcome = match self
            .tabs
            .get(self.active_tab)
            .map(|tab| (&tab.state, &tab.source_table))
        {
            Some((ResultState::Success { grid, .. }, source_table)) => grid.copy_as_text(
                format,
                column,
                &self.filter_text,
                source_table.as_ref(),
                grid.row_count(),
            ),
            _ => return,
        };
        self.finish_copy(outcome, cx);
    }

    fn finish_copy(&mut self, outcome: anyhow::Result<Option<String>>, cx: &mut Context<Self>) {
        match outcome {
            Ok(Some(text)) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.copy_error = None;
            }
            Ok(None) => {}
            Err(error) => self.copy_error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    /// A click selects the cell. Shift-click extends the selection from its anchor instead.
    fn click_cell(
        &mut self,
        row_index: usize,
        column_index: usize,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        let filter = self.filter_text.clone();
        if let Some(grid) = self.active_grid_mut() {
            if shift {
                grid.extend_selection(row_index, column_index, &filter);
            } else {
                grid.select_cell(row_index, column_index);
            }
        }
        cx.notify();
    }

    /// A context-menu choice on a cell. A cell outside the selection becomes the selection, so the
    /// choice applies to it alone. Viewing always targets the clicked cell.
    fn cell_menu_action(
        &mut self,
        row_index: usize,
        column_index: usize,
        action: CellMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let filter = self.filter_text.clone();
        let keeps_selection = action != CellMenuAction::ViewValue
            && self
                .active_grid()
                .is_some_and(|grid| grid.is_cell_selected(row_index, column_index, &filter));
        if !keeps_selection {
            self.click_cell(row_index, column_index, false, cx);
        }
        match action {
            CellMenuAction::Copy => self.copy_selection(cx),
            CellMenuAction::CopyAs(format) => self.copy_as(format, Some(column_index), cx),
            CellMenuAction::ViewValue => window.dispatch_action(ViewCell.boxed_clone(), cx),
        }
    }

    /// Export the visible rows as CSV to a file in ~/Downloads.
    fn export_csv_to_file(&mut self, _cx: &mut Context<Self>) {
        self.save_visible_rows(CopyFormat::Csv, "csv", "CSV");
    }

    /// Export the visible rows as JSON to a file in ~/Downloads.
    fn export_json_to_file(&mut self, _cx: &mut Context<Self>) {
        self.save_visible_rows(CopyFormat::Json, "json", "JSON");
    }

    fn save_visible_rows(&mut self, format: CopyFormat, extension: &str, label: &str) {
        let outcome = match self.active_grid() {
            Some(grid) => grid.format_visible(format, &self.filter_text),
            None => return,
        };
        let content = match outcome {
            Ok(content) => content,
            Err(error) => {
                self.copy_error = Some(format!("{error:#}"));
                return;
            }
        };
        let filename = format!(
            "pgblade_export_{}.{extension}",
            chrono::Utc::now().format("%Y%m%d_%H%M%S")
        );
        let path = dirs::download_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            .join(&filename);

        match std::fs::write(&path, content) {
            Ok(_) => {
                self.copy_error = None;
                tracing::info!("Exported {label} to {}", path.display());
            }
            Err(error) => {
                self.copy_error = Some(format!("{label} export failed: {error}"));
            }
        }
    }

    /// Export the visible rows as UPDATE statements to clipboard.
    fn export_update(&self, cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };

        let mut sql =
            String::from("-- No source table info. Replace 'your_table' and add WHERE clause.\n\n");
        for row in rows {
            let sets = set_clauses(columns, row);
            if sets.is_empty() {
                continue;
            }
            sql.push_str(&format!(
                "UPDATE your_table SET\n{}\nWHERE /* condition */;\n\n",
                sets.join(",\n")
            ));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
    }

    /// Export the visible rows as DELETE statements to clipboard.
    fn export_delete(&self, cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };

        let mut sql = String::new();
        for row in rows {
            sql.push_str(&format!(
                "DELETE FROM your_table\nWHERE\n    {};\n\n",
                row_predicate(columns, row)
            ));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(30.))
            .items_center()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().tab_bar_background)
            .overflow_hidden()
            .children(self.tabs.iter().enumerate().map(|(i, tab)| {
                let is_active = i == self.active_tab;
                let is_pinned = tab.pinned;
                let bg = if is_active {
                    cx.theme().colors().tab_active_background
                } else {
                    cx.theme().colors().tab_inactive_background
                };
                let idx = i;
                // Truncate label to 25 chars for preview (Unicode-safe)
                let display_label: String = if tab.label.chars().count() > 25 {
                    let truncated: String = tab.label.chars().take(25).collect();
                    format!("{truncated}...")
                } else {
                    tab.label.clone()
                };

                h_flex()
                    .id(SharedString::from(format!("result-tab-{i}")))
                    .h_full()
                    .px_2()
                    .items_center()
                    .gap_1()
                    .bg(bg)
                    .cursor_pointer()
                    .when(is_active, |s| {
                        s.border_b_2().border_color(cx.theme().colors().text_accent)
                    })
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.activate_tab(idx);
                        cx.notify();
                    }))
                    .child(
                        Label::new(display_label)
                            .size(LabelSize::XSmall)
                            .color(if is_active {
                                Color::Default
                            } else {
                                Color::Muted
                            }),
                    )
                    .child(
                        IconButton::new(SharedString::from(format!("pin-tab-{i}")), IconName::Pin)
                            .icon_size(IconSize::XSmall)
                            .icon_color(if is_pinned {
                                Color::Accent
                            } else {
                                Color::Disabled
                            })
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text(if is_pinned {
                                "Unpin tab"
                            } else {
                                "Pin tab"
                            }))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if let Some(tab) = this.tabs.get_mut(idx) {
                                    tab.pinned = !tab.pinned;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        IconButton::new(
                            SharedString::from(format!("close-result-tab-{i}")),
                            IconName::XCircle,
                        )
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.listener(
                            move |this, _, _window, cx| {
                                this.close_tab(idx, cx);
                            },
                        )),
                    )
            }))
    }

    fn render_empty(&self, _cx: &Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::ListTree)
                            .size(IconSize::Medium)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("No query results")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("Execute a query with Cmd+Enter to see results here")
                            .size(LabelSize::XSmall)
                            .color(Color::Disabled),
                    ),
            )
    }

    /// Status line shown while a query runs, with Cancel for user-connection work.
    fn render_operation_bar(
        &self,
        operation: &ActiveOperation,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .h(px(30.))
            .px_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().tab_bar_background)
            .child(
                Icon::new(IconName::LoadCircle)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                Label::new(operation.status.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .when(operation.cancellable, |bar| {
                bar.child(
                    Button::new("cancel-query", "Cancel")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .on_click(cx.listener(|this, _, _window, cx| this.cancel_active(cx))),
                )
            })
    }

    fn render_loading(&self, _cx: &Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::LoadCircle)
                            .size(IconSize::Medium)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("Executing query...")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
    }

    fn render_error(&self, message: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let sql_preview = self
            .tabs
            .get(self.active_tab)
            .and_then(|tab| tab.sql.as_ref())
            .map(|s| {
                let preview: String = s.chars().take(200).collect();
                if s.len() > 200 {
                    format!("{preview}...")
                } else {
                    preview
                }
            });

        let suggestion = if message.contains("42P01") {
            Some("Table not found. Check the table name and schema.")
        } else if message.contains("42703") {
            Some("Column not found. Check column names.")
        } else if message.contains("42601") {
            Some("Syntax error. Check your SQL syntax.")
        } else if message.contains("28P01") || message.contains("authentication") {
            Some("Authentication failed. Check username and password.")
        } else if message.contains("08") {
            Some("Connection issue. The database may be unreachable.")
        } else if message.contains("23505") {
            Some("Unique constraint violation. A duplicate value exists.")
        } else if message.contains("23503") {
            Some("Foreign key violation. Referenced record doesn't exist.")
        } else {
            None
        };

        let error_text = message.to_string();
        let can_go_to_error = self.tabs.get(self.active_tab).is_some_and(|tab| {
            self.error_highlight
                .as_ref()
                .is_some_and(|highlight| highlight.tab_id == tab.id && highlight.is_current(cx))
        });

        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(IconName::XCircle)
                            .size(IconSize::Small)
                            .color(Color::Error),
                    )
                    .child(
                        Label::new("Query Error")
                            .size(LabelSize::Default)
                            .weight(FontWeight::SEMIBOLD)
                            .color(Color::Error),
                    ),
            )
            .child(
                div()
                    .p_2()
                    .rounded_sm()
                    .bg(cx.theme().colors().surface_background)
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        Label::new(message.to_string())
                            .size(LabelSize::Small)
                            .color(Color::Default),
                    ),
            )
            .children(suggestion.map(|s| {
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(IconName::Info)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(Label::new(s).size(LabelSize::XSmall).color(Color::Muted))
            }))
            .children(sql_preview.map(|sql| {
                div()
                    .mt_1()
                    .p_2()
                    .rounded_sm()
                    .bg(cx.theme().colors().editor_background)
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .child(Label::new(sql).size(LabelSize::XSmall).color(Color::Muted))
            }))
            .child(
                h_flex()
                    .mt_1()
                    .gap_1()
                    .child(
                        Button::new("copy-error", "Copy Error")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click({
                                let err = error_text.clone();
                                cx.listener(move |_this, _, _window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(err.clone()));
                                })
                            }),
                    )
                    .when(can_go_to_error, |row| {
                        row.child(
                            Button::new("go-to-error", "Go to error")
                                .style(ButtonStyle::Subtle)
                                .label_size(LabelSize::XSmall)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.go_to_error(window, cx);
                                })),
                        )
                    }),
            )
    }

    fn render_ddl(&self, ddl: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let _ddl_text = ddl.to_string();
        v_flex()
            .size_full()
            .overflow_hidden()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .h(px(30.))
                    .px_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().title_bar_background)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Icon::new(IconName::FileCode)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new("Table DDL")
                                    .size(LabelSize::Small)
                                    .weight(FontWeight::SEMIBOLD),
                            ),
                    )
                    .child(
                        IconButton::new("copy-ddl", IconName::Copy)
                            .icon_size(IconSize::XSmall)
                            .icon_color(Color::Muted)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Copy DDL"))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if let Some(tab) = this.tabs.get(this.active_tab)
                                    && let ResultState::Ddl(ref ddl) = tab.state
                                {
                                    cx.write_to_clipboard(ClipboardItem::new_string(ddl.clone()));
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .id("ddl-scroll-container")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .child(
                        div()
                            .text_xs()
                            .font_family("monospace")
                            .text_color(cx.theme().colors().text)
                            .whitespace_nowrap()
                            .child(ddl.to_string()),
                    ),
            )
    }

    fn render_explain(&self, plan: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let plan_owned = plan.to_string();
        v_flex()
            .size_full()
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(30.))
                    .px_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().title_bar_background)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Icon::new(IconName::PlayFilled)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new("Query Execution Plan")
                                    .size(LabelSize::Small)
                                    .weight(FontWeight::SEMIBOLD),
                            ),
                    )
                    .child(
                        IconButton::new("copy-plan", IconName::Copy)
                            .icon_size(IconSize::XSmall)
                            .icon_color(Color::Muted)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Copy Plan"))
                            .on_click(cx.listener(move |_this, _, _window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    plan_owned.clone(),
                                ));
                            })),
                    ),
            )
            .child(
                div()
                    .id("explain-scroll-container")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .child(
                        div()
                            .text_xs()
                            .font_family("monospace")
                            .text_color(cx.theme().colors().text)
                            .whitespace_nowrap()
                            .child(plan.to_string()),
                    ),
            )
    }

    /// Render the filter bar shown above the table when filter is active.
    fn render_filter_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(24.))
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().surface_background)
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(if self.filter_text.is_empty() {
                        cx.theme().colors().text_disabled
                    } else {
                        cx.theme().colors().text
                    })
                    .child(if self.filter_text.is_empty() {
                        "Type to filter rows...".to_string()
                    } else {
                        self.filter_text.clone()
                    }),
            )
            .when(!self.filter_text.is_empty(), |el| {
                el.child(
                    IconButton::new("clear-filter", IconName::XCircle)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("Clear filter (Escape)"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.filter_text.clear();
                            cx.notify();
                        })),
                )
            })
    }

    fn render_results(
        &self,
        grid: &DataGrid,
        visible: Arc<Vec<usize>>,
        duration_ms: u128,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let visible_count = visible.len();
        let this = cx.entity().downgrade();
        let on_sort: GridCallback = {
            let this = this.clone();
            Rc::new(move |column: usize, _window: &mut Window, cx: &mut App| {
                this.update(cx, |panel, cx| panel.sort_active_column(column, cx))
                    .ok();
            })
        };
        let on_begin_column_drag: ColumnPointerCallback = {
            let this = this.clone();
            Rc::new(
                move |column: usize, pointer_x: Pixels, _window: &mut Window, cx: &mut App| {
                    this.update(cx, |panel, cx| {
                        panel.begin_column_drag(column, pointer_x, cx)
                    })
                    .ok();
                },
            )
        };
        let on_resize_column: ColumnPointerCallback = {
            let this = this.clone();
            Rc::new(
                move |column: usize, pointer_x: Pixels, _window: &mut Window, cx: &mut App| {
                    this.update(cx, |panel, cx| panel.resize_column(column, pointer_x, cx))
                        .ok();
                },
            )
        };
        let on_fit_column: GridCallback = {
            let this = this.clone();
            Rc::new(move |column: usize, _window: &mut Window, cx: &mut App| {
                this.update(cx, |panel, cx| panel.fit_column(column, cx))
                    .ok();
            })
        };
        let on_cell_click: CellCallback = {
            let this = this.clone();
            Rc::new(
                move |row_index: usize,
                      column_index: usize,
                      click: CellClick,
                      _window: &mut Window,
                      cx: &mut App| {
                    this.update(cx, |panel, cx| {
                        panel.click_cell(row_index, column_index, click.shift, cx)
                    })
                    .ok();
                },
            )
        };
        let on_cell_menu: CellMenuCallback = {
            let this = this.clone();
            Rc::new(
                move |row_index: usize,
                      column_index: usize,
                      action: CellMenuAction,
                      window: &mut Window,
                      cx: &mut App| {
                    this.update(cx, |panel, cx| {
                        panel.cell_menu_action(row_index, column_index, action, window, cx)
                    })
                    .ok();
                },
            )
        };
        let on_select: GridCallback =
            Rc::new(move |position: usize, _window: &mut Window, cx: &mut App| {
                this.update(cx, |panel, cx| panel.select_row(position, cx))
                    .ok();
            });
        let table = render_table(
            grid,
            visible,
            TableOptions {
                interaction: self.table_interaction.clone(),
                masking_enabled: self.data_masking_enabled,
                overrides: None,
                on_sort,
                on_begin_column_drag,
                on_resize_column,
                on_fit_column,
                on_select,
                on_cell_click: Some(on_cell_click),
                on_cell_menu: Some(on_cell_menu),
            },
            cx,
        );

        v_flex()
            .size_full()
            .child(self.render_filter_bar(cx))
            .child(table)
            .child(self.render_footer(
                grid.row_count(),
                visible_count,
                duration_ms,
                grid.visible_selection(&self.filter_text),
                cx,
            ))
    }

    fn render_exported(&self, rows: u64, path: &Path) -> impl IntoElement {
        let reveal_path = path.to_path_buf();
        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                Label::new(format!("Exported {rows} rows to {}", path.display()))
                    .size(LabelSize::Small),
            )
            .child(
                Button::new("reveal-export", "Reveal")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(move |_, _window, cx| cx.reveal_path(&reveal_path)),
            )
    }

    fn render_export_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        export_popover(
            "export-menu",
            cx.entity().downgrade(),
            |panel, format, cx| {
                panel.export_current_tab(format, cx);
            },
        )
    }

    fn render_copy_as_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        copy_as_popover(
            "copy-as-menu",
            cx.entity().downgrade(),
            |panel, format, cx| {
                panel.copy_as(format, None, cx);
            },
        )
    }

    fn render_footer(
        &self,
        total_row_count: usize,
        visible_row_count: usize,
        duration_ms: u128,
        selected: Option<usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row_word = if total_row_count == 1 { "row" } else { "rows" };
        let has_selected = selected.is_some();
        let active = self.tabs.get(self.active_tab);
        let has_more = active.is_some_and(|t| t.has_more);
        let grid_truncated = active.is_some_and(|t| t.grid_truncated);
        let owns_cursor = active.is_some_and(|t| Some(t.id) == self.cursor_owner);
        let is_filtered = !self.filter_text.is_empty();

        // Left: row count + timing (indicate truncation when has_more)
        let is_metadata = active.is_some_and(|t| t.origin == QueryOrigin::Metadata);
        let left_info = if grid_truncated && is_metadata {
            format!("showing first {METADATA_ROW_CAP} rows in {duration_ms}ms")
        } else if grid_truncated {
            format!("{total_row_count}+ rows (truncated at {MAX_GRID_ROWS}) in {duration_ms}ms")
        } else if has_more && is_filtered {
            format!(
                "{visible_row_count}/{total_row_count}+ rows (filtered, limited) in {duration_ms}ms"
            )
        } else if has_more {
            format!("{total_row_count}+ rows (limited) in {duration_ms}ms")
        } else if is_filtered {
            format!(
                "{visible_row_count}/{total_row_count} {row_word} (filtered) in {duration_ms}ms"
            )
        } else {
            format!("{total_row_count} {row_word} in {duration_ms}ms")
        };
        // Center: tab indicator
        let center_info = format!("Tab {} / {}", self.active_tab + 1, self.tabs.len());
        // Selected row info
        let selected_info = selected
            .map(|row_index| format!("Row {}", row_index + 1))
            .unwrap_or_default();

        let mut footer = h_flex()
            .items_center()
            .h(px(30.))
            .px_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().title_bar_background);
        if let Some(message) = &self.copy_error {
            footer = footer.child(
                Label::new(message.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Error),
            );
        }

        // Left side: row count + timing
        footer = footer.child(
            h_flex()
                .flex_1()
                .gap_2()
                .child(
                    Label::new(left_info)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .when(!selected_info.is_empty(), |s| {
                    s.child(
                        Label::new(selected_info)
                            .size(LabelSize::XSmall)
                            .color(Color::Accent),
                    )
                }),
        );

        // Center: tab info
        footer = footer.child(
            Label::new(center_info)
                .size(LabelSize::XSmall)
                .color(Color::Disabled),
        );

        // Only the tab that owns the open cursor can fetch more; other tabs need a re-run
        if has_more && owns_cursor {
            footer = footer.child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("load-more", format!("Load {PAGE_SIZE} more"))
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, _window, cx| this.load_more(cx))),
                    )
                    .child(
                        Button::new("load-all", "Load All")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, _window, cx| this.load_all(cx))),
                    ),
            );
        } else if has_more {
            footer = footer.child(
                Label::new("Re-run to load more")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        }

        // Right side: action buttons
        let mut buttons = h_flex().flex_1().justify_end().gap_0p5();

        // Show Edit Row and Delete Row buttons when a row is selected
        if has_selected {
            buttons = buttons
                .child(
                    IconButton::new("edit-row-btn", IconName::Pencil)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("Edit Row"))
                        .on_click(cx.listener(|this, _, _window, cx| this.edit_selected_row(cx))),
                )
                .child(
                    IconButton::new("delete-row-btn", IconName::Trash)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Error)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("Delete Row"))
                        .on_click(cx.listener(|this, _, _window, cx| this.delete_selected_row(cx))),
                );
        }

        let edit_data_target = active.and_then(|tab| {
            let (schema, table) = tab.source_table.clone()?;
            Some((tab.session.clone()?, schema, table))
        });
        if let Some((session, schema, table)) = edit_data_target {
            buttons = buttons.child(
                Button::new("edit-data-btn", "Edit data")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |_, _, _window, cx| {
                        cx.emit(ResultPanelEvent::OpenDataEditor {
                            session: session.clone(),
                            schema: schema.clone(),
                            table: table.clone(),
                        });
                    })),
            );
        }

        let masking_active = self.data_masking_enabled;
        buttons = buttons
            .child(
                Button::new(
                    "toggle-masking",
                    if masking_active {
                        "Mask: ON"
                    } else {
                        "Mask: OFF"
                    },
                )
                .style(ButtonStyle::Subtle)
                .label_size(LabelSize::XSmall)
                .tooltip(Tooltip::text(
                    "Toggle data masking for sensitive columns (passwords, tokens, emails, etc.)",
                ))
                .on_click(cx.listener(|this, _, _window, cx| this.toggle_data_masking(cx))),
            )
            .child(
                IconButton::new("refresh-btn", IconName::RefreshTitle)
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Muted)
                    .style(ButtonStyle::Subtle)
                    .tooltip(Tooltip::text("Refresh"))
                    .on_click(cx.listener(|this, _, _window, cx| this.refresh_current_tab(cx))),
            )
            .child(
                IconButton::new("clear-btn", IconName::Eraser)
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Muted)
                    .style(ButtonStyle::Subtle)
                    .tooltip(Tooltip::text("Clear All Tabs"))
                    .on_click(cx.listener(|this, _, _window, cx| this.clear_all(cx))),
            )
            .child(self.render_copy_as_menu(cx))
            .child(self.render_export_menu(cx))
            .child(
                Button::new("save-csv", "Save CSV")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Save CSV to ~/Downloads"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_csv_to_file(cx))),
            )
            .child(
                Button::new("save-json", "Save JSON")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Save JSON to ~/Downloads"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_json_to_file(cx))),
            )
            .child(
                Button::new("export-update", "UPD")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Copy as UPDATE"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_update(cx))),
            )
            .child(
                Button::new("export-delete", "DEL")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Copy as DELETE"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_delete(cx))),
            );

        footer = footer.child(buttons);
        footer
    }
}

impl ScriptLog {
    fn record_success(&mut self, statement: &str) {
        if is_schema_changing(statement) {
            self.schema_changed = true;
        }
    }
}

async fn run_script(this: WeakEntity<ResultPanel>, cx: &mut AsyncApp, script: Script) {
    let total = script.statements.len();
    let mut log = ScriptLog::default();
    for (index, script_statement) in script.statements.iter().enumerate() {
        let number = index + 1;
        let statement = &script_statement.text;
        let may_continue = this
            .update(cx, |panel, cx| panel.begin_statement(number, total, cx))
            .unwrap_or(false);
        if !may_continue {
            break;
        }

        let started = std::time::Instant::now();
        let session = script.context.session.clone();
        let sql = statement.clone();
        let outcome = run_on_runtime(&script.context.runtime, async move {
            session.execute_user(&sql, PAGE_SIZE).await
        })
        .await;
        let elapsed = started.elapsed().as_millis();

        match outcome {
            Ok(ExecutionOutcome::Rows {
                columns,
                rows,
                has_more,
                cursor,
                truncated,
            }) => {
                log.lines.push(output_line(
                    number,
                    statement,
                    &format!("{} rows", rows.len()),
                    elapsed,
                ));
                log.record_success(statement);
                let label = ResultPanel::smart_label(statement);
                let grid = DataGrid::new(columns, rows);
                let context = script.context.clone();
                let sql = statement.clone();
                this.update(cx, move |panel, _cx| {
                    let state = ResultState::Success {
                        grid: grid.with_masking(panel.data_masking_enabled),
                        duration_ms: elapsed,
                    };
                    let tab_id = panel.allocate_tab_id();
                    let mut tab = ResultTab::new(tab_id, label, state).with_query(sql, &context);
                    tab.has_more = has_more;
                    tab.cursor = cursor;
                    tab.grid_truncated = truncated;
                    panel.open_rows_tab(tab);
                })
                .ok();
            }
            Ok(ExecutionOutcome::Command { rows_affected }) => {
                log.ran_command = true;
                log.record_success(statement);
                log.lines.push(output_line(
                    number,
                    statement,
                    &command_summary(rows_affected),
                    elapsed,
                ));
            }
            Err(error) => {
                log.lines
                    .push(output_line(number, statement, "ERROR", elapsed));
                let message = format!(
                    "Statement {number} of {total} failed\n\n{}",
                    format_query_error(&error)
                );
                let sql = statement.clone();
                let failed = script_statement.clone();
                let editor_run = script.editor_run.clone();
                this.update(cx, move |panel, cx| {
                    let tab_id = panel.add_error_tab("Error", message, Some(sql), cx);
                    panel.show_error_position(tab_id, editor_run.as_ref(), &failed, &error, cx);
                })
                .ok();
                break;
            }
        }
    }
    let session = script.context.session.clone();
    this.update(cx, |panel, cx| panel.finish_script(log, total, session, cx))
        .ok();
}

/// Await a session future on the tokio runtime, turning a join failure into a query error.
#[cfg(not(test))]
pub(crate) async fn run_on_runtime<T, Fut>(runtime: &Runtime, future: Fut) -> Result<T, QueryError>
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, QueryError>> + Send + 'static,
{
    match runtime.spawn(future).await {
        Ok(result) => result,
        Err(join_error) => Err(QueryError::Other {
            message: format!("runtime error: {join_error}"),
        }),
    }
}

/// The gpui test scheduler rejects activity on tokio worker threads, so tests await the
/// session future inline. The fake sessions in the tests never block.
#[cfg(test)]
pub(crate) async fn run_on_runtime<T, Fut>(_runtime: &Runtime, future: Fut) -> Result<T, QueryError>
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, QueryError>> + Send + 'static,
{
    future.await
}

/// Times the first page of a query on the user connection, then closes its cursor.
async fn time_read_query(
    session: Arc<dyn DatabaseSession>,
    sql: String,
) -> Result<PerformanceSample, QueryError> {
    let start = std::time::Instant::now();
    let outcome = session.execute_user(&sql, PERFORMANCE_PAGE_SIZE).await?;
    let elapsed_micros = start.elapsed().as_micros();

    // Plain queries keep a server-side cursor open until it is closed.
    if let ExecutionOutcome::Rows {
        cursor: Some(token),
        ..
    } = &outcome
    {
        session.close_cursor(*token).await?;
    }

    Ok(match outcome {
        ExecutionOutcome::Rows { rows, has_more, .. } => PerformanceSample {
            elapsed_micros,
            rows_returned: rows.len(),
            has_more,
        },
        ExecutionOutcome::Command { .. } => PerformanceSample {
            elapsed_micros,
            rows_returned: 0,
            has_more: false,
        },
    })
}

/// The cursor a finished fetch leaves open. A failed statement leaves none: the session aborts
/// its cursor on failure.
pub(crate) fn cursor_after(outcome: &Result<ExecutionOutcome, QueryError>) -> Option<CursorToken> {
    match outcome {
        Ok(ExecutionOutcome::Rows { cursor, .. }) => *cursor,
        _ => None,
    }
}

pub(crate) async fn close_cursor(
    session: Arc<dyn DatabaseSession>,
    token: CursorToken,
    runtime: &Runtime,
) {
    if let Err(error) =
        run_on_runtime(runtime, async move { session.close_cursor(token).await }).await
    {
        tracing::warn!(%error, "failed to close result cursor");
    }
}

/// Drain the open cursor, starting from the rows already in the grid. Stops at `row_cap`
/// rows, closing the cursor when the server still holds rows.
async fn drain_cursor(
    session: Arc<dyn DatabaseSession>,
    token: CursorToken,
    runtime: Arc<Runtime>,
    mut rows: Vec<Vec<CellValue>>,
    row_cap: usize,
) -> DrainedRows {
    loop {
        let next_session = session.clone();
        let outcome = run_on_runtime(&runtime, async move {
            next_session.fetch_more(token, LOAD_ALL_CHUNK_SIZE).await
        })
        .await;
        match outcome {
            Ok(ExecutionOutcome::Rows {
                rows: chunk,
                has_more,
                ..
            }) => {
                rows.extend(chunk);
                if apply_row_cap(&mut rows, row_cap, has_more) {
                    if has_more {
                        close_cursor(session, token, &runtime).await;
                    }
                    return DrainedRows {
                        rows,
                        has_more: false,
                        truncated: true,
                        error: None,
                    };
                }
                if !has_more {
                    return DrainedRows {
                        rows,
                        has_more: false,
                        truncated: false,
                        error: None,
                    };
                }
            }
            Ok(ExecutionOutcome::Command { .. }) => {
                return DrainedRows {
                    rows,
                    has_more: false,
                    truncated: false,
                    error: Some(QueryError::Other {
                        message: "Unexpected command result while fetching rows.".to_string(),
                    }),
                };
            }
            Err(error) => {
                return DrainedRows {
                    rows,
                    has_more: true,
                    truncated: false,
                    error: Some(error),
                };
            }
        }
    }
}

const SCHEMA_CHANGING_KEYWORDS: [&str; 7] = [
    "CREATE", "ALTER", "DROP", "TRUNCATE", "COMMENT", "GRANT", "REVOKE",
];

fn is_schema_changing(statement: &str) -> bool {
    leading_keyword(statement)
        .is_some_and(|keyword| SCHEMA_CHANGING_KEYWORDS.contains(&keyword.as_str()))
}

/// Cuts `rows` down to `row_cap`. Returns true when the grid is cut short: rows were dropped,
/// or the server still holds rows that would not fit.
fn apply_row_cap(rows: &mut Vec<Vec<CellValue>>, row_cap: usize, has_more: bool) -> bool {
    let cut_short = rows.len() > row_cap || (has_more && rows.len() == row_cap);
    rows.truncate(row_cap);
    cut_short
}

/// Appends a fetched page to the grid without exceeding `row_cap`. Returns the new state and
/// whether the grid was cut short.
fn append_to_grid(
    previous: ResultState,
    mut rows: Vec<Vec<CellValue>>,
    row_cap: usize,
    has_more: bool,
) -> (ResultState, bool) {
    match previous {
        ResultState::Success {
            mut grid,
            duration_ms,
        } => {
            let room = row_cap.saturating_sub(grid.row_count());
            let cut_short = apply_row_cap(&mut rows, room, has_more);
            // The caller cleared the tab's own handle, so the append happens in place.
            grid.append_rows(rows);
            (ResultState::Success { grid, duration_ms }, cut_short)
        }
        other => (other, false),
    }
}

fn command_summary(rows_affected: Option<u64>) -> String {
    match rows_affected {
        Some(count) => format!("{count} rows affected"),
        None => "OK".to_string(),
    }
}

fn output_line(number: usize, statement: &str, outcome: &str, elapsed_ms: u128) -> String {
    format!(
        "{number:>3}  {}  {outcome}  {elapsed_ms} ms",
        statement_preview(statement)
    )
}

/// The statement collapsed onto one line and cut to STATEMENT_PREVIEW_CHARS.
fn statement_preview(statement: &str) -> String {
    let collapsed = statement.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= STATEMENT_PREVIEW_CHARS {
        return collapsed;
    }
    let preview: String = collapsed.chars().take(STATEMENT_PREVIEW_CHARS).collect();
    format!("{preview}...")
}

/// The driver error text followed by the PostgreSQL detail, hint and position when present.
pub(crate) fn format_query_error(error: &QueryError) -> String {
    let QueryError::Postgres(details) = error else {
        return error.to_string();
    };
    let mut lines = vec![error.to_string()];
    lines.extend(
        details
            .detail
            .iter()
            .map(|detail| format!("Detail: {detail}")),
    );
    lines.extend(details.hint.iter().map(|hint| format!("Hint: {hint}")));
    lines.extend(
        details
            .position
            .iter()
            .map(|position| format!("Position: {position}")),
    );
    lines.join("\n")
}

/// The character position the server reported in the statement text. Positions inside
/// function bodies are internal and do not locate anything the user wrote.
fn error_position(error: &QueryError) -> Option<u32> {
    match error {
        QueryError::Postgres(details) => details.position,
        _ => None,
    }
}

/// The WHERE condition that identifies `row`. Unsupported columns cannot be compared, so they are
/// skipped and named in a leading comment. json is compared as its exact text: jsonb equality
/// would also match rows that differ only in whitespace, key order or duplicate keys, so a Delete
/// or Update could touch rows the grid does not show. When no column is left, the condition is
/// FALSE so the statement can never match every row.
fn row_predicate(columns: &[ColumnMeta], row: &[CellValue]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for (column, cell) in columns.iter().zip(row) {
        let name = quote_identifier(&column.name);
        match cell {
            CellValue::Unsupported { .. } => skipped.push(name),
            CellValue::Null => parts.push(format!("{name} IS NULL")),
            CellValue::Json(text) => parts.push(format!("{name}::text = {}", string_literal(text))),
            value => parts.push(format!("{name} = {}", sql_literal(value))),
        }
    }
    let condition = if parts.is_empty() {
        "/* no column can identify this row */ FALSE".to_string()
    } else {
        parts.join("\n    AND ")
    };
    if skipped.is_empty() {
        condition
    } else {
        // Server-supplied names may contain line breaks, which would end the comment early and
        // leave the rest of the name as live SQL, so the names are left out in that case.
        let names_are_comment_safe = skipped.iter().all(|name| !name.contains(['\r', '\n']));
        let note = if names_are_comment_safe {
            format!(
                "-- note: columns {} could not be matched exactly",
                skipped.join(", ")
            )
        } else {
            "-- note: some columns could not be matched exactly".to_string()
        };
        format!("{note}\n    {condition}")
    }
}

fn table_name_sql(source_table: Option<&(String, String)>) -> String {
    source_table
        .map(|(schema, table)| format!("{}.{}", quote_identifier(schema), quote_identifier(table)))
        .unwrap_or_else(|| "your_table".to_string())
}

/// SET clauses for `row`. Unsupported values are left out, so an UPDATE never overwrites a
/// column whose value the grid cannot represent.
fn set_clauses(columns: &[ColumnMeta], row: &[CellValue]) -> Vec<String> {
    columns
        .iter()
        .zip(row)
        .filter(|(_, cell)| !matches!(cell, CellValue::Unsupported { .. }))
        .map(|(column, cell)| {
            format!(
                "    {} = {}",
                quote_identifier(&column.name),
                sql_literal(cell)
            )
        })
        .collect()
}

fn update_row_sql(table_name: &str, columns: &[ColumnMeta], row: &[CellValue]) -> String {
    let sets = set_clauses(columns, row);
    if sets.is_empty() {
        return "-- No column can be updated: every value is of an unsupported type.".to_string();
    }
    format!(
        "UPDATE {table_name}\nSET\n{}\nWHERE\n    {};",
        sets.join(",\n"),
        row_predicate(columns, row)
    )
}

fn delete_row_sql(table_name: &str, columns: &[ColumnMeta], row: &[CellValue]) -> String {
    format!(
        "DELETE FROM {table_name}\nWHERE\n    {};",
        row_predicate(columns, row)
    )
}

impl Focusable for ResultPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for ResultPanel {}
impl EventEmitter<ResultPanelEvent> for ResultPanel {}

impl Render for ResultPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id("result-panel")
            .key_context("PgResultGrid")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &CopySelection, _window, cx| {
                this.copy_selection(cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                // Escape: clear filter
                if event.keystroke.key == "escape" {
                    this.filter_text.clear();
                    cx.notify();
                    return;
                }
                // Backspace: remove last char from filter
                if event.keystroke.key == "backspace" {
                    this.filter_text.pop();
                    this.clear_active_selection();
                    cx.notify();
                    return;
                }
                // Typing characters adds to filter
                if let Some(ref ch) = event.keystroke.key_char
                    && !event.keystroke.modifiers.platform
                    && !event.keystroke.modifiers.control
                {
                    this.filter_text.push_str(ch);
                    this.clear_active_selection();
                    cx.notify();
                }
            }));

        if let Some(operation) = &self.operation {
            panel = panel.child(self.render_operation_bar(operation, cx));
        }

        // Handle empty state (no tabs)
        if self.tabs.is_empty() {
            return panel.child(self.render_empty(cx));
        }

        // Tab bar shown when there are tabs (always, so close button is accessible)
        panel = panel.child(self.render_tab_bar(cx));

        // Clone state data needed for rendering to avoid borrow issues
        let Some(state) = self.tabs.get(self.active_tab).map(|t| t.state.clone()) else {
            // Tab was removed between the empty check and here (shouldn't happen, but be safe)
            return panel.child(self.render_empty(cx));
        };
        let visible = self.refresh_active_visible_rows();
        let content = match state {
            ResultState::Loading => self.render_loading(cx).into_any_element(),
            ResultState::Error(msg) => self.render_error(&msg, cx).into_any_element(),
            ResultState::Ddl(ddl) => self.render_ddl(&ddl, cx).into_any_element(),
            ResultState::Output(output) => self.render_ddl(&output, cx).into_any_element(),
            ResultState::Explain(plan) => self.render_explain(&plan, cx).into_any_element(),
            ResultState::Exported { rows, path } => {
                self.render_exported(rows, &path).into_any_element()
            }
            ResultState::Success { grid, duration_ms } => self
                .render_results(&grid, visible, duration_ms, cx)
                .into_any_element(),
        };

        panel.child(content)
    }
}

impl Panel for ResultPanel {
    fn persistent_name() -> &'static str {
        "ResultPanel"
    }

    fn panel_key() -> &'static str {
        "ResultPanel"
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Bottom | DockPosition::Right)
    }

    fn set_position(
        &mut self,
        _position: DockPosition,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        px(300.)
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<ui::IconName> {
        Some(IconName::ListTree)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("Query Results")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        8
    }

    fn starts_open(&self, _window: &Window, _cx: &App) -> bool {
        false
    }

    fn set_active(&mut self, active: bool, _window: &mut Window, _cx: &mut Context<Self>) {
        self.active = active;
    }
}

/// Parse EXPLAIN (FORMAT JSON) output and produce a human-readable tree.
pub fn format_explain_plan(json_text: &str) -> String {
    let Ok(plan) = serde_json::from_str::<serde_json::Value>(json_text) else {
        // Not valid JSON — return as-is (plain text EXPLAIN output)
        return json_text.to_string();
    };

    let mut output = String::new();

    // PostgreSQL EXPLAIN JSON returns an array with one element
    let plan_array = if let Some(arr) = plan.as_array() {
        arr
    } else {
        return json_text.to_string();
    };

    // Add execution summary at the top
    if let Some(plan_entry) = plan_array.first()
        && let Some(plan_node) = plan_entry.get("Plan")
    {
        let total_time = plan_node
            .get("Actual Total Time")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let total_rows = plan_node
            .get("Actual Rows")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        output.push_str("=== Execution Summary ===\n");
        output.push_str(&format!(
            "Total Time: {:.3}ms | Rows: {}\n\n",
            total_time, total_rows
        ));
    }

    for plan_entry in plan_array {
        if let Some(plan_node) = plan_entry.get("Plan") {
            format_plan_node(plan_node, 0, &mut output);
        }

        // Add summary
        if let Some(planning_time) = plan_entry.get("Planning Time") {
            output.push_str(&format!(
                "\nPlanning Time: {:.3} ms\n",
                planning_time.as_f64().unwrap_or(0.0)
            ));
        }
        if let Some(execution_time) = plan_entry.get("Execution Time") {
            output.push_str(&format!(
                "Execution Time: {:.3} ms\n",
                execution_time.as_f64().unwrap_or(0.0)
            ));
        }
    }

    output
}

pub fn format_plan_node(node: &serde_json::Value, depth: usize, output: &mut String) {
    let indent = "  ".repeat(depth);

    let node_type = node
        .get("Node Type")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown");
    let relation = node
        .get("Relation Name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let alias = node.get("Alias").and_then(|v| v.as_str()).unwrap_or("");

    let total_cost = node
        .get("Total Cost")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let actual_total = node
        .get("Actual Total Time")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let rows = node
        .get("Actual Rows")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let plan_rows = node.get("Plan Rows").and_then(|v| v.as_i64()).unwrap_or(0);
    let loops = node
        .get("Actual Loops")
        .and_then(|v| v.as_i64())
        .unwrap_or(1);

    // Warning indicators
    let mut warnings = Vec::new();
    if actual_total > 100.0 {
        warnings.push("SLOW");
    }
    if plan_rows > 0
        && rows > 0
        && (rows as f64 / plan_rows as f64 > 10.0 || (plan_rows as f64 / rows as f64) > 10.0)
    {
        warnings.push("BAD ESTIMATE");
    }
    if node_type == "Seq Scan" && rows > 10000 {
        warnings.push("LARGE SEQ SCAN");
    }

    let warning_str = if warnings.is_empty() {
        String::new()
    } else {
        format!("  !! {} !!", warnings.join(", "))
    };

    let relation_info = if !relation.is_empty() {
        if !alias.is_empty() && alias != relation {
            format!(" on {} ({})", relation, alias)
        } else {
            format!(" on {}", relation)
        }
    } else {
        String::new()
    };

    output.push_str(&format!(
        "{indent}-> {node_type}{relation_info}  (rows={rows} loops={loops}){warning_str}\n"
    ));
    output.push_str(&format!(
        "{indent}   Cost: {:.2}  Actual: {:.3}ms\n",
        total_cost, actual_total
    ));

    // Filter
    if let Some(filter) = node.get("Filter").and_then(|v| v.as_str()) {
        let rows_removed = node
            .get("Rows Removed by Filter")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if rows_removed > 0 {
            output.push_str(&format!(
                "{indent}   Filter: {filter} (removed {rows_removed} rows)\n"
            ));
        } else {
            output.push_str(&format!("{indent}   Filter: {filter}\n"));
        }
    }

    // Join conditions
    for key in &[
        "Hash Cond",
        "Join Filter",
        "Index Cond",
        "Merge Cond",
        "Recheck Cond",
    ] {
        if let Some(cond) = node.get(*key).and_then(|v| v.as_str()) {
            output.push_str(&format!("{indent}   {key}: {cond}\n"));
        }
    }

    // Sort info
    if let Some(sort_key) = node.get("Sort Key").and_then(|v| v.as_array()) {
        let keys: Vec<&str> = sort_key.iter().filter_map(|v| v.as_str()).collect();
        output.push_str(&format!("{indent}   Sort Key: {}\n", keys.join(", ")));
        if let Some(method) = node.get("Sort Method").and_then(|v| v.as_str()) {
            let space = node
                .get("Sort Space Used")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let space_type = node
                .get("Sort Space Type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            output.push_str(&format!(
                "{indent}   Sort Method: {method} ({space}kB {space_type})\n"
            ));
        }
    }

    // Buffers
    let hit = node
        .get("Shared Hit Blocks")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let read = node
        .get("Shared Read Blocks")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let written = node
        .get("Shared Written Blocks")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if hit > 0 || read > 0 || written > 0 {
        output.push_str(&format!(
            "{indent}   Buffers: hit={hit} read={read} written={written}\n"
        ));
    }

    // Workers
    if let Some(workers) = node.get("Workers").and_then(|v| v.as_array()) {
        output.push_str(&format!("{indent}   Workers: {} launched\n", workers.len()));
    }

    // Child plans
    if let Some(plans) = node.get("Plans").and_then(|v| v.as_array()) {
        for child in plans {
            format_plan_node(child, depth + 1, output);
        }
    }
}

#[cfg(test)]
mod tests;
