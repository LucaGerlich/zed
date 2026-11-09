use crate::{
    ConnectionPanel, connection_panel, execute_system_query, get_sql_from_editor,
    insert_into_editor, show_result_message,
};
use editor::Editor;
use gpui::{Context, Window};
use workspace::Workspace;

/// Generate common index patterns for a table name selected in the editor.
pub(crate) fn generate_index_patterns_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(selected) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let table = selected.trim();
    let Some(table_sql) = connection_panel::qualified_name_sql(table) else {
        show_result_message(
            workspace,
            "Select a table name on one line to generate SQL",
            window,
            cx,
        );
        return;
    };
    let table_short = connection_panel::qualified_name_parts(table)
        .and_then(|parts| parts.last().cloned())
        .unwrap_or_default();
    let table_short = connection_panel::sanitized_name_part(&table_short);
    let sql = index_pattern_template(&table_sql, &table_short);
    insert_into_editor(workspace, &sql, window, cx);
}

/// Index examples for an already quoted table reference. `table_short` is sanitized, so the
/// index names built from it are plain identifiers.
pub(crate) fn index_pattern_template(table_sql: &str, table_short: &str) -> String {
    format!(
        "-- Index patterns for {table_sql}\n\n\
         -- B-tree index (default, good for equality and range queries)\n\
         CREATE INDEX idx_{table_short}_column ON {table_sql} (column_name);\n\n\
         -- Composite index (for multi-column WHERE clauses)\n\
         CREATE INDEX idx_{table_short}_multi ON {table_sql} (col1, col2);\n\n\
         -- Partial index (only index rows matching a condition)\n\
         CREATE INDEX idx_{table_short}_active ON {table_sql} (column_name) WHERE active = true;\n\n\
         -- Unique index\n\
         CREATE UNIQUE INDEX idx_{table_short}_unique ON {table_sql} (column_name);\n\n\
         -- GIN index (for JSONB, arrays, full-text search)\n\
         CREATE INDEX idx_{table_short}_gin ON {table_sql} USING gin (jsonb_column);\n\n\
         -- GiST index (for geometric, range, full-text)\n\
         CREATE INDEX idx_{table_short}_gist ON {table_sql} USING gist (tsv_column);\n\n\
         -- BRIN index (for naturally ordered data like timestamps)\n\
         CREATE INDEX idx_{table_short}_brin ON {table_sql} USING brin (created_at);\n\n\
         -- Expression index\n\
         CREATE INDEX idx_{table_short}_lower ON {table_sql} (LOWER(email));\n\n\
         -- Covering index (INCLUDE for index-only scans)\n\
         CREATE INDEX idx_{table_short}_covering ON {table_sql} (id) INCLUDE (name, email);\n\n\
         -- Concurrent index creation (doesn't lock writes)\n\
         CREATE INDEX CONCURRENTLY idx_{table_short}_concurrent ON {table_sql} (column_name);"
    )
}

/// Generate full CRUD operations for a table, using schema columns when available.
pub(crate) fn generate_crud_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(selected) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let table = selected.trim().to_string();

    let matched = workspace.panel::<ConnectionPanel>(cx).and_then(|cp| {
        let panel = cp.read(cx);
        let tree = panel.active_schema_tree()?;
        for schema in &tree.schemas {
            for t in schema.tables.iter().chain(schema.views.iter()) {
                if t.info.name == table || t.info.qualified_name() == table {
                    let table_sql =
                        connection_panel::qualified_table_name(&schema.info.name, &t.info.name);
                    return Some((table_sql, t.columns.clone()));
                }
            }
        }
        None
    });

    let sql = match matched {
        Some((table_sql, columns)) => crud_templates(&table, &table_sql, Some(columns.as_slice())),
        None => {
            let Some(fallback_sql) = connection_panel::qualified_name_sql(&table) else {
                show_result_message(
                    workspace,
                    "Select a table name on one line to generate SQL",
                    window,
                    cx,
                );
                return;
            };
            crud_templates(&table, &fallback_sql, None)
        }
    };
    insert_into_editor(workspace, &sql, window, cx);
}

