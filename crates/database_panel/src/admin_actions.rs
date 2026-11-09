use crate::connection_form::{env_load_note, form_prefill_from_url, parse_connection_url};
use crate::{
    ConnectionPanel, ResultPanel, connection_panel, editor_context_connection,
    execute_system_query, get_sql_from_editor, insert_into_editor, run_metadata_for_editor,
    show_result_message,
};
use editor::Editor;
use gpui::{ClipboardItem, Context, TaskExt, Window};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use workspace::Workspace;

/// Generate a SELECT query with JOINs based on foreign keys from the schema tree.
pub(crate) fn snippet_select_join_action(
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
        insert_into_editor(
            workspace,
            &format!("-- {}", connection_panel::NOT_CONNECTED_MESSAGE),
            window,
            cx,
        );
        return;
    };
    let Some(schema_tree) = conn_panel.read(cx).schema_tree(connection_id) else {
        insert_into_editor(
            workspace,
            "-- The schema of this connection is not loaded yet",
            window,
            cx,
        );
        return;
    };

    // Find the first table with foreign keys and generate JOINs
    let mut sql =
        String::from("-- Auto-generated JOIN query from foreign keys\nSELECT\n    *\nFROM\n");
    let mut found = false;

    for schema in &schema_tree.schemas {
        for table in &schema.tables {
            if !table.foreign_keys.is_empty() {
                sql.push_str(&format!(
                    "    {} t1\n",
                    connection_panel::qualified_table_name(&schema.info.name, &table.info.name)
                ));

                for fk in &table.foreign_keys {
                    let col = fk.columns.first().map(|s| s.as_str()).unwrap_or("?");
                    let ref_col = fk
                        .referenced_columns
                        .first()
                        .map(|s| s.as_str())
                        .unwrap_or("?");
                    let referenced = connection_panel::quoted_identifier(&fk.referenced_table);
                    sql.push_str(&format!(
                        "    LEFT JOIN {referenced} ON t1.{} = {referenced}.{}  -- {}\n",
                        connection_panel::quoted_identifier(col),
                        connection_panel::quoted_identifier(ref_col),
                        fk.name.replace(['\r', '\n'], " ")
                    ));
                }
                found = true;
                break;
            }
        }
        if found {
            break;
        }
    }

    if !found {
        sql.push_str("    your_table t1\n    -- No foreign keys found in schema\n");
    }

    sql.push_str("LIMIT 100;");
    insert_into_editor(workspace, &sql, window, cx);
}

/// Generate a GROUP BY summary template for the selected table name.
pub(crate) fn snippet_group_summary_action(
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
    let Some(table_name) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let table = table_name.trim();
    let Some(table_sql) = connection_panel::qualified_name_sql(table) else {
        show_result_message(
            workspace,
            "Select a table name on one line to generate SQL",
            window,
            cx,
        );
        return;
    };

    let sql = format!(
        "-- Summary statistics for {table_sql}\nSELECT\n    \
        COUNT(*) AS total_rows,\n    \
        COUNT(DISTINCT column_name) AS distinct_values,\n    \
        MIN(column_name) AS min_value,\n    \
        MAX(column_name) AS max_value,\n    \
        AVG(numeric_column::numeric) AS avg_value\n\
        FROM {table_sql}\n-- GROUP BY grouping_column\n-- HAVING COUNT(*) > 1\n\
        ORDER BY total_rows DESC;"
    );
    insert_into_editor(workspace, &sql, window, cx);
}

