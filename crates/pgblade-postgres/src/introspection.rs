use std::collections::HashMap;

use tokio_postgres::{Client, Row};

use pgblade_core::error::QueryError;
use pgblade_core::schema::{
    ColumnInfo, ConstraintInfo, ConstraintKind, ForeignKeyInfo, FunctionInfo, IndexInfo,
    SchemaEntry, SchemaInfo, SchemaTree, SequenceInfo, TableEntry, TableInfo, TableKind,
    TriggerInfo,
};

use crate::error_map::map_query_error;

/// Catalog queries issued by `fetch_schema_tree`: one per object kind, however
/// many schemas, tables or columns the database holds.
pub const SCHEMA_TREE_QUERY_COUNT: usize = 9;

const SCHEMAS_SQL: &str = "SELECT schema_name::text, \
            CASE WHEN schema_name = current_schema() THEN true ELSE false END as is_default \
     FROM information_schema.schemata \
     WHERE schema_name NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
     ORDER BY schema_name";

pub async fn fetch_schemas(client: &Client) -> Result<Vec<SchemaInfo>, QueryError> {
    let rows = client
        .query(SCHEMAS_SQL, &[])
        .await
        .map_err(map_query_error)?;

    Ok(rows.iter().map(schema_info_from_row).collect())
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

fn constraint_kind(contype: &str) -> ConstraintKind {
    match contype {
        "p" => ConstraintKind::PrimaryKey,
        "f" => ConstraintKind::ForeignKey,
        "u" => ConstraintKind::Unique,
        "c" => ConstraintKind::Check,
        "x" => ConstraintKind::Exclusion,
        _ => ConstraintKind::Check,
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

pub async fn fetch_tables(
    client: &tokio_postgres::Client,
    schema: &str,
) -> Result<Vec<TableInfo>, QueryError> {
    let rows = client
        .query(
            "SELECT c.relname, c.relkind::text, c.reltuples::bigint \
             FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 \
                 AND c.relkind IN ('r', 'v', 'm', 'p') \
             ORDER BY c.relkind, c.relname",
            &[&schema],
        )
        .await
        .map_err(map_query_error)?;

    Ok(rows
        .iter()
        .map(|row| {
            let relkind: String = row.get(1);
            let kind = table_kind(&relkind);
            TableInfo {
                schema: schema.to_string(),
                name: row.get(0),
                kind,
                row_estimate: row.get(2),
            }
        })
        .collect())
}

pub async fn fetch_columns(
    client: &tokio_postgres::Client,
    schema: &str,
    table: &str,
) -> Result<Vec<ColumnInfo>, QueryError> {
    let rows = client
        .query(
            "SELECT c.column_name, c.data_type, c.is_nullable, c.column_default, \
                    c.ordinal_position::int, \
                    EXISTS( \
                        SELECT 1 FROM information_schema.table_constraints tc \
                        JOIN information_schema.key_column_usage kcu \
                            ON tc.constraint_name = kcu.constraint_name \
                            AND tc.table_schema = kcu.table_schema \
                        WHERE tc.constraint_type = 'PRIMARY KEY' \
                            AND tc.table_schema = $1 \
                            AND tc.table_name = $2 \
                            AND kcu.column_name = c.column_name \
                    ) as is_pk \
             FROM information_schema.columns c \
             WHERE c.table_schema = $1 AND c.table_name = $2 \
             ORDER BY c.ordinal_position",
            &[&schema, &table],
        )
        .await
        .map_err(map_query_error)?;

    Ok(rows
        .iter()
        .map(|row| {
            let nullable_str: String = row.get(2);
            ColumnInfo {
                name: row.get(0),
                data_type: row.get(1),
                nullable: nullable_str == "YES",
                is_primary_key: row.get(5),
                default_value: row.get(3),
                ordinal_position: row.get(4),
            }
        })
        .collect())
}

pub async fn fetch_constraints(
    client: &tokio_postgres::Client,
    schema: &str,
    table: &str,
) -> Result<Vec<ConstraintInfo>, QueryError> {
    let rows = client
        .query(
            "SELECT con.conname, con.contype::text, \
                    array_agg(att.attname ORDER BY u.ord)::text[] \
             FROM pg_constraint con \
             JOIN pg_class rel ON rel.oid = con.conrelid \
             JOIN pg_namespace nsp ON nsp.oid = rel.relnamespace \
             CROSS JOIN LATERAL unnest(con.conkey) WITH ORDINALITY AS u(attnum, ord) \
             JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = u.attnum \
             WHERE nsp.nspname = $1 AND rel.relname = $2 \
             GROUP BY con.conname, con.contype \
             ORDER BY con.conname",
            &[&schema, &table],
        )
        .await
        .map_err(map_query_error)?;

    Ok(rows
        .iter()
        .map(|row| {
            let contype: String = row.get(1);
            let kind = constraint_kind(&contype);
            let columns: Vec<String> = row.get(2);
            ConstraintInfo {
                name: row.get(0),
                kind,
                columns,
            }
        })
        .collect())
}

pub async fn fetch_foreign_keys(
    client: &tokio_postgres::Client,
    schema: &str,
    table: &str,
) -> Result<Vec<ForeignKeyInfo>, QueryError> {
    let rows = client
        .query(
            "SELECT tc.constraint_name, \
                    array_agg(kcu.column_name ORDER BY kcu.ordinal_position)::text[] as columns, \
                    ccu.table_name AS referenced_table, \
                    array_agg(ccu.column_name ORDER BY kcu.ordinal_position)::text[] as referenced_columns \
             FROM information_schema.table_constraints tc \
             JOIN information_schema.key_column_usage kcu \
                 ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema \
             JOIN information_schema.constraint_column_usage ccu \
                 ON tc.constraint_name = ccu.constraint_name AND tc.table_schema = ccu.table_schema \
             WHERE tc.constraint_type = 'FOREIGN KEY' \
                 AND tc.table_schema = $1 AND tc.table_name = $2 \
             GROUP BY tc.constraint_name, ccu.table_name \
             ORDER BY tc.constraint_name",
            &[&schema, &table],
        )
        .await
        .map_err(map_query_error)?;

    Ok(rows
        .iter()
        .map(|row| ForeignKeyInfo {
            name: row.get(0),
            columns: row.get(1),
            referenced_table: row.get(2),
            referenced_columns: row.get(3),
        })
        .collect())
}

pub async fn fetch_indexes(
    client: &tokio_postgres::Client,
    schema: &str,
    table: &str,
) -> Result<Vec<IndexInfo>, QueryError> {
    let rows = client
        .query(
            "SELECT i.relname, ix.indisunique, am.amname, \
                    array_agg(a.attname ORDER BY array_position(ix.indkey, a.attnum))::text[] \
             FROM pg_index ix \
             JOIN pg_class t ON t.oid = ix.indrelid \
             JOIN pg_class i ON i.oid = ix.indexrelid \
             JOIN pg_namespace n ON n.oid = t.relnamespace \
             JOIN pg_am am ON am.oid = i.relam \
             JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = ANY(ix.indkey) \
             WHERE n.nspname = $1 AND t.relname = $2 \
             GROUP BY i.relname, ix.indisunique, am.amname \
             ORDER BY i.relname",
            &[&schema, &table],
        )
        .await
        .map_err(map_query_error)?;

    Ok(rows
        .iter()
        .map(|row| IndexInfo {
            name: row.get(0),
            is_unique: row.get(1),
            index_type: row.get(2),
            columns: row.get(3),
        })
        .collect())
}

pub async fn fetch_triggers(
    client: &tokio_postgres::Client,
    schema: &str,
    table: &str,
) -> Result<Vec<TriggerInfo>, QueryError> {
    let rows = client
        .query(
            "SELECT trigger_name, action_timing, event_manipulation \
             FROM information_schema.triggers \
             WHERE trigger_schema = $1 AND event_object_table = $2 \
             ORDER BY trigger_name",
            &[&schema, &table],
        )
        .await
        .map_err(map_query_error)?;

    Ok(rows
        .iter()
        .map(|row| TriggerInfo {
            name: row.get(0),
            timing: row.get(1),
            event: row.get(2),
        })
        .collect())
}

pub async fn fetch_functions(
    client: &tokio_postgres::Client,
    schema: &str,
) -> Result<Vec<FunctionInfo>, QueryError> {
    let rows = client
        .query(
            "SELECT p.proname, n.nspname, \
                    pg_get_function_arguments(p.oid) as args, \
                    pg_get_function_result(p.oid) as return_type, \
                    l.lanname \
             FROM pg_proc p \
             JOIN pg_namespace n ON n.oid = p.pronamespace \
             JOIN pg_language l ON l.oid = p.prolang \
             WHERE n.nspname = $1 \
                 AND p.prokind IN ('f', 'p') \
             ORDER BY p.proname",
            &[&schema],
        )
        .await
        .map_err(map_query_error)?;

    Ok(rows.iter().map(function_from_row).collect())
}

pub async fn fetch_sequences(
    client: &tokio_postgres::Client,
    schema: &str,
) -> Result<Vec<SequenceInfo>, QueryError> {
    let rows = client
        .query(
            "SELECT sequencename, data_type \
             FROM pg_sequences \
             WHERE schemaname = $1 \
             ORDER BY sequencename",
            &[&schema],
        )
        .await
        .map_err(map_query_error)?;

    Ok(rows
        .iter()
        .map(|row| SequenceInfo {
            name: row.get(0),
            schema: schema.to_string(),
            data_type: row.get(1),
        })
        .collect())
}

type RelationKey = (String, String);

const RELATIONS_SQL: &str = "SELECT n.nspname::text, c.relname::text, c.relkind::text, c.reltuples::bigint \
     FROM pg_class c \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
         AND c.relkind IN ('r', 'v', 'm', 'p') \
     ORDER BY n.nspname, c.relkind, c.relname";

/// Columns: schema, table, column, data type, is_nullable, default, ordinal position, primary key.
const COLUMNS_SQL: &str = "WITH primary_key_columns AS ( \
         SELECT DISTINCT con.conrelid, att.attname::text AS column_name \
         FROM pg_constraint con \
         JOIN pg_attribute att ON att.attrelid = con.conrelid AND att.attnum = ANY(con.conkey) \
         WHERE con.contype = 'p' \
     ) \
     SELECT c.table_schema::text, c.table_name::text, c.column_name::text, c.data_type::text, \
            c.is_nullable::text, c.column_default::text, c.ordinal_position::int, \
            (pk.column_name IS NOT NULL) AS is_pk \
     FROM information_schema.columns c \
     JOIN pg_namespace n ON n.nspname = c.table_schema::text \
     JOIN pg_class rel ON rel.relnamespace = n.oid AND rel.relname = c.table_name::text \
     LEFT JOIN primary_key_columns pk \
         ON pk.conrelid = rel.oid AND pk.column_name = c.column_name::text \
     WHERE c.table_schema NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
     ORDER BY c.table_schema, c.table_name, c.ordinal_position";

/// Columns: schema, table, constraint, contype, columns.
const CONSTRAINTS_SQL: &str = "SELECT n.nspname::text, rel.relname::text, con.conname::text, \
            con.contype::text, \
            array_agg(att.attname::text ORDER BY u.ord)::text[] \
     FROM pg_constraint con \
     JOIN pg_class rel ON rel.oid = con.conrelid \
     JOIN pg_namespace n ON n.oid = rel.relnamespace \
     CROSS JOIN LATERAL unnest(con.conkey) WITH ORDINALITY AS u(attnum, ord) \
     JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = u.attnum \
     WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
     GROUP BY n.nspname, rel.relname, con.conname, con.contype \
     ORDER BY n.nspname, rel.relname, con.conname";

/// Columns: schema, table, constraint, columns, referenced table, referenced columns.
const FOREIGN_KEYS_SQL: &str = "SELECT n.nspname::text, rel.relname::text, con.conname::text, \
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
     WHERE con.contype = 'f' \
         AND n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
     GROUP BY n.nspname, rel.relname, con.conname, fref.relname \
     ORDER BY n.nspname, rel.relname, con.conname";

/// Columns: schema, table, index, is_unique, access method, columns.
const INDEXES_SQL: &str = "SELECT n.nspname::text, t.relname::text, i.relname::text, \
            ix.indisunique, am.amname::text, \
            array_agg(a.attname::text ORDER BY array_position(ix.indkey, a.attnum))::text[] \
     FROM pg_index ix \
     JOIN pg_class t ON t.oid = ix.indrelid \
     JOIN pg_class i ON i.oid = ix.indexrelid \
     JOIN pg_namespace n ON n.oid = t.relnamespace \
     JOIN pg_am am ON am.oid = i.relam \
     JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = ANY(ix.indkey) \
     WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
     GROUP BY n.nspname, t.relname, i.relname, ix.indisunique, am.amname \
     ORDER BY n.nspname, t.relname, i.relname";

/// Columns: schema, table, trigger, timing, event.
const TRIGGERS_SQL: &str = "SELECT trigger_schema::text, event_object_table::text, \
            trigger_name::text, action_timing::text, event_manipulation::text \
     FROM information_schema.triggers \
     WHERE trigger_schema NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
     ORDER BY trigger_schema, event_object_table, trigger_name";

/// Columns: function, schema, arguments, return type, language (see `function_from_row`).
const FUNCTIONS_SQL: &str = "SELECT p.proname::text, n.nspname::text, \
            pg_get_function_arguments(p.oid), pg_get_function_result(p.oid), l.lanname::text \
     FROM pg_proc p \
     JOIN pg_namespace n ON n.oid = p.pronamespace \
     JOIN pg_language l ON l.oid = p.prolang \
     WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
         AND p.prokind IN ('f', 'p') \
     ORDER BY n.nspname, p.proname";

/// Columns: schema, sequence, data type.
const SEQUENCES_SQL: &str = "SELECT schemaname::text, sequencename::text, data_type::text \
     FROM pg_sequences \
     WHERE schemaname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
     ORDER BY schemaname, sequencename";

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

/// Loads every user schema with `SCHEMA_TREE_QUERY_COUNT` catalog queries.
pub async fn fetch_schema_tree(client: &Client) -> Result<SchemaTree, QueryError> {
    fetch_schema_tree_counted(client)
        .await
        .map(|(tree, _issued)| tree)
}

/// As `fetch_schema_tree`, and also reports how many catalog queries were issued.
pub async fn fetch_schema_tree_counted(client: &Client) -> Result<(SchemaTree, usize), QueryError> {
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
        constraint_rows
            .iter()
            .map(|row| (relation_key(row, 0, 1), constraint_from_row(row))),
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

/// Columns: schema, table, column, data type, is_nullable, default, ordinal position, primary key.
fn column_from_row(row: &Row) -> ColumnInfo {
    let nullable: String = row.get(4);
    ColumnInfo {
        name: row.get(2),
        data_type: row.get(3),
        nullable: nullable == "YES",
        is_primary_key: row.get(7),
        default_value: row.get(5),
        ordinal_position: row.get(6),
    }
}

/// Columns: schema, table, constraint, contype, columns.
fn constraint_from_row(row: &Row) -> ConstraintInfo {
    let contype: String = row.get(3);
    ConstraintInfo {
        name: row.get(2),
        kind: constraint_kind(&contype),
        columns: row.get(4),
    }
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

    /// Creates 20 tables in a transaction that the test rolls back, so the
    /// seeded database is left as it was.
    const PROBE_SQL: &str = "BEGIN; \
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
            let (baseline, baseline_issued) = fetch_schema_tree_counted(&client)
                .await
                .expect("baseline tree should load");
            assert_eq!(baseline_issued, SCHEMA_TREE_QUERY_COUNT);
            assert!(!baseline.schemas.is_empty());

            client
                .batch_execute(PROBE_SQL)
                .await
                .expect("probe objects should be created");
            let grown = fetch_schema_tree_counted(&client).await;
            client
                .batch_execute("ROLLBACK")
                .await
                .expect("probe transaction should roll back");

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
}
