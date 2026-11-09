use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio_postgres::{Client, Row};

use pgblade_core::driver::DatabaseSession;
use pgblade_core::error::QueryError;
use pgblade_core::result::{CellValue, ResultSet};
use pgblade_core::schema::{
    ColumnInfo, ConstraintInfo, ConstraintKind, DatabaseInfo, ForeignKeyInfo, FunctionInfo,
    IndexInfo, SchemaEntry, SchemaInfo, SchemaTree, SequenceInfo, TableEntry, TableInfo, TableKind,
    TriggerInfo,
};
use pgblade_core::sql_quote::{quote_identifier, string_literal};

use crate::error_map::map_query_error;

/// Catalog queries issued by `fetch_schema_tree`: one per object kind, however
/// many schemas, tables or columns the database holds.
pub const SCHEMA_TREE_QUERY_COUNT: usize = 9;

/// Excludes system schemas and every session's temporary schemas. `_` is
/// escaped because LIKE would otherwise match any character.
macro_rules! user_schema_filter {
    ($column:literal) => {
        concat!(
            $column,
            " NOT IN ('pg_catalog', 'information_schema', 'pg_toast') AND ",
            $column,
            " NOT LIKE 'pg\\_temp\\_%' AND ",
            $column,
            " NOT LIKE 'pg\\_toast\\_temp\\_%'"
        )
    };
}

const SCHEMAS_SQL: &str = concat!(
    "SELECT schema_name::text, \
            CASE WHEN schema_name = current_schema() THEN true ELSE false END as is_default \
     FROM information_schema.schemata \
     WHERE ",
    user_schema_filter!("schema_name::text"),
    " ORDER BY schema_name"
);

const SCHEMA_SNAPSHOT_BEGIN_SQL: &str =
    "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY";
const SNAPSHOT_SETTINGS_SQL: &str =
    "SELECT current_setting('transaction_isolation'), current_setting('transaction_read_only')";
const SNAPSHOT_BEGIN_ATTEMPTS: usize = 2;

const DATABASES_SQL: &str = "SELECT datname::text AS name, \
            datname = current_database() AS is_current, \
            has_database_privilege(datname, 'CONNECT') AS can_connect \
     FROM pg_database \
     WHERE NOT datistemplate AND datallowconn \
     ORDER BY datname";

pub async fn fetch_databases(client: &Client) -> Result<Vec<DatabaseInfo>, QueryError> {
    let rows = client
        .query(DATABASES_SQL, &[])
        .await
        .map_err(map_query_error)?;

    Ok(rows
        .iter()
        .map(|row| DatabaseInfo {
            name: row.get(0),
            is_current: row.get(1),
            can_connect: row.get(2),
        })
        .collect())
}

fn schema_info_from_row(row: &Row) -> SchemaInfo {
    SchemaInfo {
        name: row.get(0),
        is_default: row.get(1),
    }
}

fn table_kind(relkind: &str) -> TableKind {
    match relkind {
        "v" => TableKind::View,
        "m" => TableKind::MaterializedView,
        _ => TableKind::Table,
    }
}

/// `None` for catalog rows that are not table constraints. PostgreSQL 18 stores
/// NOT NULL as a constraint (`n`), which the navigator shows as column metadata.
fn constraint_kind(contype: &str) -> Option<ConstraintKind> {
    match contype {
        "p" => Some(ConstraintKind::PrimaryKey),
        "f" => Some(ConstraintKind::ForeignKey),
        "u" => Some(ConstraintKind::Unique),
        "c" => Some(ConstraintKind::Check),
        "x" => Some(ConstraintKind::Exclusion),
        _ => None,
    }
}

/// Columns: function, schema, arguments, return type, language.
fn function_from_row(row: &Row) -> FunctionInfo {
    FunctionInfo {
        name: row.get(0),
        schema: row.get(1),
        arguments: row.get(2),
        // Procedures have no result type, so PostgreSQL returns NULL here.
        return_type: row.get::<_, Option<String>>(3).unwrap_or_default(),
        language: row.get(4),
    }
}

type RelationKey = (String, String);

