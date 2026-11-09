use crate::{
    ConnectionPanel, ResultPanel, confirm_request, connection_panel, csv_delimiter,
    csv_insert_statement, editor_context_connection, execute_system_query, get_sql_from_editor,
    metadata_result_label, parse_csv_records, resolve_editor_target, run_metadata_for_editor,
    show_result_message, sql_completion,
};
use editor::Editor;
use gpui::{ClipboardItem, Context, Window};
use pgblade_core::safety::{ConfirmationRequest, run_confirmation};
use picker::Picker;
use workspace::Workspace;

/// Terminate a PostgreSQL backend by PID. Reads the PID from the active editor selection.
pub(crate) fn kill_backend_action(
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
        tracing::warn!("KillBackend: no text selected");
        return;
    };
    let pid = selected.trim().to_string();

    if pid.parse::<i32>().is_err() {
        tracing::warn!("KillBackend: selected text is not a valid PID: {pid}");
        return;
    }

    let target =
        match resolve_editor_target(workspace, Some(&editor), kill_backend_action, window, cx) {
            Ok(target) => target,
            Err(message) => {
                show_result_message(workspace, &message, window, cx);
                return;
            }
        };

    let sql = format!("SELECT pg_terminate_backend({pid})");
    // Terminating a backend is always confirmed. The environment only adds its risk text.
    let reason = match run_confirmation(std::slice::from_ref(&sql), target.environment, false) {
        Some(request) => format!("Terminate backend {pid}: {}", request.reason),
        None => format!("Terminate backend {pid}"),
    };
    let request = ConfirmationRequest {
        reason,
        statements: vec![sql.clone()],
    };

    workspace.open_panel::<ResultPanel>(window, cx);
    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };
    let session = target.session;
    let runtime = target.runtime;
    let label = metadata_result_label("Terminate backend", &target.connection_name);
    confirm_request(Some(request), window, cx, move |app| {
        result_panel.update(app, |panel, cx| {
            panel.run_metadata_query(sql, Some(label), session, runtime, cx);
        });
    });
}

/// Show database-level statistics (size, connections, collation).
pub(crate) fn database_info_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        pg_database.datname AS database, \
        pg_size_pretty(pg_database_size(pg_database.datname)) AS size, \
        (SELECT count(*) FROM pg_stat_activity WHERE datname = pg_database.datname) AS connections, \
        pg_database.datcollate AS collation, \
        pg_database.encoding AS encoding_id \
    FROM pg_database \
    WHERE datistemplate = false \
    ORDER BY pg_database_size(pg_database.datname) DESC";

    execute_system_query(workspace, "Database info", sql, window, cx);
}

/// Show table sizes ordered by total size descending.
pub(crate) fn table_sizes_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname || '.' || tablename AS table_name, \
        pg_size_pretty(pg_total_relation_size(schemaname || '.' || tablename)) AS total_size, \
        pg_size_pretty(pg_relation_size(schemaname || '.' || tablename)) AS data_size, \
        pg_size_pretty(pg_total_relation_size(schemaname || '.' || tablename) - pg_relation_size(schemaname || '.' || tablename)) AS index_size, \
        (SELECT c.reltuples::bigint FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = pg_tables.schemaname AND c.relname = pg_tables.tablename) AS estimated_rows \
    FROM pg_tables \
    WHERE schemaname NOT IN ('pg_catalog', 'information_schema') \
    ORDER BY pg_total_relation_size(schemaname || '.' || tablename) DESC \
    LIMIT 50";

    execute_system_query(workspace, "Table sizes", sql, window, cx);
}

/// Show currently running (non-idle) queries ordered by duration.
pub(crate) fn slow_queries_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        pid, \
        now() - pg_stat_activity.query_start AS duration, \
        state, \
        usename AS user, \
        datname AS database, \
        LEFT(query, 300) AS query \
    FROM pg_stat_activity \
    WHERE state != 'idle' \
        AND query NOT ILIKE '%pg_stat_activity%' \
    ORDER BY duration DESC \
    LIMIT 20";

    execute_system_query(workspace, "Slow queries", sql, window, cx);
}

