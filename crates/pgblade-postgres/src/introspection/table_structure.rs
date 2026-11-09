use pgblade_core::driver::DatabaseSession;
use pgblade_core::error::QueryError;
use pgblade_core::result::{CellValue, ResultSet};
use pgblade_core::schema::ConstraintKind;
use pgblade_core::sql_quote::{quote_identifier, string_literal};

use super::constraint_kind;

/// The catalog queries behind the table structure view. Each one filters by the table's oid,
/// which `to_regclass` resolves, so a missing table yields no rows instead of an error.
pub struct TableStructureSql {
    pub columns: String,
    pub constraints: String,
    pub indexes: String,
    pub triggers: String,
    pub partitions: String,
}

pub fn table_structure_sql(schema: &str, table: &str) -> TableStructureSql {
    let relation = string_literal(&format!(
        "{}.{}",
        quote_identifier(schema),
        quote_identifier(table)
    ));
    let oid = format!("to_regclass({relation})::oid");
    TableStructureSql {
        columns: format!(
            "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), a.attnotnull, \
                    pg_get_expr(d.adbin, d.adrelid), a.attidentity::text, a.attgenerated::text, \
                    col_description(a.attrelid, a.attnum), a.attnum::text, \
                    EXISTS (SELECT 1 FROM pg_constraint k \
                            WHERE k.conrelid = a.attrelid AND k.contype = 'p' AND a.attnum = ANY (k.conkey)) \
             FROM pg_attribute a \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped \
             ORDER BY a.attnum"
        ),
        constraints: format!(
            "SELECT c.conname::text, c.contype::text, pg_get_constraintdef(c.oid, true) \
             FROM pg_constraint c \
             WHERE c.conrelid = {oid} AND c.contype IN ('p', 'u', 'f', 'c', 'x') \
             ORDER BY c.contype, c.conname"
        ),
        indexes: format!(
            "SELECT i.relname::text, pg_get_indexdef(i.oid), ix.indisunique, ix.indisprimary, \
                    ix.indisvalid, pg_relation_size(i.oid)::text \
             FROM pg_index ix \
             JOIN pg_class i ON i.oid = ix.indexrelid \
             WHERE ix.indrelid = {oid} \
             ORDER BY i.relname"
        ),
        triggers: format!(
            "SELECT t.tgname::text, pg_get_triggerdef(t.oid, true), t.tgenabled::text \
             FROM pg_trigger t \
             WHERE t.tgrelid = {oid} AND NOT t.tgisinternal \
             ORDER BY t.tgname"
        ),
        partitions: format!(
            "SELECT 'parent'::text, pn.nspname::text, pc.relname::text, pg_get_expr(c.relpartbound, c.oid) \
             FROM pg_class c \
             JOIN pg_inherits ih ON ih.inhrelid = c.oid \
             JOIN pg_class pc ON pc.oid = ih.inhparent \
             JOIN pg_namespace pn ON pn.oid = pc.relnamespace \
             WHERE c.oid = {oid} AND c.relispartition \
             UNION ALL \
             SELECT 'child'::text, cn.nspname::text, cc.relname::text, pg_get_expr(cc.relpartbound, cc.oid) \
             FROM pg_inherits ih \
             JOIN pg_class cc ON cc.oid = ih.inhrelid \
             JOIN pg_namespace cn ON cn.oid = cc.relnamespace \
             WHERE ih.inhparent = {oid} AND cc.relispartition \
             ORDER BY 3"
        ),
    }
}

