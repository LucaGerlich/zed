//! Pure helpers for the editor's pending changes: building the edit model from table metadata,
//! mapping grid rows to the rows they edit, drawing edits over the grid, and wording errors.

use std::collections::HashMap;

use ui::prelude::*;

use pgblade_core::data_edit::{
    CellEdit, CellTarget, EditableColumn, InsertRowId, PendingChanges, PlannedStatement, RowKey,
};
use pgblade_core::driver::{ApplyError, ApplyErrorKind};
use pgblade_core::result::{CellValue, ColumnMeta};
use pgblade_core::schema::ColumnInfo;

use super::TableMeta;
use crate::data_grid::CellOverride;

/// Values longer than this, or with a line break, are edited in the popover, not the input.
pub(super) const INLINE_EDIT_MAX_CHARS: usize = 500;

const ROW_CHANGED_MESSAGE: &str =
    "Row was changed or deleted by someone else \u{2014} refresh and retry";

pub(super) fn new_pending(meta: &TableMeta) -> PendingChanges {
    PendingChanges::new(editable_columns(&meta.columns), meta.primary_key.clone())
}

fn editable_columns(columns: &[ColumnInfo]) -> Vec<EditableColumn> {
    columns
        .iter()
        .map(|column| EditableColumn {
            name: column.name.clone(),
            type_name: column.data_type.clone(),
            nullable: column.nullable,
            has_default: column.default_value.is_some(),
            // The schema tree does not record generated columns, so none are flagged here. The
            // server rejects a statement that writes one, and that error is shown inline.
            generated: false,
        })
        .collect()
}

/// Grid positions of the key columns, in key order. Keys missing from the grid are skipped.
pub(super) fn primary_key_positions(columns: &[ColumnMeta], primary_key: &[String]) -> Vec<usize> {
    primary_key
        .iter()
        .filter_map(|name| columns.iter().position(|column| &column.name == name))
        .collect()
}

pub(super) fn key_for_row(row: &[CellValue], positions: &[usize]) -> Option<RowKey> {
    positions
        .iter()
        .map(|&position| row.get(position).cloned())
        .collect::<Option<Vec<_>>>()
        .map(RowKey)
}

/// The text an edit starts from. NULL starts empty, so typing replaces it.
pub(super) fn inline_text(cell: &CellValue) -> String {
    match cell {
        CellValue::Null => String::new(),
        other => other.display(),
    }
}

/// The text a cell shows for a value that is not edited.
pub(super) fn cell_display(cell: &CellValue) -> String {
    match cell {
        CellValue::Null => "NULL".to_string(),
        other => other.display(),
    }
}

pub(super) fn edit_display(edit: &CellEdit) -> String {
    match edit {
        CellEdit::Value(text) => text.clone(),
        CellEdit::Null => "NULL".to_string(),
        CellEdit::Default => "DEFAULT".to_string(),
    }
}

pub(super) fn needs_viewer(text: &str) -> bool {
    text.contains('\n') || text.chars().count() > INLINE_EDIT_MAX_CHARS
}

/// The row each statement of `generate_statements` changes, in statement order: deletes, then
/// updates, then inserts. Index `i` of this list belongs to statement `i`.
pub(super) fn statement_targets(pending: &PendingChanges) -> Vec<CellTarget> {
    let deletes = pending.deletes().iter().cloned().map(CellTarget::Existing);
    let updates = pending
        .updates()
        .map(|(key, _)| CellTarget::Existing(key.clone()));
    let inserts = pending
        .inserts()
        .map(|(id, _): (InsertRowId, _)| CellTarget::Inserted(id));
    deletes.chain(updates).chain(inserts).collect()
}

pub(super) fn sql_preview(statements: &[PlannedStatement]) -> String {
    statements
        .iter()
        .map(|statement| format!("{};", statement.sql))
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(super) fn save_error_message(error: &ApplyError) -> String {
    match &error.kind {
        ApplyErrorKind::RowCountMismatch { .. } => ROW_CHANGED_MESSAGE.to_string(),
        other => format!("{other}\n{}", error.statement),
    }
}

/// What the grid needs to draw pending changes over its rows.
pub(super) struct OverlayView<'a> {
    pub(super) pending: &'a PendingChanges,
    pub(super) rows: &'a [Vec<CellValue>],
    pub(super) columns: &'a [ColumnMeta],
    /// Rows below this index come from the table. The rest are insert rows, in insert order.
    pub(super) base_row_count: usize,
    pub(super) primary_key_positions: &'a [usize],
    /// The row the last save failed on.
    pub(super) failed: Option<&'a CellTarget>,
}

/// Overrides keyed by (row index, column index), for `CellOverrides`.
pub(super) fn cell_overrides(view: &OverlayView<'_>) -> HashMap<(usize, usize), CellOverride> {
    let inserts: Vec<(InsertRowId, &[(String, CellEdit)])> = view.pending.inserts().collect();
    let mut overrides = HashMap::new();
    for (row_index, row) in view.rows.iter().enumerate() {
        let target = if row_index < view.base_row_count {
            let Some(key) = key_for_row(row, view.primary_key_positions) else {
                continue;
            };
            CellTarget::Existing(key)
        } else {
            let Some((id, _)) = inserts.get(row_index - view.base_row_count) else {
                continue;
            };
            CellTarget::Inserted(*id)
        };
        let deleted =
            matches!(&target, CellTarget::Existing(key) if view.pending.deletes().contains(key));
        for (column_index, column) in view.columns.iter().enumerate() {
            let Some(cell) = row.get(column_index) else {
                continue;
            };
            let edit = view.pending.edit_for(&target, &column.name);
            let text_override = if deleted {
                Some(CellOverride {
                    text: cell_display(cell),
                    color: Color::Muted,
                    strikethrough: true,
                })
            } else if let Some(edit) = edit {
                Some(CellOverride {
                    text: edit_display(edit),
                    color: Color::Accent,
                    strikethrough: false,
                })
            } else if matches!(target, CellTarget::Inserted(_)) {
                Some(CellOverride {
                    text: "DEFAULT".to_string(),
                    color: Color::Muted,
                    strikethrough: false,
                })
            } else {
                None
            };
            let failed = view.failed == Some(&target);
            let override_entry = match (text_override, failed) {
                (Some(entry), _) => Some(entry),
                (None, true) => Some(CellOverride {
                    text: cell_display(cell),
                    color: Color::Error,
                    strikethrough: false,
                }),
                (None, false) => None,
            };
            if let Some(entry) = override_entry {
                overrides.insert((row_index, column_index), entry);
            }
        }
    }
    overrides
}