/// Show blocked and blocking queries (lock contention).
pub(crate) fn view_locks_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        blocked_locks.pid AS blocked_pid, \
        blocked_activity.usename AS blocked_user, \
        LEFT(blocked_activity.query, 200) AS blocked_query, \
        blocking_locks.pid AS blocking_pid, \
        blocking_activity.usename AS blocking_user, \
        LEFT(blocking_activity.query, 200) AS blocking_query \
    FROM pg_catalog.pg_locks blocked_locks \
    JOIN pg_catalog.pg_stat_activity blocked_activity ON blocked_activity.pid = blocked_locks.pid \
    JOIN pg_catalog.pg_locks blocking_locks ON blocking_locks.locktype = blocked_locks.locktype \
        AND blocking_locks.database IS NOT DISTINCT FROM blocked_locks.database \
        AND blocking_locks.relation IS NOT DISTINCT FROM blocked_locks.relation \
        AND blocking_locks.page IS NOT DISTINCT FROM blocked_locks.page \
        AND blocking_locks.tuple IS NOT DISTINCT FROM blocked_locks.tuple \
        AND blocking_locks.virtualxid IS NOT DISTINCT FROM blocked_locks.virtualxid \
        AND blocking_locks.transactionid IS NOT DISTINCT FROM blocked_locks.transactionid \
        AND blocking_locks.classid IS NOT DISTINCT FROM blocked_locks.classid \
        AND blocking_locks.objid IS NOT DISTINCT FROM blocked_locks.objid \
        AND blocking_locks.objsubid IS NOT DISTINCT FROM blocked_locks.objsubid \
        AND blocking_locks.pid != blocked_locks.pid \
    JOIN pg_catalog.pg_stat_activity blocking_activity ON blocking_activity.pid = blocking_locks.pid \
    WHERE NOT blocked_locks.granted \
    ORDER BY blocked_activity.query_start";

    execute_system_query(workspace, "Locks", sql, window, cx);
}

/// Show index usage statistics sorted by least-used indexes.
pub(crate) fn index_usage_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname || '.' || relname AS table, \
        indexrelname AS index, \
        idx_scan AS scans, \
        pg_size_pretty(pg_relation_size(indexrelid)) AS size, \
        idx_tup_read AS tuples_read, \
        idx_tup_fetch AS tuples_fetched \
    FROM pg_stat_user_indexes \
    ORDER BY idx_scan ASC, pg_relation_size(indexrelid) DESC \
    LIMIT 30";

    execute_system_query(workspace, "Index usage", sql, window, cx);
}

/// Generate a Mermaid ER diagram from the introspected schema tree.
pub(crate) fn er_diagram_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let Some(schema_tree) = conn_panel.read(cx).active_schema_tree() else {
        tracing::warn!("ERDiagram: no schema tree available (not connected or schema not loaded)");
        return;
    };

    let mut mermaid = String::from("erDiagram\n");

    for schema in &schema_tree.schemas {
        // Tables
        for table in &schema.tables {
            let table_name = format!("{}_{}", schema.info.name, table.info.name);
            mermaid.push_str(&format!("    {} {{\n", table_name));
            for col in &table.columns {
                let pk = if col.is_primary_key { " PK" } else { "" };
                let nullable = if col.nullable { " \"nullable\"" } else { "" };
                let type_name = col.data_type.replace(' ', "_");
                mermaid.push_str(&format!(
                    "        {} {}{}{}\n",
                    type_name, col.name, pk, nullable
                ));
            }
            mermaid.push_str("    }\n");
        }

        // Relationships from foreign keys
        for table in &schema.tables {
            let table_name = format!("{}_{}", schema.info.name, table.info.name);
            for fk in &table.foreign_keys {
                let ref_table = if fk.referenced_table.contains('.') {
                    fk.referenced_table.replace('.', "_")
                } else {
                    format!("{}_{}", schema.info.name, fk.referenced_table)
                };
                mermaid.push_str(&format!(
                    "    {} ||--o{{ {} : \"{}\"\n",
                    ref_table, table_name, fk.name
                ));
            }
        }
    }

    // Show in result panel
    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| {
            panel.show_ddl(mermaid, cx);
        });
    }
}

