//! Editing in the table data editor: inline cell edits, the pending changes they build, the SQL
//! preview, and the transactional save. The tab owns the state; these methods change it.

use std::rc::Rc;
use std::sync::Arc;

use editor::Editor;
use gpui::{AnyElement, App, Context, Entity, Focusable, KeyDownEvent, Window, div};
use tokio::runtime::Runtime;
use ui::prelude::*;
use ui::{Button, ButtonStyle, Label, LabelSize};

use pgblade_core::data_edit::{
    CellEdit, CellTarget, DataEditError, PlannedStatement, TableRef, generate_statements,
};
use pgblade_core::driver::{ApplyError, DatabaseSession};
use pgblade_core::result::CellValue;

use super::pending::{
    OverlayView, cell_overrides, inline_text, key_for_row, needs_viewer, new_pending,
    primary_key_positions, save_error_message, sql_preview, statement_targets,
};
use super::{TableDataEditor, input_field};
use crate::data_grid::{CellOverrides, DataGrid};
use crate::run_with_confirmation;

const VIEWER_NOTE: &str =
    "Long or multi-line values are edited here. The full cell viewer arrives in M4.";
const DISCONNECTED_SAVE: &str = "Disconnected \u{2014} reconnect before saving";

/// A single-line input open over the active cell.
pub(super) struct InlineEdit {
    pub(super) target: CellTarget,
    pub(super) column: usize,
    pub(super) input: Entity<Editor>,
}

/// A panel that replaces the grid while open.
pub(super) enum Overlay {
    /// The SQL the pending changes would run. Read-only.
    Preview { editor: Entity<Editor> },
    /// A multi-line editor for one cell.
    Viewer {
        editor: Entity<Editor>,
        target: CellTarget,
        column: usize,
    },
}

type SaveCallback = Box<dyn FnOnce(&mut App)>;

/// Runs the apply on the runtime that owns the user connection. A join failure becomes an
/// `ApplyError`, so the caller keeps the pending changes like any other failed save.
#[cfg(not(test))]
async fn apply_on_runtime(
    runtime: &Runtime,
    session: Arc<dyn DatabaseSession>,
    statements: Vec<PlannedStatement>,
) -> Result<Vec<u64>, ApplyError> {
    match runtime
        .spawn(async move { session.apply_changes(statements).await })
        .await
    {
        Ok(result) => result,
        Err(join_error) => Err(ApplyError {
            statement_index: None,
            statement: String::new(),
            kind: pgblade_core::driver::ApplyErrorKind::Query(
                pgblade_core::error::QueryError::Other {
                    message: format!("runtime error: {join_error}"),
                },
            ),
        }),
    }
}

/// The gpui test scheduler rejects activity on tokio worker threads, so tests await the fake
/// session inline, as `run_on_runtime` does for queries.
#[cfg(test)]
async fn apply_on_runtime(
    _runtime: &Runtime,
    session: Arc<dyn DatabaseSession>,
    statements: Vec<PlannedStatement>,
) -> Result<Vec<u64>, ApplyError> {
    session.apply_changes(statements).await
}

impl TableDataEditor {
    /// Whether the table accepts edits right now.
    pub(super) fn editable(&self) -> bool {
        self.meta.read_only_reason.is_none() && self.can_load() && self.grid.is_some()
    }

    fn table_ref(&self) -> TableRef {
        TableRef {
            schema: self.target.schema.clone(),
            name: self.target.table.clone(),
        }
    }

    /// The row a grid row index edits: a key for a table row, an insert id for an added row.
    fn row_target(&self, row_index: usize) -> Option<CellTarget> {
        let grid = self.grid.as_ref()?;
        if row_index < self.base_row_count {
            let positions = primary_key_positions(grid.columns(), &self.meta.primary_key);
            let row = grid.rows().get(row_index)?;
            key_for_row(row, &positions).map(CellTarget::Existing)
        } else {
            self.pending
                .inserts()
                .nth(row_index - self.base_row_count)
                .map(|(id, _)| CellTarget::Inserted(id))
        }
    }

