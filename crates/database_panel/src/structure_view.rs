mod sections;

use std::sync::Arc;

use editor::Editor;
use gpui::{App, Context, Entity, EventEmitter, FocusHandle, Focusable, Render, Task, Window, div};
use tokio::runtime::Runtime;
use tokio::task::AbortHandle;
use ui::prelude::*;
use ui::{Button, ButtonStyle, Icon, IconName, Label, LabelSize};
use workspace::notifications::NotificationId;
use workspace::{Item, Workspace};

use pgblade_core::completion::{Resolution, resolve_object_at};
use pgblade_core::connection::ConnectionId;
use pgblade_core::driver::DatabaseSession;
use pgblade_core::error::QueryError;
use pgblade_core::schema::TableKind;
use pgblade_postgres::introspection::{TableStructureRows, fetch_table_structure};

use crate::connection_panel::{ConnectionPanel, table_ddl, table_kind};
use crate::result_panel::format_query_error;
use crate::table_data_editor::TableTarget;
use crate::{TableStructure, focused_editor, resolve_editor_target, statement_source_from_editor};
use sections::{Section, SectionBody, TableSection, build_sections};

const DISCONNECTED: &str = "Disconnected \u{2014} reconnect to refresh";

/// The session and table a structure view reads from. The session is the connection's metadata
/// session at the time the view opens; refresh rebinds it after a reconnect.
pub(crate) struct StructureSource {
    pub(crate) target: TableTarget,
    pub(crate) connection_name: String,
    pub(crate) session: Arc<dyn DatabaseSession>,
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) ddl: Option<String>,
    pub(crate) kind: Option<TableKind>,
}

pub struct StructureView {
    focus_handle: FocusHandle,
    title: String,
    target: TableTarget,
    connection_panel: Option<gpui::WeakEntity<ConnectionPanel>>,
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    ddl: Option<String>,
    kind: Option<TableKind>,
    sections: Vec<Section>,
    loading: bool,
    error: Option<String>,
    /// Dropping the task abandons the pending load, so a closed tab never writes back.
    load_task: Option<Task<()>>,
    /// Aborts the query task on the runtime when the view drops, which stops the wait for it.
    load_abort: Option<AbortHandle>,
}

impl Drop for StructureView {
    fn drop(&mut self) {
        if let Some(abort) = self.load_abort.take() {
            abort.abort();
        }
    }
}

impl StructureView {
    fn new(
        source: StructureSource,
        panel: Option<Entity<ConnectionPanel>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = format!(
            "{}.{} \u{2014} {} (structure)",
            source.target.schema, source.target.table, source.connection_name
        );
        Self {
            focus_handle: cx.focus_handle(),
            title,
            target: source.target,
            connection_panel: panel.as_ref().map(Entity::downgrade),
            session: source.session,
            runtime: source.runtime,
            ddl: source.ddl,
            kind: source.kind,
            sections: Vec::new(),
            loading: false,
            error: None,
            load_task: None,
            load_abort: None,
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        cx.notify();

        let session = Arc::clone(&self.session);
        let schema = self.target.schema.clone();
        let table = self.target.table.clone();
        let query = self
            .runtime
            .spawn(async move { fetch_table_structure(session.as_ref(), &schema, &table).await });
        self.load_abort = Some(query.abort_handle());
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let outcome = match query.await {
                Ok(outcome) => outcome,
                Err(join_error) => Err(QueryError::Other {
                    message: format!("runtime error: {join_error}"),
                }),
            };
            if this
                .update(cx, |view, cx| view.finish_load(outcome, cx))
                .is_err()
            {
                tracing::debug!("structure view closed before its load finished");
            }
        }));
    }

    fn finish_load(
        &mut self,
        outcome: Result<TableStructureRows, QueryError>,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        match outcome {
            Ok(structure) => {
                self.sections = build_sections(&structure, self.ddl.as_deref(), self.kind);
                self.error = None;
            }
            Err(error) => {
                self.sections.clear();
                self.error = Some(format_query_error(&error));
            }
        }
        cx.notify();
    }

    /// Rebinds to the connection's current session and DDL before reloading. A connection that
    /// is gone shows the disconnect notice instead of loading.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if let Some(panel) = self
            .connection_panel
            .as_ref()
            .and_then(|panel| panel.upgrade())
        {
            let current = {
                let panel = panel.read(cx);
                panel.session(self.target.connection_id).map(|session| {
                    let tree = panel.schema_tree(self.target.connection_id);
                    let ddl = tree
                        .and_then(|tree| table_ddl(tree, &self.target.schema, &self.target.table));
                    let kind = tree
                        .and_then(|tree| table_kind(tree, &self.target.schema, &self.target.table));
                    (session, panel.runtime(), ddl, kind)
                })
            };
            let Some((session, runtime, ddl, kind)) = current else {
                self.sections.clear();
                self.error = Some(DISCONNECTED.to_string());
                cx.notify();
                return;
            };
            self.session = session;
            self.runtime = runtime;
            self.ddl = ddl;
            self.kind = kind;
        }
        self.load(cx);
    }
}