/// Import CSV data from the clipboard and generate INSERT statements.
pub(crate) fn import_csv_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(clipboard) = cx.read_from_clipboard() else {
        tracing::warn!("ImportCsv: clipboard is empty");
        return;
    };
    let Some(text) = clipboard.text() else {
        tracing::warn!("ImportCsv: clipboard has no text content");
        return;
    };
    if text.trim().is_empty() {
        tracing::warn!("ImportCsv: clipboard text is empty");
        return;
    }

    let records = match parse_csv_records(&text, csv_delimiter(&text)) {
        Ok(records) => records,
        Err(error) => {
            show_result_message(workspace, &error.to_string(), window, cx);
            return;
        }
    };
    if records.is_empty() {
        return;
    }
    let statement = match csv_insert_statement("your_table", &records) {
        Ok(statement) => statement,
        Err(error) => {
            show_result_message(workspace, &error.to_string(), window, cx);
            return;
        }
    };
    let row_count = records.len().saturating_sub(1);

    // Header text stays out of comments: a line break in a quoted header would end the comment.
    let mut inserts = String::from("-- Replace 'your_table' with the target table name\n\n");
    if let Some(statement) = statement {
        inserts.push_str(&statement);
        inserts.push('\n');
    }
    inserts.push_str(&format!("\n-- {row_count} rows imported from clipboard\n"));

    cx.write_to_clipboard(ClipboardItem::new_string(inserts.clone()));

    // Show in result panel
    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| {
            panel.show_ddl(inserts, cx);
        });
    }
}

/// Show schema comparison data: tables with column, index, and FK counts.
pub(crate) fn compare_schemas_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        t.table_schema, \
        t.table_name, \
        (SELECT count(*) FROM information_schema.columns c \
            WHERE c.table_schema = t.table_schema AND c.table_name = t.table_name) AS column_count, \
        (SELECT count(*) FROM pg_indexes i \
            WHERE i.schemaname = t.table_schema AND i.tablename = t.table_name) AS index_count, \
        (SELECT count(*) FROM information_schema.table_constraints tc \
            WHERE tc.table_schema = t.table_schema AND tc.table_name = t.table_name \
            AND tc.constraint_type = 'FOREIGN KEY') AS fk_count \
    FROM information_schema.tables t \
    WHERE t.table_schema NOT IN ('pg_catalog', 'information_schema') \
    AND t.table_type = 'BASE TABLE' \
    ORDER BY t.table_schema, t.table_name";

    execute_system_query(workspace, "Compare schemas", sql, window, cx);
}

/// Show installed PostgreSQL extensions with their versions.
pub(crate) fn view_extensions_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        e.extname AS name, \
        e.extversion AS version, \
        n.nspname AS schema, \
        c.description \
    FROM pg_extension e \
    JOIN pg_namespace n ON n.oid = e.extnamespace \
    LEFT JOIN pg_description c ON c.objoid = e.oid \
    ORDER BY e.extname";

    execute_system_query(workspace, "Extensions", sql, window, cx);
}

/// Open the SQL completion picker populated with schema objects and SQL keywords.
pub(crate) fn sql_complete_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let active_editor = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx));
    let Some((conn_panel, connection_id)) =
        editor_context_connection(workspace, active_editor.as_ref(), cx)
    else {
        show_result_message(
            workspace,
            connection_panel::NOT_CONNECTED_MESSAGE,
            window,
            cx,
        );
        return;
    };
    let Some(schema_tree) = conn_panel.read(cx).schema_tree(connection_id) else {
        tracing::warn!("SqlComplete: no schema tree available (schema not loaded)");
        return;
    };

    let items = sql_completion::build_completion_items(schema_tree);
    let workspace_weak = cx.weak_entity();

    workspace.toggle_modal(window, cx, |window, cx| {
        let delegate = sql_completion::SqlCompletionDelegate::new(items, workspace_weak);
        Picker::uniform_list(delegate, window, cx)
    });
}

/// Show all table and column comments from the connected database.
pub(crate) fn view_comments_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        c.relname AS object_name, \
        CASE c.relkind \
            WHEN 'r' THEN 'table' \
            WHEN 'v' THEN 'view' \
            WHEN 'm' THEN 'materialized view' \
            WHEN 'S' THEN 'sequence' \
        END AS object_type, \
        obj_description(c.oid) AS comment \
    FROM pg_class c \
    JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
        AND obj_description(c.oid) IS NOT NULL \
    UNION ALL \
    SELECT \
        c.relname || '.' || a.attname, \
        'column', \
        col_description(c.oid, a.attnum) \
    FROM pg_class c \
    JOIN pg_namespace n ON n.oid = c.relnamespace \
    JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
    WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
        AND col_description(c.oid, a.attnum) IS NOT NULL \
    ORDER BY object_type, object_name";

    execute_system_query(workspace, "Comments", sql, window, cx);
}

