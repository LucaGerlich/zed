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
    /// Catalog output from `format_type`. Display only: generated SQL never contains type names,
    /// because Postgres coerces untyped string literals to the target column type.
    pub type_name: String,
    pub nullable: bool,
    pub has_default: bool,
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

#[derive(Debug, Clone, PartialEq)]
pub enum CellTarget {
    Existing(RowKey),
    /// Index into `PendingChanges::inserts`.
    Inserted(usize),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PendingChanges {
    pub updates: Vec<(RowKey, Vec<(String, CellEdit)>)>,
    pub inserts: Vec<Vec<(String, CellEdit)>>,
    pub deletes: Vec<RowKey>,
}

impl PendingChanges {
    /// Rejects edits to a row marked for deletion. Saving would drop them silently, so the caller
    /// must unmark the row first.
    pub fn set_cell(
        &mut self,
        target: CellTarget,
        column: &str,
        edit: CellEdit,
    ) -> Result<(), DataEditError> {
        match target {
            CellTarget::Existing(key) => {
                if self.deletes.contains(&key) {
                    return Err(DataEditError::RowDeleted);
                }
                let position = self
                    .updates
                    .iter()
                    .position(|(existing, _)| *existing == key);
                let index = match position {
                    Some(index) => index,
                    None => {
                        self.updates.push((key, Vec::new()));
                        self.updates.len() - 1
                    }
                };
                upsert_edit(&mut self.updates[index].1, column, edit);
            }
            CellTarget::Inserted(index) => {
                let row = self
                    .inserts
                    .get_mut(index)
                    .ok_or(DataEditError::InsertRowNotFound { index })?;
                upsert_edit(row, column, edit);
            }
        }
        Ok(())
    }

    /// Reverts one cell back to its stored value. Removing the last edit of a row drops the row.
    pub fn clear_cell(&mut self, target: &CellTarget, column: &str) -> Result<(), DataEditError> {
        match target {
            CellTarget::Existing(key) => {
                if let Some(position) = self
                    .updates
                    .iter()
                    .position(|(existing, _)| existing == key)
                {
                    self.updates[position].1.retain(|(name, _)| name != column);
                    if self.updates[position].1.is_empty() {
                        self.updates.remove(position);
                    }
                }
            }
            CellTarget::Inserted(index) => {
                let row = self
                    .inserts
                    .get_mut(*index)
                    .ok_or(DataEditError::InsertRowNotFound { index: *index })?;
                row.retain(|(name, _)| name != column);
            }
        }
        Ok(())
    }

    /// Appends an insert row with every column at its default and returns its index.
    pub fn add_insert_row(&mut self) -> usize {
        self.inserts.push(Vec::new());
        self.inserts.len() - 1
    }

    pub fn remove_insert_row(&mut self, index: usize) -> Result<(), DataEditError> {
        if index >= self.inserts.len() {
            return Err(DataEditError::InsertRowNotFound { index });
        }
        self.inserts.remove(index);
        Ok(())
    }

    /// Drops pending updates for the row, so the saved statement is a single DELETE.
    pub fn mark_delete(&mut self, key: RowKey) {
        self.updates.retain(|(existing, _)| *existing != key);
        if !self.deletes.contains(&key) {
            self.deletes.push(key);
        }
    }

    pub fn unmark_delete(&mut self, key: &RowKey) {
        self.deletes.retain(|existing| existing != key);
    }

    pub fn is_empty(&self) -> bool {
        self.change_count() == 0
    }

