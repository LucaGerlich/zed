//! Editing in the table data editor: inline cell edits, the pending changes they build, the SQL
//! preview, and the transactional save. The tab owns the state; these methods change it.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use editor::Editor;
use gpui::{AnyElement, App, Context, Entity, Focusable, KeyDownEvent, Window, div};
use tokio::runtime::Runtime;
use ui::prelude::*;
use ui::{Button, ButtonStyle, Label, LabelSize};

use pgblade_core::data_edit::{
    CellEdit, CellTarget, DataEditError, PlannedStatement, TableRef, generate_statements, seed_text,
};
use pgblade_core::driver::{ApplyError, DatabaseSession};
use pgblade_core::result::CellValue;

use super::pending::{
    OverlayView, cell_overrides, key_for_row, key_text, needs_viewer, new_pending,
    primary_key_positions, save_error_message, sql_preview, statement_targets,
};
use super::{TableDataEditor, input_field};
use crate::data_grid::CellOverrides;
use crate::run_with_confirmation;

const VIEWER_NOTE: &str =
    "Long or multi-line values are edited here. The full cell viewer arrives in M4.";
const ROW_NOT_LOADED: &str = "The selected row is no longer loaded \u{2014} select it again";
const DISCONNECTED_SAVE: &str = "Disconnected \u{2014} reconnect before saving";

/// A single-line input open over the active cell. `prefill` is the text it opened with. Committing
/// that same text changes nothing. `original` is the stored value's text, or None for an insert.
pub(super) struct InlineEdit {
    pub(super) target: CellTarget,
    pub(super) column: usize,
    pub(super) input: Entity<Editor>,
    pub(super) prefill: String,
    pub(super) original: Option<String>,
}

/// The cell that keyboard and button actions apply to. The target follows its row across
/// reloads and loads, so an action can only reach the row the user chose.
#[derive(Clone)]
pub(super) struct CellFocus {
    pub(super) target: CellTarget,
    pub(super) column: usize,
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
        prefill: String,
        original: Option<String>,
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

