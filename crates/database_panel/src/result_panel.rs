pub(crate) use analysis::format_explain_plan;
pub(crate) use errors::format_query_error;
pub(crate) use paging::{close_cursor, cursor_after};
pub(crate) use run::run_on_runtime;
use run::{append_to_grid, apply_row_cap, command_summary};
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
use crate::sql_error_position::{ExplainMode, error_range};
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

mod analysis;
mod errors;
mod explain_view;
mod export;
mod generators;
mod operation;
mod paging;
mod refresh;
mod render;
mod render_grid;
mod render_state;
mod rows;
mod run;
mod tabs;

use explain_view::ExplainView;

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
    Explain(Arc<ExplainView>),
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
        let tab_id = self.tabs.get(self.active_tab).map_or(0, |tab| tab.id);
        let content = match state {
            ResultState::Loading => self.render_loading(cx).into_any_element(),
            ResultState::Error(msg) => self.render_error(&msg, cx).into_any_element(),
            ResultState::Ddl(ddl) => self.render_ddl(&ddl, cx).into_any_element(),
            ResultState::Output(output) => self.render_ddl(&output, cx).into_any_element(),
            ResultState::Explain(view) => self.render_explain(&view, tab_id, cx).into_any_element(),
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

#[cfg(test)]
mod tests;