    /// Counts changed rows, not cells: one per updated row, inserted row and deleted row.
    pub fn change_count(&self) -> usize {
        self.updates.len() + self.inserts.len() + self.deletes.len()
    }
}

fn upsert_edit(edits: &mut Vec<(String, CellEdit)>, column: &str, edit: CellEdit) {
    match edits.iter_mut().find(|(name, _)| name == column) {
        Some((_, existing)) => *existing = edit,
        None => edits.push((column.to_string(), edit)),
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
    #[error("primary key column '{column}' is NULL, so the row cannot be matched")]
    NullPrimaryKey { column: String },
    #[error("row key has {actual} values but the primary key has {expected} columns")]
    KeyLengthMismatch { expected: usize, actual: usize },
    #[error("a value of type {type_name} cannot be used to match a row")]
    UnsupportedKeyValue { type_name: String },
    #[error("the row is marked for deletion and cannot be edited")]
    RowDeleted,
    #[error("insert row {index} does not exist")]
    InsertRowNotFound { index: usize },
}

pub fn generate_statements(
    table: &TableRef,
    columns: &[EditableColumn],
    primary_key: &[String],
    changes: &PendingChanges,
) -> Result<Vec<PlannedStatement>, DataEditError> {
    if changes.is_empty() {
        return Err(DataEditError::NoChanges);
    }
    if primary_key.is_empty() {
        return Err(DataEditError::NoPrimaryKey);
    }

    let table_sql = qualified_table_name(table);
    let mut statements = Vec::new();

    for key in &changes.deletes {
        let condition = key_condition(columns, primary_key, key)?;
        statements.push(PlannedStatement {
            sql: format!("DELETE FROM {table_sql} WHERE {condition}"),
            expected_rows: Some(1),
        });
    }

    for (key, edits) in &changes.updates {
        if edits.is_empty() {
            continue;
        }
        let assignments = edits
            .iter()
            .map(|(name, edit)| {
                let column = find_column(columns, name)?;
                let value = assignment_value(edit);
                Ok(format!("{} = {value}", quote_identifier(&column.name)))
            })
            .collect::<Result<Vec<_>, DataEditError>>()?;
        let condition = key_condition(columns, primary_key, key)?;
        statements.push(PlannedStatement {
            sql: format!(
                "UPDATE {table_sql} SET {} WHERE {condition}",
                assignments.join(", ")
            ),
            expected_rows: Some(1),
        });
    }

    for edits in &changes.inserts {
        statements.push(insert_statement(&table_sql, columns, edits)?);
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
    let mut listed = Vec::new();
    for (name, edit) in edits {
        let column = find_column(columns, name)?;
        // An explicit DEFAULT is the same as leaving the column out of the INSERT.
        if matches!(edit, CellEdit::Default) {
            continue;
        }
        listed.push((quote_identifier(&column.name), assignment_value(edit)));
    }

    let sql = if listed.is_empty() {
        format!("INSERT INTO {table_sql} DEFAULT VALUES")
    } else {
        let names = listed
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let values = listed
            .iter()
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!("INSERT INTO {table_sql} ({names}) VALUES ({values})")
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

/// Untyped literals let Postgres coerce the text to the column type, so no cast is emitted.
fn assignment_value(edit: &CellEdit) -> String {
    match edit {
        CellEdit::Value(text) => string_literal(text),
        CellEdit::Null => "NULL".to_string(),
        CellEdit::Default => "DEFAULT".to_string(),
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

/// Plain numbers and booleans are used where Postgres parses them unambiguously. Values Postgres
/// only accepts as text (NaN, infinities) are quoted so they still coerce to the column type.
fn key_literal(column_name: &str, value: &CellValue) -> Result<String, DataEditError> {
    match value {
        CellValue::Null => Err(DataEditError::NullPrimaryKey {
            column: column_name.to_string(),
        }),
        CellValue::Boolean(flag) => Ok(flag.to_string()),
        CellValue::Integer(number) => Ok(number.to_string()),
        CellValue::Float(number) if number.is_nan() => Ok("'NaN'".to_string()),
        CellValue::Float(number) if number.is_infinite() && number.is_sign_positive() => {
            Ok("'Infinity'".to_string())
        }
        CellValue::Float(number) if number.is_infinite() => Ok("'-Infinity'".to_string()),
        CellValue::Float(number) => Ok(number.to_string()),
        CellValue::Unsupported { type_name } => Err(DataEditError::UnsupportedKeyValue {
            type_name: type_name.clone(),
        }),
        other => {
            let text = cell_text(other)?.unwrap_or_default();
            Ok(string_literal(&text))
        }
    }
}

/// The text Postgres accepts as this value's input. `None` means SQL NULL.
fn cell_text(value: &CellValue) -> Result<Option<String>, DataEditError> {
    let text = match value {
        CellValue::Null => return Ok(None),
        CellValue::Boolean(flag) => flag.to_string(),
        CellValue::Integer(number) => number.to_string(),
        CellValue::Float(number) => number.to_string(),
        CellValue::Text(text)
        | CellValue::Numeric(text)
        | CellValue::Json(text)
        | CellValue::Timestamp(text)
        | CellValue::Date(text)
        | CellValue::Time(text)
        | CellValue::Interval(text)
        | CellValue::Uuid(text) => text.clone(),
        CellValue::Bytes(bytes) => format!(
            "\\x{}",
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ),
        CellValue::Array(elements) => array_literal(elements)?,
        CellValue::Unsupported { type_name } => {
            return Err(DataEditError::UnsupportedKeyValue {
                type_name: type_name.clone(),
            });
        }
    };
    Ok(Some(text))
}

fn array_literal(elements: &[CellValue]) -> Result<String, DataEditError> {
    let parts = elements
        .iter()
        .map(array_element)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!("{{{}}}", parts.join(",")))
}

fn array_element(element: &CellValue) -> Result<String, DataEditError> {
    let Some(text) = cell_text(element)? else {
        return Ok("NULL".to_string());
    };
    if matches!(element, CellValue::Array(_)) {
        return Ok(text);
    }
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TableRef {
        TableRef {
            schema: "public".to_string(),
            name: "orders".to_string(),
        }
    }

    fn column(name: &str, type_name: &str) -> EditableColumn {
        EditableColumn {
            name: name.to_string(),
            type_name: type_name.to_string(),
            nullable: true,
            has_default: false,
        }
    }

    fn orders_columns() -> Vec<EditableColumn> {
        vec![
            column("tenant_id", "integer"),
            column("order_no", "text"),
            column("amount", "numeric(12,2)"),
            column("payload", "jsonb"),
            column("tags", "text[]"),
            column("status", "sales.order_status"),
            column("placed_on", "date"),
        ]
    }

    fn pk() -> Vec<String> {
        vec!["tenant_id".to_string(), "order_no".to_string()]
    }

    fn key(tenant: i64, order_no: &str) -> RowKey {
        RowKey(vec![
            CellValue::Integer(tenant),
            CellValue::Text(order_no.to_string()),
        ])
    }

    fn value(text: &str) -> CellEdit {
        CellEdit::Value(text.to_string())
    }

    fn sql_of(changes: &PendingChanges) -> Vec<String> {
        generate_statements(&table(), &orders_columns(), &pk(), changes)
            .expect("statements should generate")
            .into_iter()
            .map(|statement| statement.sql)
            .collect()
    }

    fn one_update(key_value: RowKey, column_name: &str, edit: CellEdit) -> PendingChanges {
        let mut changes = PendingChanges::default();
        changes
            .set_cell(CellTarget::Existing(key_value), column_name, edit)
            .expect("edit should apply");
        changes
    }

    #[test]
    fn composite_primary_key_updates_match_every_key_column() {
        let changes = one_update(key(7, "A-1"), "amount", value("12.50"));
        assert_eq!(
            sql_of(&changes),
            vec![
                "UPDATE \"public\".\"orders\" SET \"amount\" = '12.50' \
                 WHERE \"tenant_id\" = 7 AND \"order_no\" = 'A-1'"
            ]
        );
    }

    #[test]
    fn update_reports_exactly_one_expected_row() {
        let changes = one_update(key(1, "x"), "amount", value("1"));
        let statements = generate_statements(&table(), &orders_columns(), &pk(), &changes)
            .expect("statements should generate");
        assert_eq!(statements[0].expected_rows, Some(1));
    }

    #[test]
    fn null_and_default_edits_are_emitted_as_keywords() {
        let mut changes = PendingChanges::default();
        changes
            .set_cell(CellTarget::Existing(key(1, "x")), "amount", CellEdit::Null)
            .expect("edit should apply");
        changes
            .set_cell(
                CellTarget::Existing(key(1, "x")),
                "placed_on",
                CellEdit::Default,
            )
            .expect("edit should apply");
        assert_eq!(
            sql_of(&changes),
            vec![
                "UPDATE \"public\".\"orders\" SET \"amount\" = NULL, \"placed_on\" = DEFAULT \
                 WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"
            ]
        );
    }

    #[test]
    fn json_array_enum_and_date_text_are_untyped_literals() {
        let mut changes = PendingChanges::default();
        let target = CellTarget::Existing(key(1, "x"));
        changes
            .set_cell(target.clone(), "payload", value("{\"a\": \"b\\\\c\"}"))
            .expect("edit should apply");
        changes
            .set_cell(target.clone(), "tags", value("{a,b}"))
            .expect("edit should apply");
        changes
            .set_cell(target.clone(), "status", value("shipped"))
            .expect("edit should apply");
        changes
            .set_cell(target, "placed_on", value("2026-01-31"))
            .expect("edit should apply");
        let sql = sql_of(&changes).remove(0);
        assert!(
            sql.contains("\"payload\" = E'{\"a\": \"b\\\\\\\\c\"}'"),
            "{sql}"
        );
        assert!(sql.contains("\"tags\" = '{a,b}'"), "{sql}");
        assert!(sql.contains("\"status\" = 'shipped'"), "{sql}");
        assert!(sql.contains("\"placed_on\" = '2026-01-31'"), "{sql}");
    }

    #[test]
    fn hostile_identifiers_are_quoted_and_cannot_break_out() {
        let table = TableRef {
            schema: "pub\"lic".to_string(),
            name: "we\"ird; DROP".to_string(),
        };
        let columns = vec![column("id", "integer"), column("we\"ird", "text")];
        let primary_key = vec!["id".to_string()];
        let changes = one_update(RowKey(vec![CellValue::Integer(3)]), "we\"ird", value("x"));
        let statements = generate_statements(&table, &columns, &primary_key, &changes)
            .expect("statements should generate");
        assert_eq!(
            statements[0].sql,
            "UPDATE \"pub\"\"lic\".\"we\"\"ird; DROP\" SET \"we\"\"ird\" = 'x' \
             WHERE \"id\" = 3"
        );
    }

    #[test]
    fn hostile_values_stay_inside_their_literal() {
        let hostile = "it's a \\ test */ -- \n;DROP";
        let changes = one_update(key(1, "x"), "order_no", value(hostile));
        let sql = sql_of(&changes).remove(0);
        assert_eq!(
            sql,
            "UPDATE \"public\".\"orders\" SET \"order_no\" = E'it''s a \\\\ test */ -- \n;DROP' \
             WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"
        );
    }

    #[test]
    fn hostile_primary_key_values_are_escaped_in_where() {
        let changes = one_update(key(1, "o'brien\\"), "amount", value("1"));
        let sql = sql_of(&changes).remove(0);
        assert!(sql.ends_with("AND \"order_no\" = E'o''brien\\\\'"), "{sql}");
    }

    #[test]
    fn generated_statements_never_contain_a_cast() {
        let mut columns = orders_columns();
        columns.push(column("ids", "integer[]"));
        columns.push(column("blob", "bytea"));
        let primary_key = vec!["ids".to_string(), "blob".to_string()];
        let mut changes = one_update(
            RowKey(vec![
                CellValue::Array(vec![CellValue::Integer(1), CellValue::Null]),
                CellValue::Bytes(vec![0x0a]),
            ]),
            "status",
            value("shipped"),
        );
        changes.mark_delete(RowKey(vec![
            CellValue::Array(vec![CellValue::Integer(2)]),
            CellValue::Bytes(vec![0x01]),
        ]));
        let index = changes.add_insert_row();
        changes
            .set_cell(CellTarget::Inserted(index), "amount", value("3.00"))
            .expect("edit should apply");
        changes
            .set_cell(CellTarget::Inserted(index), "tags", CellEdit::Null)
            .expect("edit should apply");
        let statements = generate_statements(&table(), &columns, &primary_key, &changes)
            .expect("statements should generate");
        assert_eq!(statements.len(), 3);
        for statement in &statements {
            assert!(!statement.sql.contains("::"), "{}", statement.sql);
        }
    }

    #[test]
    fn updated_then_deleted_row_produces_only_delete() {
        let mut changes = one_update(key(1, "x"), "amount", value("1"));
        changes.mark_delete(key(1, "x"));
        assert_eq!(
            sql_of(&changes),
            vec![
                "DELETE FROM \"public\".\"orders\" WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"
            ]
        );
    }

    #[test]
    fn editing_a_deleted_row_is_rejected() {
        let mut changes = PendingChanges::default();
        changes.mark_delete(key(1, "x"));
        let result = changes.set_cell(CellTarget::Existing(key(1, "x")), "amount", value("1"));
        assert_eq!(result, Err(DataEditError::RowDeleted));
    }

    #[test]
    fn unmarking_a_delete_keeps_the_row_out_of_the_statements() {
        let mut changes = PendingChanges::default();
        changes.mark_delete(key(1, "x"));
        changes.unmark_delete(&key(1, "x"));
        assert!(changes.is_empty());
    }

    #[test]
    fn statements_run_in_delete_update_insert_order() {
        let mut changes = one_update(key(2, "b"), "amount", value("2"));
        changes.mark_delete(key(1, "a"));
        let index = changes.add_insert_row();
        changes
            .set_cell(CellTarget::Inserted(index), "order_no", value("new"))
            .expect("edit should apply");
        let sql = sql_of(&changes);
        assert!(sql[0].starts_with("DELETE"), "{sql:?}");
        assert!(sql[1].starts_with("UPDATE"), "{sql:?}");
        assert!(sql[2].starts_with("INSERT"), "{sql:?}");
    }

    #[test]
    fn insert_lists_only_edited_columns() {
        let mut changes = PendingChanges::default();
        let index = changes.add_insert_row();
        changes
            .set_cell(CellTarget::Inserted(index), "tenant_id", value("5"))
            .expect("edit should apply");
        changes
            .set_cell(CellTarget::Inserted(index), "amount", CellEdit::Null)
            .expect("edit should apply");
        changes
            .set_cell(CellTarget::Inserted(index), "placed_on", CellEdit::Default)
            .expect("edit should apply");
        assert_eq!(
            sql_of(&changes),
            vec![
                "INSERT INTO \"public\".\"orders\" (\"tenant_id\", \"amount\") VALUES ('5', NULL)"
            ]
        );
    }

    #[test]
    fn insert_without_edits_uses_default_values() {
        let mut changes = PendingChanges::default();
        changes.add_insert_row();
        let statements = generate_statements(&table(), &orders_columns(), &pk(), &changes)
            .expect("statements should generate");
        assert_eq!(
            statements,
            vec![PlannedStatement {
                sql: "INSERT INTO \"public\".\"orders\" DEFAULT VALUES".to_string(),
                expected_rows: None,
            }]
        );
    }

    #[test]
    fn insert_then_edit_yields_a_single_insert() {
        let mut changes = PendingChanges::default();
        let index = changes.add_insert_row();
        changes
            .set_cell(CellTarget::Inserted(index), "order_no", value("first"))
            .expect("edit should apply");
        changes
            .set_cell(CellTarget::Inserted(index), "order_no", value("second"))
            .expect("edit should apply");
        assert_eq!(changes.change_count(), 1);
        assert_eq!(
            sql_of(&changes),
            vec!["INSERT INTO \"public\".\"orders\" (\"order_no\") VALUES ('second')"]
        );
    }

    #[test]
    fn removing_an_insert_row_drops_it() {
        let mut changes = PendingChanges::default();
        let first = changes.add_insert_row();
        changes.add_insert_row();
        changes.remove_insert_row(first).expect("row should exist");
        assert_eq!(changes.change_count(), 1);
        assert_eq!(
            changes.remove_insert_row(5),
            Err(DataEditError::InsertRowNotFound { index: 5 })
        );
    }

    #[test]
    fn clearing_the_last_cell_removes_the_row_update() {
        let mut changes = one_update(key(1, "x"), "amount", value("1"));
        changes
            .clear_cell(&CellTarget::Existing(key(1, "x")), "amount")
            .expect("clear should apply");
        assert!(changes.is_empty());
    }

    #[test]
    fn set_cell_on_same_column_replaces_the_previous_edit() {
        let mut changes = one_update(key(1, "x"), "amount", value("1"));
        changes
            .set_cell(CellTarget::Existing(key(1, "x")), "amount", CellEdit::Null)
            .expect("edit should apply");
        assert_eq!(changes.change_count(), 1);
        assert_eq!(
            sql_of(&changes),
            vec![
                "UPDATE \"public\".\"orders\" SET \"amount\" = NULL WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"
            ]
        );
    }

    #[test]
    fn change_count_counts_rows() {
        let mut changes = one_update(key(1, "x"), "amount", value("1"));
        changes
            .set_cell(
                CellTarget::Existing(key(1, "x")),
                "placed_on",
                value("2026-01-01"),
            )
            .expect("edit should apply");
        changes.mark_delete(key(2, "y"));
        changes.add_insert_row();
        assert_eq!(changes.change_count(), 3);
    }

    #[test]
    fn no_changes_is_an_error() {
        let result = generate_statements(
            &table(),
            &orders_columns(),
            &pk(),
            &PendingChanges::default(),
        );
        assert_eq!(result, Err(DataEditError::NoChanges));
    }

    #[test]
    fn missing_primary_key_is_an_error() {
        let changes = one_update(key(1, "x"), "amount", value("1"));
        let result = generate_statements(&table(), &orders_columns(), &[], &changes);
        assert_eq!(result, Err(DataEditError::NoPrimaryKey));
    }

    #[test]
    fn unknown_column_is_an_error() {
        let changes = one_update(key(1, "x"), "missing", value("1"));
        let result = generate_statements(&table(), &orders_columns(), &pk(), &changes);
        assert_eq!(
            result,
            Err(DataEditError::UnknownColumn {
                column: "missing".to_string()
            })
        );
    }

    #[test]
    fn null_primary_key_value_is_an_error() {
        let changes = one_update(
            RowKey(vec![CellValue::Null, CellValue::Text("x".to_string())]),
            "amount",
            value("1"),
        );
        let result = generate_statements(&table(), &orders_columns(), &pk(), &changes);
        assert_eq!(
            result,
            Err(DataEditError::NullPrimaryKey {
                column: "tenant_id".to_string()
            })
        );
    }

    #[test]
    fn key_with_wrong_arity_is_an_error() {
        let changes = one_update(RowKey(vec![CellValue::Integer(1)]), "amount", value("1"));
        let result = generate_statements(&table(), &orders_columns(), &pk(), &changes);
        assert_eq!(
            result,
            Err(DataEditError::KeyLengthMismatch {
                expected: 2,
                actual: 1
            })
        );
    }

    #[test]
    fn array_and_bytes_key_values_render_as_text_literals() {
        let mut columns = orders_columns();
        columns.push(column("ids", "integer[]"));
        columns.push(column("blob", "bytea"));
        let primary_key = vec!["ids".to_string(), "blob".to_string()];
        let changes = one_update(
            RowKey(vec![
                CellValue::Array(vec![CellValue::Integer(1), CellValue::Null]),
                CellValue::Bytes(vec![0x0a, 0xff]),
            ]),
            "amount",
            value("1"),
        );
        let statements = generate_statements(&table(), &columns, &primary_key, &changes)
            .expect("statements should generate");
        assert!(
            statements[0]
                .sql
                .ends_with("WHERE \"ids\" = '{\"1\",NULL}' AND \"blob\" = E'\\\\x0aff'"),
            "{}",
            statements[0].sql
        );
    }

    #[test]
    fn float_key_values_quote_only_non_finite_numbers() {
        let columns = vec![column("amount", "numeric")];
        let primary_key = vec!["amount".to_string()];
        let cases = [
            (1.5, "1.5"),
            (f64::NAN, "'NaN'"),
            (f64::INFINITY, "'Infinity'"),
            (f64::NEG_INFINITY, "'-Infinity'"),
        ];
        for (number, expected) in cases {
            let changes = one_update(RowKey(vec![CellValue::Float(number)]), "amount", value("1"));
            let statements = generate_statements(&table(), &columns, &primary_key, &changes)
                .expect("statements should generate");
            assert!(
                statements[0]
                    .sql
                    .ends_with(&format!("WHERE \"amount\" = {expected}")),
                "{}",
                statements[0].sql
            );
        }
    }

    #[test]
    fn boolean_and_numeric_key_values_use_their_literal_forms() {
        let columns = vec![column("active", "boolean"), column("code", "numeric")];
        let primary_key = vec!["active".to_string(), "code".to_string()];
        let changes = one_update(
            RowKey(vec![
                CellValue::Boolean(true),
                CellValue::Numeric("12.50".to_string()),
            ]),
            "code",
            value("1"),
        );
        let statements = generate_statements(&table(), &columns, &primary_key, &changes)
            .expect("statements should generate");
        assert!(
            statements[0]
                .sql
                .ends_with("WHERE \"active\" = true AND \"code\" = '12.50'"),
            "{}",
            statements[0].sql
        );
    }

    #[test]
    fn unsupported_key_value_is_an_error() {
        let changes = one_update(
            RowKey(vec![
                CellValue::Unsupported {
                    type_name: "money".to_string(),
                },
                CellValue::Text("x".to_string()),
            ]),
            "amount",
            value("1"),
        );
        let result = generate_statements(&table(), &orders_columns(), &pk(), &changes);
        assert_eq!(
            result,
            Err(DataEditError::UnsupportedKeyValue {
                type_name: "money".to_string()
            })
        );
    }

    #[test]
    fn row_key_equality_compares_values() {
        assert_eq!(key(1, "x"), key(1, "x"));
        assert_ne!(key(1, "x"), key(2, "x"));
    }
}