    /// The target of a grid row: its key for a table row, its insert id for an added row.
    /// Tables without a key have no targets, because every row would share the empty key.
    fn row_target(&self, row_index: usize) -> Option<CellTarget> {
        let grid = self.grid.as_ref()?;
        if row_index < self.base_row_count {
            if self.meta.primary_key.is_empty() {
                return None;
            }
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

    /// The grid row a target is drawn on now, or None when the row is no longer loaded.
    pub(super) fn resolve_row(&self, target: &CellTarget) -> Option<usize> {
        match target {
            CellTarget::Existing(key) => self.key_index.get(&key_text(key)).copied(),
            CellTarget::Inserted(id) => self
                .pending
                .inserts()
                .position(|(row_id, _)| row_id == *id)
                .map(|position| self.base_row_count + position),
        }
    }

    fn selected_row(&self) -> Option<usize> {
        self.selected
            .as_ref()
            .and_then(|target| self.resolve_row(target))
    }

    /// The focused cell and its current grid row. Errors say why no action can run.
    fn focused_cell(&self) -> Result<(CellFocus, usize), String> {
        let focus = self
            .active_cell
            .clone()
            .ok_or_else(|| "Select a cell first".to_string())?;
        let row_index = self
            .resolve_row(&focus.target)
            .ok_or_else(|| ROW_NOT_LOADED.to_string())?;
        Ok((focus, row_index))
    }

    /// Makes `target` the selected row and `column` of it the focused cell.
    fn focus_cell(&mut self, target: Option<CellTarget>, column: usize, cx: &mut Context<Self>) {
        let unchanged = self
            .active_cell
            .as_ref()
            .is_some_and(|focus| Some(&focus.target) == target.as_ref() && focus.column == column);
        if !unchanged {
            self.inline_edit = None;
        }
        self.selected = target.clone();
        self.active_cell = target.map(|target| CellFocus { target, column });
        self.sync_selection_highlight();
        cx.notify();
    }

    fn column_name(&self, column: usize) -> Option<String> {
        self.grid
            .as_ref()?
            .columns()
            .get(column)
            .map(|column| column.name.clone())
    }

    /// Rebuilds the grid rows as the table's rows followed by one placeholder row per insert,
    /// then re-indexes the table rows by key and redraws the selection on its new row.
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
        self.key_index = self.build_key_index();
        self.sync_selection_highlight();
    }

    fn build_key_index(&self) -> HashMap<String, usize> {
        let Some(grid) = self.grid.as_ref() else {
            return HashMap::new();
        };
        let positions = primary_key_positions(grid.columns(), &self.meta.primary_key);
        if positions.is_empty() {
            return HashMap::new();
        }
        grid.rows()
            .iter()
            .take(self.base_row_count)
            .enumerate()
            .filter_map(|(row_index, row)| {
                key_for_row(row, &positions).map(|key| (key_text(&key), row_index))
            })
            .collect()
    }

    fn sync_selection_highlight(&mut self) {
        let selected = self.selected_row();
        if let Some(grid) = self.grid.as_mut() {
            grid.clear_selection();
            if let Some(row_index) = selected {
                grid.toggle_selection(row_index);
            }
        }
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
        let target = self.row_target(row_index);
        self.focus_cell(target, column, cx);
    }

    /// Toggles the selection of a row, as a row click does.
    pub(super) fn select_row(&mut self, row_index: usize, cx: &mut Context<Self>) {
        let target = if self.selected_row() == Some(row_index) {
            None
        } else {
            self.row_target(row_index)
        };
        self.selected = target;
        self.sync_selection_highlight();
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
        match self.open_inline_edit(window, cx) {
            Ok(()) => self.edit_message = None,
            Err(message) => self.edit_message = Some(message),
        }
        cx.notify();
    }

    fn open_inline_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (focus, row_index) = self.focused_cell()?;
        let column_name = self
            .column_name(focus.column)
            .ok_or_else(|| "the column no longer exists".to_string())?;
        let cell = self
            .grid
            .as_ref()
            .and_then(|grid| grid.rows().get(row_index))
            .and_then(|row| row.get(focus.column))
            .cloned()
            .unwrap_or(CellValue::Null);
        if let CellValue::Unsupported { type_name } = &cell {
            return Err(format!("A value of type {type_name} cannot be edited here"));
        }
        let is_insert = matches!(focus.target, CellTarget::Inserted(_));
        let original = if is_insert {
            None
        } else {
            Some(seed_text(&cell).map_err(|error| error.to_string())?)
        };
        let prefill = match self.pending.edit_for(&focus.target, &column_name) {
            Some(CellEdit::Value(text)) => text.clone(),
            Some(CellEdit::Null | CellEdit::Default) => String::new(),
            None => original.clone().unwrap_or_default(),
        };
        if needs_viewer(&prefill) {
            self.open_viewer(focus.target, focus.column, prefill, original, window, cx);
            return Ok(());
        }
        let input = cx.new(|cx| Editor::single_line(window, cx));
        input.update(cx, |input, cx| input.set_text(prefill.as_str(), window, cx));
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.inline_edit = Some(InlineEdit {
            target: focus.target,
            column: focus.column,
            input,
            prefill,
            original,
        });
        Ok(())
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
        let prefill = edit.prefill.clone();
        let original = edit.original.clone();
        match self.commit_text(target, column, &prefill, original.as_deref(), text) {
            Ok(()) => {
                self.inline_edit = None;
                self.edit_message = None;
            }
            Err(message) => self.edit_message = Some(message),
        }
        window.focus(&self.grid_focus, cx);
        cx.notify();
    }

    /// Records committed text for a cell. Text the editor opened with changes nothing. Text equal
    /// to the stored value's original text removes the edit, so nothing is written for a value
    /// the user put back.
    fn commit_text(
        &mut self,
        target: CellTarget,
        column: usize,
        prefill: &str,
        original: Option<&str>,
        text: String,
    ) -> Result<(), String> {
        if text == prefill {
            return Ok(());
        }
        if original == Some(text.as_str()) {
            return self.restore_cell(target, column);
        }
        self.apply_edit(target, column, CellEdit::Value(text))
    }

