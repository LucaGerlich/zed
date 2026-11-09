use crate::{
    ConnectionPanel, connection_panel, execute_system_query, get_sql_from_editor,
    insert_into_editor, show_result_message,
};
use editor::Editor;
use gpui::{Context, Window};
use workspace::Workspace;

/// Insert a Row Level Security template for the selected table.
pub(crate) fn rls_template_action(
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
    let Some((schema_literal, table_name_literal)) =
        connection_panel::schema_and_table_literals(table)
    else {
        show_result_message(
            workspace,
            "Select a table name on one line to generate SQL",
            window,
            cx,
        );
        return;
    };

    let sql = format!(
        "-- Row Level Security for {table_sql}\n\n\
         -- Enable RLS\n\
         ALTER TABLE {table_sql} ENABLE ROW LEVEL SECURITY;\n\n\
         -- Policy: users can only see their own rows\n\
         CREATE POLICY user_isolation ON {table_sql}\n\
         \tFOR ALL\n\
         \tUSING (user_id = current_user_id())\n\
         \tWITH CHECK (user_id = current_user_id());\n\n\
         -- Policy: read-only for specific role\n\
         CREATE POLICY readonly_access ON {table_sql}\n\
         \tFOR SELECT\n\
         \tTO readonly_role\n\
         \tUSING (true);\n\n\
         -- View policies\n\
         SELECT * FROM pg_policies WHERE schemaname = {schema_literal} AND tablename = {table_name_literal};\n\n\
         -- Disable RLS\n\
         -- ALTER TABLE {table_sql} DISABLE ROW LEVEL SECURITY;"
    );
    insert_into_editor(workspace, &sql, window, cx);
}

/// Show all Row Level Security policies.
pub(crate) fn view_policies_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname AS schema, \
        tablename AS table_name, \
        policyname AS policy, \
        permissive, \
        roles, \
        cmd AS operation, \
        LEFT(qual::text, 100) AS using_expr, \
        LEFT(with_check::text, 100) AS check_expr \
    FROM pg_policies \
    ORDER BY schemaname, tablename, policyname";
    execute_system_query(workspace, "Policies", sql, window, cx);
}

/// Show security-related PostgreSQL settings.
pub(crate) fn security_audit_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT name, setting, short_desc \
    FROM pg_settings \
    WHERE name IN ( \
        'ssl', 'ssl_cert_file', 'ssl_key_file', \
        'password_encryption', 'log_connections', 'log_disconnections', \
        'log_statement', 'log_min_duration_statement', \
        'row_security', 'track_activities', 'track_counts', \
        'pg_stat_statements.track', 'shared_preload_libraries', \
        'authentication_timeout', 'idle_in_transaction_session_timeout', \
        'statement_timeout', 'lock_timeout' \
    ) ORDER BY name";
    execute_system_query(workspace, "Security audit", sql, window, cx);
}

/// Generate pg_dump / pg_restore commands using the current connection profile.
pub(crate) fn generate_pgdump_action(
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
    let host = &profile.host;
    let port = profile.port;
    let username = &profile.username;
    let database = &profile.database;

    let sql = format!(
        "-- pg_dump commands for {database}\n\n\
         -- Full database dump (custom format, best for restore)\n\
         pg_dump -h {host} -p {port} -U {username} -Fc -f {database}_$(date +%Y%m%d).dump {database}\n\n\
         -- Schema only (no data)\n\
         pg_dump -h {host} -p {port} -U {username} --schema-only -f {database}_schema.sql {database}\n\n\
         -- Data only\n\
         pg_dump -h {host} -p {port} -U {username} --data-only -f {database}_data.sql {database}\n\n\
         -- Specific tables\n\
         pg_dump -h {host} -p {port} -U {username} -t table1 -t table2 -f tables.sql {database}\n\n\
         -- Restore from custom format\n\
         pg_restore -h {host} -p {port} -U {username} -d {database} -Fc {database}_dump.dump\n\n\
         -- Plain SQL restore\n\
         psql -h {host} -p {port} -U {username} -d {database} -f dump.sql"
    );
    insert_into_editor(workspace, &sql, window, cx);
}