impl ConnectionPanel {
    pub(crate) fn structure_source(
        &self,
        connection_id: pgblade_core::connection::ConnectionId,
        schema: &str,
        table: &str,
    ) -> Option<StructureSource> {
        let session = self.session(connection_id)?;
        Some(StructureSource {
            target: TableTarget {
                connection_id,
                schema: schema.to_string(),
                table: table.to_string(),
            },
            connection_name: self.connection_name(connection_id),
            session,
            runtime: self.runtime(),
            ddl: self
                .schema_tree(connection_id)
                .and_then(|tree| table_ddl(tree, schema, table)),
            kind: self
                .schema_tree(connection_id)
                .and_then(|tree| table_kind(tree, schema, table)),
        })
    }
}

pub(crate) fn open_structure_view(
    workspace: &mut Workspace,
    source: StructureSource,
    panel: Option<Entity<ConnectionPanel>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing = workspace
        .items_of_type::<StructureView>(cx)
        .find(|view| view.read(cx).target == source.target);
    if let Some(view) = existing {
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let view = cx.new(|cx| StructureView::new(source, panel, cx));
    workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
    view.update(cx, |view, cx| view.load(cx));
}

impl Focusable for StructureView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<()> for StructureView {}

impl Item for StructureView {
    type Event = ();

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Table))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        SharedString::from(self.title.clone())
    }
}