    /// Drops the pending edit of one cell, if it has one.
    fn restore_cell(&mut self, target: CellTarget, column: usize) -> Result<(), String> {
        let column_name = self
            .column_name(column)
            .ok_or_else(|| "the column no longer exists".to_string())?;
        if self.pending.edit_for(&target, &column_name).is_none() {
            return Ok(());
        }
        self.pending
            .clear_cell(target, &column_name)
            .map_err(|error| error.to_string())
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
        self.edit_message = match self.focused_cell() {
            Ok((focus, _)) => self.apply_edit(focus.target, focus.column, edit).err(),
            Err(message) => Some(message),
        };
        cx.notify();
    }

    pub(super) fn revert_active_cell(&mut self, cx: &mut Context<Self>) {
        self.edit_message = match self.focused_cell() {
            Ok((focus, _)) => self.restore_cell(focus.target, focus.column).err(),
            Err(message) => Some(message),
        };
        cx.notify();
    }

    pub(super) fn add_row(&mut self, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        match self.pending.add_insert_row() {
            Ok(id) => {
                self.sync_insert_rows();
                self.edit_message = None;
                self.focus_cell(Some(CellTarget::Inserted(id)), 0, cx);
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
        let Some(target) = self.selected_target(cx) else {
            return;
        };
        let (outcome, notice) = match target {
            CellTarget::Existing(key) => {
                let dropped = self
                    .edited_column_names(&CellTarget::Existing(key.clone()))
                    .len();
                let notice = (dropped > 0).then(|| {
                    format!("Marked for deletion; its {dropped} pending cell edit(s) were dropped")
                });
                (self.pending.mark_delete(key), notice)
            }
            CellTarget::Inserted(id) => {
                let removed = self.pending.remove_insert_row(id);
                if removed.is_ok() {
                    self.selected = None;
                    self.active_cell = None;
                    self.sync_insert_rows();
                }
                (removed, None)
            }
        };
        self.record_outcome(outcome, notice, cx);
    }

    /// The selected row's target, or the reason no row action can run.
    fn selected_target(&mut self, cx: &mut Context<Self>) -> Option<CellTarget> {
        let Some(target) = self.selected.clone() else {
            self.edit_message = Some("Select a row first".to_string());
            cx.notify();
            return None;
        };
        if self.resolve_row(&target).is_none() {
            self.edit_message = Some(ROW_NOT_LOADED.to_string());
            cx.notify();
            return None;
        }
        Some(target)
    }

    /// Reverts the selected row: its cell edits and deletion, or the added row itself.
    pub(super) fn revert_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.selected_target(cx) else {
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
        self.record_outcome(outcome, None, cx);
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

    fn record_outcome(
        &mut self,
        outcome: Result<(), DataEditError>,
        notice: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.edit_message = match outcome {
            Ok(()) => notice,
            Err(error) => Some(error.to_string()),
        };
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
        prefill: String,
        original: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = cx.new(|cx| Editor::multi_line(window, cx));
        editor.update(cx, |editor, cx| {
            editor.set_text(prefill.as_str(), window, cx)
        });
        self.overlay = Some(Overlay::Viewer {
            editor,
            target,
            column,
            prefill,
            original,
        });
        self.edit_message = Some(VIEWER_NOTE.to_string());
        cx.notify();
    }

    pub(super) fn commit_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (editor, target, column, prefill, original) = match self.overlay.as_ref() {
            Some(Overlay::Viewer {
                editor,
                target,
                column,
                prefill,
                original,
            }) => (
                editor.clone(),
                target.clone(),
                *column,
                prefill.clone(),
                original.clone(),
            ),
            _ => return,
        };
        let text = editor.read(cx).text(cx);
        match self.commit_text(target, column, &prefill, original.as_deref(), text) {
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
        let is_insert = matches!(self.active_cell.as_ref()?.target, CellTarget::Inserted(_));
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