    fn column_name(&self, column: usize) -> Option<String> {
        self.grid
            .as_ref()?
            .columns()
            .get(column)
            .map(|column| column.name.clone())
    }

    /// Rebuilds the grid rows as the table's rows followed by one placeholder row per insert.
    pub(super) fn sync_insert_rows(&mut self) {
        let Some(grid) = self.grid.as_mut() else {
            return;
        };
        let width = grid.columns().len();
        let mut rows = grid.take_rows();
        rows.truncate(self.base_row_count);
        rows.extend(self.pending.inserts().map(|_| vec![CellValue::Null; width]));
        grid.replace_rows(rows);
        grid.refresh_visible_indices("");
    }

    /// Adds rows read from the table after the ones already loaded, keeping insert rows last.
    pub(super) fn append_table_rows(&mut self, new_rows: Vec<Vec<CellValue>>) {
        let Some(grid) = self.grid.as_mut() else {
            return;
        };
        let mut rows = grid.take_rows();
        rows.truncate(self.base_row_count);
        rows.extend(new_rows);
        self.base_row_count = rows.len();
        grid.replace_rows(rows);
        self.sync_insert_rows();
    }

    pub(super) fn select_cell(&mut self, row_index: usize, column: usize, cx: &mut Context<Self>) {
        if self.active_cell != Some((row_index, column)) {
            self.inline_edit = None;
        }
        if let Some(grid) = self.grid.as_mut()
            && grid.selected() != Some(row_index)
        {
            grid.toggle_selection(row_index);
        }
        self.active_cell = Some((row_index, column));
        cx.notify();
    }

    pub(super) fn cell_clicked(
        &mut self,
        row_index: usize,
        column: usize,
        double_click: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_cell(row_index, column, cx);
        window.focus(&self.grid_focus, cx);
        if double_click {
            self.begin_inline_edit(window, cx);
        }
    }

    /// Opens the input for the active cell, prefilled with its current text. Long and
    /// multi-line values open the popover editor instead.
    pub(super) fn begin_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() || self.inline_edit.is_some() {
            return;
        }
        let Some((row_index, column)) = self.active_cell else {
            return;
        };
        let (Some(target), Some(column_name)) =
            (self.row_target(row_index), self.column_name(column))
        else {
            return;
        };
        let stored = self.pending.edit_for(&target, &column_name).cloned();
        let cell = self
            .grid
            .as_ref()
            .and_then(|grid| grid.rows().get(row_index))
            .and_then(|row| row.get(column))
            .cloned()
            .unwrap_or(CellValue::Null);
        let current = match &stored {
            Some(CellEdit::Value(text)) => text.clone(),
            Some(CellEdit::Null | CellEdit::Default) => String::new(),
            None => inline_text(&cell),
        };
        let full = match &stored {
            Some(CellEdit::Value(text)) => text.clone(),
            _ => cell.display(),
        };
        if needs_viewer(&full) {
            self.open_viewer(target, column, &full, window, cx);
            return;
        }
        let input = cx.new(|cx| Editor::single_line(window, cx));
        input.update(cx, |input, cx| input.set_text(current.as_str(), window, cx));
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.inline_edit = Some(InlineEdit {
            target,
            column,
            input,
        });
        self.edit_message = None;
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn inline_edit_input(&self) -> Option<Entity<Editor>> {
        self.inline_edit.as_ref().map(|edit| edit.input.clone())
    }

