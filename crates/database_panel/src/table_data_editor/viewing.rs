use std::rc::Rc;

use gpui::{App, Context, WeakEntity, Window};

use pgblade_core::data_edit::{CellEdit, CellTarget, seed_text};
use pgblade_core::result::CellValue;

use super::TableDataEditor;
use super::editing::{CellFocus, ROW_NOT_LOADED};
use crate::cell_viewer::{
    CellEditing, CellViewer, CellViewerRequest, ViewerWrite, ViewerWriter, grid_cell_request,
    pretty_json,
};

impl TableDataEditor {
    pub(crate) fn cell_viewer_request(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Result<CellViewerRequest, String> {
        if self.inline_edit.is_some() {
            return Err("Finish the inline edit first".to_string());
        }
        if !self.grid_focus.contains_focused(window, cx) {
            return Err("Focus a cell in the grid to view it".to_string());
        }
        if self.active_cell.is_none() {
            return self.grid_selection_request();
        }
        let (focus, row_index) = self.focused_cell()?;
        let column_name = self
            .column_name(focus.column)
            .ok_or_else(|| "the column no longer exists".to_string())?;
        let type_name = self
            .grid
            .as_ref()
            .and_then(|grid| grid.columns().get(focus.column))
            .map(|column| column.type_name.clone())
            .unwrap_or_default();
        let value = self.cell_value(row_index, focus.column);
        let generated = self
            .pending
            .columns()
            .iter()
            .any(|column| column.name == column_name && column.generated);
        let editable =
            self.editable() && !generated && !matches!(value, CellValue::Unsupported { .. });
        let editing = if editable {
            Some(self.cell_editing(focus, column_name.as_str(), &value, cx)?)
        } else {
            None
        };
        Ok(CellViewerRequest {
            column_name,
            type_name,
            value,
            editing,
        })
    }

    pub(super) fn open_cell_viewer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let request = self.cell_viewer_request(window, cx)?;
        let workspace = self
            .workspace
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .ok_or_else(|| "The data editor is not open in a workspace".to_string())?;
        workspace.update(cx, |workspace, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                CellViewer::new(request, window, cx)
            });
        });
        Ok(())
    }

    /// Tables without a key have no cell targets, so their selected grid cell is viewed read-only.
    fn grid_selection_request(&self) -> Result<CellViewerRequest, String> {
        let grid = self
            .grid
            .as_ref()
            .ok_or_else(|| "Select a cell first".to_string())?;
        let (row_index, column) = grid
            .selected_cell()
            .ok_or_else(|| "Select a cell first".to_string())?;
        grid_cell_request(grid, row_index, column)
    }

    fn cell_editing(
        &self,
        focus: CellFocus,
        column_name: &str,
        value: &CellValue,
        cx: &mut Context<Self>,
    ) -> Result<CellEditing, String> {
        let is_insert = matches!(focus.target, CellTarget::Inserted(_));
        let original = if is_insert {
            None
        } else {
            Some(seed_text(value).map_err(|error| error.to_string())?)
        };
        let prefill = match self.pending.edit_for(&focus.target, column_name) {
            Some(CellEdit::Value(text)) => text.clone(),
            Some(CellEdit::Null | CellEdit::Default) => String::new(),
            None => match value {
                CellValue::Json(raw) => pretty_json(raw),
                _ => original.clone().unwrap_or_default(),
            },
        };
        let weak = cx.entity().downgrade();
        let target = focus.target;
        let column = focus.column;
        let write_prefill = prefill.clone();
        let write: ViewerWriter = Rc::new(move |write: ViewerWrite, cx: &mut App| {
            match weak.update(cx, |editor, cx| {
                editor.write_from_viewer(
                    &target,
                    column,
                    &write_prefill,
                    original.as_deref(),
                    write,
                    cx,
                )
            }) {
                Ok(outcome) => outcome,
                Err(error) => Err(error.to_string()),
            }
        });
        Ok(CellEditing { prefill, write })
    }

    fn write_from_viewer(
        &mut self,
        target: &CellTarget,
        column: usize,
        prefill: &str,
        original: Option<&str>,
        write: ViewerWrite,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let outcome = match write {
            ViewerWrite::Text(text) => {
                self.commit_text(target.clone(), column, prefill, original, text)
            }
            ViewerWrite::Null => self.apply_viewer_edit(target, column, CellEdit::Null),
            ViewerWrite::Empty => {
                self.apply_viewer_edit(target, column, CellEdit::Value(String::new()))
            }
        };
        cx.notify();
        outcome
    }

    fn apply_viewer_edit(
        &mut self,
        target: &CellTarget,
        column: usize,
        edit: CellEdit,
    ) -> Result<(), String> {
        let row_index = self
            .resolve_row(target)
            .ok_or_else(|| ROW_NOT_LOADED.to_string())?;
        let focus = CellFocus {
            target: target.clone(),
            column,
        };
        self.apply_cell_action(focus, row_index, edit)
    }
}
