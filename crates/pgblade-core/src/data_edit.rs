use crate::data_edit_literals::key_literal;
use crate::result::CellValue;
use crate::sql_quote::{quote_identifier, string_literal};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRef {
    pub schema: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableColumn {
    pub name: String,
    /// Display only. Generated SQL never contains type names.
    pub type_name: String,
    pub nullable: bool,
    pub has_default: bool,
    /// `GENERATED ALWAYS AS ... STORED` or `GENERATED ALWAYS AS IDENTITY`.
    pub generated: bool,
}

/// Primary key values in primary key column order.
#[derive(Debug, Clone, PartialEq)]
pub struct RowKey(pub Vec<CellValue>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellEdit {
    /// Text typed by the user, sent as an untyped string literal.
    Value(String),
    Null,
    Default,
}

/// Stable identity of an insert row. Positions shift when rows are removed, ids do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InsertRowId(u64);

#[derive(Debug, Clone, PartialEq)]
pub enum CellTarget {
    Existing(RowKey),
    Inserted(InsertRowId),
}

#[derive(Debug, Clone, PartialEq)]
struct UpdatedRow {
    key: RowKey,
    edits: Vec<(String, CellEdit)>,
}

#[derive(Debug, Clone, PartialEq)]
struct InsertedRow {
    id: InsertRowId,
    edits: Vec<(String, CellEdit)>,
}

/// Fields are private so the invariants hold: no update for a deleted key, no duplicate keys,
/// no empty edit lists. The table layout is captured here so every edit is checked against it.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingChanges {
    columns: Vec<EditableColumn>,
    primary_key: Vec<String>,
    updates: Vec<UpdatedRow>,
    inserts: Vec<InsertedRow>,
    deletes: Vec<RowKey>,
    next_insert_id: u64,
}

impl PendingChanges {
    pub fn new(columns: Vec<EditableColumn>, primary_key: Vec<String>) -> Self {
        Self {
            columns,
            primary_key,
            updates: Vec::new(),
            inserts: Vec::new(),
            deletes: Vec::new(),
            next_insert_id: 0,
        }
    }

    pub fn columns(&self) -> &[EditableColumn] {
        &self.columns
    }

    pub fn primary_key(&self) -> &[String] {
        &self.primary_key
    }

    pub fn updates(&self) -> impl Iterator<Item = (&RowKey, &[(String, CellEdit)])> {
        self.updates
            .iter()
            .map(|row| (&row.key, row.edits.as_slice()))
    }

    pub fn inserts(&self) -> impl Iterator<Item = (InsertRowId, &[(String, CellEdit)])> {
        self.inserts
            .iter()
            .map(|row| (row.id, row.edits.as_slice()))
    }

    pub fn deletes(&self) -> &[RowKey] {
        &self.deletes
    }

    pub fn edit_for(&self, target: &CellTarget, column_name: &str) -> Option<&CellEdit> {
        let edits = match target {
            CellTarget::Existing(key) => self
                .updates
                .iter()
                .find(|row| row.key == *key)
                .map(|row| row.edits.as_slice())?,
            CellTarget::Inserted(id) => self
                .inserts
                .iter()
                .find(|row| row.id == *id)
                .map(|row| row.edits.as_slice())?,
        };
        find_edit(edits, column_name)
    }

    pub fn set_cell(
        &mut self,
        target: CellTarget,
        column_name: &str,
        edit: CellEdit,
    ) -> Result<(), DataEditError> {
        assignable_column(&self.columns, column_name)?;
        match target {
            CellTarget::Existing(key) => {
                reject_nan_key(&key)?;
                self.require_primary_key()?;
                if self.primary_key.iter().any(|name| name == column_name) {
                    return Err(DataEditError::PrimaryKeyColumn);
                }
                // Rejected rather than dropped at save: the row is going away.
                if self.deletes.contains(&key) {
                    return Err(DataEditError::RowDeleted);
                }
                key_condition(&self.columns, &self.primary_key, &key)?;
                match self.updates.iter_mut().find(|row| row.key == key) {
                    Some(row) => upsert_edit(&mut row.edits, column_name, edit),
                    None => self.updates.push(UpdatedRow {
                        key,
                        edits: vec![(column_name.to_string(), edit)],
                    }),
                }
            }
            CellTarget::Inserted(id) => {
                let row = self
                    .inserts
                    .iter_mut()
                    .find(|row| row.id == id)
                    .ok_or(DataEditError::InsertRowNotFound { id })?;
                upsert_edit(&mut row.edits, column_name, edit);
            }
        }
        Ok(())
    }

    /// Reverting a cell that is not pending is an error, the same as targeting a missing row.
    pub fn clear_cell(
        &mut self,
        target: CellTarget,
        column_name: &str,
    ) -> Result<(), DataEditError> {
        find_column(&self.columns, column_name)?;
        match target {
            CellTarget::Existing(key) => {
                reject_nan_key(&key)?;
                let position = self
                    .updates
                    .iter()
                    .position(|row| row.key == key)
                    .ok_or(DataEditError::RowNotPending)?;
                self.updates[position]
                    .edits
                    .retain(|(name, _)| name != column_name);
                if self.updates[position].edits.is_empty() {
                    self.updates.remove(position);
                }
            }
            CellTarget::Inserted(id) => {
                let row = self
                    .inserts
                    .iter_mut()
                    .find(|row| row.id == id)
                    .ok_or(DataEditError::InsertRowNotFound { id })?;
                row.edits.retain(|(name, _)| name != column_name);
            }
        }
        Ok(())
    }

    pub fn add_insert_row(&mut self) -> Result<InsertRowId, DataEditError> {
        self.require_primary_key()?;
        let id = InsertRowId(self.next_insert_id);
        self.next_insert_id += 1;
        self.inserts.push(InsertedRow {
            id,
            edits: Vec::new(),
        });
        Ok(id)
    }

    pub fn remove_insert_row(&mut self, id: InsertRowId) -> Result<(), DataEditError> {
        let position = self
            .inserts
            .iter()
            .position(|row| row.id == id)
            .ok_or(DataEditError::InsertRowNotFound { id })?;
        self.inserts.remove(position);
        Ok(())
    }

    /// Drops pending updates for the row, so the saved statement is a single DELETE.
    pub fn mark_delete(&mut self, key: RowKey) -> Result<(), DataEditError> {
        reject_nan_key(&key)?;
        self.require_primary_key()?;
        key_condition(&self.columns, &self.primary_key, &key)?;
        self.updates.retain(|row| row.key != key);
        if !self.deletes.contains(&key) {
            self.deletes.push(key);
        }
        Ok(())
    }

    pub fn unmark_delete(&mut self, key: &RowKey) -> Result<(), DataEditError> {
        reject_nan_key(key)?;
        self.deletes.retain(|existing| existing != key);
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.change_count() == 0
    }

    /// Counts rows, not cells: one per updated row, inserted row and deleted row.
    pub fn change_count(&self) -> usize {
        self.updates.len() + self.inserts.len() + self.deletes.len()
    }

    fn require_primary_key(&self) -> Result<(), DataEditError> {
        if self.primary_key.is_empty() {
            return Err(DataEditError::NoPrimaryKey);
        }
        Ok(())
    }
}

fn find_edit<'edits>(
    edits: &'edits [(String, CellEdit)],
    column_name: &str,
) -> Option<&'edits CellEdit> {
    edits
        .iter()
        .find(|(name, _)| name == column_name)
        .map(|(_, edit)| edit)
}