const RELATIONS_SQL: &str = concat!(
    "SELECT n.nspname::text, c.relname::text, c.relkind::text, c.reltuples::bigint \
     FROM pg_class c \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE ",
    user_schema_filter!("n.nspname::text"),
    " AND c.relkind IN ('r', 'v', 'm', 'p') \
     ORDER BY n.nspname, c.relkind, c.relname"
);

/// Read from pg_attribute rather than information_schema.columns, which leaves
/// out materialized views. Columns: schema, relation, column, type, nullable,
/// default, attnum, primary key, identity, identity always, generated.
const COLUMNS_SQL: &str = concat!(
    "SELECT n.nspname::text, c.relname::text, a.attname::text, \
            format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
            pg_get_expr(d.adbin, d.adrelid), a.attnum::int, \
            EXISTS ( \
                SELECT 1 FROM pg_constraint con \
                WHERE con.conrelid = c.oid AND con.contype = 'p' AND a.attnum = ANY(con.conkey) \
            ), \
            a.attidentity IN ('a', 'd'), a.attidentity = 'a', a.attgenerated = 's' \
     FROM pg_attribute a \
     JOIN pg_class c ON c.oid = a.attrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
     WHERE c.relkind IN ('r', 'v', 'm', 'p', 'f') \
         AND a.attnum > 0 AND NOT a.attisdropped \
         AND ",
    user_schema_filter!("n.nspname::text"),
    " ORDER BY n.nspname, c.relname, a.attnum"
);

/// Columns: schema, table, constraint, contype, columns.
const CONSTRAINTS_SQL: &str = concat!(
    "SELECT n.nspname::text, rel.relname::text, con.conname::text, con.contype::text, \
            array_agg(att.attname::text ORDER BY u.ord)::text[] \
     FROM pg_constraint con \
     JOIN pg_class rel ON rel.oid = con.conrelid \
     JOIN pg_namespace n ON n.oid = rel.relnamespace \
     CROSS JOIN LATERAL unnest(con.conkey) WITH ORDINALITY AS u(attnum, ord) \
     JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = u.attnum \
     WHERE ",
    user_schema_filter!("n.nspname::text"),
    " GROUP BY n.nspname, rel.relname, con.conname, con.contype \
     ORDER BY n.nspname, rel.relname, con.conname"
);

/// Columns: schema, table, constraint, columns, referenced table, referenced columns.
const FOREIGN_KEYS_SQL: &str = concat!(
    "SELECT n.nspname::text, rel.relname::text, con.conname::text, \
            array_agg(att.attname::text ORDER BY u.ord)::text[], \
            fref.relname::text, \
            array_agg(fatt.attname::text ORDER BY u.ord)::text[] \
     FROM pg_constraint con \
     JOIN pg_class rel ON rel.oid = con.conrelid \
     JOIN pg_namespace n ON n.oid = rel.relnamespace \
     JOIN pg_class fref ON fref.oid = con.confrelid \
     CROSS JOIN LATERAL unnest(con.conkey, con.confkey) WITH ORDINALITY AS u(attnum, fattnum, ord) \
     JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = u.attnum \
     JOIN pg_attribute fatt ON fatt.attrelid = fref.oid AND fatt.attnum = u.fattnum \
     WHERE con.contype = 'f' AND ",
    user_schema_filter!("n.nspname::text"),
    " GROUP BY n.nspname, rel.relname, con.conname, fref.relname \
     ORDER BY n.nspname, rel.relname, con.conname"
);