    /// Commits the inline text into the pending changes. A rejected edit keeps the input open
    /// with the reason shown.
    pub(super) fn commit_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.inline_edit.as_ref() else {
            return;
        };
        let text = edit.input.read(cx).text(cx);
        let (target, column) = (edit.target.clone(), edit.column);
        match self.apply_edit(target, column, CellEdit::Value(text)) {
            Ok(()) => {
                self.inline_edit = None;
                self.edit_message = None;
            }
            Err(message) => self.edit_message = Some(message),
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn cancel_inline_edit(&mut self, cx: &mut Context<Self>) {
        self.inline_edit = None;
        self.edit_message = None;
        cx.notify();
    }

    fn apply_edit(
        &mut self,
        target: CellTarget,
        column: usize,
        edit: CellEdit,
    ) -> Result<(), String> {
        let column_name = self
            .column_name(column)
            .ok_or_else(|| "the column no longer exists".to_string())?;
        self.pending
            .set_cell(target, &column_name, edit)
            .map_err(|error| error.to_string())
    }

    /// Sets the active cell to `edit`: NULL, DEFAULT, or a typed value.
    pub(super) fn edit_active_cell(&mut self, edit: CellEdit, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let Some((row_index, column)) = self.active_cell else {
            return;
        };
        let Some(target) = self.row_target(row_index) else {
            return;
        };
        self.edit_message = self.apply_edit(target, column, edit).err();
        cx.notify();
    }

    pub(super) fn revert_active_cell(&mut self, cx: &mut Context<Self>) {
        let Some((row_index, column)) = self.active_cell else {
            return;
        };
        let (Some(target), Some(column_name)) =
            (self.row_target(row_index), self.column_name(column))
        else {
            return;
        };
        self.edit_message = if self.pending.edit_for(&target, &column_name).is_some() {
            self.pending
                .clear_cell(target, &column_name)
                .err()
                .map(|error| error.to_string())
        } else {
            None
        };
        cx.notify();
    }

    pub(super) fn add_row(&mut self, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        match self.pending.add_insert_row() {
            Ok(_) => {
                self.sync_insert_rows();
                let new_row = self.base_row_count + self.pending.inserts().count() - 1;
                self.edit_message = None;
                self.select_cell(new_row, 0, cx);
            }
            Err(error) => {
                self.edit_message = Some(error.to_string());
                cx.notify();
            }
        }
    }

    /// Marks the selected table row for deletion, or drops the selected added row.
    pub(super) fn delete_selected_row(&mut self, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let Some(row_index) = self.grid.as_ref().and_then(DataGrid::selected) else {
            return;
        };
        let Some(target) = self.row_target(row_index) else {
            return;
        };
        let outcome = match target {
            CellTarget::Existing(key) => self.pending.mark_delete(key),
            CellTarget::Inserted(id) => {
                let removed = self.pending.remove_insert_row(id);
                if removed.is_ok() {
                    self.sync_insert_rows();
                    if let Some(grid) = self.grid.as_mut() {
                        grid.clear_selection();
                    }
                    self.active_cell = None;
                }
                removed
            }
        };
        self.record_outcome(outcome, cx);
    }

    /// Reverts the selected row: its cell edits and deletion, or the added row itself.
    pub(super) fn revert_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(row_index) = self.grid.as_ref().and_then(DataGrid::selected) else {
            return;
        };
        let Some(target) = self.row_target(row_index) else {
            return;
        };
        let outcome = match &target {
            CellTarget::Existing(key) => {
                let edited_columns = self.edited_column_names(&target);
                let cleared = edited_columns
                    .iter()
                    .try_for_each(|name| self.pending.clear_cell(target.clone(), name));
                match cleared {
                    Ok(()) if self.pending.deletes().contains(key) => {
                        self.pending.unmark_delete(key)
                    }
                    other => other,
                }
            }
            CellTarget::Inserted(id) => self.pending.remove_insert_row(*id),
        };
        self.sync_insert_rows();
        self.record_outcome(outcome, cx);
    }

    fn edited_column_names(&self, target: &CellTarget) -> Vec<String> {
        let Some(grid) = self.grid.as_ref() else {
            return Vec::new();
        };
        grid.columns()
            .iter()
            .filter(|column| self.pending.edit_for(target, &column.name).is_some())
            .map(|column| column.name.clone())
            .collect()
    }

    pub(super) fn revert_all(&mut self, cx: &mut Context<Self>) {
        self.pending = new_pending(&self.meta);
        self.inline_edit = None;
        self.edit_message = None;
        self.save_error = None;
        self.failed_target = None;
        self.sync_insert_rows();
        cx.notify();
    }

    fn record_outcome(&mut self, outcome: Result<(), DataEditError>, cx: &mut Context<Self>) {
        self.edit_message = outcome.err().map(|error| error.to_string());
        cx.notify();
    }

