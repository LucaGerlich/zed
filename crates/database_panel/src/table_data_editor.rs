//! The table data editor: a center-pane tab that browses one table over the user connection.
//! Rows come from a server-side WHERE and ORDER BY and load one page at a time.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use editor::Editor;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Subscription,
    WeakEntity, Window, div,
};
use tokio::runtime::Runtime;
use ui::prelude::*;
use ui::{Button, ButtonStyle, Icon, IconName, Label, LabelSize, TableInteractionState, Tooltip};
use workspace::{Item, Workspace};

use pgblade_core::connection::ConnectionId;
use pgblade_core::driver::DatabaseSession;
use pgblade_core::error::QueryError;
use pgblade_core::result::{CursorToken, ExecutionOutcome};
use pgblade_core::schema::{ColumnInfo, ConstraintKind, SchemaTree, TableEntry, TableKind};

use crate::connection_panel::{ConnectionPanel, qualified_table_name};
use crate::data_grid::{DataGrid, GridCallback, TableOptions, render_table};
use crate::result_panel::{
    PAGE_SIZE, close_cursor, cursor_after, format_query_error, run_on_runtime,
};

const NO_PRIMARY_KEY: &str = "No primary key \u{2014} read-only";
const VIEW_READ_ONLY: &str = "Views are read-only";
const DETAILS_MISSING: &str = "Table details are not loaded \u{2014} refresh the schema";
const DISCONNECTED: &str = "Disconnected \u{2014} reconnect to refresh";
const EDITING_PENDING: &str = "Editing is not available yet";

/// Which table an editor shows. Each target has at most one editor tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TableTarget {
    pub(crate) connection_id: ConnectionId,
    pub(crate) schema: String,
    pub(crate) table: String,
}

/// Columns and key of a table, as the connection's schema tree describes them.
pub(crate) struct TableMeta {
    pub(crate) columns: Vec<ColumnInfo>,
    /// Column names of the primary key, in column order.
    pub(crate) primary_key: Vec<String>,
    /// Why the table cannot be edited. None when it can.
    pub(crate) read_only_reason: Option<&'static str>,
}

impl TableMeta {
    pub(crate) fn for_table(tree: Option<&SchemaTree>, schema: &str, table: &str) -> Self {
        let Some(entry) = tree.and_then(|tree| find_table(tree, schema, table)) else {
            return Self {
                columns: Vec::new(),
                primary_key: Vec::new(),
                read_only_reason: Some(DETAILS_MISSING),
            };
        };
        let mut columns = entry.columns.clone();
        columns.sort_by_key(|column| column.ordinal_position);
        let primary_key = primary_key_columns(entry, &columns);
        let read_only_reason = if !matches!(entry.info.kind, TableKind::Table) {
            Some(VIEW_READ_ONLY)
        } else if primary_key.is_empty() {
            Some(NO_PRIMARY_KEY)
        } else {
            None
        };
        Self {
            columns,
            primary_key,
            read_only_reason,
        }
    }
}

/// Key columns in the key's own order, which can differ from the column order. Falls back to
/// the key flags when the schema tree has no primary-key constraint.
fn primary_key_columns(entry: &TableEntry, columns: &[ColumnInfo]) -> Vec<String> {
    if let Some(constraint) = entry
        .constraints
        .iter()
        .find(|constraint| constraint.kind == ConstraintKind::PrimaryKey)
    {
        return constraint.columns.clone();
    }
    columns
        .iter()
        .filter(|column| column.is_primary_key)
        .map(|column| column.name.clone())
        .collect()
}

fn find_table<'a>(tree: &'a SchemaTree, schema: &str, table: &str) -> Option<&'a TableEntry> {
    let schema_entry = tree
        .schemas
        .iter()
        .find(|entry| entry.info.name == schema)?;
    schema_entry
        .tables
        .iter()
        .chain(&schema_entry.views)
        .chain(&schema_entry.materialized_views)
        .find(|entry| entry.info.name == table)
}

/// The session and table an editor reads from. The session is the table's own user connection,
/// captured when the editor opens, so a later navigator selection cannot redirect it.
pub(crate) struct EditorSource {
    pub(crate) target: TableTarget,
    pub(crate) connection_name: String,
    pub(crate) session: Arc<dyn DatabaseSession>,
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) meta: TableMeta,
}

/// Builds the SELECT an editor runs. The user's filter and order are wrapped, so they cannot
/// change the shape of the statement.
pub(crate) fn select_sql(qualified_table: &str, filter: &str, order: &str) -> String {
    let mut clauses = vec![format!("SELECT * FROM {qualified_table}")];
    let filter = filter.trim();
    if !filter.is_empty() {
        clauses.push(format!("WHERE ({filter})"));
    }
    let order = order.trim();
    if !order.is_empty() {
        clauses.push(format!("ORDER BY {order}"));
    }
    clauses.join(" ")
}

