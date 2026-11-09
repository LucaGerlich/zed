use crate::{
    ResultPanel, connection_panel, execute_system_query, get_sql_from_editor,
    run_metadata_for_editor, show_result_message,
};
use editor::Editor;
use gpui::{Context, Window};
use workspace::Workspace;

/// Show table dependencies (what depends on the selected table).
/// Reads the table name from the selected text in the active editor.
pub(crate) fn view_dependencies_action(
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
            "Select a table name on one line to show its dependencies",
            window,
            cx,
        );
        return;
    };

    let sql = format!(
        "SELECT DISTINCT \
            d.classid::regclass AS source_type, \
            d.objid::regclass AS dependent_object, \
            d.deptype AS dependency_type \
        FROM pg_depend d \
        JOIN pg_class c ON c.oid = d.refobjid \
        JOIN pg_namespace n ON n.oid = c.relnamespace \
        WHERE n.nspname = {schema} AND c.relname = {table} \
            AND d.deptype IN ('n', 'a') \
            AND d.classid = 'pg_class'::regclass \
        UNION \
        SELECT \
            'foreign_key' AS source_type, \
            conrelid::regclass AS dependent_object, \
            'fk: ' || conname AS dependency_type \
        FROM pg_constraint \
        WHERE confrelid = ( \
            SELECT c.oid FROM pg_class c \
            JOIN pg_namespace n ON n.oid = c.relnamespace \
            WHERE n.nspname = {schema} AND c.relname = {table} \
        ) \
        ORDER BY dependent_object"
    );
    run_metadata_for_editor(
        workspace,
        &editor,
        &sql,
        view_dependencies_action,
        window,
        cx,
    );
}

/// Show database connection statistics grouped by database.
pub(crate) fn connection_stats_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        datname AS database, \
        count(*) AS total, \
        count(*) FILTER (WHERE state = 'active') AS active, \
        count(*) FILTER (WHERE state = 'idle') AS idle, \
        count(*) FILTER (WHERE state = 'idle in transaction') AS idle_in_tx, \
        count(*) FILTER (WHERE wait_event_type IS NOT NULL) AS waiting, \
        max(now() - query_start) FILTER (WHERE state = 'active') AS longest_query \
    FROM pg_stat_activity \
    WHERE datname IS NOT NULL \
    GROUP BY datname \
    ORDER BY total DESC";

    execute_system_query(workspace, "Connection stats", sql, window, cx);
}

/// Show WAL (Write-Ahead Log) status and configuration.
pub(crate) fn wal_status_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        pg_walfile_name(pg_current_wal_lsn()) AS current_wal_file, \
        pg_current_wal_lsn() AS current_lsn, \
        pg_size_pretty(pg_wal_lsn_diff(pg_current_wal_lsn(), '0/0')) AS total_wal_generated, \
        (SELECT count(*) FROM pg_ls_waldir()) AS wal_files_count, \
        pg_size_pretty((SELECT sum(size) FROM pg_ls_waldir())) AS wal_directory_size, \
        (SELECT setting FROM pg_settings WHERE name = 'wal_level') AS wal_level, \
        (SELECT setting FROM pg_settings WHERE name = 'max_wal_size') AS max_wal_size";

    execute_system_query(workspace, "WAL status", sql, window, cx);
}

/// Show tables with the most dead tuples (bloat candidates).
pub(crate) fn table_bloat_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname || '.' || tablename AS table_name, \
        pg_size_pretty(pg_total_relation_size(schemaname || '.' || tablename)) AS total_size, \
        CASE WHEN n_live_tup > 0 THEN \
            round(100.0 * n_dead_tup / (n_live_tup + n_dead_tup), 1) \
        ELSE 0 END AS dead_tuple_pct, \
        n_live_tup AS live_tuples, \
        n_dead_tup AS dead_tuples, \
        last_vacuum::text, \
        last_autovacuum::text, \
        last_analyze::text \
    FROM pg_stat_user_tables \
    WHERE n_dead_tup > 0 \
    ORDER BY n_dead_tup DESC \
    LIMIT 30";

    execute_system_query(workspace, "Table bloat", sql, window, cx);
}

