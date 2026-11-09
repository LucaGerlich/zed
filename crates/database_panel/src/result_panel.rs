use std::cmp::Ordering;
use std::future::Future;
use std::sync::Arc;

use gpui::*;
use tokio::runtime::Runtime;
use ui::prelude::*;
use ui::{
    Button, ButtonStyle, IconButton, IconName, IconSize, Label, LabelCommon, LabelSize, Table,
    TableInteractionState, Tooltip,
};
use workspace::Workspace;
use workspace::dock::{DockPosition, Panel, PanelEvent};

use crate::connection_panel::{escape_sql_identifier, sql_string_literal};
use crate::{PERFORMANCE_ITERATIONS, PERFORMANCE_PAGE_SIZE, PerformanceSample, performance_report};
use pgblade_core::classifier::classify_sql;
use pgblade_core::driver::DatabaseSession;
use pgblade_core::error::QueryError;
use pgblade_core::query::QueryClassification;
use pgblade_core::result::{CellValue, ColumnMeta, ExecutionOutcome, METADATA_ROW_CAP, ResultSet};
use pgblade_core::sql_split::leading_keyword;

/// Rows requested per round trip for the first page and each "Load more".
const PAGE_SIZE: usize = 500;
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
        columns: Vec<ColumnMeta>,
        /// Shared so rendering and "Load more" never copy cell data.
        rows: Arc<Vec<Vec<CellValue>>>,
        duration_ms: u128,
    },
    Ddl(String),
    Output(String),
    Explain(String),
    Error(String),
}

/// Which connection a tab's query ran on, so a refresh re-runs it the same way.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueryOrigin {
    /// The user connection, paged through a server-side cursor.
    User,
    /// The metadata connection, capped at 5,000 rows and never paged.
    Metadata,
}

/// The connection and table context shared by the statements of one run.
#[derive(Clone)]
struct QueryContext {
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    source_table: Option<(String, String)>,
    origin: QueryOrigin,
}

/// The display order of one tab's rows. Valid only while the sort, filter and rows it was
/// built from are unchanged; `ResultPanel::set_tab_state` clears it when the rows change.
#[derive(Clone)]
struct VisibleRows {
    sort: Option<SortSpec>,
    filter: String,
    indices: Arc<Vec<usize>>,
}

#[derive(Clone)]
pub(crate) struct ResultTab {
    pub(crate) id: u64,
    pub(crate) label: String,
    pub(crate) state: ResultState,
    sort_column: Option<usize>,
    sort_ascending: bool,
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
    /// The grid stopped at MAX_GRID_ROWS, so later rows were dropped.
    grid_truncated: bool,
    /// When true, this tab is pinned and won't be auto-closed or cleared.
    pinned: bool,
    visible_rows: Option<VisibleRows>,
}

