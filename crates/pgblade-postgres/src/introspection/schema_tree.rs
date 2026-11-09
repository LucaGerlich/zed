use std::collections::HashMap;

use tokio_postgres::{Client, Row};

use pgblade_core::error::QueryError;
use pgblade_core::schema::{
    ColumnInfo, ConstraintInfo, ForeignKeyInfo, FunctionInfo, IndexInfo, SchemaEntry, SchemaInfo,
    SchemaTree, SequenceInfo, TableEntry, TableInfo, TableKind, TriggerInfo,
};

use crate::error_map::map_query_error;

use super::constraint_kind;
use super::sql::{
    COLUMNS_SQL, CONSTRAINTS_SQL, FOREIGN_KEYS_SQL, FUNCTIONS_SQL, INDEXES_SQL, RELATIONS_SQL,
    SCHEMAS_SQL, SEQUENCES_SQL, TRIGGERS_SQL,
};

type RelationKey = (String, String);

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

pub(super) async fn read_schema_tree(client: &Client) -> Result<(SchemaTree, usize), QueryError> {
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