/// Show indexes that have never been used (candidates for removal).
pub(crate) fn unused_indexes_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname || '.' || relname AS table_name, \
        indexrelname AS index_name, \
        pg_size_pretty(pg_relation_size(indexrelid)) AS index_size, \
        idx_scan AS times_used, \
        idx_tup_read AS tuples_read \
    FROM pg_stat_user_indexes \
    WHERE idx_scan = 0 \
        AND indexrelname NOT LIKE '%_pkey' \
    ORDER BY pg_relation_size(indexrelid) DESC \
    LIMIT 30";

    execute_system_query(workspace, "Unused indexes", sql, window, cx);
}

/// Show tables with high sequential scan ratios (missing index candidates).
pub(crate) fn missing_indexes_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname || '.' || relname AS table_name, \
        seq_scan AS sequential_scans, \
        idx_scan AS index_scans, \
        CASE WHEN (seq_scan + idx_scan) > 0 THEN \
            round(100.0 * seq_scan / (seq_scan + idx_scan), 1) \
        ELSE 0 END AS seq_scan_pct, \
        n_live_tup AS estimated_rows, \
        pg_size_pretty(pg_relation_size(relid)) AS table_size \
    FROM pg_stat_user_tables \
    WHERE seq_scan > idx_scan \
        AND n_live_tup > 1000 \
    ORDER BY seq_scan DESC \
    LIMIT 20";

    execute_system_query(workspace, "Missing indexes", sql, window, cx);
}

/// Show table partitions with their bounds, sizes, and estimated rows.
pub(crate) fn view_partitions_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        parent.relname AS parent_table, \
        child.relname AS partition, \
        pg_get_expr(child.relpartbound, child.oid) AS partition_bound, \
        pg_size_pretty(pg_relation_size(child.oid)) AS size, \
        (SELECT reltuples::bigint FROM pg_class WHERE oid = child.oid) AS est_rows \
    FROM pg_inherits \
    JOIN pg_class parent ON parent.oid = inhparent \
    JOIN pg_class child ON child.oid = inhrelid \
    JOIN pg_namespace n ON n.oid = parent.relnamespace \
    WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') \
    ORDER BY parent.relname, child.relname";

    execute_system_query(workspace, "Partitions", sql, window, cx);
}

/// Show active autovacuum workers and their progress.
pub(crate) fn autovacuum_status_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        pid, \
        datname AS database, \
        relid::regclass AS table_name, \
        phase, \
        heap_blks_total, \
        heap_blks_scanned, \
        CASE WHEN heap_blks_total > 0 THEN \
            round(100.0 * heap_blks_scanned / heap_blks_total, 1) \
        ELSE 0 END AS scan_pct, \
        now() - query_start AS duration \
    FROM pg_stat_progress_vacuum \
    JOIN pg_stat_activity USING (pid) \
    ORDER BY query_start";

    execute_system_query(workspace, "Autovacuum status", sql, window, cx);
}

/// Show foreign tables and their associated foreign servers.
pub(crate) fn view_foreign_tables_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        foreign_table_schema AS schema, \
        foreign_table_name AS table_name, \
        foreign_server_name AS server \
    FROM information_schema.foreign_tables \
    ORDER BY foreign_table_schema, foreign_table_name";

    execute_system_query(workspace, "Foreign tables", sql, window, cx);
}

/// Insert a CREATE FUNCTION template into the active editor.
pub(crate) fn create_function_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let template = "CREATE OR REPLACE FUNCTION my_function(param1 integer, param2 text)\n\
        RETURNS void AS $$\n\
        BEGIN\n\
            -- Your code here\n\
            RAISE NOTICE 'Hello from my_function';\n\
        END;\n\
        $$ LANGUAGE plpgsql;";

    if let Some(active_item) = workspace.active_item(cx)
        && let Some(editor) = active_item.act_as::<Editor>(cx)
    {
        editor.update(cx, |editor, cx| {
            let text = editor.text(cx);
            let prefix = if text.is_empty() { "" } else { "\n\n" };
            editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
            editor.insert(&format!("{prefix}{template}"), window, cx);
        });
    }
}