/// CRUD statements for one table. `table_label` only appears in a comment, so its line breaks
/// are flattened. `table_sql` is the already quoted table reference used in the statements.
pub(crate) fn crud_templates(
    table_label: &str,
    table_sql: &str,
    columns: Option<&[pgblade_core::schema::ColumnInfo]>,
) -> String {
    let label = table_label.replace(['\r', '\n'], " ");
    let mut sql = format!("-- CRUD Operations for {label}\n\n");
    let Some(cols) = columns else {
        sql.push_str(
            "-- Connect to a database and select a table name to generate schema-aware CRUD\n\n",
        );
        sql.push_str(&format!(
            "-- READ\nSELECT * FROM {table_sql} WHERE id = $1;\n\n"
        ));
        sql.push_str(&format!(
            "-- CREATE\nINSERT INTO {table_sql} (col1, col2) VALUES ($1, $2) RETURNING *;\n\n"
        ));
        sql.push_str(&format!(
            "-- UPDATE\nUPDATE {table_sql} SET col1 = $1 WHERE id = $2 RETURNING *;\n\n"
        ));
        sql.push_str(&format!(
            "-- DELETE\nDELETE FROM {table_sql} WHERE id = $1 RETURNING *;\n"
        ));
        return sql;
    };

    let all_cols = cols
        .iter()
        .map(|c| connection_panel::quoted_identifier(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let non_pk_cols: Vec<&pgblade_core::schema::ColumnInfo> =
        cols.iter().filter(|c| !c.is_primary_key).collect();
    let pk_name = cols
        .iter()
        .find(|c| c.is_primary_key)
        .map(|c| connection_panel::quoted_identifier(&c.name));
    let where_pk = |parameter: usize| match &pk_name {
        Some(name) => format!("{name} = ${parameter}"),
        None => "/* condition */".to_string(),
    };
    let read_where = where_pk(1);
    let update_where = where_pk(non_pk_cols.len() + 1);
    let insert_cols = non_pk_cols
        .iter()
        .map(|c| connection_panel::quoted_identifier(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let insert_placeholders = (1..=non_pk_cols.len())
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let set_clauses = non_pk_cols
        .iter()
        .enumerate()
        .map(|(index, c)| {
            format!(
                "{} = ${}",
                connection_panel::quoted_identifier(&c.name),
                index + 1
            )
        })
        .collect::<Vec<_>>()
        .join(", ");

    sql.push_str(&format!(
        "-- READ\nSELECT {all_cols}\nFROM {table_sql}\nWHERE {read_where};\n\n"
    ));
    sql.push_str(&format!(
        "-- CREATE\nINSERT INTO {table_sql} ({insert_cols})\nVALUES ({insert_placeholders})\nRETURNING *;\n\n"
    ));
    sql.push_str(&format!(
        "-- UPDATE\nUPDATE {table_sql}\nSET {set_clauses}\nWHERE {update_where}\nRETURNING *;\n\n"
    ));
    sql.push_str(&format!(
        "-- DELETE\nDELETE FROM {table_sql}\nWHERE {read_where}\nRETURNING *;\n\n"
    ));

    if let Some(pk) = &pk_name {
        let all_placeholders = (1..=cols.len())
            .map(|i| format!("${i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let excluded = non_pk_cols
            .iter()
            .map(|c| {
                let name = connection_panel::quoted_identifier(&c.name);
                format!("{name} = EXCLUDED.{name}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(&format!(
            "-- UPSERT\nINSERT INTO {table_sql} ({all_cols})\nVALUES ({all_placeholders})\nON CONFLICT ({pk}) DO UPDATE SET\n{excluded}\nRETURNING *;\n"
        ));
    }
    sql
}

/// Show database event triggers.
pub(crate) fn view_event_triggers_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        evtname AS trigger_name, \
        evtevent AS event, \
        evtowner::regrole AS owner, \
        evtfoid::regproc AS function, \
        evtenabled AS enabled, \
        evttags AS tags \
    FROM pg_event_trigger \
    ORDER BY evtname";
    execute_system_query(workspace, "Event triggers", sql, window, cx);
}

/// Show logical replication publications.
pub(crate) fn view_publications_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        pubname AS publication, \
        pubowner::regrole AS owner, \
        puballtables AS all_tables, \
        pubinsert AS inserts, \
        pubupdate AS updates, \
        pubdelete AS deletes, \
        pubtruncate AS truncates \
    FROM pg_publication \
    ORDER BY pubname";
    execute_system_query(workspace, "Publications", sql, window, cx);
}

/// Show logical replication subscriptions.
pub(crate) fn view_subscriptions_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        subname AS subscription, \
        subowner::regrole AS owner, \
        subenabled AS enabled, \
        subconninfo AS connection_info, \
        subpublications AS publications \
    FROM pg_subscription \
    ORDER BY subname";
    execute_system_query(workspace, "Subscriptions", sql, window, cx);
}

/// Generate connection strings in various formats for the current connection.
pub(crate) fn generate_connection_strings_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let Some(profile) = conn_panel.read(cx).active_profile() else {
        insert_into_editor(workspace, "-- Connect to a database first", window, cx);
        return;
    };

    let h = &profile.host;
    let p = profile.port;
    let d = &profile.database;
    let u = &profile.username;

    let sql = format!(
        "-- Connection strings for {d}@{h}\n\n\
         -- PostgreSQL URI\n\
         postgresql://{u}:PASSWORD@{h}:{p}/{d}\n\n\
         -- JDBC\n\
         jdbc:postgresql://{h}:{p}/{d}?user={u}&password=PASSWORD\n\n\
         -- .NET / Npgsql\n\
         Host={h};Port={p};Database={d};Username={u};Password=PASSWORD\n\n\
         -- Python (psycopg2)\n\
         dbname='{d}' user='{u}' host='{h}' port='{p}' password='PASSWORD'\n\n\
         -- Node.js\n\
         {{ host: '{h}', port: {p}, database: '{d}', user: '{u}', password: 'PASSWORD' }}\n\n\
         -- Go (lib/pq)\n\
         postgres://{u}:PASSWORD@{h}:{p}/{d}?sslmode=disable\n\n\
         -- Rust (tokio-postgres)\n\
         host='{h}' port={p} dbname='{d}' user='{u}' password='PASSWORD'\n\n\
         -- Environment variable\n\
         DATABASE_URL=postgresql://{u}:PASSWORD@{h}:{p}/{d}"
    );
    insert_into_editor(workspace, &sql, window, cx);
}

/// A partition object name: the schema part is kept, `suffix` is appended to the table part,
/// and every part is quoted.
pub(crate) fn partition_object_sql(table_parts: &[String], suffix: &str) -> String {
    let mut parts = table_parts.to_vec();
    if let Some(last) = parts.last_mut() {
        last.push_str(suffix);
    }
    connection_panel::join_quoted_parts(&parts)
}

/// Generate partition management templates for a table name selected in the editor.
pub(crate) fn partition_template_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(selected) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let table = selected.trim();
    let Some(table_parts) = connection_panel::qualified_name_parts(table) else {
        show_result_message(
            workspace,
            "Select a table name on one line to generate SQL",
            window,
            cx,
        );
        return;
    };
    let table_sql = connection_panel::join_quoted_parts(&table_parts);
    let partitioned = partition_object_sql(&table_parts, "_partitioned");
    let q1 = partition_object_sql(&table_parts, "_2026_q1");
    let q2 = partition_object_sql(&table_parts, "_2026_q2");
    let list = partition_object_sql(&table_parts, "_list");
    let us = partition_object_sql(&table_parts, "_us");

    let sql = format!(
        "-- Partition management for {table_sql}\n\n\
         -- Create partitioned table (range)\n\
         CREATE TABLE {partitioned} (\n\
         \tid SERIAL,\n\
         \tcreated_at TIMESTAMPTZ NOT NULL,\n\
         \tdata TEXT\n\
         ) PARTITION BY RANGE (created_at);\n\n\
         -- Create partitions\n\
         CREATE TABLE {q1} PARTITION OF {partitioned}\n\
         \tFOR VALUES FROM ('2026-01-01') TO ('2026-04-01');\n\
         CREATE TABLE {q2} PARTITION OF {partitioned}\n\
         \tFOR VALUES FROM ('2026-04-01') TO ('2026-07-01');\n\n\
         -- Create partition (list)\n\
         -- CREATE TABLE {list} (\n\
         --     region TEXT NOT NULL,\n\
         --     data TEXT\n\
         -- ) PARTITION BY LIST (region);\n\
         -- CREATE TABLE {us} PARTITION OF {list} FOR VALUES IN ('us-east', 'us-west');\n\n\
         -- Detach partition\n\
         -- ALTER TABLE {partitioned} DETACH PARTITION {q1};\n\n\
         -- Attach partition\n\
         -- ALTER TABLE {partitioned} ATTACH PARTITION {q1}\n\
         --     FOR VALUES FROM ('2026-01-01') TO ('2026-04-01');"
    );
    insert_into_editor(workspace, &sql, window, cx);
}