/// Show table privileges for non-system schemas.
pub(crate) fn view_privileges_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        grantee, \
        table_schema, \
        table_name, \
        privilege_type, \
        is_grantable \
    FROM information_schema.table_privileges \
    WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
    ORDER BY table_schema, table_name, grantee, privilege_type";

    execute_system_query(workspace, "Privileges", sql, window, cx);
}

/// Show database roles and their attributes.
pub(crate) fn view_roles_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        rolname AS role, \
        rolsuper AS superuser, \
        rolcreaterole AS can_create_role, \
        rolcreatedb AS can_create_db, \
        rolcanlogin AS can_login, \
        rolconnlimit AS conn_limit, \
        rolvaliduntil AS valid_until \
    FROM pg_roles \
    WHERE rolname NOT LIKE 'pg_%' \
    ORDER BY rolname";

    execute_system_query(workspace, "Roles", sql, window, cx);
}

/// Show tablespace information including size and location.
pub(crate) fn view_tablespaces_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        spcname AS tablespace, \
        pg_size_pretty(pg_tablespace_size(spcname)) AS size, \
        spcowner::regrole AS owner, \
        spclocation AS location \
    FROM pg_tablespace \
    ORDER BY spcname";

    execute_system_query(workspace, "Tablespaces", sql, window, cx);
}

/// Show replication status for connected replicas.
pub(crate) fn view_replication_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        pid, \
        usename AS user_name, \
        application_name AS app, \
        client_addr AS client, \
        state, \
        sent_lsn, \
        write_lsn, \
        flush_lsn, \
        replay_lsn, \
        sync_state \
    FROM pg_stat_replication \
    ORDER BY application_name";

    execute_system_query(workspace, "Replication", sql, window, cx);
}

/// Generate a full DDL dump for all schemas in the schema tree.
pub(crate) fn dump_schema_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let Some(schema_tree) = conn_panel.read(cx).active_schema_tree() else {
        tracing::warn!("DumpSchema: no schema tree available (not connected or schema not loaded)");
        return;
    };

    let mut ddl = String::new();
    ddl.push_str("-- PgBlade Schema Dump\n");
    ddl.push_str(&format!(
        "-- Generated: {}\n\n",
        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC")
    ));

    for schema in &schema_tree.schemas {
        ddl.push_str(&format!("-- Schema: {}\n\n", schema.info.name));

        // Sequences first
        for seq in &schema.sequences {
            ddl.push_str(&format!(
                "CREATE SEQUENCE IF NOT EXISTS {};\n\n",
                connection_panel::qualified_table_name(&schema.info.name, &seq.name)
            ));
        }

        // Tables
        for table in &schema.tables {
            ddl.push_str(&ConnectionPanel::generate_ddl(table));
            ddl.push('\n');

            // Indexes (already included in generate_ddl, but add schema-qualified IF NOT EXISTS)
            for idx in &table.indexes {
                let unique = if idx.is_unique { "UNIQUE " } else { "" };
                let cols = idx
                    .columns
                    .iter()
                    .map(|c| connection_panel::quoted_identifier(c))
                    .collect::<Vec<_>>()
                    .join(", ");
                ddl.push_str(&format!(
                    "CREATE {unique}INDEX IF NOT EXISTS {} ON {} USING {} ({cols});\n",
                    connection_panel::quoted_identifier(&idx.name),
                    connection_panel::qualified_table_name(&schema.info.name, &table.info.name),
                    connection_panel::index_method_sql(&idx.index_type)
                ));
            }
            ddl.push('\n');
        }

        // Views
        for view in &schema.views {
            ddl.push_str(&format!(
                "-- View: {}.{}\n",
                schema.info.name, view.info.name
            ));
            ddl.push_str("-- (View definition not available from introspection)\n\n");
        }
    }

    // Show in result panel
    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| {
            panel.show_ddl(ddl, cx);
        });
    }
}

/// Show the SQL definition of a view or materialized view.
/// Reads the view name from the selected text in the active editor.
pub(crate) fn view_definition_action(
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
    let Some((schema, view)) = connection_panel::schema_and_table_literals(selected.trim()) else {
        show_result_message(
            workspace,
            "Select a view name on one line to show its definition",
            window,
            cx,
        );
        return;
    };

    let sql = format!(
        "SELECT definition FROM pg_views WHERE schemaname = {schema} AND viewname = {view} \
         UNION ALL \
         SELECT definition FROM pg_matviews WHERE schemaname = {schema} AND matviewname = {view}"
    );
    run_metadata_for_editor(workspace, &editor, &sql, view_definition_action, window, cx);
}

