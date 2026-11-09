//! Cell editing for the table data editor: the selected row and focused cell, inline and
//! viewer edits, and the pending changes they record.

use std::collections::HashMap;

use editor::Editor;
use gpui::{AppContext, ClipboardItem, Context, Entity, Focusable, Window};

use pgblade_core::data_edit::{CellEdit, CellTarget, DataEditError, TableRef, seed_text};
use pgblade_core::result::CellValue;

use crate::copy_formats::CopyFormat;
use crate::data_grid::{CellClick, CellMenuAction};

use super::TableDataEditor;
use super::pending::{key_for_row, key_text, needs_viewer, new_pending, primary_key_positions};

fn unsupported_message(type_name: &str) -> String {
    format!("A value of type {type_name} cannot be edited here")
}

pub(super) const ROW_NOT_LOADED: &str =
    "The selected row is no longer loaded \u{2014} select it again";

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
}

impl TableDataEditor {
    /// Whether the table accepts edits right now.
    pub(super) fn editable(&self) -> bool {
        self.meta.read_only_reason.is_none() && self.can_load() && self.grid.is_some()
    }

    pub(super) fn table_ref(&self) -> TableRef {
        TableRef {
            schema: self.target.schema.clone(),
            name: self.target.table.clone(),
        }
    }