impl ResultTab {
    fn new(id: u64, label: String, state: ResultState) -> Self {
        Self {
            id,
            label,
            state,
            sort_column: None,
            sort_ascending: true,
            source_table: None,
            sql: None,
            session: None,
            runtime: None,
            origin: QueryOrigin::User,
            has_more: false,
            grid_truncated: false,
            pinned: false,
            visible_rows: None,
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

    fn sort_spec(&self) -> Option<SortSpec> {
        self.sort_column.map(|column| SortSpec {
            column,
            ascending: self.sort_ascending,
        })
    }

    fn cached_visible_indices(&self, filter: &str) -> Option<Arc<Vec<usize>>> {
        let cached = self.visible_rows.as_ref()?;
        (cached.sort == self.sort_spec() && cached.filter == filter).then(|| cached.indices.clone())
    }

    /// The visible row indices, reusing the cache when it is still valid.
    fn visible_indices(&self, filter: &str) -> Option<Arc<Vec<usize>>> {
        if let Some(indices) = self.cached_visible_indices(filter) {
            return Some(indices);
        }
        let ResultState::Success { rows, .. } = &self.state else {
            return None;
        };
        Some(Arc::new(visible_row_indices(
            rows,
            filter,
            self.sort_spec(),
        )))
    }

    /// Like `visible_indices`, but stores the result on the tab for the next call.
    fn refresh_visible_indices(&mut self, filter: &str) -> Option<Arc<Vec<usize>>> {
        if let Some(indices) = self.cached_visible_indices(filter) {
            return Some(indices);
        }
        let indices = self.visible_indices(filter)?;
        self.visible_rows = Some(VisibleRows {
            sort: self.sort_spec(),
            filter: filter.to_string(),
            indices: indices.clone(),
        });
        Some(indices)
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
    status: String,
}

pub struct ResultPanel {
    focus_handle: FocusHandle,
    active: bool,
    pub(crate) tabs: Vec<ResultTab>,
    active_tab: usize,
    /// The most rows a tab may hold. Tests lower it to exercise truncation.
    grid_row_cap: usize,
    /// Currently selected row index (for inline editing).
    selected_row: Option<usize>,
    /// Table interaction state for the ui::Table component.
    table_interaction: Entity<TableInteractionState>,
    /// Filter text for live row filtering.
    filter_text: String,
    /// When true, sensitive-looking columns are masked in the display.
    data_masking_enabled: bool,
    tab_id_counter: u64,
    /// The tab whose rows the open user-connection cursor feeds.
    cursor_owner: Option<u64>,
    /// The session may hold a cursor this panel opened and has not yet closed.
    cursor_open: bool,
    operation: Option<ActiveOperation>,
}

/// One statement of a script run, with the output log accumulated so far.
#[derive(Default)]
struct ScriptLog {
    lines: Vec<String>,
    ran_command: bool,
    schema_changed: bool,
}

struct Script {
    statements: Vec<String>,
    context: QueryContext,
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
            selected_row: None,
            table_interaction,
            filter_text: String::new(),
            data_masking_enabled: false,
            tab_id_counter: 0,
            cursor_owner: None,
            cursor_open: false,
            operation: None,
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
        if statements.is_empty() {
            return;
        }
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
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
        self.start_metadata_fetch(tab_id, sql, &context, cx);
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
            columns,
            rows: Arc::new(rows),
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
        self.operation.is_some() || self.cursor_open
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
    pub fn execute_explain(
        &mut self,
        sql: String,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        cx: &mut Context<Self>,
    ) {
        if self.operation.is_some() {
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
            "Explain".to_string(),
            ResultState::Loading,
        ));
        // Executing a statement on the user connection replaces any open cursor.
        self.cursor_owner = None;
        self.cursor_open = false;
        self.begin_operation(&context, true, "Running EXPLAIN ANALYZE...".to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let outcome = run_on_runtime(&runtime, async move {
                session.execute_user(&sql, PAGE_SIZE).await
            })
            .await;
            this.update(cx, |panel, cx| panel.finish_explain(tab_id, outcome, cx))
                .ok();
        })
        .detach();
    }

    fn finish_explain(
        &mut self,
        tab_id: u64,
        outcome: Result<ExecutionOutcome, QueryError>,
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
            Err(error) => ResultState::Error(format_query_error(&error)),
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
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
    }

    fn reset_view(&mut self) {
        self.selected_row = None;
        self.filter_text.clear();
    }

    fn tab_mut(&mut self, tab_id: u64) -> Option<&mut ResultTab> {
        self.tabs.iter_mut().find(|tab| tab.id == tab_id)
    }

    fn set_tab_state(&mut self, tab_id: u64, state: ResultState) {
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.state = state;
            tab.visible_rows = None;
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
        let cursor_open = std::mem::take(&mut self.cursor_open);
        if !operation.cancellable || !cursor_open {
            return;
        }
        let ActiveOperation {
            session, runtime, ..
        } = operation;
        cx.spawn(async move |_this, _cx| {
            close_cursor(session, &runtime).await;
        })
        .detach();
    }

    fn begin_operation(&mut self, context: &QueryContext, cancellable: bool, status: String) {
        self.operation = Some(ActiveOperation {
            session: context.session.clone(),
            runtime: context.runtime.clone(),
            cancellable,
            cancel_requested: false,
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
        self.cursor_open = false;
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
        let tab_id = self.allocate_tab_id();
        let mut tab = ResultTab::new(tab_id, label.to_string(), ResultState::Error(message));
        tab.sql = sql;
        self.push_tab(tab);
        cx.notify();
    }

    fn open_rows_tab(&mut self, tab: ResultTab) {
        if tab.has_more {
            self.cursor_owner = Some(tab.id);
            self.cursor_open = true;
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
                self.active_tab = index;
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
        self.cursor_open = false;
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
            close_cursor(session, &runtime).await;
        })
        .detach();
    }

    fn start_metadata_fetch(
        &mut self,
        tab_id: u64,
        sql: String,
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
                panel.finish_metadata_fetch(tab_id, result, elapsed, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_metadata_fetch(
        &mut self,
        tab_id: u64,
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
                columns: result_set.columns,
                rows: Arc::new(result_set.rows),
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
        self.filter_text.clear();
        match context.origin {
            QueryOrigin::Metadata => self.start_metadata_fetch(tab_id, sql, &context, cx),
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
        self.cursor_open = false;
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
        // A page with more rows leaves the cursor open. A cancel leaves its state unknown, so it is
        // treated as open and closed when the operation ends. Any other outcome has closed it.
        self.cursor_open = matches!(
            &outcome,
            Ok(ExecutionOutcome::Rows { has_more: true, .. }) | Err(QueryError::Cancelled)
        );
        let state = match outcome {
            Ok(ExecutionOutcome::Rows {
                columns,
                rows,
                has_more,
                truncated,
            }) => {
                if has_more && self.tab_exists(tab_id) {
                    self.cursor_owner = Some(tab_id);
                }
                if let Some(tab) = self.tab_mut(tab_id) {
                    tab.has_more = has_more;
                    tab.grid_truncated = truncated;
                    tab.sort_column = None;
                    tab.sort_ascending = true;
                }
                ResultState::Success {
                    columns,
                    rows: Arc::new(rows),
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
            let outcome =
                run_on_runtime(&runtime, async move { session.fetch_more(PAGE_SIZE).await }).await;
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
        self.cursor_open = matches!(
            &outcome,
            Ok(ExecutionOutcome::Rows { has_more: true, .. }) | Err(QueryError::Cancelled)
        );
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
                self.cursor_open = server_has_more;
                self.cursor_owner = (server_has_more && self.tab_exists(tab_id)).then_some(tab_id);
                if cut_short && has_more {
                    let QueryContext {
                        session, runtime, ..
                    } = context;
                    cx.spawn(async move |_this, _cx| {
                        close_cursor(session, &runtime).await;
                    })
                    .detach();
                }
            }
            Err(QueryError::Cancelled) => {
                // The cursor's position is unknown after a cancel, so the tab offers a re-run instead.
                self.set_tab_state(tab_id, previous);
                self.cursor_owner = None;
            }
            Ok(ExecutionOutcome::Command { .. }) => {
                self.cursor_owner = None;
                self.set_tab_state(
                    tab_id,
                    ResultState::Error(
                        "Unexpected command result while fetching rows.".to_string(),
                    ),
                );
            }
            Err(error) => {
                self.cursor_owner = None;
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
            columns,
            rows,
            duration_ms,
        } = tab.state.clone()
        else {
            return;
        };
        self.set_tab_state(tab_id, ResultState::Loading);
        // The tab no longer holds the rows, so this moves them out instead of copying.
        let rows = Arc::unwrap_or_clone(rows);
        self.begin_operation(&context, true, "Loading all rows...".to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        let row_cap = self.grid_row_cap;
        cx.spawn(async move |this, cx| {
            let drained = drain_cursor(session, runtime, rows, row_cap).await;
            this.update(cx, |panel, cx| {
                panel.finish_load_all(tab_id, columns, duration_ms, drained, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_load_all(
        &mut self,
        tab_id: u64,
        columns: Vec<ColumnMeta>,
        duration_ms: u128,
        drained: DrainedRows,
        cx: &mut Context<Self>,
    ) {
        // Draining ends with the cursor closed or aborted, except when cancelled mid-drain.
        self.cursor_owner = None;
        self.cursor_open = matches!(&drained.error, Some(QueryError::Cancelled));
        let DrainedRows {
            rows,
            has_more,
            truncated,
            error,
        } = drained;
        let state = match error {
            Some(QueryError::Cancelled) | None => ResultState::Success {
                columns,
                rows: Arc::new(rows),
                duration_ms,
            },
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
        self.tabs.remove(index);
        self.selected_row = None;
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
        self.tabs.retain(|tab| tab.pinned);
        self.selected_row = None;
        self.filter_text.clear();
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        cx.notify();
    }

    /// Toggle data masking for sensitive columns in query results.
    fn toggle_data_masking(&mut self, cx: &mut Context<Self>) {
        self.data_masking_enabled = !self.data_masking_enabled;
        cx.notify();
    }

    /// Select a row by index for inline editing.
    fn select_row(&mut self, row_idx: usize, cx: &mut Context<Self>) {
        if self.selected_row == Some(row_idx) {
            self.selected_row = None;
        } else {
            self.selected_row = Some(row_idx);
        }
        cx.notify();
    }

    /// Generate an UPDATE statement for the selected row and open it in a new DDL tab.
    fn edit_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(position) = self.selected_row else {
            return;
        };
        let Some(origin) = self.tabs.get(self.active_tab) else {
            return;
        };
        let ResultState::Success { columns, rows, .. } = &origin.state else {
            return;
        };
        let Some(visible) = origin.visible_indices(&self.filter_text) else {
            return;
        };
        let Some(row) = row_at_visible_position(rows, &visible, position) else {
            return;
        };
        let sql = update_row_sql(&table_name_sql(origin.source_table.as_ref()), columns, row);
        let text = format!(
            "-- Edit the values below and execute with Cmd+Enter\n\
             -- Original row #{}\n\
             -- (Also copied to clipboard)\n\n{sql}",
            position + 1
        );
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
        self.open_generated_tab(format!("Edit Row {}", position + 1), text);
        cx.notify();
    }

    /// Generate a DELETE statement for the selected row and open it in a new DDL tab.
    fn delete_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(position) = self.selected_row else {
            return;
        };
        let Some(origin) = self.tabs.get(self.active_tab) else {
            return;
        };
        let ResultState::Success { columns, rows, .. } = &origin.state else {
            return;
        };
        let Some(visible) = origin.visible_indices(&self.filter_text) else {
            return;
        };
        let Some(row) = row_at_visible_position(rows, &visible, position) else {
            return;
        };
        let sql = delete_row_sql(&table_name_sql(origin.source_table.as_ref()), columns, row);
        let text = format!(
            "-- Review the DELETE below and execute with Cmd+Enter\n\
             -- Original row #{}\n\
             -- (Also copied to clipboard)\n\n{sql}",
            position + 1
        );
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
        self.open_generated_tab(format!("Delete Row {}", position + 1), text);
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
        self.tabs
            .get_mut(self.active_tab)
            .and_then(|tab| tab.refresh_visible_indices(&self.filter_text))
            .unwrap_or_default()
    }

    /// Columns and the visible (filtered and sorted) rows of the active grid, for copy and export.
    fn active_visible_grid(&self) -> Option<(&[ColumnMeta], Vec<&Vec<CellValue>>)> {
        let tab = self.tabs.get(self.active_tab)?;
        let ResultState::Success { columns, rows, .. } = &tab.state else {
            return None;
        };
        let visible = tab.visible_indices(&self.filter_text)?;
        Some((columns.as_slice(), visible_row_refs(rows, &visible)))
    }

    /// Build CSV content from columns and rows.
    fn build_csv(columns: &[ColumnMeta], rows: &[&Vec<CellValue>]) -> String {
        let mut csv = String::new();

        // Header row
        let header: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        csv.push_str(&header.join(","));
        csv.push('\n');

        // Data rows
        for row in rows {
            let line: Vec<String> = row
                .iter()
                .map(|cell| {
                    let val = cell.display();
                    if val.contains(',') || val.contains('"') || val.contains('\n') {
                        format!("\"{}\"", val.replace('"', "\"\""))
                    } else {
                        val
                    }
                })
                .collect();
            csv.push_str(&line.join(","));
            csv.push('\n');
        }

        csv
    }

    /// Build JSON content from columns and rows.
    fn build_json(columns: &[ColumnMeta], rows: &[&Vec<CellValue>]) -> String {
        let json_rows: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                let mut obj = serde_json::Map::new();
                for (i, cell) in row.iter().enumerate() {
                    let key = columns.get(i).map(|c| c.name.as_str()).unwrap_or("?");
                    let val = match cell {
                        CellValue::Null => serde_json::Value::Null,
                        CellValue::Boolean(b) => serde_json::Value::Bool(*b),
                        CellValue::Integer(n) => serde_json::json!(*n),
                        CellValue::Float(f) => serde_json::json!(*f),
                        _ => serde_json::Value::String(cell.display()),
                    };
                    obj.insert(key.to_string(), val);
                }
                serde_json::Value::Object(obj)
            })
            .collect();

        serde_json::to_string_pretty(&json_rows).unwrap_or_default()
    }

    /// Export the visible rows as CSV to clipboard.
    fn export_csv(&self, cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };
        let csv = Self::build_csv(columns, &rows);
        cx.write_to_clipboard(ClipboardItem::new_string(csv));
    }

    /// Export the visible rows as JSON to clipboard.
    fn export_json(&self, cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };
        let json = Self::build_json(columns, &rows);
        cx.write_to_clipboard(ClipboardItem::new_string(json));
    }

    /// Export the visible rows as CSV to a file in ~/Downloads.
    fn export_csv_to_file(&self, _cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };
        let csv = Self::build_csv(columns, &rows);
        let filename = format!(
            "pgblade_export_{}.csv",
            chrono::Utc::now().format("%Y%m%d_%H%M%S")
        );
        let path = dirs::download_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            .join(&filename);

        match std::fs::write(&path, csv) {
            Ok(_) => {
                tracing::info!("Exported CSV to {}", path.display());
            }
            Err(e) => {
                tracing::error!("CSV export failed: {e}");
            }
        }
    }

    /// Export the visible rows as JSON to a file in ~/Downloads.
    fn export_json_to_file(&self, _cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };
        let json = Self::build_json(columns, &rows);
        let filename = format!(
            "pgblade_export_{}.json",
            chrono::Utc::now().format("%Y%m%d_%H%M%S")
        );
        let path = dirs::download_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            .join(&filename);

        match std::fs::write(&path, json) {
            Ok(_) => {
                tracing::info!("Exported JSON to {}", path.display());
            }
            Err(e) => {
                tracing::error!("JSON export failed: {e}");
            }
        }
    }

    /// Export the visible rows as INSERT statements to clipboard.
    fn export_insert(&self, cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };

        let col_names = columns
            .iter()
            .map(|c| quote_identifier(&c.name))
            .collect::<Vec<_>>()
            .join(", ");

        let mut sql = String::new();
        for row in rows {
            let values: Vec<String> = row.iter().map(cell_to_sql_literal).collect();
            sql.push_str(&format!(
                "INSERT INTO your_table ({col_names}) VALUES ({});\n",
                values.join(", ")
            ));
        }

        cx.write_to_clipboard(ClipboardItem::new_string(sql));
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

    /// Copy the visible rows as tab-separated values to the clipboard.
    fn copy_results_tsv(&self, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };

        let mut tsv = String::new();
        // Header
        tsv.push_str(
            &columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join("\t"),
        );
        tsv.push('\n');
        // Rows
        for row in rows {
            tsv.push_str(
                &row.iter()
                    .map(|c| c.display())
                    .collect::<Vec<_>>()
                    .join("\t"),
            );
            tsv.push('\n');
        }

        cx.write_to_clipboard(ClipboardItem::new_string(tsv));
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
                        this.active_tab = idx;
                        this.selected_row = None;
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
                h_flex().mt_1().child(
                    Button::new("copy-error", "Copy Error")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .on_click({
                            let err = error_text.clone();
                            cx.listener(move |_this, _, _window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(err.clone()));
                            })
                        }),
                ),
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
        columns: &[ColumnMeta],
        rows: &Arc<Vec<Vec<CellValue>>>,
        visible: Arc<Vec<usize>>,
        duration_ms: u128,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let col_count = columns.len() + 1; // +1 for row number column

        // Build header cells
        let mut header_cells: Vec<AnyElement> = vec![
            Label::new("#")
                .size(LabelSize::XSmall)
                .color(Color::Disabled)
                .into_any_element(),
        ];

        let active_sort_column = self.tabs.get(self.active_tab).and_then(|t| t.sort_column);
        let active_sort_ascending = self
            .tabs
            .get(self.active_tab)
            .map(|t| t.sort_ascending)
            .unwrap_or(true);

        for (i, col) in columns.iter().enumerate() {
            let col_idx = i;
            let is_sorted = active_sort_column == Some(i);
            let sort_indicator = if is_sorted {
                if active_sort_ascending { " ^" } else { " v" }
            } else {
                ""
            };

            header_cells.push(
                div()
                    .id(SharedString::from(format!("col-h-{i}")))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                            if tab.sort_column == Some(col_idx) {
                                tab.sort_ascending = !tab.sort_ascending;
                            } else {
                                tab.sort_column = Some(col_idx);
                                tab.sort_ascending = true;
                            }
                            cx.notify();
                        }
                    }))
                    .child(
                        Label::new(format!("{}{sort_indicator}", col.name))
                            .size(LabelSize::XSmall)
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .into_any_element(),
            );
        }

        let row_count = visible.len();
        let total_row_count = rows.len();
        let selected_row = self.selected_row;
        let this = cx.entity().downgrade();

        let selection_bg = cx.theme().colors().element_selected;

        let masking_enabled = self.data_masking_enabled;

        let table = Table::new(col_count)
            .header(header_cells)
            .striped()
            .uniform_list("result-data", row_count, {
                let columns = columns.to_vec();
                let rows = Arc::clone(rows);
                let visible = Arc::clone(&visible);
                move |range, _window, _cx| {
                    visible
                        .get(range.clone())
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|&row_index| rows.get(row_index))
                        .enumerate()
                        .map(|(local_idx, row)| {
                            let _idx = range.start + local_idx;
                            let mut cells: Vec<AnyElement> = vec![
                                Label::new((range.start + local_idx + 1).to_string())
                                    .size(LabelSize::XSmall)
                                    .color(Color::Disabled)
                                    .into_any_element(),
                            ];

                            for (col_i, cell) in row.iter().enumerate() {
                                let col_name =
                                    columns.get(col_i).map(|c| c.name.as_str()).unwrap_or("");
                                let (text, color) = match cell {
                                    CellValue::Null => ("NULL".to_string(), Color::Disabled),
                                    _ => {
                                        let raw = cell.display();
                                        let display = if raw.chars().count() > 500 {
                                            let truncated: String = raw.chars().take(500).collect();
                                            format!("{truncated}...")
                                        } else {
                                            raw
                                        };
                                        let display =
                                            mask_cell_display(&display, col_name, masking_enabled);
                                        let col_type = columns
                                            .get(col_i)
                                            .map(|c| c.type_name.as_str())
                                            .unwrap_or("");
                                        let color = match col_type {
                                            "int4" | "int8" | "float4" | "float8" | "numeric" => {
                                                Color::Accent
                                            }
                                            "bool" => Color::Warning,
                                            _ => Color::Default,
                                        };
                                        (display, color)
                                    }
                                };
                                cells.push(
                                    Label::new(text)
                                        .size(LabelSize::XSmall)
                                        .color(color)
                                        .into_any_element(),
                                );
                            }
                            cells
                        })
                        .collect()
                }
            })
            .interactable(&self.table_interaction)
            .map_row({
                let this = this.clone();
                move |(idx, row_div), _window, _cx| {
                    let this = this.clone();
                    let is_selected = selected_row == Some(idx);
                    row_div
                        .when(is_selected, |d| d.bg(selection_bg))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            this.update(cx, |panel, cx| {
                                panel.select_row(idx, cx);
                            })
                            .ok();
                        })
                        .into_any_element()
                }
            });

        v_flex()
            .size_full()
            .child(self.render_filter_bar(cx))
            .child(table)
            .child(self.render_footer(total_row_count, row_count, duration_ms, cx))
    }

    fn render_footer(
        &self,
        total_row_count: usize,
        visible_row_count: usize,
        duration_ms: u128,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row_word = if total_row_count == 1 { "row" } else { "rows" };
        let has_selected = self.selected_row.is_some();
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
        let selected_info = self
            .selected_row
            .map(|r| format!("Row {}", r + 1))
            .unwrap_or_default();

        let mut footer = h_flex()
            .items_center()
            .h(px(30.))
            .px_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().title_bar_background);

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
            .child(
                Button::new("export-csv", "CSV")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Copy as CSV"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_csv(cx))),
            )
            .child(
                Button::new("export-json", "JSON")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Copy as JSON"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_json(cx))),
            )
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
                Button::new("export-insert", "INS")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Copy as INSERT"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_insert(cx))),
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
    for (index, statement) in script.statements.iter().enumerate() {
        let number = index + 1;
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
                let state = ResultState::Success {
                    columns,
                    rows: Arc::new(rows),
                    duration_ms: elapsed,
                };
                let context = script.context.clone();
                let sql = statement.clone();
                this.update(cx, move |panel, _cx| {
                    let tab_id = panel.allocate_tab_id();
                    let mut tab = ResultTab::new(tab_id, label, state).with_query(sql, &context);
                    tab.has_more = has_more;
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
                this.update(cx, move |panel, cx| {
                    panel.open_error_tab("Error", message, Some(sql), cx);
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
async fn run_on_runtime<T, Fut>(runtime: &Runtime, future: Fut) -> Result<T, QueryError>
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
async fn run_on_runtime<T, Fut>(_runtime: &Runtime, future: Fut) -> Result<T, QueryError>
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
    session.close_cursor().await?;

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

async fn close_cursor(session: Arc<dyn DatabaseSession>, runtime: &Runtime) {
    if let Err(error) = run_on_runtime(runtime, async move { session.close_cursor().await }).await {
        tracing::warn!(%error, "failed to close result cursor");
    }
}

/// Drain the open cursor, starting from the rows already in the grid. Stops at `row_cap`
/// rows, closing the cursor when the server still holds rows.
async fn drain_cursor(
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    mut rows: Vec<Vec<CellValue>>,
    row_cap: usize,
) -> DrainedRows {
    loop {
        let next_session = session.clone();
        let outcome = run_on_runtime(&runtime, async move {
            next_session.fetch_more(LOAD_ALL_CHUNK_SIZE).await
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
                        close_cursor(session, &runtime).await;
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
            columns,
            rows: mut grid_rows,
            duration_ms,
        } => {
            let room = row_cap.saturating_sub(grid_rows.len());
            let cut_short = apply_row_cap(&mut rows, room, has_more);
            // The caller cleared the tab's own handle, so make_mut appends in place.
            Arc::make_mut(&mut grid_rows).extend(rows);
            let state = ResultState::Success {
                columns,
                rows: grid_rows,
                duration_ms,
            };
            (state, cut_short)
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
fn format_query_error(error: &QueryError) -> String {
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

/// Mask a cell's display value when data masking is enabled.
/// Fully masks sensitive columns (passwords, tokens, etc.) and partially masks PII columns.
fn mask_cell_display(value: &str, column_name: &str, masking_enabled: bool) -> String {
    if !masking_enabled {
        return value.to_string();
    }

    let name_lower = column_name.to_lowercase();

    let is_sensitive = [
        "password",
        "passwd",
        "pwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_key",
        "private_key",
        "credit_card",
        "card_number",
        "cvv",
        "ssn",
        "social_security",
    ]
    .iter()
    .any(|p| name_lower.contains(p));

    let is_pii = ["email", "phone", "mobile", "address", "birth", "dob"]
        .iter()
        .any(|p| name_lower.contains(p));

    if is_sensitive {
        "****".to_string()
    } else if is_pii && value.len() > 4 {
        let end = value
            .char_indices()
            .nth(2)
            .map(|(i, _)| i)
            .unwrap_or(value.len());
        format!("{}***", &value[..end])
    } else {
        value.to_string()
    }
}

/// Which column the grid is ordered by, and in which direction.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SortSpec {
    column: usize,
    ascending: bool,
}

/// Row indices in display order: the rows matching `filter` (case-insensitive substring of any
/// cell), sorted by `sort`. Ties keep their original order in both directions.
fn visible_row_indices(
    rows: &[Vec<CellValue>],
    filter: &str,
    sort: Option<SortSpec>,
) -> Vec<usize> {
    let needle = filter.to_lowercase();
    let matching: Vec<(usize, &Vec<CellValue>)> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| needle.is_empty() || row_matches(row, &needle))
        .collect();
    let Some(SortSpec { column, ascending }) = sort else {
        return matching.into_iter().map(|(index, _)| index).collect();
    };

    // Keys are built once per row, so the comparator does no parsing or allocation.
    let mut keyed: Vec<(SortKey, usize)> = matching
        .into_iter()
        .map(|(index, row)| (sort_key(row.get(column)), index))
        .collect();
    keyed.sort_by(|(left, _), (right, _)| {
        let ordering = compare_sort_keys(left, right);
        if ascending {
            ordering
        } else {
            ordering.reverse()
        }
    });
    keyed.into_iter().map(|(_, index)| index).collect()
}

/// The row at `position` in the visible order, or None when out of range.
fn row_at_visible_position<'a>(
    rows: &'a [Vec<CellValue>],
    visible: &[usize],
    position: usize,
) -> Option<&'a Vec<CellValue>> {
    visible.get(position).and_then(|&index| rows.get(index))
}

fn visible_row_refs<'a>(rows: &'a [Vec<CellValue>], visible: &[usize]) -> Vec<&'a Vec<CellValue>> {
    visible
        .iter()
        .filter_map(|&index| rows.get(index))
        .collect()
}

fn row_matches(row: &[CellValue], needle: &str) -> bool {
    row.iter()
        .any(|cell| cell.display().to_lowercase().contains(needle))
}

/// A cell reduced to what the grid sorts by.
enum SortKey {
    Boolean(bool),
    Integer(i64),
    /// Float and Numeric values. `text` breaks ties between equal numbers.
    Decimal {
        value: f64,
        text: String,
    },
    Text(String),
    /// Ranks after every other key, so NULLs come last ascending and first descending.
    Null,
}

fn sort_key(cell: Option<&CellValue>) -> SortKey {
    match cell {
        None | Some(CellValue::Null) => SortKey::Null,
        Some(CellValue::Boolean(value)) => SortKey::Boolean(*value),
        Some(CellValue::Integer(value)) => SortKey::Integer(*value),
        Some(CellValue::Float(value)) => SortKey::Decimal {
            value: *value,
            text: value.to_string(),
        },
        Some(CellValue::Numeric(text)) => match text.parse::<f64>() {
            Ok(value) => SortKey::Decimal {
                value,
                text: text.clone(),
            },
            Err(_) => SortKey::Text(text.clone()),
        },
        Some(other) => SortKey::Text(other.display()),
    }
}

fn compare_sort_keys(left: &SortKey, right: &SortKey) -> Ordering {
    match (left, right) {
        (SortKey::Null, SortKey::Null) => Ordering::Equal,
        (SortKey::Null, _) => Ordering::Greater,
        (_, SortKey::Null) => Ordering::Less,
        (SortKey::Boolean(a), SortKey::Boolean(b)) => a.cmp(b),
        (SortKey::Integer(a), SortKey::Integer(b)) => a.cmp(b),
        (SortKey::Text(a), SortKey::Text(b)) => a.cmp(b),
        (
            SortKey::Integer(_) | SortKey::Decimal { .. },
            SortKey::Integer(_) | SortKey::Decimal { .. },
        ) => compare_numbers(left, right),
        _ => sort_rank(left).cmp(&sort_rank(right)),
    }
}

/// Numbers order by value first. Equal values then order by variant (Integer before Decimal) and
/// exactly within the variant. An i64 and an f64 can round to the same value, so comparing by
/// value alone would not be a total order.
fn compare_numbers(left: &SortKey, right: &SortKey) -> Ordering {
    number_value(left)
        .total_cmp(&number_value(right))
        .then_with(|| number_rank(left).cmp(&number_rank(right)))
        .then_with(|| match (left, right) {
            (SortKey::Integer(a), SortKey::Integer(b)) => a.cmp(b),
            (SortKey::Decimal { text: a, .. }, SortKey::Decimal { text: b, .. }) => a.cmp(b),
            _ => Ordering::Equal,
        })
}

fn number_rank(key: &SortKey) -> u8 {
    match key {
        SortKey::Integer(_) => 0,
        _ => 1,
    }
}

fn sort_rank(key: &SortKey) -> u8 {
    match key {
        SortKey::Boolean(_) => 0,
        SortKey::Integer(_) | SortKey::Decimal { .. } => 1,
        SortKey::Text(_) => 2,
        SortKey::Null => 3,
    }
}

fn number_value(key: &SortKey) -> f64 {
    match key {
        SortKey::Integer(value) => *value as f64,
        SortKey::Decimal { value, .. } => *value,
        _ => f64::NAN,
    }
}

/// A double-quoted identifier. Only embedded double quotes need escaping.
fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", escape_sql_identifier(name))
}

/// The literal for a cell in generated SQL. Unsupported types become a bare NULL, never the
/// server-supplied type name, which could otherwise break out of a comment.
fn cell_to_sql_literal(cell: &CellValue) -> String {
    match cell {
        CellValue::Null | CellValue::Unsupported { .. } => "NULL".to_string(),
        CellValue::Boolean(value) => value.to_string(),
        CellValue::Integer(value) => value.to_string(),
        CellValue::Float(value) => float_literal(*value),
        CellValue::Numeric(text) => numeric_literal(text),
        CellValue::Bytes(bytes) => {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            format!(r"E'\\x{hex}'::bytea")
        }
        CellValue::Json(text) => format!("{}::jsonb", sql_string_literal(text)),
        CellValue::Array(items) => sql_string_literal(&array_literal(items)),
        CellValue::Text(text)
        | CellValue::Timestamp(text)
        | CellValue::Date(text)
        | CellValue::Time(text)
        | CellValue::Uuid(text)
        | CellValue::Interval(text) => sql_string_literal(text),
    }
}

/// Non-finite floats have no bare SQL spelling, so they are quoted with PostgreSQL's names.
fn float_literal(value: f64) -> String {
    if value.is_nan() {
        "'NaN'".to_string()
    } else if value.is_infinite() {
        if value.is_sign_positive() {
            "'Infinity'".to_string()
        } else {
            "'-Infinity'".to_string()
        }
    } else {
        value.to_string()
    }
}

/// Only plain decimals go unquoted. Anything else (NaN, Infinity, exponents) is quoted so the
/// server parses it as a string literal rather than a column reference.
fn numeric_literal(text: &str) -> String {
    if is_plain_decimal(text) {
        text.to_string()
    } else {
        sql_string_literal(text)
    }
}

fn is_plain_decimal(text: &str) -> bool {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let all_digits =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    match unsigned.split_once('.') {
        Some((whole, fraction)) => all_digits(whole) && all_digits(fraction),
        None => all_digits(unsigned),
    }
}

/// A PostgreSQL array literal. Elements are double-quoted with `\` and `"` escaped, and nested
/// arrays keep their braces. Null and Unsupported elements become the unquoted NULL.
fn array_literal(items: &[CellValue]) -> String {
    let elements: Vec<String> = items.iter().map(array_element).collect();
    format!("{{{}}}", elements.join(","))
}

fn array_element(cell: &CellValue) -> String {
    match cell {
        CellValue::Null | CellValue::Unsupported { .. } => "NULL".to_string(),
        CellValue::Array(items) => array_literal(items),
        other => {
            let escaped = other.display().replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\"")
        }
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
            CellValue::Json(text) => {
                parts.push(format!("{name}::text = {}", sql_string_literal(text)))
            }
            value => parts.push(format!("{name} = {}", cell_to_sql_literal(value))),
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
                cell_to_sql_literal(cell)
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
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                // Cmd+C: copy TSV
                if event.keystroke.key == "c" && event.keystroke.modifiers.platform {
                    this.copy_results_tsv(cx);
                    return;
                }
                // Escape: clear filter
                if event.keystroke.key == "escape" {
                    this.filter_text.clear();
                    cx.notify();
                    return;
                }
                // Backspace: remove last char from filter
                if event.keystroke.key == "backspace" {
                    this.filter_text.pop();
                    this.selected_row = None;
                    cx.notify();
                    return;
                }
                // Typing characters adds to filter
                if let Some(ref ch) = event.keystroke.key_char
                    && !event.keystroke.modifiers.platform
                    && !event.keystroke.modifiers.control
                {
                    this.filter_text.push_str(ch);
                    this.selected_row = None;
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
            ResultState::Success {
                columns,
                rows,
                duration_ms,
            } => self
                .render_results(&columns, &rows, visible, duration_ms, cx)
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