fn upsert_edit(edits: &mut Vec<(String, CellEdit)>, column_name: &str, edit: CellEdit) {
    match edits.iter_mut().find(|(name, _)| name == column_name) {
        Some((_, existing)) => *existing = edit,
        None => edits.push((column_name.to_string(), edit)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedStatement {
    pub sql: String,
    /// `Some(1)` for UPDATE and DELETE, which must match exactly one row. `None` for INSERT.
    pub expected_rows: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DataEditError {
    #[error("there are no pending changes to save")]
    NoChanges,
    #[error("the table has no primary key, so its rows cannot be edited")]
    NoPrimaryKey,
    #[error("column '{column}' does not exist on the table")]
    UnknownColumn { column: String },
    #[error("column '{column}' is generated and cannot be edited")]
    GeneratedColumn { column: String },
    #[error("primary key columns cannot be edited")]
    PrimaryKeyColumn,
    #[error("rows whose primary key contains NaN cannot be edited")]
    NanPrimaryKey,
    #[error("primary key column '{column}' is NULL, so the row cannot be matched")]
    NullPrimaryKey { column: String },
    #[error("row key has {actual} values but the primary key has {expected} columns")]
    KeyLengthMismatch { expected: usize, actual: usize },
    #[error("a value of type {type_name} cannot be used to match a row")]
    UnsupportedKeyValue { type_name: String },
    #[error("the row is marked for deletion and cannot be edited")]
    RowDeleted,
    #[error("the row has no pending changes")]
    RowNotPending,
    #[error("the insert row no longer exists")]
    InsertRowNotFound { id: InsertRowId },
}

/// The text an edit of this value starts from: what Postgres reads back for it, `NULL` as empty.
/// Refuses values that have no text input form.
pub fn seed_text(value: &CellValue) -> Result<String, DataEditError> {
    crate::data_edit_literals::seed_text(value)
}

pub fn generate_statements(
    table: &TableRef,
    changes: &PendingChanges,
) -> Result<Vec<PlannedStatement>, DataEditError> {
    if changes.is_empty() {
        return Err(DataEditError::NoChanges);
    }
    changes.require_primary_key()?;
    let columns = changes.columns.as_slice();
    let primary_key = changes.primary_key.as_slice();
    let table_sql = qualified_table_name(table);
    let mut statements = Vec::new();

    for key in &changes.deletes {
        let condition = key_condition(columns, primary_key, key)?;
        statements.push(PlannedStatement {
            sql: format!("DELETE FROM {table_sql} WHERE {condition}"),
            expected_rows: Some(1),
        });
    }

    for row in &changes.updates {
        // Defense in depth: a deleted row's edits are dropped even if one slipped in.
        if row.edits.is_empty() || changes.deletes.contains(&row.key) {
            continue;
        }
        let mut assignments = Vec::with_capacity(row.edits.len());
        for (name, edit) in &row.edits {
            assignable_column(columns, name)?;
            if primary_key.iter().any(|key_name| key_name == name) {
                return Err(DataEditError::PrimaryKeyColumn);
            }
            assignments.push(format!(
                "{} = {}",
                quote_identifier(name),
                assignment_value(edit)
            ));
        }
        let condition = key_condition(columns, primary_key, &row.key)?;
        statements.push(PlannedStatement {
            sql: format!(
                "UPDATE {table_sql} SET {} WHERE {condition}",
                assignments.join(", ")
            ),
            expected_rows: Some(1),
        });
    }

    for row in &changes.inserts {
        statements.push(insert_statement(&table_sql, columns, &row.edits)?);
    }

    if statements.is_empty() {
        return Err(DataEditError::NoChanges);
    }
    Ok(statements)
}

fn insert_statement(
    table_sql: &str,
    columns: &[EditableColumn],
    edits: &[(String, CellEdit)],
) -> Result<PlannedStatement, DataEditError> {
    let mut names = Vec::new();
    let mut values = Vec::new();
    for (name, edit) in edits {
        assignable_column(columns, name)?;
        // An explicit DEFAULT is the same as leaving the column out of the INSERT.
        if matches!(edit, CellEdit::Default) {
            continue;
        }
        names.push(quote_identifier(name));
        values.push(assignment_value(edit));
    }

    let sql = if names.is_empty() {
        format!("INSERT INTO {table_sql} DEFAULT VALUES")
    } else {
        format!(
            "INSERT INTO {table_sql} ({}) VALUES ({})",
            names.join(", "),
            values.join(", ")
        )
    };
    Ok(PlannedStatement {
        sql,
        expected_rows: None,
    })
}

fn qualified_table_name(table: &TableRef) -> String {
    format!(
        "{}.{}",
        quote_identifier(&table.schema),
        quote_identifier(&table.name)
    )
}

fn find_column<'columns>(
    columns: &'columns [EditableColumn],
    name: &str,
) -> Result<&'columns EditableColumn, DataEditError> {
    columns
        .iter()
        .find(|column| column.name == name)
        .ok_or_else(|| DataEditError::UnknownColumn {
            column: name.to_string(),
        })
}

fn assignable_column<'columns>(
    columns: &'columns [EditableColumn],
    name: &str,
) -> Result<&'columns EditableColumn, DataEditError> {
    let column = find_column(columns, name)?;
    if column.generated {
        return Err(DataEditError::GeneratedColumn {
            column: name.to_string(),
        });
    }
    Ok(column)
}