/// Run a comprehensive database health check and display results.
pub(crate) fn health_check_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "WITH db_size AS ( \
        SELECT pg_size_pretty(pg_database_size(current_database())) AS database_size \
    ), \
    connections AS ( \
        SELECT count(*) AS total_connections, \
            count(*) FILTER (WHERE state = 'active') AS active, \
            count(*) FILTER (WHERE state = 'idle') AS idle, \
            count(*) FILTER (WHERE state = 'idle in transaction') AS idle_in_tx \
        FROM pg_stat_activity WHERE datname = current_database() \
    ), \
    cache AS ( \
        SELECT CASE WHEN sum(blks_hit) + sum(blks_read) > 0 \
            THEN round(100.0 * sum(blks_hit) / (sum(blks_hit) + sum(blks_read)), 2) \
            ELSE 0 END AS cache_hit_pct \
        FROM pg_stat_database WHERE datname = current_database() \
    ), \
    tables AS ( \
        SELECT count(*) AS table_count, \
            sum(n_dead_tup) AS total_dead_tuples, \
            count(*) FILTER (WHERE n_dead_tup > n_live_tup * 0.2) AS tables_need_vacuum \
        FROM pg_stat_user_tables \
    ), \
    indexes AS ( \
        SELECT count(*) AS total_indexes, \
            count(*) FILTER (WHERE idx_scan = 0 AND indexrelname NOT LIKE '%_pkey') AS unused_indexes \
        FROM pg_stat_user_indexes \
    ) \
    SELECT \
        'Database Size' AS metric, db_size.database_size AS value FROM db_size \
    UNION ALL SELECT 'Total Connections', connections.total_connections::text FROM connections \
    UNION ALL SELECT 'Active Queries', connections.active::text FROM connections \
    UNION ALL SELECT 'Idle Connections', connections.idle::text FROM connections \
    UNION ALL SELECT 'Idle in Transaction', connections.idle_in_tx::text FROM connections \
    UNION ALL SELECT 'Cache Hit Rate %', cache.cache_hit_pct::text FROM cache \
    UNION ALL SELECT 'User Tables', tables.table_count::text FROM tables \
    UNION ALL SELECT 'Dead Tuples', tables.total_dead_tuples::text FROM tables \
    UNION ALL SELECT 'Tables Need VACUUM', tables.tables_need_vacuum::text FROM tables \
    UNION ALL SELECT 'Total Indexes', indexes.total_indexes::text FROM indexes \
    UNION ALL SELECT 'Unused Indexes', indexes.unused_indexes::text FROM indexes";

    execute_system_query(workspace, "Health check", sql, window, cx);
}

/// Copy the selected text as a properly quoted SQL identifier to the clipboard.
pub(crate) fn copy_qualified_name_action(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(selected) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let trimmed = selected.trim();
    if trimmed.is_empty() {
        return;
    }

    // Quote it as a SQL identifier
    let qualified = if trimmed.contains('.') {
        let parts: Vec<&str> = trimmed.split('.').collect();
        parts
            .iter()
            .map(|p| format!("\"{}\"", p.trim_matches('"')))
            .collect::<Vec<_>>()
            .join(".")
    } else {
        format!("\"{}\"", trimmed.trim_matches('"'))
    };

    cx.write_to_clipboard(ClipboardItem::new_string(qualified));
}

/// Generate GRANT/REVOKE statements for the selected table name.
pub(crate) fn generate_grant_action(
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
    let sql = grant_template(&table_sql);
    insert_into_editor(workspace, &sql, window, cx);
}

/// Grant and revoke statements for an already quoted table reference.
pub(crate) fn grant_template(table_sql: &str) -> String {
    format!(
        "-- Grant permissions on {table_sql}\n\
         GRANT SELECT ON {table_sql} TO role_name;\n\
         GRANT INSERT, UPDATE, DELETE ON {table_sql} TO role_name;\n\
         GRANT ALL PRIVILEGES ON {table_sql} TO role_name;\n\n\
         -- Revoke permissions\n\
         REVOKE ALL PRIVILEGES ON {table_sql} FROM role_name;\n\n\
         -- Grant with grant option\n\
         GRANT SELECT ON {table_sql} TO role_name WITH GRANT OPTION;"
    )
}

/// Insert common PostgreSQL admin commands into the active editor.
pub(crate) fn admin_commands_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "-- Common PostgreSQL Admin Commands\n\n\
        -- Terminate all connections to a database\n\
        SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'database_name' AND pid <> pg_backend_pid();\n\n\
        -- Reload PostgreSQL configuration\n\
        SELECT pg_reload_conf();\n\n\
        -- Check if PostgreSQL is in recovery\n\
        SELECT pg_is_in_recovery();\n\n\
        -- Current WAL position\n\
        SELECT pg_current_wal_lsn();\n\n\
        -- Cancel a running query (graceful)\n\
        SELECT pg_cancel_backend(pid);\n\n\
        -- Terminate a backend (forceful)\n\
        SELECT pg_terminate_backend(pid);\n\n\
        -- List all databases with sizes\n\
        SELECT datname, pg_size_pretty(pg_database_size(datname)) FROM pg_database ORDER BY pg_database_size(datname) DESC;\n\n\
        -- Show current connections per database\n\
        SELECT datname, count(*) FROM pg_stat_activity GROUP BY datname ORDER BY count(*) DESC;\n\n\
        -- Reset statistics\n\
        SELECT pg_stat_reset();";
    insert_into_editor(workspace, sql, window, cx);
}