    pub(super) fn preview_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match generate_statements(&self.table_ref(), &self.pending) {
            Ok(statements) => {
                let text = sql_preview(&statements);
                let editor = cx.new(|cx| Editor::multi_line(window, cx));
                editor.update(cx, |editor, cx| {
                    editor.set_text(text.as_str(), window, cx);
                    editor.set_read_only(true);
                });
                self.overlay = Some(Overlay::Preview { editor });
                self.edit_message = None;
            }
            Err(error) => self.edit_message = Some(error.to_string()),
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn preview_text(&self, cx: &App) -> Option<String> {
        match &self.overlay {
            Some(Overlay::Preview { editor }) => Some(editor.read(cx).text(cx)),
            _ => None,
        }
    }

    fn open_viewer(
        &mut self,
        target: CellTarget,
        column: usize,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = cx.new(|cx| Editor::multi_line(window, cx));
        editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
        self.overlay = Some(Overlay::Viewer {
            editor,
            target,
            column,
        });
        self.edit_message = Some(VIEWER_NOTE.to_string());
        cx.notify();
    }

    pub(super) fn commit_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (editor, target, column) = match self.overlay.as_ref() {
            Some(Overlay::Viewer {
                editor,
                target,
                column,
            }) => (editor.clone(), target.clone(), *column),
            _ => return,
        };
        let text = editor.read(cx).text(cx);
        match self.apply_edit(target, column, CellEdit::Value(text)) {
            Ok(()) => {
                self.overlay = None;
                self.edit_message = None;
            }
            Err(message) => self.edit_message = Some(message),
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_save(window, cx, Box::new(|_: &mut App| {}));
    }

    /// Confirms and runs the pending changes. `on_applied` runs once they are committed. It is
    /// dropped when the save fails or is cancelled, so a waiter sees that as a failure.
    pub(super) fn start_save(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_applied: SaveCallback,
    ) {
        if self.pending.is_empty() {
            on_applied(cx);
            return;
        }
        if !self.can_load() {
            self.save_error = Some(DISCONNECTED_SAVE.to_string());
            cx.notify();
            return;
        }
        let statements = match generate_statements(&self.table_ref(), &self.pending) {
            Ok(statements) => statements,
            Err(error) => {
                self.save_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let targets = statement_targets(&self.pending);
        if targets.len() != statements.len() {
            self.save_error = Some("the statements do not match the pending changes".to_string());
            cx.notify();
            return;
        }
        self.save_error = None;
        self.edit_message = None;
        cx.notify();
        let texts: Vec<String> = statements
            .iter()
            .map(|statement| statement.sql.clone())
            .collect();
        let weak = cx.entity().downgrade();
        run_with_confirmation(
            &texts,
            self.environment,
            false,
            window,
            cx,
            move |cx: &mut App| {
                // Confirmation can run synchronously while this editor is already being
                // updated, so the save starts once that update has finished.
                cx.defer(move |cx| {
                    weak.update(cx, |editor, cx| {
                        editor.run_save(statements, targets, on_applied, cx);
                    })
                    .ok();
                });
            },
        );
    }

    fn run_save(
        &mut self,
        statements: Vec<PlannedStatement>,
        targets: Vec<CellTarget>,
        on_applied: SaveCallback,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.can_load() {
            self.save_error = Some(DISCONNECTED_SAVE.to_string());
            cx.notify();
            return;
        }
        self.busy = true;
        // Applying closes any cursor this editor left open on the connection.
        self.cursor.set(None);
        self.save_error = None;
        cx.notify();

        let session = Arc::clone(&self.session);
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let outcome = apply_on_runtime(&runtime, session, statements).await;
            this.update(cx, |editor, cx| {
                editor.finish_save(outcome, &targets, on_applied, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_save(
        &mut self,
        outcome: Result<Vec<u64>, ApplyError>,
        targets: &[CellTarget],
        on_applied: SaveCallback,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        match outcome {
            Ok(_) => {
                self.pending = new_pending(&self.meta);
                self.inline_edit = None;
                self.failed_target = None;
                self.save_error = None;
                self.edit_message = None;
                self.apply_inputs(cx);
                on_applied(cx);
            }
            Err(error) => {
                self.failed_target = error
                    .statement_index
                    .and_then(|index| targets.get(index))
                    .cloned();
                self.save_error = Some(save_error_message(&error));
            }
        }
        cx.notify();
    }

    /// The row and column editing state drawn as a strip above the grid.
    pub(super) fn render_edit_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(edit) = self.inline_edit.as_ref() {
            let column_name = self.column_name(edit.column).unwrap_or_default();
            return Some(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .child(
                        Label::new(format!("Editing {column_name}"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(input_field(
                        &edit.input,
                        cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            // The grid body handles Enter to start an edit; keep it from
                            // starting a new one right after this input commits.
                            cx.stop_propagation();
                            match event.keystroke.key.as_str() {
                                "enter" => this.commit_inline_edit(window, cx),
                                "escape" => this.cancel_inline_edit(cx),
                                _ => {}
                            }
                        }),
                        cx,
                    ))
                    .child(
                        Label::new("Enter commits \u{b7} Esc cancels")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .into_any_element(),
            );
        }
        let (row_index, _) = self.active_cell?;
        let target = self.row_target(row_index)?;
        let is_insert = matches!(target, CellTarget::Inserted(_));
        Some(
            h_flex()
                .px_2()
                .py_1()
                .gap_1()
                .items_center()
                .child(
                    Button::new("data-editor-cell-edit", "Edit cell")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .disabled(!self.editable())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.begin_inline_edit(window, cx);
                        })),
                )
                .child(
                    Button::new("data-editor-cell-null", "Set NULL")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .disabled(!self.editable())
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.edit_active_cell(CellEdit::Null, cx);
                        })),
                )
                .when(is_insert, |row| {
                    row.child(
                        Button::new("data-editor-cell-default", "Set DEFAULT")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .disabled(!self.editable())
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.edit_active_cell(CellEdit::Default, cx);
                            })),
                    )
                })
                .child(
                    Button::new("data-editor-cell-revert", "Revert cell")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .on_click(cx.listener(|this, _, _window, cx| this.revert_active_cell(cx))),
                )
                .child(div().flex_1())
                .child(
                    Label::new(if is_insert { "Added row" } else { "Table row" })
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .into_any_element(),
        )
    }