/// Display all PgBlade keyboard shortcuts in the result panel.
pub(crate) fn show_shortcuts_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let shortcuts = "\
PgBlade Keyboard Shortcuts
==========================

Query Execution:
  Cmd+Enter          Execute query (selected text or full buffer)
  Cmd+Alt+X          EXPLAIN ANALYZE
  Ctrl+Space         SQL auto-completion

Navigation:
  Ctrl+Shift+D       Toggle Database Panel
  Cmd+Shift+P        Command palette (type any action name)

All actions are available in the command palette:
  Execute Query, Format SQL, View Sessions, Slow Queries,
  View Locks, Kill Backend, Database Info, Table Sizes,
  Index Usage, Unused Indexes, Missing Indexes, Table Bloat,
  Cache Hit Ratio, Vacuum Progress, Autovacuum Status,
  Connection Stats, WAL Status, View Privileges, View Roles,
  View Tablespaces, View Replication, View Settings,
  View Comments, View Extensions, View Definition,
  View Dependencies, View Partitions, View Foreign Tables,
  Sequence Values, Column Stats, Compare Schemas,
  Dump Schema, ER Diagram, Import CSV, View History,
  Search Objects, Disconnect, Create Function, Create Trigger,
  Stat Statements, Table Access Stats, Active Queries,
  Connection Limits, Maintenance Recommendations,
  Duplicate Indexes, Show Shortcuts, Lint SQL, Compare Explain,
  Explain Query AI,

Server Administration:
  Create Role, Alter Role (select role name), Role Memberships,
  Role Permissions (select role name), Create Database,
  Database Activity, Create Schema, Object Ownership,
  Transfer Ownership (select role name), RLS Template (select table),
  View Policies, Security Audit, Generate pg_dump,
  Table Maintenance, Connection Age, Checkpoint Stats, IO Stats";

    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| {
            panel.show_ddl(shortcuts.to_string(), cx);
        });
    }
}

/// Show the top queries by total execution time from pg_stat_statements.
/// Requires the pg_stat_statements extension to be installed.
pub(crate) fn stat_statements_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        calls, \
        round(total_exec_time::numeric, 2) AS total_time_ms, \
        round(mean_exec_time::numeric, 2) AS avg_time_ms, \
        round(max_exec_time::numeric, 2) AS max_time_ms, \
        rows, \
        shared_blks_hit + shared_blks_read AS total_blks, \
        CASE WHEN shared_blks_hit + shared_blks_read > 0 \
            THEN round(100.0 * shared_blks_hit / (shared_blks_hit + shared_blks_read), 1) \
            ELSE 0 END AS cache_hit_pct, \
        LEFT(query, 300) AS query \
    FROM pg_stat_statements \
    WHERE userid = (SELECT usesysid FROM pg_user WHERE usename = current_user) \
    ORDER BY total_exec_time DESC \
    LIMIT 25";

    execute_system_query(workspace, "Statement stats", sql, window, cx);
}

/// Show table access statistics ordered by total scans.
pub(crate) fn table_access_stats_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname || '.' || relname AS table_name, \
        seq_scan, \
        seq_tup_read, \
        idx_scan, \
        idx_tup_fetch, \
        n_tup_ins AS inserts, \
        n_tup_upd AS updates, \
        n_tup_del AS deletes, \
        n_tup_hot_upd AS hot_updates, \
        n_live_tup AS live_rows, \
        n_dead_tup AS dead_rows \
    FROM pg_stat_user_tables \
    ORDER BY seq_scan + COALESCE(idx_scan, 0) DESC \
    LIMIT 30";

    execute_system_query(workspace, "Table access stats", sql, window, cx);
}

/// Show currently active queries (excluding this session).
pub(crate) fn active_queries_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        pid, \
        usename AS user_name, \
        datname AS database, \
        state, \
        now() - query_start AS duration, \
        wait_event_type, \
        wait_event, \
        LEFT(query, 500) AS query \
    FROM pg_stat_activity \
    WHERE state = 'active' \
        AND pid != pg_backend_pid() \
    ORDER BY query_start \
    LIMIT 50";

    execute_system_query(workspace, "Active queries", sql, window, cx);
}