/// Columns: schema, table, index, is_unique, access method, columns.
/// Each index column is rendered by `pg_get_indexdef`, so an expression key such as `lower(email)`
/// is listed as written; a plain attnum join would drop expression keys (attnum 0).
///
/// `pg_get_indexdef` answers from the current catalog, not the statement snapshot, so it returns
/// NULL for an index another session dropped after the snapshot. Those keys are filtered out
/// because the reader cannot represent NULL.
const INDEXES_SQL: &str = concat!(
    "SELECT n.nspname::text, t.relname::text, i.relname::text, \
            ix.indisunique, am.amname::text, \
            array_agg(key.definition ORDER BY key.position)::text[] \
     FROM pg_index ix \
     JOIN pg_class t ON t.oid = ix.indrelid \
     JOIN pg_class i ON i.oid = ix.indexrelid \
     JOIN pg_namespace n ON n.oid = t.relnamespace \
     JOIN pg_am am ON am.oid = i.relam \
     CROSS JOIN LATERAL generate_series(1, ix.indnkeyatts::int) AS k(position) \
     CROSS JOIN LATERAL (SELECT k.position, pg_get_indexdef(ix.indexrelid, k.position, true) AS definition) key \
     WHERE key.definition IS NOT NULL AND ",
    user_schema_filter!("n.nspname::text"),
    " GROUP BY n.nspname, t.relname, i.relname, ix.indisunique, am.amname \
     ORDER BY n.nspname, t.relname, i.relname"
);

/// information_schema.triggers has one row per event, so events are joined here.
/// Columns: schema, table, trigger, timing, events.
const TRIGGERS_SQL: &str = concat!(
    "SELECT trigger_schema::text, event_object_table::text, trigger_name::text, \
            action_timing::text, \
            string_agg(event_manipulation::text, ' OR ' ORDER BY event_manipulation::text)::text \
     FROM information_schema.triggers \
     WHERE ",
    user_schema_filter!("trigger_schema::text"),
    " GROUP BY trigger_schema, event_object_table, trigger_name, action_timing \
     ORDER BY trigger_schema, event_object_table, trigger_name"
);

/// The definition of one overload. Overloads share a name, so the identity argument list is
/// part of the match. Every value goes through the shared literal quoting.
pub fn function_definition_sql(schema: &str, name: &str, identity_arguments: &str) -> String {
    format!(
        "SELECT pg_get_functiondef(p.oid) AS definition \
         FROM pg_proc p \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE p.proname = {} AND n.nspname = {} \
           AND pg_get_function_identity_arguments(p.oid) = {}",
        string_literal(name),
        string_literal(schema),
        string_literal(identity_arguments),
    )
}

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

/// Columns: function, schema, arguments, return type, language (see `function_from_row`).
const FUNCTIONS_SQL: &str = concat!(
    "SELECT p.proname::text, n.nspname::text, \
            pg_get_function_identity_arguments(p.oid), pg_get_function_result(p.oid), l.lanname::text \
     FROM pg_proc p \
     JOIN pg_namespace n ON n.oid = p.pronamespace \
     JOIN pg_language l ON l.oid = p.prolang \
     WHERE ",
    user_schema_filter!("n.nspname::text"),
    " AND p.prokind IN ('f', 'p') \
     AND pg_get_function_identity_arguments(p.oid) IS NOT NULL \
     ORDER BY n.nspname, p.proname"
);

/// Columns: schema, sequence, data type.
const SEQUENCES_SQL: &str = concat!(
    "SELECT schemaname::text, sequencename::text, data_type::text \
     FROM pg_sequences \
     WHERE ",
    user_schema_filter!("schemaname::text"),
    " ORDER BY schemaname, sequencename"
);

/// Counts the catalog queries issued through it.
struct CatalogQueries<'client> {
    client: &'client Client,
    issued: usize,
}

impl CatalogQueries<'_> {
    async fn run(&mut self, sql: &str) -> Result<Vec<Row>, QueryError> {
        self.issued += 1;
        self.client.query(sql, &[]).await.map_err(map_query_error)
    }
}

/// Loads every user schema with `SCHEMA_TREE_QUERY_COUNT` catalog queries, all in one
/// REPEATABLE READ snapshot so the tree is internally consistent.
///
/// `snapshot_open` is set for as long as the connection may hold this snapshot's transaction.
/// It is cleared only once a COMMIT or ROLLBACK has been confirmed, so a failed rollback leaves
/// it set and the owner must discard the connection before using it again.
pub async fn fetch_schema_tree(
    client: &Client,
    snapshot_open: &AtomicBool,
) -> Result<SchemaTree, QueryError> {
    fetch_schema_tree_counted(client, snapshot_open)
        .await
        .map(|(tree, _issued)| tree)
}