/// Whether `current` is the session an editor holds. Used to tell whether the panel still has
/// the connection the editor was opened on.
fn holds_session(
    current: Option<&Arc<dyn DatabaseSession>>,
    session: &Arc<dyn DatabaseSession>,
) -> bool {
    current.is_some_and(|current| Arc::ptr_eq(current, session))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageKind {
    /// Replaces the grid with the first page of a new query.
    Replace,
    /// Appends the next page to the grid.
    Append,
}

enum PageRequest {
    Query(String),
    NextPage(CursorToken),
}

pub struct TableDataEditor {
    focus_handle: FocusHandle,
    title: String,
    target: TableTarget,
    connection_panel: Option<WeakEntity<ConnectionPanel>>,
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    meta: TableMeta,
    where_editor: Entity<Editor>,
    order_editor: Entity<Editor>,
    applied_filter: String,
    applied_order: String,
    grid: Option<DataGrid>,
    error: Option<String>,
    has_more: bool,
    truncated: bool,
    /// The cursor this editor opened on the user connection and has not closed yet.
    cursor: Cell<Option<CursorToken>>,
    busy: bool,
    /// The connection panel still holds the session this editor was opened on.
    connected: bool,
    /// The tab was removed. A page still in flight must then close its cursor when it lands.
    closed: Cell<bool>,
    table_interaction: Entity<TableInteractionState>,
    _panel_observation: Option<Subscription>,
}

impl TableDataEditor {
    fn new(
        source: EditorSource,
        panel: Option<Entity<ConnectionPanel>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let EditorSource {
            target,
            connection_name,
            session,
            runtime,
            meta,
        } = source;
        let title = format!(
            "{}.{} \u{2014} {connection_name}",
            target.schema, target.table
        );
        let panel_observation = panel
            .as_ref()
            .map(|panel| cx.observe(panel, |editor, _panel, cx| editor.sync_connection(cx)));
        Self {
            focus_handle: cx.focus_handle(),
            title,
            target,
            connection_panel: panel.as_ref().map(Entity::downgrade),
            session,
            runtime,
            meta,
            where_editor: sql_input("WHERE condition, for example status = 'open'", window, cx),
            order_editor: sql_input("ORDER BY, for example created_at DESC", window, cx),
            applied_filter: String::new(),
            applied_order: String::new(),
            grid: None,
            error: None,
            has_more: false,
            truncated: false,
            cursor: Cell::new(None),
            busy: false,
            connected: true,
            closed: Cell::new(false),
            table_interaction: cx.new(|cx| TableInteractionState::new(cx)),
            _panel_observation: panel_observation,
        }
    }

    fn can_load(&self) -> bool {
        self.connected && !self.session.is_closed()
    }

    /// Called when the connection panel changes. Marks the editor disconnected once the panel no
    /// longer holds its session, and closes the cursor the editor left open on it.
    fn sync_connection(&mut self, cx: &mut Context<Self>) {
        let still_held = self.connection_panel.as_ref().is_some_and(|panel| {
            panel.upgrade().is_some_and(|panel| {
                let current = panel.read(cx).session(self.target.connection_id);
                holds_session(current.as_ref(), &self.session)
            })
        });
        if !still_held && self.connected {
            self.connected = false;
            self.release_cursor(cx);
        }
        cx.notify();
    }

    /// Re-binds to the connection's current session after a reconnect, refreshes the table
    /// details and reloads the first page. Does nothing while the connection is still gone.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(panel) = self.connection_panel.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let (current, runtime, meta) = {
            let panel = panel.read(cx);
            (
                panel.session(self.target.connection_id),
                panel.runtime(),
                TableMeta::for_table(
                    panel.schema_tree(self.target.connection_id),
                    &self.target.schema,
                    &self.target.table,
                ),
            )
        };
        let Some(session) = current else {
            self.connected = false;
            cx.notify();
            return;
        };
        if !holds_session(Some(&session), &self.session) {
            self.release_cursor(cx);
            self.session = session;
        }
        self.runtime = runtime;
        self.meta = meta;
        self.connected = true;
        self.apply_inputs(cx);
    }

    /// Takes the WHERE and ORDER BY text as the applied values and reloads the first page.
    fn apply_inputs(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.applied_filter = self.where_editor.read(cx).text(cx);
        self.applied_order = self.order_editor.read(cx).text(cx);
        self.load_page(PageKind::Replace, cx);
    }

    fn load_next_page(&mut self, cx: &mut Context<Self>) {
        self.load_page(PageKind::Append, cx);
    }

    fn load_page(&mut self, kind: PageKind, cx: &mut Context<Self>) {
        if self.busy || !self.can_load() {
            return;
        }
        let request = match kind {
            PageKind::Replace => {
                // Executing on the user connection replaces any cursor this editor left open.
                self.cursor.set(None);
                PageRequest::Query(select_sql(
                    &qualified_table_name(&self.target.schema, &self.target.table),
                    &self.applied_filter,
                    &self.applied_order,
                ))
            }
            PageKind::Append => {
                let Some(token) = self.cursor.get() else {
                    return;
                };
                PageRequest::NextPage(token)
            }
        };
        self.busy = true;
        self.error = None;
        cx.notify();

        let session = Arc::clone(&self.session);
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let outcome = run_on_runtime(&runtime, {
                let session = Arc::clone(&session);
                async move {
                    match request {
                        PageRequest::Query(sql) => session.execute_user(&sql, PAGE_SIZE).await,
                        PageRequest::NextPage(token) => session.fetch_more(token, PAGE_SIZE).await,
                    }
                }
            })
            .await;
            let opened = cursor_after(&outcome);
            let delivered = this.update(cx, |editor, cx| editor.finish_page(kind, outcome, cx));
            // The tab was dropped before the page landed, so nothing else will close the cursor
            // this page opened.
            if let (Err(_), Some(token)) = (&delivered, opened) {
                close_cursor(session, token, &runtime).await;
            }
        })
        .detach();
    }

    fn finish_page(
        &mut self,
        kind: PageKind,
        outcome: Result<ExecutionOutcome, QueryError>,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        match outcome {
            Ok(ExecutionOutcome::Rows {
                columns,
                rows,
                has_more,
                cursor,
                truncated,
            }) => {
                self.cursor.set(cursor);
                self.has_more = has_more;
                self.truncated = truncated;
                match kind {
                    PageKind::Replace => {
                        let sort = self
                            .grid
                            .as_ref()
                            .and_then(DataGrid::sort_spec)
                            .filter(|spec| spec.column < columns.len());
                        self.grid = Some(DataGrid::new(columns, rows).with_sort(sort));
                    }
                    PageKind::Append => {
                        if let Some(grid) = self.grid.as_mut() {
                            grid.append_rows(rows);
                        }
                    }
                }
                if let Some(grid) = self.grid.as_mut() {
                    grid.refresh_visible_indices("");
                }
            }
            Ok(ExecutionOutcome::Command { .. }) => {
                self.cursor.set(None);
                self.has_more = false;
                self.grid = None;
                self.error = Some("The query returned no rows.".to_string());
            }
            Err(error) => {
                self.cursor.set(None);
                self.has_more = false;
                if kind == PageKind::Replace {
                    self.grid = None;
                }
                self.error = Some(format_query_error(&error));
            }
        }
        if self.closed.get() {
            self.release_cursor(cx);
        }
        cx.notify();
    }

    fn sort_column(&mut self, column: usize, cx: &mut Context<Self>) {
        if let Some(grid) = self.grid.as_mut() {
            grid.toggle_sort(column);
            grid.refresh_visible_indices("");
        }
        cx.notify();
    }

    fn select_row(&mut self, row_index: usize, cx: &mut Context<Self>) {
        if let Some(grid) = self.grid.as_mut() {
            grid.toggle_selection(row_index);
        }
        cx.notify();
    }

    /// Closes the cursor this editor opened, if it is still open. Closing happens on the
    /// runtime, so a tab closing or a connection dropping never waits on the UI.
    fn release_cursor(&self, cx: &mut Context<Self>) {
        let Some(token) = self.cursor.take() else {
            return;
        };
        let session = Arc::clone(&self.session);
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |_, _| close_cursor(session, token, &runtime).await)
            .detach();
    }

    fn banner(&self) -> Option<(&'static str, Color)> {
        if !self.can_load() {
            Some((DISCONNECTED, Color::Warning))
        } else {
            self.meta
                .read_only_reason
                .map(|reason| (reason, Color::Muted))
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .child(input_field(
                &self.where_editor,
                cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "enter" {
                        this.apply_inputs(cx);
                    }
                }),
                cx,
            ))
            .child(input_field(
                &self.order_editor,
                cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "enter" {
                        this.apply_inputs(cx);
                    }
                }),
                cx,
            ))
            .child(
                Button::new("data-editor-apply", "Apply")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .disabled(self.busy || !self.can_load())
                    .on_click(cx.listener(|this, _, _window, cx| this.apply_inputs(cx))),
            )
            .child(
                Button::new("data-editor-refresh", "Refresh")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _window, cx| this.refresh(cx))),
            )
    }

    fn render_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pending = |id: &'static str, label: &'static str| {
            Button::new(id, label)
                .style(ButtonStyle::Subtle)
                .label_size(LabelSize::XSmall)
                .disabled(true)
                .tooltip(Tooltip::text(EDITING_PENDING))
        };
        let mut status = self.row_count_label();
        if self.has_more {
            status.push_str(", more available");
        }
        h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(pending("data-editor-add", "Add row"))
            .child(pending("data-editor-delete", "Delete"))
            .child(pending("data-editor-revert", "Revert"))
            .child(pending("data-editor-save", "Save"))
            .child(pending("data-editor-preview", "Preview SQL"))
            .child(div().flex_1())
            .child(
                Label::new(status)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .when(self.has_more, |row| {
                row.child(
                    Button::new("data-editor-load-more", "Load more")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .disabled(self.busy || !self.can_load())
                        .on_click(cx.listener(|this, _, _window, cx| this.load_next_page(cx))),
                )
            })
    }

    fn row_count_label(&self) -> String {
        let rows = self.grid.as_ref().map_or(0, DataGrid::row_count);
        let key = if self.meta.primary_key.is_empty() {
            "no key".to_string()
        } else {
            format!("key: {}", self.meta.primary_key.join(", "))
        };
        let mut label = format!(
            "{rows} rows \u{b7} {} columns \u{b7} {key}",
            self.meta.columns.len()
        );
        if self.truncated {
            label.push_str(" (truncated)");
        }
        label
    }

    fn render_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(error) = &self.error {
            return Label::new(error.clone())
                .size(LabelSize::XSmall)
                .color(Color::Error)
                .into_any_element();
        }
        let Some(grid) = self.grid.as_ref() else {
            let message = if self.busy {
                "Loading..."
            } else {
                "No rows loaded"
            };
            return Label::new(message)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .into_any_element();
        };
        let visible = grid.visible_indices("");
        let weak = cx.entity().downgrade();
        let on_sort: GridCallback = {
            let weak = weak.clone();
            Rc::new(move |column: usize, _window: &mut Window, cx: &mut App| {
                weak.update(cx, |editor, cx| editor.sort_column(column, cx))
                    .ok();
            })
        };
        let on_select: GridCallback = Rc::new(
            move |row_index: usize, _window: &mut Window, cx: &mut App| {
                weak.update(cx, |editor, cx| editor.select_row(row_index, cx))
                    .ok();
            },
        );
        render_table(
            grid,
            visible,
            TableOptions {
                interaction: self.table_interaction.clone(),
                // Editing needs the real values, so masking stays off in the editor.
                masking_enabled: false,
                overrides: None,
                on_sort,
                on_select,
            },
            cx,
        )
        .into_any_element()
    }
}