/// Show database connection limits per role with current usage.
pub(crate) fn connection_limits_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        rolname AS role, \
        rolconnlimit AS max_connections, \
        (SELECT count(*) FROM pg_stat_activity WHERE usename = rolname) AS current_connections, \
        CASE WHEN rolconnlimit > 0 \
            THEN round(100.0 * (SELECT count(*) FROM pg_stat_activity WHERE usename = rolname) / rolconnlimit, 1) \
            ELSE 0 END AS usage_pct \
    FROM pg_roles \
    WHERE rolcanlogin = true \
    ORDER BY current_connections DESC";

    execute_system_query(workspace, "Connection limits", sql, window, cx);
}

/// Show tables that need maintenance (vacuum, analyze, reindex).
pub(crate) fn maintenance_recommendations_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        schemaname || '.' || relname AS table_name, \
        n_live_tup AS live_rows, \
        n_dead_tup AS dead_rows, \
        CASE WHEN n_live_tup > 0 THEN round(100.0 * n_dead_tup / n_live_tup, 1) ELSE 0 END AS bloat_pct, \
        last_vacuum::date AS last_vacuum, \
        last_autovacuum::date AS last_autovacuum, \
        last_analyze::date AS last_analyze, \
        last_autoanalyze::date AS last_autoanalyze, \
        CASE \
            WHEN n_dead_tup > n_live_tup * 0.2 THEN 'VACUUM NEEDED' \
            WHEN last_analyze IS NULL AND last_autoanalyze IS NULL THEN 'ANALYZE NEEDED' \
            WHEN last_vacuum IS NULL AND last_autovacuum IS NULL AND n_dead_tup > 1000 THEN 'VACUUM RECOMMENDED' \
            ELSE 'OK' \
        END AS recommendation \
    FROM pg_stat_user_tables \
    WHERE n_dead_tup > 100 OR last_analyze IS NULL \
    ORDER BY n_dead_tup DESC \
    LIMIT 30";

    execute_system_query(workspace, "Maintenance recommendations", sql, window, cx);
}

/// Find duplicate indexes that waste disk space.
pub(crate) fn duplicate_indexes_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        pg_size_pretty(sum(pg_relation_size(idx))::bigint) AS total_size, \
        array_agg(idx) AS indexes, \
        (array_agg(idx))[1] AS table_name, \
        array_agg(pg_get_indexdef(idx)) AS definitions \
    FROM ( \
        SELECT indexrelid::regclass AS idx, \
            (indrelid::text || E'\\n' || indclass::text || E'\\n' || \
             indkey::text || E'\\n' || coalesce(indexprs::text, '') || \
             E'\\n' || coalesce(indpred::text, '')) AS key \
        FROM pg_index \
    ) sub \
    GROUP BY key \
    HAVING count(*) > 1 \
    ORDER BY sum(pg_relation_size(idx)) DESC";

    execute_system_query(workspace, "Duplicate indexes", sql, window, cx);
}

/// Insert a CREATE TRIGGER template into the active editor.
pub(crate) fn create_trigger_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let template = "CREATE OR REPLACE FUNCTION my_trigger_function()\n\
        RETURNS trigger AS $$\n\
        BEGIN\n\
            -- Your trigger logic here\n\
            RETURN NEW;\n\
        END;\n\
        $$ LANGUAGE plpgsql;\n\n\
        CREATE TRIGGER my_trigger\n\
            BEFORE INSERT OR UPDATE ON my_table\n\
            FOR EACH ROW\n\
            EXECUTE FUNCTION my_trigger_function();";

    if let Some(active_item) = workspace.active_item(cx)
        && let Some(editor) = active_item.act_as::<Editor>(cx)
    {
        editor.update(cx, |editor, cx| {
            let text = editor.text(cx);
            let prefix = if text.is_empty() { "" } else { "\n\n" };
            editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
            editor.insert(&format!("{prefix}{template}"), window, cx);
        });
    }
}