/// Untyped literals let Postgres coerce the text to the column type, so no cast is emitted.
fn assignment_value(edit: &CellEdit) -> String {
    match edit {
        CellEdit::Value(text) => string_literal(text),
        CellEdit::Null => "NULL".to_string(),
        CellEdit::Default => "DEFAULT".to_string(),
    }
}

/// NaN never compares equal to itself, so a key containing it could not be matched in the
/// pending lists. Infinities compare equal and stay allowed.
fn reject_nan_key(key: &RowKey) -> Result<(), DataEditError> {
    if key.0.iter().any(contains_nan) {
        return Err(DataEditError::NanPrimaryKey);
    }
    Ok(())
}

fn contains_nan(value: &CellValue) -> bool {
    match value {
        CellValue::Float(number) => number.is_nan(),
        CellValue::Array(elements) => elements.iter().any(contains_nan),
        _ => false,
    }
}

fn key_condition(
    columns: &[EditableColumn],
    primary_key: &[String],
    key: &RowKey,
) -> Result<String, DataEditError> {
    if key.0.len() != primary_key.len() {
        return Err(DataEditError::KeyLengthMismatch {
            expected: primary_key.len(),
            actual: key.0.len(),
        });
    }
    let mut conditions = Vec::with_capacity(primary_key.len());
    for (name, value) in primary_key.iter().zip(&key.0) {
        let column = find_column(columns, name)?;
        let literal = key_literal(&column.name, value)?;
        conditions.push(format!("{} = {literal}", quote_identifier(&column.name)));
    }
    Ok(conditions.join(" AND "))
}

#[cfg(test)]
#[path = "data_edit_tests.rs"]
mod tests;