/// `GENERATED ... AS IDENTITY` kind of a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    Always,
    ByDefault,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnRow {
    /// `attnum`, the column's position in the table.
    pub ordinal: i32,
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    /// The default expression, or the generation expression for a generated column.
    pub default_value: Option<String>,
    pub identity: Option<Identity>,
    /// `GENERATED ALWAYS AS (expression) STORED`.
    pub generated: bool,
    pub comment: Option<String>,
    pub is_primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstraintRow {
    pub name: String,
    pub kind: ConstraintKind,
    /// `pg_get_constraintdef`, which includes referenced table, FK actions and check expressions.
    pub definition: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRow {
    pub name: String,
    pub definition: String,
    pub is_unique: bool,
    pub is_primary: bool,
    pub is_valid: bool,
    pub size_bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerRow {
    pub name: String,
    pub definition: String,
    /// False for `ALTER TABLE ... DISABLE TRIGGER`.
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionRole {
    /// The table this one is a partition of.
    Parent,
    /// A partition of this table.
    Child,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionRow {
    pub role: PartitionRole,
    pub schema: String,
    pub name: String,
    /// `FOR VALUES ...` or `DEFAULT`, as `pg_get_expr` renders it.
    pub bound: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableStructureRows {
    pub columns: Vec<ColumnRow>,
    pub constraints: Vec<ConstraintRow>,
    pub indexes: Vec<IndexRow>,
    pub triggers: Vec<TriggerRow>,
    pub partitions: Vec<PartitionRow>,
}

pub async fn fetch_table_structure(
    session: &dyn DatabaseSession,
    schema: &str,
    table: &str,
) -> Result<TableStructureRows, QueryError> {
    let sql = table_structure_sql(schema, table);
    Ok(TableStructureRows {
        columns: parse_columns(&session.execute(&sql.columns).await?)?,
        constraints: parse_constraints(&session.execute(&sql.constraints).await?)?,
        indexes: parse_indexes(&session.execute(&sql.indexes).await?)?,
        triggers: parse_triggers(&session.execute(&sql.triggers).await?)?,
        partitions: parse_partitions(&session.execute(&sql.partitions).await?)?,
    })
}

fn unexpected_layout() -> QueryError {
    QueryError::Other {
        message: "the table structure query returned an unexpected row layout".to_string(),
    }
}

fn cell_at(row: &[CellValue], index: usize) -> Result<&CellValue, QueryError> {
    row.get(index).ok_or_else(unexpected_layout)
}

/// NULL reads as None. Other values are read through their display text, which is how the
/// queries cast them.
fn optional_text(row: &[CellValue], index: usize) -> Result<Option<String>, QueryError> {
    Ok(match cell_at(row, index)? {
        CellValue::Null => None,
        value => Some(value.display()),
    })
}

fn required_text(row: &[CellValue], index: usize) -> Result<String, QueryError> {
    optional_text(row, index)?.ok_or_else(unexpected_layout)
}

fn flag_at(row: &[CellValue], index: usize) -> Result<bool, QueryError> {
    Ok(required_text(row, index)? == "true")
}

fn parse_columns(result: &ResultSet) -> Result<Vec<ColumnRow>, QueryError> {
    result
        .rows
        .iter()
        .map(|row| {
            let identity = match optional_text(row, 4)?.as_deref() {
                Some("a") => Some(Identity::Always),
                Some("d") => Some(Identity::ByDefault),
                _ => None,
            };
            let ordinal = required_text(row, 7)?
                .parse::<i32>()
                .map_err(|_| unexpected_layout())?;
            Ok(ColumnRow {
                ordinal,
                name: required_text(row, 0)?,
                data_type: required_text(row, 1)?,
                nullable: !flag_at(row, 2)?,

                default_value: optional_text(row, 3)?,
                identity,
                generated: optional_text(row, 5)?.as_deref() == Some("s"),
                comment: optional_text(row, 6)?,
                is_primary_key: flag_at(row, 8)?,
            })
        })
        .collect()
}

fn parse_constraints(result: &ResultSet) -> Result<Vec<ConstraintRow>, QueryError> {
    result
        .rows
        .iter()
        .map(|row| {
            let kind = constraint_kind(&required_text(row, 1)?).ok_or_else(unexpected_layout)?;
            Ok(ConstraintRow {
                name: required_text(row, 0)?,
                kind,
                definition: required_text(row, 2)?,
            })
        })
        .collect()
}

fn parse_indexes(result: &ResultSet) -> Result<Vec<IndexRow>, QueryError> {
    result
        .rows
        .iter()
        .map(|row| {
            let size_bytes = required_text(row, 5)?
                .parse::<i64>()
                .map_err(|_| unexpected_layout())?;
            Ok(IndexRow {
                name: required_text(row, 0)?,
                definition: required_text(row, 1)?,
                is_unique: flag_at(row, 2)?,
                is_primary: flag_at(row, 3)?,
                is_valid: flag_at(row, 4)?,
                size_bytes,
            })
        })
        .collect()
}

fn parse_triggers(result: &ResultSet) -> Result<Vec<TriggerRow>, QueryError> {
    result
        .rows
        .iter()
        .map(|row| {
            Ok(TriggerRow {
                name: required_text(row, 0)?,
                definition: required_text(row, 1)?,
                // 'D' is the only disabled state; origin, replica and always are all enabled.
                enabled: required_text(row, 2)? != "D",
            })
        })
        .collect()
}

fn parse_partitions(result: &ResultSet) -> Result<Vec<PartitionRow>, QueryError> {
    result
        .rows
        .iter()
        .map(|row| {
            let role = match required_text(row, 0)?.as_str() {
                "parent" => PartitionRole::Parent,
                "child" => PartitionRole::Child,
                _ => return Err(unexpected_layout()),
            };
            Ok(PartitionRow {
                role,
                schema: required_text(row, 1)?,
                name: required_text(row, 2)?,
                bound: optional_text(row, 3)?,
            })
        })
        .collect()
}