impl Render for StructureView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = h_flex()
            .px_2()
            .py_1()
            .gap_2()
            .items_center()
            .child(Label::new(self.title.clone()).size(LabelSize::Small))
            .child(div().flex_1())
            .when(self.loading, |row| {
                row.child(
                    Label::new("Loading\u{2026}")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .child(
                Button::new("structure-refresh", "Refresh")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .disabled(self.loading)
                    .on_click(cx.listener(|this, _, _window, cx| this.refresh(cx))),
            );

        let body = if self.sections.is_empty() && self.loading {
            Label::new("Loading the table structure\u{2026}")
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .into_any_element()
        } else {
            v_flex()
                .id("structure-body")
                .flex_1()
                .overflow_y_scroll()
                .p_2()
                .gap_4()
                .children(
                    self.sections
                        .iter()
                        .map(|section| render_section(section, cx)),
                )
                .into_any_element()
        };

        v_flex()
            .size_full()
            .key_context("PgStructureView")
            .track_focus(&self.focus_handle)
            .child(header)
            .when_some(self.error.clone(), |column, text| {
                column.child(
                    div()
                        .px_2()
                        .py_1()
                        .child(Label::new(text).size(LabelSize::XSmall).color(Color::Error)),
                )
            })
            .child(body)
    }
}

fn render_section(section: &Section, cx: &App) -> impl IntoElement {
    let content = match &section.body {
        SectionBody::Table(table) => render_table(table).into_any_element(),
        SectionBody::Text(text) => div()
            .child(
                Label::new(text.clone())
                    .size(LabelSize::XSmall)
                    .buffer_font(cx),
            )
            .into_any_element(),
    };
    v_flex()
        .gap_1()
        .child(Label::new(section.title).size(LabelSize::Small))
        .child(content)
}

fn render_table(table: &TableSection) -> impl IntoElement {
    let header = h_flex()
        .gap_2()
        .children(table.headers.iter().map(|header| {
            div().flex_1().min_w_0().child(
                Label::new(*header)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        }));
    let rows = table.rows.iter().map(|row| {
        h_flex().gap_2().children(row.iter().map(|cell| {
            div()
                .flex_1()
                .min_w_0()
                .child(Label::new(cell.clone()).size(LabelSize::XSmall))
        }))
    });
    v_flex()
        .gap_px()
        .child(header)
        .when(table.rows.is_empty(), |column| {
            column.child(
                Label::new(table.empty_text)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        })
        .children(rows)
}

pub(crate) fn table_structure_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(editor) = focused_editor(workspace, window, cx) else {
        show_structure_message(
            workspace,
            "Focus a SQL editor to show a table's structure.",
            cx,
        );
        return;
    };
    table_structure_in_editor(workspace, &editor, window, cx);
}

// The rerun resolves against the editor that started the action, not whichever editor has
// focus once the binding has connected.
fn table_structure_in_editor(
    workspace: &mut Workspace,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (text, selection, cursor, _is_sql) = statement_source_from_editor(editor, cx);
    let (text, cursor) = match selection.and_then(|range| text.get(range).map(str::to_string)) {
        Some(selected) => {
            let end = selected.len();
            (selected, end)
        }
        None => (text, cursor),
    };
    let rerun_editor = editor.downgrade();
    let target = match resolve_editor_target(
        workspace,
        Some(editor),
        move |workspace, window, cx| {
            if let Some(editor) = rerun_editor.upgrade() {
                table_structure_in_editor(workspace, &editor, window, cx);
            }
        },
        window,
        cx,
    ) {
        Ok(target) => target,
        Err(message) => {
            show_structure_message(workspace, &message, cx);
            return;
        }
    };
    let connection_id = target.connection_id;
    let resolution = workspace.panel::<ConnectionPanel>(cx).and_then(|panel| {
        panel
            .read(cx)
            .schema_tree(connection_id)
            .map(|tree| resolve_object_at(&text, cursor, tree))
    });
    let Some(resolution) = resolution else {
        let message = format!("The schema of {} is still loading.", target.connection_name);
        show_structure_message(workspace, &message, cx);
        return;
    };
    let workspace_handle = cx.entity();
    window.defer(cx, move |window, cx| {
        open_structure_resolution(&workspace_handle, connection_id, resolution, window, cx);
    });
}

fn open_structure_resolution(
    workspace: &Entity<Workspace>,
    connection_id: ConnectionId,
    resolution: Resolution,
    window: &mut Window,
    cx: &mut App,
) {
    match resolution {
        Resolution::Table { schema, name }
        | Resolution::View { schema, name }
        | Resolution::MaterializedView { schema, name } => {
            let Some(panel) = workspace.read(cx).panel::<ConnectionPanel>(cx) else {
                return;
            };
            let source = panel
                .read(cx)
                .structure_source(connection_id, &schema, &name);
            match source {
                Some(source) => workspace.update(cx, |workspace, cx| {
                    open_structure_view(workspace, source, Some(panel), window, cx);
                }),
                None => show_structure_toast(workspace, "The database is not connected.", cx),
            }
        }
        other => {
            let message = other
                .message()
                .unwrap_or_else(|| "No table under the cursor".to_string());
            show_structure_toast(workspace, &message, cx);
        }
    }
}

fn show_structure_message(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        workspace::Toast::new(
            NotificationId::unique::<TableStructure>(),
            message.to_string(),
        ),
        cx,
    );
}

fn show_structure_toast(workspace: &Entity<Workspace>, message: &str, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        show_structure_message(workspace, message, cx);
    });
}