/// As `fetch_schema_tree`, and also reports how many catalog queries were issued.
pub async fn fetch_schema_tree_counted(
    client: &Client,
    snapshot_open: &AtomicBool,
) -> Result<(SchemaTree, usize), QueryError> {
    snapshot_open.store(true, Ordering::SeqCst);
    match read_in_snapshot(client).await {
        Ok(loaded) => {
            snapshot_open.store(false, Ordering::SeqCst);
            Ok(loaded)
        }
        Err(error) => {
            end_open_snapshot(client, snapshot_open).await;
            Err(error)
        }
    }
}

async fn read_in_snapshot(client: &Client) -> Result<(SchemaTree, usize), QueryError> {
    begin_verified_snapshot(client).await?;
    let loaded = read_schema_tree(client).await?;
    client
        .batch_execute("COMMIT")
        .await
        .map_err(map_query_error)?;
    Ok(loaded)
}

/// Starts the snapshot and checks the server agreed to it. A mismatch is retried once from a clean
/// state, because the snapshot is what makes the tree consistent.
async fn begin_verified_snapshot(client: &Client) -> Result<(), QueryError> {
    for attempt in 1..=SNAPSHOT_BEGIN_ATTEMPTS {
        client
            .batch_execute(SCHEMA_SNAPSHOT_BEGIN_SQL)
            .await
            .map_err(map_query_error)?;
        let settings = client
            .query_one(SNAPSHOT_SETTINGS_SQL, &[])
            .await
            .map_err(map_query_error)?;
        let isolation: String = settings.get(0);
        let read_only: String = settings.get(1);
        if snapshot_settings_match(&isolation, &read_only) {
            return Ok(());
        }
        client
            .batch_execute("ROLLBACK")
            .await
            .map_err(map_query_error)?;
        if attempt == SNAPSHOT_BEGIN_ATTEMPTS {
            return Err(QueryError::Other {
                message: format!(
                    "the schema snapshot could not be started (isolation '{isolation}', read only '{read_only}')"
                ),
            });
        }
    }
    Err(QueryError::Other {
        message: "the schema snapshot could not be started".to_string(),
    })
}

/// Ends a transaction left open by a failed load. Only a confirmed ROLLBACK clears
/// `snapshot_open`; otherwise the connection stays marked for discarding.
async fn end_open_snapshot(client: &Client, snapshot_open: &AtomicBool) {
    match client.batch_execute("ROLLBACK").await {
        Ok(()) => snapshot_open.store(false, Ordering::SeqCst),
        Err(rollback_error) => {
            tracing::warn!(%rollback_error, "rolling back the schema snapshot failed");
        }
    }
}

/// Whether the server reports the snapshot settings the schema load depends on.
pub(crate) fn snapshot_settings_match(isolation: &str, read_only: &str) -> bool {
    isolation == "repeatable read" && read_only == "on"
}

/// PostgreSQL resolves a catalog function's OID after the statement snapshot, so a table or
/// function dropped by another session in between fails with this internal error. A retry sees
/// the new catalog.
pub(crate) fn is_concurrent_catalog_change(error: &QueryError) -> bool {
    matches!(
        error,
        QueryError::Postgres(details)
            if details.code == "XX000"
                && details.message.starts_with("could not open relation with OID")
    )
}