    /// The target of a grid row: its key for a table row, its insert id for an added row.
    /// Tables without a key have no targets, because every row would share the empty key.
    pub(super) fn row_target(&self, row_index: usize) -> Option<CellTarget> {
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

    /// Pending edits and deletes on table rows that are not on the current page.
    pub(super) fn off_page_pending_rows(&self) -> usize {
        let updates = self.pending.updates().map(|(key, _)| key);
        let deletes = self.pending.deletes().iter();
        updates
            .chain(deletes)
            .filter(|key| {
                self.resolve_row(&CellTarget::Existing((*key).clone()))
                    .is_none()
            })
            .count()
    }

    pub(super) fn selected_row(&self) -> Option<usize> {
        self.selected
            .as_ref()
            .and_then(|target| self.resolve_row(target))
    }

    /// The focused cell and its current grid row. Errors say why no action can run.
    pub(super) fn focused_cell(&self) -> Result<(CellFocus, usize), String> {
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
    pub(super) fn focus_cell(
        &mut self,
        target: Option<CellTarget>,
        column: usize,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn column_name(&self, column: usize) -> Option<String> {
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

    pub(super) fn build_key_index(&self) -> HashMap<String, usize> {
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

    pub(super) fn sync_selection_highlight(&mut self) {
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
        if let Some(grid) = self.grid.as_mut() {
            grid.select_cell(row_index, column);
        }
        cx.notify();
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

    /// A shift-click extends the grid selection without moving the editing target. Any other
    /// click selects the cell and focuses the grid, and a double click starts an edit.
    pub(super) fn cell_clicked(
        &mut self,
        row_index: usize,
        column: usize,
        click: CellClick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.grid_focus, cx);
        if click.shift {
            if let Some(grid) = self.grid.as_mut() {
                grid.extend_selection(row_index, column, "");
            }
            cx.notify();
            return;
        }
        self.select_cell(row_index, column, cx);
        if click.double {
            self.begin_inline_edit(window, cx);
        }
    }

    /// Cmd+C. Copies the loaded values of the selected rows, or of a single selected cell.
    /// Pending edits are not copied, and an open inline edit keeps its own copy.
    pub(super) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if self.inline_edit.is_some() {
            return;
        }
        let outcome = match self.grid.as_ref() {
            Some(grid) => grid.copy_selection_text("", self.base_row_count),
            None => return,
        };
        self.finish_copy(outcome, cx);
    }

    /// "Copy as" over the loaded values. Without a selection it covers every loaded row.
    pub(super) fn copy_as(
        &mut self,
        format: CopyFormat,
        column: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let source_table = (self.target.schema.clone(), self.target.table.clone());
        let outcome = match self.grid.as_ref() {
            Some(grid) => {
                grid.copy_as_text(format, column, "", Some(&source_table), self.base_row_count)
            }
            None => return,
        };
        self.finish_copy(outcome, cx);
    }

    fn finish_copy(&mut self, outcome: anyhow::Result<Option<String>>, cx: &mut Context<Self>) {
        match outcome {
            Ok(Some(text)) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Ok(None) => {}
            Err(error) => self.edit_message = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    /// A context-menu choice on a cell. A cell outside the selection becomes the selection, and
    /// viewing always targets the clicked cell.
    pub(super) fn cell_menu_action(
        &mut self,
        row_index: usize,
        column: usize,
        action: CellMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keeps_selection = action != CellMenuAction::ViewValue
            && self
                .grid
                .as_ref()
                .is_some_and(|grid| grid.is_cell_selected(row_index, column, ""));
        if !keeps_selection {
            self.select_cell(row_index, column, cx);
        }
        match action {
            CellMenuAction::Copy => self.copy_selection(cx),
            CellMenuAction::CopyAs(format) => self.copy_as(format, Some(column), cx),
            CellMenuAction::ViewValue => {
                if let Err(message) = self.open_cell_viewer(window, cx) {
                    self.edit_message = Some(message);
                    cx.notify();
                }
            }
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

    pub(super) fn open_inline_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (focus, row_index) = self.focused_cell()?;
        let column_name = self
            .column_name(focus.column)
            .ok_or_else(|| "the column no longer exists".to_string())?;
        let cell = self.cell_value(row_index, focus.column);
        if let CellValue::Unsupported { type_name } = &cell {
            return Err(unsupported_message(type_name));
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
            return self.open_cell_viewer(window, cx);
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
    pub(super) fn commit_text(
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
    pub(super) fn restore_cell(&mut self, target: CellTarget, column: usize) -> Result<(), String> {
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

    pub(super) fn apply_edit(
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
            Ok((focus, row_index)) => self.apply_cell_action(focus, row_index, edit).err(),
            Err(message) => Some(message),
        };
        cx.notify();
    }

    /// Set NULL and Set empty string follow the rules of typed text: a table row already holding
    /// that value changes nothing, and setting it over a typed edit puts the original back.
    /// Unsupported values are refused.
    pub(super) fn apply_cell_action(
        &mut self,
        focus: CellFocus,
        row_index: usize,
        edit: CellEdit,
    ) -> Result<(), String> {
        let cell = self.cell_value(row_index, focus.column);
        if let CellValue::Unsupported { type_name } = &cell {
            return Err(unsupported_message(type_name));
        }
        let is_table_row = matches!(focus.target, CellTarget::Existing(_));
        // An added cell with no edit already reads DEFAULT, so DEFAULT over it changes nothing.
        let unchanged = match &edit {
            CellEdit::Null => is_table_row && cell.is_null(),
            CellEdit::Default => !is_table_row,
            CellEdit::Value(text) if text.is_empty() => {
                is_table_row && matches!(&cell, CellValue::Text(original) if original.is_empty())
            }
            CellEdit::Value(_) => false,
        };
        if unchanged {
            return self.restore_cell(focus.target, focus.column);
        }
        self.apply_edit(focus.target, focus.column, edit)
    }

    pub(super) fn cell_value(&self, row_index: usize, column: usize) -> CellValue {
        self.grid
            .as_ref()
            .and_then(|grid| grid.rows().get(row_index))
            .and_then(|row| row.get(column))
            .cloned()
            .unwrap_or(CellValue::Null)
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
    pub(super) fn selected_target(&mut self, cx: &mut Context<Self>) -> Option<CellTarget> {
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

    pub(super) fn edited_column_names(&self, target: &CellTarget) -> Vec<String> {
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

    pub(super) fn record_outcome(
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
}