/// Show column-level statistics from pg_stats for a table.
/// Reads the table name from the selected text in the active editor.
pub(crate) fn column_stats_action(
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
    let Some((schema, table)) = connection_panel::schema_and_table_literals(selected.trim()) else {
        show_result_message(
            workspace,
            "Select a table name on one line to show column statistics",
            window,
            cx,
        );
        return;
    };

    let sql = format!(
        "SELECT \
            attname AS column, \
            n_distinct, \
            most_common_vals::text AS common_values, \
            most_common_freqs::text AS common_frequencies, \
            null_frac AS null_fraction, \
            avg_width \
        FROM pg_stats \
        WHERE schemaname = {schema} AND tablename = {table} \
        ORDER BY attname"
    );
    run_metadata_for_editor(workspace, &editor, &sql, column_stats_action, window, cx);
}

/// Show the progress of any currently running VACUUM operations.
pub(crate) fn vacuum_progress_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        p.pid, \
        a.datname AS database, \
        t.relname AS table_name, \
        p.phase, \
        p.heap_blks_total, \
        p.heap_blks_scanned, \
        p.heap_blks_vacuumed, \
        CASE WHEN p.heap_blks_total > 0 \
            THEN round(100.0 * p.heap_blks_vacuumed / p.heap_blks_total, 1) \
            ELSE 0 \
        END AS progress_pct \
    FROM pg_stat_progress_vacuum p \
    JOIN pg_stat_activity a ON a.pid = p.pid \
    JOIN pg_class t ON t.oid = p.relid \
    ORDER BY p.pid";

    execute_system_query(workspace, "Vacuum progress", sql, window, cx);
}

/// Show cache hit ratios for indexes, tables, and the overall database.
pub(crate) fn cache_hit_ratio_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        'index hit rate' AS metric, \
        CASE WHEN (sum(idx_blks_hit) + sum(idx_blks_read)) > 0 \
            THEN round(sum(idx_blks_hit) / (sum(idx_blks_hit) + sum(idx_blks_read))::numeric, 4) \
            ELSE 0 END AS ratio \
    FROM pg_statio_user_indexes \
    UNION ALL \
    SELECT \
        'table hit rate', \
        CASE WHEN (sum(heap_blks_hit) + sum(heap_blks_read)) > 0 \
            THEN round(sum(heap_blks_hit) / (sum(heap_blks_hit) + sum(heap_blks_read))::numeric, 4) \
            ELSE 0 END \
    FROM pg_statio_user_tables \
    UNION ALL \
    SELECT \
        'total hit rate', \
        CASE WHEN (sum(blks_hit) + sum(blks_read)) > 0 \
            THEN round(sum(blks_hit) / (sum(blks_hit) + sum(blks_read))::numeric, 4) \
            ELSE 0 END \
    FROM pg_stat_database \
    WHERE datname = current_database()";

    execute_system_query(workspace, "Cache hit ratio", sql, window, cx);
}

/// Show non-default and important PostgreSQL settings.
pub(crate) fn view_settings_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT name, setting, unit, short_desc, source, boot_val \
    FROM pg_settings \
    WHERE source != 'default' OR name IN ('max_connections', 'shared_buffers', 'work_mem', \
        'maintenance_work_mem', 'effective_cache_size', 'random_page_cost', 'wal_level', \
        'max_wal_size', 'checkpoint_completion_target', 'log_min_duration_statement', \
        'autovacuum', 'timezone') \
    ORDER BY name";

    execute_system_query(workspace, "Settings", sql, window, cx);
}

/// Show sequence values for user schemas.
pub(crate) fn sequence_values_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT schemaname AS schema, sequencename AS sequence, \
        data_type, start_value, min_value, max_value, increment_by, \
        last_value, cycle AS is_cyclic, cache_size \
    FROM pg_sequences \
    WHERE schemaname NOT IN ('pg_catalog', 'information_schema') \
    ORDER BY schemaname, sequencename";

    execute_system_query(workspace, "Sequence values", sql, window, cx);
}