async fn read_schema_tree(client: &Client) -> Result<(SchemaTree, usize), QueryError> {
    let mut queries = CatalogQueries { client, issued: 0 };

    let schema_rows = queries.run(SCHEMAS_SQL).await?;
    let mut schemas: Vec<SchemaEntry> = schema_rows
        .iter()
        .map(|row| SchemaEntry {
            info: schema_info_from_row(row),
            tables: Vec::new(),
            views: Vec::new(),
            materialized_views: Vec::new(),
            functions: Vec::new(),
            sequences: Vec::new(),
        })
        .collect();
    let schema_positions: HashMap<String, usize> = schemas
        .iter()
        .enumerate()
        .map(|(position, entry)| (entry.info.name.clone(), position))
        .collect();

    let relation_rows = queries.run(RELATIONS_SQL).await?;
    let mut tables: Vec<TableEntry> = relation_rows.iter().map(table_entry_from_row).collect();
    let table_positions: HashMap<RelationKey, usize> = tables
        .iter()
        .enumerate()
        .map(|(position, table)| {
            (
                (table.info.schema.clone(), table.info.name.clone()),
                position,
            )
        })
        .collect();

    let column_rows = queries.run(COLUMNS_SQL).await?;
    attach(
        &mut tables,
        &table_positions,
        column_rows
            .iter()
            .map(|row| (relation_key(row, 0, 1), column_from_row(row))),
        |table, column| table.columns.push(column),
    );

    let constraint_rows = queries.run(CONSTRAINTS_SQL).await?;
    attach(
        &mut tables,
        &table_positions,
        constraint_rows.iter().filter_map(|row| {
            constraint_from_row(row).map(|constraint| (relation_key(row, 0, 1), constraint))
        }),
        |table, constraint| table.constraints.push(constraint),
    );

    let foreign_key_rows = queries.run(FOREIGN_KEYS_SQL).await?;
    attach(
        &mut tables,
        &table_positions,
        foreign_key_rows
            .iter()
            .map(|row| (relation_key(row, 0, 1), foreign_key_from_row(row))),
        |table, foreign_key| table.foreign_keys.push(foreign_key),
    );

    let index_rows = queries.run(INDEXES_SQL).await?;
    attach(
        &mut tables,
        &table_positions,
        index_rows
            .iter()
            .map(|row| (relation_key(row, 0, 1), index_from_row(row))),
        |table, index| table.indexes.push(index),
    );

    let trigger_rows = queries.run(TRIGGERS_SQL).await?;
    attach(
        &mut tables,
        &table_positions,
        trigger_rows
            .iter()
            .map(|row| (relation_key(row, 0, 1), trigger_from_row(row))),
        |table, trigger| table.triggers.push(trigger),
    );

    for table in tables {
        let Some(schema) = schema_entry_mut(&mut schemas, &schema_positions, &table.info.schema)
        else {
            continue;
        };
        match table.info.kind {
            TableKind::Table => schema.tables.push(table),
            TableKind::View => schema.views.push(table),
            TableKind::MaterializedView => schema.materialized_views.push(table),
        }
    }

    let function_rows = queries.run(FUNCTIONS_SQL).await?;
    for row in &function_rows {
        let function = function_from_row(row);
        if let Some(schema) = schema_entry_mut(&mut schemas, &schema_positions, &function.schema) {
            schema.functions.push(function);
        }
    }

    let sequence_rows = queries.run(SEQUENCES_SQL).await?;
    for row in &sequence_rows {
        let sequence = SequenceInfo {
            schema: row.get(0),
            name: row.get(1),
            data_type: row.get(2),
        };
        if let Some(schema) = schema_entry_mut(&mut schemas, &schema_positions, &sequence.schema) {
            schema.sequences.push(sequence);
        }
    }

    let issued = queries.issued;
    Ok((SchemaTree { schemas }, issued))
}

fn schema_entry_mut<'a>(
    schemas: &'a mut [SchemaEntry],
    positions: &HashMap<String, usize>,
    schema: &str,
) -> Option<&'a mut SchemaEntry> {
    positions
        .get(schema)
        .and_then(|&position| schemas.get_mut(position))
}

fn attach<T>(
    tables: &mut [TableEntry],
    positions: &HashMap<RelationKey, usize>,
    children: impl Iterator<Item = (RelationKey, T)>,
    push: impl Fn(&mut TableEntry, T),
) {
    for (key, child) in children {
        if let Some(table) = positions
            .get(&key)
            .and_then(|&position| tables.get_mut(position))
        {
            push(table, child);
        }
    }
}

fn relation_key(row: &Row, schema_column: usize, table_column: usize) -> RelationKey {
    (row.get(schema_column), row.get(table_column))
}

/// Columns: schema, relation, relation kind, row estimate.
fn table_entry_from_row(row: &Row) -> TableEntry {
    let relkind: String = row.get(2);
    TableEntry {
        info: TableInfo {
            schema: row.get(0),
            name: row.get(1),
            kind: table_kind(&relkind),
            row_estimate: row.get(3),
        },
        columns: Vec::new(),
        constraints: Vec::new(),
        foreign_keys: Vec::new(),
        indexes: Vec::new(),
        triggers: Vec::new(),
    }
}