    /// The preview or viewer panel that replaces the grid, if one is open.
    pub(super) fn render_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (editor, title) = match self.overlay.as_ref()? {
            Overlay::Preview { editor } => (editor.clone(), "SQL that Save would run"),
            Overlay::Viewer { editor, .. } => (editor.clone(), "Edit value"),
        };
        let is_viewer = matches!(self.overlay, Some(Overlay::Viewer { .. }));
        let mut panel = v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .child(
                        Label::new(title)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1())
                    .when(is_viewer, |row| {
                        row.child(
                            Button::new("data-editor-viewer-apply", "Apply")
                                .style(ButtonStyle::Subtle)
                                .label_size(LabelSize::XSmall)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_viewer(window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("data-editor-overlay-close", "Close")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_overlay(window, cx);
                            })),
                    ),
            )
            .child(div().flex_1().overflow_hidden().child(editor));
        if is_viewer {
            panel = panel.child(
                div().px_2().py_1().child(
                    Label::new("Edits here are staged, like inline edits. Apply to keep them.")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            );
        }
        Some(panel.into_any_element())
    }

    /// Cell overrides that draw the pending changes over the grid rows.
    pub(super) fn grid_overrides(&self) -> Option<CellOverrides> {
        let grid = self.grid.as_ref()?;
        let positions = primary_key_positions(grid.columns(), &self.meta.primary_key);
        let overrides = cell_overrides(&OverlayView {
            pending: &self.pending,
            rows: grid.rows(),
            columns: grid.columns(),
            base_row_count: self.base_row_count,
            primary_key_positions: &positions,
            failed: self.failed_target.as_ref(),
        });
        let lookup: CellOverrides = Rc::new(move |row_index, column_index| {
            overrides.get(&(row_index, column_index)).cloned()
        });
        Some(lookup)
    }
}