// ---------------------------------------------------------------------------
// Feature 1: .env File Integration
// ---------------------------------------------------------------------------

/// Largest env file that is read. A file over this is skipped, so a stray large file cannot
/// stall the scan.
pub(crate) const MAX_ENV_FILE_BYTES: u64 = 64 * 1024;

const ENV_FILES: [&str; 4] = [".env", ".env.local", ".env.development", ".env.production"];
const DATABASE_URL_KEYS: [&str; 5] = [
    "DATABASE_URL",
    "DB_URL",
    "POSTGRES_URL",
    "PG_URL",
    "POSTGRESQL_URL",
];

/// Postgres URLs named by the database keys in the env files under `cwd`, as
/// (file, key, url). Runs on the background executor, so file reads never block the UI thread.
pub(crate) fn scan_env_database_urls(cwd: &Path) -> Vec<(String, String, String)> {
    let mut database_urls = Vec::new();
    for env_file in ENV_FILES {
        let Ok(content) = read_capped_env_file(&cwd.join(env_file)) else {
            continue;
        };
        for line in content.lines() {
            let line = line.trim();
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            for key in DATABASE_URL_KEYS {
                if let Some(value) = line.strip_prefix(&format!("{key}=")) {
                    let url = value.trim().trim_matches('"').trim_matches('\'');
                    if url.starts_with("postgres://") || url.starts_with("postgresql://") {
                        database_urls.push((
                            env_file.to_string(),
                            key.to_string(),
                            url.to_string(),
                        ));
                    }
                }
            }
        }
    }
    database_urls
}

fn read_capped_env_file(path: &Path) -> std::io::Result<String> {
    let mut content = String::new();
    File::open(path)?
        .take(MAX_ENV_FILE_BYTES + 1)
        .read_to_string(&mut content)?;
    if content.len() as u64 > MAX_ENV_FILE_BYTES {
        return Err(std::io::Error::other("env file exceeds the size cap"));
    }
    Ok(content)
}

/// Detect DATABASE_URL from .env files in the current working directory and open the connection
/// form prefilled with it. Nothing is connected.
pub(crate) fn detect_env_database_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let cwd = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(_) => {
            if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                workspace.open_panel::<ResultPanel>(window, cx);
                result_panel.update(cx, |panel, cx| {
                    panel.show_ddl(
                        "Could not determine current working directory.".to_string(),
                        cx,
                    );
                });
            }
            return;
        }
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let database_urls = cx
            .background_executor()
            .spawn(async move { scan_env_database_urls(&cwd) })
            .await;
        workspace.update_in(cx, |workspace, window, cx| {
            show_env_database_urls(workspace, database_urls, window, cx);
        })
    })
    .detach_and_log_err(cx);
}

fn show_env_database_urls(
    workspace: &mut Workspace,
    database_urls: Vec<(String, String, String)>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((file, key, url)) = database_urls.first() else {
        if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
            workspace.open_panel::<ResultPanel>(window, cx);
            result_panel.update(cx, |panel, cx| {
                panel.show_ddl(
                    "No DATABASE_URL found in .env files.\n\n\
                     Checked: .env, .env.local, .env.development, .env.production\n\
                     Looked for: DATABASE_URL, DB_URL, POSTGRES_URL, PG_URL, POSTGRESQL_URL"
                        .to_string(),
                    cx,
                );
            });
        }
        return;
    };

    let note = match parse_connection_url(url) {
        Ok(parsed) => {
            let prefill = form_prefill_from_url(&parsed, file);
            let form_opened = match workspace.panel::<ConnectionPanel>(cx) {
                Some(conn_panel) => {
                    workspace.open_panel::<ConnectionPanel>(window, cx);
                    conn_panel.update(cx, |panel, cx| {
                        panel.open_form_from_env(prefill, window, cx);
                    });
                    true
                }
                None => false,
            };
            env_load_note(file, key, database_urls.len(), form_opened)
        }
        Err(_) => format!("Found {key} in {file} but could not parse the URL. Nothing was loaded."),
    };

    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        workspace.open_panel::<ResultPanel>(window, cx);
        result_panel.update(cx, |panel, cx| {
            panel.show_ddl(note, cx);
        });
    }
}