/// Show per-table maintenance statistics (vacuum, analyze, bloat).
pub(crate) fn table_maintenance_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname || '.' || relname AS table_name, \
        n_live_tup AS live_rows, \
        n_dead_tup AS dead_rows, \
        CASE WHEN n_live_tup > 0 \
            THEN round(100.0 * n_dead_tup / n_live_tup, 1) ELSE 0 END AS bloat_pct, \
        last_vacuum::timestamp(0) AS last_vacuum, \
        last_autovacuum::timestamp(0) AS last_autovacuum, \
        last_analyze::timestamp(0) AS last_analyze, \
        vacuum_count, \
        autovacuum_count, \
        analyze_count, \
        autoanalyze_count \
    FROM pg_stat_user_tables \
    ORDER BY n_dead_tup DESC \
    LIMIT 30";
    execute_system_query(workspace, "Table maintenance", sql, window, cx);
}

/// Show connection age and long-lived connections.
pub(crate) fn connection_age_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        pid, \
        usename AS user_name, \
        datname AS database, \
        application_name AS app, \
        client_addr AS client, \
        now() - backend_start AS connection_age, \
        state, \
        CASE WHEN state = 'active' THEN now() - query_start END AS query_duration \
    FROM pg_stat_activity \
    WHERE datname IS NOT NULL \
    ORDER BY backend_start \
    LIMIT 30";
    execute_system_query(workspace, "Connection age", sql, window, cx);
}

/// Show checkpoint and background writer statistics.
pub(crate) fn checkpoint_stats_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        checkpoints_timed, \
        checkpoints_req, \
        checkpoint_write_time / 1000 AS write_time_sec, \
        checkpoint_sync_time / 1000 AS sync_time_sec, \
        buffers_checkpoint, \
        buffers_clean, \
        buffers_backend, \
        maxwritten_clean, \
        buffers_alloc, \
        stats_reset \
    FROM pg_stat_bgwriter";
    execute_system_query(workspace, "Checkpoint stats", sql, window, cx);
}

/// Show per-table I/O statistics (heap and index cache hit ratios).
pub(crate) fn io_stats_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname || '.' || relname AS table_name, \
        heap_blks_read AS heap_disk_reads, \
        heap_blks_hit AS heap_cache_hits, \
        CASE WHEN heap_blks_read + heap_blks_hit > 0 \
            THEN round(100.0 * heap_blks_hit / (heap_blks_read + heap_blks_hit), 1) \
            ELSE 0 END AS heap_cache_pct, \
        idx_blks_read AS idx_disk_reads, \
        idx_blks_hit AS idx_cache_hits, \
        CASE WHEN idx_blks_read + idx_blks_hit > 0 \
            THEN round(100.0 * idx_blks_hit / (idx_blks_read + idx_blks_hit), 1) \
            ELSE 0 END AS idx_cache_pct, \
        toast_blks_read AS toast_disk, \
        toast_blks_hit AS toast_cache \
    FROM pg_statio_user_tables \
    WHERE heap_blks_read + heap_blks_hit > 0 \
    ORDER BY heap_blks_read DESC \
    LIMIT 20";
    execute_system_query(workspace, "I/O stats", sql, window, cx);
}

/// Show pg_hba.conf authentication rules.
pub(crate) fn view_hba_rules_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        line_number, \
        type, \
        database, \
        user_name, \
        address, \
        netmask, \
        auth_method, \
        options, \
        error \
    FROM pg_hba_file_rules \
    ORDER BY line_number";
    execute_system_query(workspace, "HBA rules", sql, window, cx);
}

/// Show configuration file locations.
pub(crate) fn config_files_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT name, setting AS value \
    FROM pg_settings \
    WHERE name IN ('config_file', 'hba_file', 'ident_file', 'data_directory', \
        'log_directory', 'archive_command', 'ssl_cert_file', 'ssl_key_file') \
    ORDER BY name";
    execute_system_query(workspace, "Config files", sql, window, cx);
}