fn sql_input(
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<TableDataEditor>,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = Editor::single_line(window, cx);
        editor.set_placeholder_text(placeholder, window, cx);
        editor
    })
}

fn input_field(
    editor: &Entity<Editor>,
    on_key_down: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    cx: &Context<TableDataEditor>,
) -> impl IntoElement {
    div()
        .flex_1()
        .on_key_down(on_key_down)
        .h(px(28.))
        .px_1()
        .bg(cx.theme().colors().editor_background)
        .border_1()
        .border_color(cx.theme().colors().border)
        .rounded_sm()
        .child(editor.clone())
}

impl Focusable for TableDataEditor {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<()> for TableDataEditor {}

impl Render for TableDataEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let banner = self.banner();
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(self.render_toolbar(cx))
            .when_some(banner, |column, (text, color)| {
                column.child(
                    div()
                        .px_2()
                        .py_1()
                        .child(Label::new(text).size(LabelSize::XSmall).color(color)),
                )
            })
            .child(div().flex_1().overflow_hidden().child(self.render_body(cx)))
            .child(self.render_actions(cx))
    }
}

impl Item for TableDataEditor {
    type Event = ();

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Table))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        SharedString::from(self.title.clone())
    }

    fn on_removed(&self, cx: &mut Context<Self>) {
        self.closed.set(true);
        self.release_cursor(cx);
    }
}

impl Drop for TableDataEditor {
    fn drop(&mut self) {
        let Some(token) = self.cursor.get() else {
            return;
        };
        let session = Arc::clone(&self.session);
        self.runtime.spawn(async move {
            if let Err(error) = session.close_cursor(token).await {
                tracing::warn!(%error, "failed to close table editor cursor");
            }
        });
    }
}

/// Opens the table's editor in `workspace`, or focuses the editor already open for it.
/// `panel` is the connection panel that reports disconnects to the editor.
pub(crate) fn open_table_data_editor(
    workspace: &mut Workspace,
    source: EditorSource,
    panel: Option<Entity<ConnectionPanel>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing = workspace
        .items_of_type::<TableDataEditor>(cx)
        .find(|editor| editor.read(cx).target == source.target);
    if let Some(editor) = existing {
        workspace.activate_item(&editor, true, true, window, cx);
        return;
    }
    let editor = cx.new(|cx| TableDataEditor::new(source, panel, window, cx));
    workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
    editor.update(cx, |editor, cx| editor.apply_inputs(cx));
}

#[cfg(test)]
mod tests;
