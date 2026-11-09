//! Pure helpers for the editor's pending changes: building the edit model from table metadata,
//! mapping grid rows to the rows they edit, drawing edits over the grid, and wording errors.

use std::collections::HashMap;

use ui::prelude::*;

use pgblade_core::data_edit::{
    CellEdit, CellTarget, DataEditError, EditableColumn, InsertRowId, PendingChanges,
    PlannedStatement, RowKey,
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
            // Always-identity columns reject explicit values, so they are read-only like
            // generated ones. BY DEFAULT identity accepts an explicit value and stays editable.
            generated: column.generated || column.identity_always,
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
    /// The target the last save failed on.
    pub(super) failed: Option<&'a CellTarget>,
}

/// Overrides keyed by (row index, column index), for `CellOverrides`. Only the pending entries are
/// visited, so the work follows the edits rather than the size of the grid.
pub(super) fn cell_overrides(
    view: &OverlayView<'_>,
    row_of: impl Fn(&CellTarget) -> Option<usize>,
) -> HashMap<(usize, usize), CellOverride> {
    let column_index: HashMap<&str, usize> = view
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| (column.name.as_str(), index))
        .collect();
    let mut overrides = HashMap::new();
    for (key, edits) in view.pending.updates() {
        let Some(row_index) = row_of(&CellTarget::Existing(key.clone())) else {
            continue;
        };
        for (name, edit) in edits {
            if let Some(&column) = column_index.get(name.as_str()) {
                overrides.insert(
                    (row_index, column),
                    CellOverride {
                        text: edit_display(edit),
                        color: Color::Accent,
                        strikethrough: false,
                    },
                );
            }
        }
    }
    for key in view.pending.deletes() {
        let Some(row_index) = row_of(&CellTarget::Existing(key.clone())) else {
            continue;
        };
        let Some(row) = view.rows.get(row_index) else {
            continue;
        };
        for (column, cell) in row.iter().enumerate() {
            overrides.insert(
                (row_index, column),
                CellOverride {
                    text: cell_display(cell),
                    color: Color::Muted,
                    strikethrough: true,
                },
            );
        }
    }
    for (id, edits) in view.pending.inserts() {
        let Some(row_index) = row_of(&CellTarget::Inserted(id)) else {
            continue;
        };
        for (column, meta) in view.columns.iter().enumerate() {
            let entry = match edits.iter().find(|(name, _)| name == &meta.name) {
                Some((_, edit)) => CellOverride {
                    text: edit_display(edit),
                    color: Color::Accent,
                    strikethrough: false,
                },
                None => CellOverride {
                    text: "DEFAULT".to_string(),
                    color: Color::Muted,
                    strikethrough: false,
                },
            };
            overrides.insert((row_index, column), entry);
        }
    }
    if let Some(failed) = view.failed
        && let Some(row_index) = row_of(failed)
        && let Some(row) = view.rows.get(row_index)
    {
        for (column, cell) in row.iter().enumerate() {
            overrides
                .entry((row_index, column))
                .or_insert(CellOverride {
                    text: cell_display(cell),
                    color: Color::Error,
                    strikethrough: false,
                });
        }
    }
    overrides
}

/// The pending changes left once `saved` has been written. An edit counts as saved only while it
/// still holds the value that was saved, so edits made during the save survive it.
pub(super) fn without_saved(
    current: &PendingChanges,
    saved: &PendingChanges,
) -> Result<PendingChanges, DataEditError> {
    let mut remaining = current.clone();
    for (key, edits) in saved.updates() {
        let target = CellTarget::Existing(key.clone());
        for (name, edit) in edits {
            if remaining.edit_for(&target, name) == Some(edit) {
                remaining.clear_cell(target.clone(), name)?;
            }
        }
    }
    for key in saved.deletes() {
        if remaining.deletes().contains(key) {
            remaining.unmark_delete(key)?;
        }
    }
    for (id, edits) in saved.inserts() {
        let unchanged = remaining
            .inserts()
            .any(|(current_id, current_edits)| current_id == id && current_edits == edits);
        if unchanged {
            remaining.remove_insert_row(id)?;
        }
    }
    Ok(remaining)
}

/// Identifies a row key in the editor's key index. Debug output keeps value types apart.
pub(super) fn key_text(key: &RowKey) -> String {
    format!("{:?}", key.0)
}

/// The note shown while pending edits target rows the grid does not show.
pub(super) fn off_page_note(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some(
            "1 pending change is on a row not currently shown \u{2014} see Preview SQL".to_string(),
        ),
        n => Some(format!(
            "{n} pending changes are on rows not currently shown \u{2014} see Preview SQL"
        )),
    }
}