/// Columns: schema, relation, column, type, nullable, default, attnum, primary key.
fn column_from_row(row: &Row) -> ColumnInfo {
    ColumnInfo {
        name: row.get(2),
        data_type: row.get(3),
        nullable: row.get(4),
        is_primary_key: row.get(7),
        default_value: row.get(5),
        ordinal_position: row.get(6),
        identity: row.get(8),
        identity_always: row.get(9),
        generated: row.get(10),
    }
}

/// Columns: schema, table, constraint, contype, columns. Rows that are not
/// table constraints map to `None`.
fn constraint_from_row(row: &Row) -> Option<ConstraintInfo> {
    let contype: String = row.get(3);
    Some(ConstraintInfo {
        name: row.get(2),
        kind: constraint_kind(&contype)?,
        columns: row.get(4),
    })
}

/// Columns: schema, table, constraint, columns, referenced table, referenced columns.
fn foreign_key_from_row(row: &Row) -> ForeignKeyInfo {
    ForeignKeyInfo {
        name: row.get(2),
        columns: row.get(3),
        referenced_table: row.get(4),
        referenced_columns: row.get(5),
    }
}

/// Columns: schema, table, index, is_unique, access method, columns.
fn index_from_row(row: &Row) -> IndexInfo {
    IndexInfo {
        name: row.get(2),
        is_unique: row.get(3),
        index_type: row.get(4),
        columns: row.get(5),
    }
}