// ---------------------------------------------------------------------------
// Feature 3: Query Timeout Configuration
// ---------------------------------------------------------------------------

/// Set statement_timeout for the current session. Reads timeout value from
/// the active editor selection (in seconds or PostgreSQL interval notation).
pub(crate) fn set_timeout_action(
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
        // Default to 30 seconds if nothing is selected
        let sql = "SET statement_timeout = '30s'";
        run_metadata_for_editor(workspace, &editor, sql, set_timeout_action, window, cx);
        return;
    };
    let Some(timeout) = statement_timeout_value(selected.trim()) else {
        show_result_message(
            workspace,
            "Select a timeout such as 500, 30s, 5min or 1h",
            window,
            cx,
        );
        return;
    };

    let sql = format!("SET statement_timeout = '{timeout}'");
    run_metadata_for_editor(workspace, &editor, &sql, set_timeout_action, window, cx);
}

/// A plain number means seconds. Only digits and a PostgreSQL time unit are accepted, because
/// the value is placed into a SET statement.
pub(crate) fn statement_timeout_value(input: &str) -> Option<String> {
    let unit_start = input
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(input.len());
    let (digits, unit) = input.split_at(unit_start);
    if digits.is_empty() {
        return None;
    }
    match unit {
        "" => Some(format!("{digits}s")),
        "ms" | "s" | "min" | "h" | "d" => Some(format!("{digits}{unit}")),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Feature: SQL Linting (Common Anti-Pattern Detection)
// ---------------------------------------------------------------------------

/// Analyze the current SQL for common anti-patterns and display warnings.
/// This is a local analysis that does not require a database connection.
pub(crate) fn lint_sql_action(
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
    let Some(sql) = get_sql_from_editor(&editor, cx) else {
        return;
    };

    let mut warnings: Vec<(String, String, String)> = Vec::new();
    let upper = sql.to_uppercase();

    // SELECT *
    if upper.contains("SELECT *") && !upper.contains("COUNT(*)") && !upper.contains("EXISTS") {
        warnings.push((
            "SELECT *".to_string(),
            "Specify columns explicitly. SELECT * fetches unnecessary data and breaks if schema changes.".to_string(),
            "MEDIUM".to_string(),
        ));
    }

    // DELETE/UPDATE without WHERE
    if (upper.contains("DELETE FROM") || upper.starts_with("UPDATE")) && !upper.contains("WHERE") {
        warnings.push((
            "Missing WHERE clause".to_string(),
            "DELETE/UPDATE without WHERE affects ALL rows. This is usually a mistake.".to_string(),
            "CRITICAL".to_string(),
        ));
    }

    // LIKE with leading wildcard
    if upper.contains("LIKE '%") || upper.contains("ILIKE '%") {
        warnings.push((
            "Leading wildcard in LIKE".to_string(),
            "LIKE '%value' cannot use indexes. Consider full-text search (tsvector) or trigram indexes (pg_trgm).".to_string(),
            "HIGH".to_string(),
        ));
    }

    // Implicit type casting in WHERE
    if upper.contains("::TEXT") && upper.contains("WHERE") {
        warnings.push((
            "Type casting in WHERE".to_string(),
            "Casting columns in WHERE clauses prevents index usage. Cast the parameter instead."
                .to_string(),
            "MEDIUM".to_string(),
        ));
    }

    // NOT IN with subquery
    if upper.contains("NOT IN (SELECT") {
        warnings.push((
            "NOT IN with subquery".to_string(),
            "NOT IN returns no rows if any value is NULL. Use NOT EXISTS instead.".to_string(),
            "HIGH".to_string(),
        ));
    }

    // ORDER BY without LIMIT
    if upper.contains("ORDER BY") && !upper.contains("LIMIT") && !upper.contains("FETCH") {
        warnings.push((
            "ORDER BY without LIMIT".to_string(),
            "Sorting entire result set is expensive. Add LIMIT for pagination.".to_string(),
            "LOW".to_string(),
        ));
    }

    // Cartesian join (FROM a, b without WHERE)
    if upper.contains("FROM")
        && !upper.contains("JOIN")
        && !upper.contains("WHERE")
        && let Some(from_idx) = upper.find("FROM")
    {
        let after_from = &upper[from_idx..];
        if after_from.contains(',') {
            warnings.push((
                    "Possible Cartesian join".to_string(),
                    "Multiple tables in FROM without WHERE produces a cross product. Use explicit JOIN.".to_string(),
                    "HIGH".to_string(),
                ));
        }
    }

    // DISTINCT with JOIN
    if upper.contains("SELECT DISTINCT") && upper.contains("JOIN") {
        warnings.push((
            "DISTINCT with JOIN".to_string(),
            "DISTINCT after JOIN often indicates a join producing duplicates. Check join conditions.".to_string(),
            "MEDIUM".to_string(),
        ));
    }

    // Deep subquery nesting
    let subquery_count = upper.matches("(SELECT").count();
    if subquery_count > 2 {
        let subquery_msg = format!(
            "{subquery_count} nested subqueries detected. Consider using CTEs (WITH clause) for readability."
        );
        warnings.push((
            "Deep subquery nesting".to_string(),
            subquery_msg,
            "MEDIUM".to_string(),
        ));
    }

    // COUNT(*) without WHERE on entire table
    if upper.contains("COUNT(*)") && !upper.contains("WHERE") && !upper.contains("GROUP BY") {
        warnings.push((
            "Unfiltered COUNT(*)".to_string(),
            "COUNT(*) without WHERE scans the entire table. This is slow on large tables."
                .to_string(),
            "LOW".to_string(),
        ));
    }

    // Build output
    let mut output = format!(
        "=== SQL Lint Report ===\n{} issue(s) found\n\n",
        warnings.len()
    );

    if warnings.is_empty() {
        output.push_str("No issues detected. Query looks good!\n");
    } else {
        for (i, (title, desc, severity)) in warnings.iter().enumerate() {
            output.push_str(&format!(
                "{}. [{}] {}\n   {}\n\n",
                i + 1,
                severity,
                title,
                desc
            ));
        }

        output.push_str("---\nSeverity levels:\n");
        output.push_str("  CRITICAL: Will cause data loss or incorrect results\n");
        output.push_str("  HIGH: Performance or correctness issue\n");
        output.push_str("  MEDIUM: Could be improved\n");
        output.push_str("  LOW: Suggestion\n");
    }

    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        workspace.open_panel::<ResultPanel>(window, cx);
        result_panel.update(cx, |panel, cx| {
            panel.show_ddl(output, cx);
        });
    }
}

// ---------------------------------------------------------------------------
// Feature: Query Plan Comparison
// ---------------------------------------------------------------------------

#[cfg(test)]
mod env_scan_tests {
    use super::{MAX_ENV_FILE_BYTES, scan_env_database_urls};
    use std::fs;
    use std::path::PathBuf;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pgblade-env-{name}-{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("clear scratch dir");
        }
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn finds_postgres_urls_in_small_env_files() {
        let dir = scratch_dir("small");
        fs::write(
            dir.join(".env"),
            "# comment\nDATABASE_URL=\"postgres://u@h/db\"\n",
        )
        .expect("write");

        assert_eq!(
            scan_env_database_urls(&dir),
            vec![(
                ".env".to_string(),
                "DATABASE_URL".to_string(),
                "postgres://u@h/db".to_string()
            )]
        );
    }

    #[test]
    fn skips_env_files_over_the_size_cap() {
        let dir = scratch_dir("oversized");
        let padding = "X=1\n".repeat(MAX_ENV_FILE_BYTES as usize / 4 + 1);
        fs::write(
            dir.join(".env"),
            format!("DATABASE_URL=postgres://u@h/db\n{padding}"),
        )
        .expect("write");

        assert!(scan_env_database_urls(&dir).is_empty());
    }
}
