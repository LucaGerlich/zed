//! The cell viewer's side of the table data editor. A viewer opened on the focused cell applies
//! its text and NULL through the same pending-change path that inline edits use.

use std::rc::Rc;

use gpui::{App, Context};

use pgblade_core::data_edit::{CellEdit, CellTarget, seed_text};
use pgblade_core::result::CellValue;

use super::TableDataEditor;
use super::editing::{CellFocus, ROW_NOT_LOADED};
use crate::cell_viewer::{CellEditing, CellViewerRequest, ViewerWrite, ViewerWriter, pretty_json};

impl TableDataEditor {
    /// The viewer request for the focused cell. Editing is offered only where inline edits are
    /// allowed; unsupported values stay read-only.
    pub(crate) fn cell_viewer_request(
        &self,
        cx: &mut Context<Self>,
    ) -> Result<CellViewerRequest, String> {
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
        let editable = self.editable() && !matches!(value, CellValue::Unsupported { .. });
        let editing = if editable {
            Some(self.cell_editing(focus, &value, cx)?)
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

    /// The text the viewer opens with and the writer its buttons call. The prefill follows the
    /// inline edit: a pending edit's text, else the stored text. JSON opens pretty-printed.
    fn cell_editing(
        &self,
        focus: CellFocus,
        value: &CellValue,
        cx: &mut Context<Self>,
    ) -> Result<CellEditing, String> {
        let column_name = self
            .column_name(focus.column)
            .ok_or_else(|| "the column no longer exists".to_string())?;
        let is_insert = matches!(focus.target, CellTarget::Inserted(_));
        let original = if is_insert {
            None
        } else {
            Some(seed_text(value).map_err(|error| error.to_string())?)
        };
        let prefill = match self.pending.edit_for(&focus.target, &column_name) {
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

    /// Applies a viewer's text or NULL to the cell it was opened on, through the inline edit rules.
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
            ViewerWrite::Null => {
                let row_index = self
                    .resolve_row(target)
                    .ok_or_else(|| ROW_NOT_LOADED.to_string())?;
                let focus = CellFocus {
                    target: target.clone(),
                    column,
                };
                self.apply_cell_action(focus, row_index, CellEdit::Null)
            }
        };
        cx.notify();
        outcome
    }
}