/// Columns: schema, table, trigger, timing, event.
fn trigger_from_row(row: &Row) -> TriggerInfo {
    TriggerInfo {
        name: row.get(2),
        timing: row.get(3),
        event: row.get(4),
    }
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Runtime;
    use tokio_postgres::NoTls;

    use super::*;

    /// Creates 20 tables. Committed rather than rolled back: the loader opens its own snapshot
    /// transaction, so the probe cannot sit inside one. The test drops it again.
    const PROBE_SQL: &str = "DROP SCHEMA IF EXISTS pgblade_query_probe CASCADE; \
         CREATE SCHEMA pgblade_query_probe; \
         DO $$ BEGIN \
             FOR i IN 1..20 LOOP \
                 EXECUTE format('CREATE TABLE pgblade_query_probe.t%s (id bigint PRIMARY KEY, value text)', i); \
             END LOOP; \
         END $$;";

    async fn connect_test_client() -> Option<Client> {
        match tokio_postgres::Config::new()
            .host("127.0.0.1")
            .port(15432)
            .user("pgblade_test")
            .password("pgblade_test")
            .dbname("pgblade_test")
            .connect(NoTls)
            .await
        {
            Ok((client, connection)) => {
                tokio::spawn(async move {
                    if let Err(error) = connection.await {
                        eprintln!("test connection closed: {error}");
                    }
                });
                Some(client)
            }
            Err(error) => {
                let required =
                    std::env::var("PGBLADE_REQUIRE_TEST_DB").is_ok_and(|value| !value.is_empty());
                assert!(
                    !required,
                    "test database is required (PGBLADE_REQUIRE_TEST_DB is set) but unreachable: {error}"
                );
                eprintln!(
                    "SKIPPING: test database not available. Run: script/pgblade-test-db start"
                );
                None
            }
        }
    }

    #[test]
    fn schema_tree_issues_the_same_queries_for_a_larger_database() {
        let runtime = Runtime::new().expect("test runtime");
        let Some(client) = runtime.block_on(connect_test_client()) else {
            return;
        };

        runtime.block_on(async {
            let (baseline, baseline_issued) =
                fetch_schema_tree_counted(&client, &AtomicBool::new(false))
                    .await
                    .expect("baseline tree should load");
            assert_eq!(baseline_issued, SCHEMA_TREE_QUERY_COUNT);
            assert!(!baseline.schemas.is_empty());

            client
                .batch_execute(PROBE_SQL)
                .await
                .expect("probe objects should be created");
            let grown = fetch_schema_tree_counted(&client, &AtomicBool::new(false)).await;
            client
                .batch_execute("DROP SCHEMA pgblade_query_probe CASCADE")
                .await
                .expect("probe schema should be dropped");

            let (grown, grown_issued) = grown.expect("grown tree should load");
            assert_eq!(grown_issued, SCHEMA_TREE_QUERY_COUNT);
            let probe = grown
                .schemas
                .iter()
                .find(|entry| entry.info.name == "pgblade_query_probe")
                .expect("probe schema should be in the tree");
            assert_eq!(probe.tables.len(), 20);
            assert!(probe.tables.iter().all(|table| table.columns.len() == 2));
            assert!(
                probe
                    .tables
                    .iter()
                    .all(|table| table.constraints.len() == 1)
            );
        });
    }

    #[test]
    fn snapshot_must_be_repeatable_read_and_read_only() {
        assert!(snapshot_settings_match("repeatable read", "on"));
        assert!(!snapshot_settings_match("read committed", "on"));
        assert!(!snapshot_settings_match("repeatable read", "off"));
    }

    #[test]
    fn only_a_concurrent_catalog_drop_is_retried() {
        let details = |code: &str, message: &str| {
            QueryError::Postgres(Box::new(pgblade_core::error::PostgresErrorDetails {
                code: code.to_string(),
                severity: "ERROR".to_string(),
                message: message.to_string(),
                detail: None,
                hint: None,
                position: None,
            }))
        };
        assert!(is_concurrent_catalog_change(&details(
            "XX000",
            "could not open relation with OID 33447"
        )));
        assert!(!is_concurrent_catalog_change(&details(
            "XX000",
            "some other internal error"
        )));
        assert!(!is_concurrent_catalog_change(&details(
            "42P01",
            "could not open relation with OID 1"
        )));
        assert!(!is_concurrent_catalog_change(&QueryError::Other {
            message: "could not open relation with OID 1".to_string(),
        }));
    }

    #[test]
    fn constraint_kind_skips_not_null_and_other_catalog_rows() {
        assert_eq!(constraint_kind("p"), Some(ConstraintKind::PrimaryKey));
        assert_eq!(constraint_kind("c"), Some(ConstraintKind::Check));
        assert_eq!(constraint_kind("n"), None);
        assert_eq!(constraint_kind("t"), None);
    }

    /// One trigger on two events. Committed, and dropped by the test, for the same reason as `PROBE_SQL`.
    const TRIGGER_PROBE_SQL: &str = "DROP SCHEMA IF EXISTS pgblade_trigger_probe CASCADE; \
         CREATE SCHEMA pgblade_trigger_probe; \
         CREATE TABLE pgblade_trigger_probe.events (id bigint PRIMARY KEY, value text); \
         CREATE FUNCTION pgblade_trigger_probe.touch() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER events_touch AFTER INSERT OR UPDATE ON pgblade_trigger_probe.events \
             FOR EACH ROW EXECUTE FUNCTION pgblade_trigger_probe.touch();";

    #[test]
    fn multi_event_trigger_is_one_entry_with_joined_events() {
        let runtime = Runtime::new().expect("test runtime");
        let Some(client) = runtime.block_on(connect_test_client()) else {
            return;
        };

        runtime.block_on(async {
            client
                .batch_execute(TRIGGER_PROBE_SQL)
                .await
                .expect("trigger probe should be created");
            let tree = fetch_schema_tree(&client, &AtomicBool::new(false)).await;
            client
                .batch_execute("DROP SCHEMA pgblade_trigger_probe CASCADE")
                .await
                .expect("trigger probe schema should be dropped");

            let tree = tree.expect("tree should load");
            let schema = tree
                .schemas
                .iter()
                .find(|entry| entry.info.name == "pgblade_trigger_probe")
                .expect("probe schema");
            let events = schema
                .tables
                .iter()
                .find(|table| table.info.name == "events")
                .expect("events table");
            assert_eq!(events.triggers.len(), 1);
            let trigger = &events.triggers[0];
            assert_eq!(trigger.name, "events_touch");
            assert_eq!(trigger.timing, "AFTER");
            assert_eq!(trigger.event, "INSERT OR UPDATE");
        });
    }
}
