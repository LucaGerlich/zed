use crate::sql_error_position::{explain_analyze_sql, explain_error_in_user_text};
use crate::{
    ResultPanel, RunMode, confirmation_detail, connection_panel, editor_context_connection,
    get_sql_from_editor, insert_into_editor, is_sql_editor, resolve_editor_target,
    resolve_run_statements, result_panel, run_with_confirmation, show_result_message,
    statement_texts,
};
use editor::Editor;
use gpui::{ClipboardItem, Context, PromptLevel, TaskExt, Window};
use pgblade_core::classifier::classify_sql;
use pgblade_core::driver::DatabaseSession;
use pgblade_core::query::QueryClassification;
use pgblade_core::result::ExecutionOutcome;
use std::path::Path;
use std::sync::Arc;
use tokio::runtime::Runtime;
use workspace::Workspace;

/// Run EXPLAIN ANALYZE on two queries separated by `---` and show both plans
/// side by side for comparison.
pub(crate) fn compare_explain_action(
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
    if editor.read(cx).buffer().read(cx).as_singleton().is_none() {
        show_result_message(workspace, MULTI_EXCERPT_RUN_MESSAGE, window, cx);
        return;
    }
    let sql = editor.read(cx).text(cx);

    // Split by "---" separator
    let parts: Vec<&str> = sql.split("---").collect();
    if parts.len() < 2 {
        if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
            workspace.open_panel::<ResultPanel>(window, cx);
            result_panel.update(cx, |panel, cx| {
                panel.show_ddl(
                    "To compare query plans, write two queries separated by ---\n\n\
                     Example:\n\
                     SELECT * FROM users WHERE email = 'test@test.com'\n\
                     ---\n\
                     SELECT * FROM users WHERE id = 1"
                        .to_string(),
                    cx,
                );
            });
        }
        return;
    }

    let query1 = parts[0].trim().to_string();
    let query2 = parts[1].trim().to_string();

    if query1.is_empty() || query2.is_empty() {
        return;
    }

    let target =
        match resolve_editor_target(workspace, Some(&editor), compare_explain_action, window, cx) {
            Ok(target) => target,
            Err(message) => {
                show_result_message(workspace, &message, window, cx);
                return;
            }
        };
    let session = target.session;
    let runtime = target.runtime;
    let environment = target.environment;
    let from_non_sql_buffer = !is_sql_editor(editor.read(cx), cx);

    let explain1 = explain_analyze_sql(query1.trim_end_matches(';'));
    let explain2 = explain_analyze_sql(query2.trim_end_matches(';'));

    workspace.open_panel::<ResultPanel>(window, cx);
    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };
    // Both plans run on the user connection, so they wait for an idle result panel.
    if result_panel.read(cx).is_busy_or_owns_cursor() {
        show_result_message(workspace, COMPARE_BUSY_MESSAGE, window, cx);
        return;
    }

    run_with_confirmation(
        &[query1.clone(), query2.clone()],
        environment,
        from_non_sql_buffer,
        window,
        cx,
        move |app| {
            result_panel.update(app, |panel, cx| {
                panel.show_ddl("Comparing query plans...".to_string(), cx);

                let tab_idx = panel.tabs.len() - 1;
                let q1 = query1.clone();
                let q2 = query2.clone();

                cx.spawn(async move |this, cx| {
                    let plan1 = explain_plan_text(session.clone(), runtime.clone(), explain1).await;
                    let plan2 = explain_plan_text(session, runtime, explain2).await;

                    let formatted1 = result_panel::format_explain_plan(&plan1);
                    let formatted2 = result_panel::format_explain_plan(&plan2);

                    let comparison = format!(
                        "=== Query Plan Comparison ===\n\n\
                 --- Query 1 ---\n{}\n\n\
                 --- Plan 1 ---\n{}\n\n\
                 ===============\n\n\
                 --- Query 2 ---\n{}\n\n\
                 --- Plan 2 ---\n{}\n",
                        q1, formatted1, q2, formatted2
                    );

                    this.update(cx, |panel, cx| {
                        if let Some(tab) = panel.tabs.get_mut(tab_idx) {
                            tab.state = result_panel::ResultState::Ddl(comparison);
                            tab.label = "Plan Compare".to_string();
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            });
        },
    );
}

pub(crate) const MULTI_EXCERPT_RUN_MESSAGE: &str = "Open the SQL file in a single editor to run it";
const COMPARE_BUSY_MESSAGE: &str = "Finish or close the current result before comparing plans";

/// Runs one EXPLAIN ANALYZE on the user connection and returns the plan text. Errors are
/// rendered into the text so a failed plan is shown next to the other one.
async fn explain_plan_text(
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    sql: String,
) -> String {
    let outcome = runtime
        .spawn(async move { session.execute_user(&sql, PERFORMANCE_PAGE_SIZE).await })
        .await;
    match outcome {
        Ok(Ok(ExecutionOutcome::Rows { rows, .. })) => rows
            .first()
            .and_then(|row| row.first())
            .map(|cell| cell.display())
            .unwrap_or_else(|| "No plan returned".to_string()),
        Ok(Ok(ExecutionOutcome::Command { .. })) => "No plan returned".to_string(),
        Ok(Err(error)) => {
            let rebased = explain_error_in_user_text(error);
            format!("Plan error: {}", result_panel::format_query_error(&rebased))
        }
        Err(error) => format!("Plan execution failed: {error}"),
    }
}

// ---------------------------------------------------------------------------
// Feature: Explain This Query (AI Context Preparation)
// ---------------------------------------------------------------------------

/// Prepare AI context for query analysis and copy to clipboard.
/// Includes the SQL query and available schema information so the user
/// can paste it into Zed's AI assistant for analysis.
pub(crate) fn explain_query_ai_action(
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

    // Build context with schema information
    let mut context =
        format!("Please explain and optimize this PostgreSQL query:\n\n```sql\n{sql}\n```\n\n");

    // Add schema context if available
    let schema_connection = editor_context_connection(workspace, Some(&editor), cx);
    if let Some((conn_panel, connection_id)) = schema_connection
        && let Some(schema_tree) = conn_panel.read(cx).schema_tree(connection_id)
    {
        context.push_str("## Available Schema:\n\n");
        for schema in &schema_tree.schemas {
            for table in &schema.tables {
                context.push_str(&format!("### {}.{}\n", schema.info.name, table.info.name));
                for col in &table.columns {
                    let pk = if col.is_primary_key { " (PK)" } else { "" };
                    context.push_str(&format!("- {} {}{}\n", col.name, col.data_type, pk));
                }
                if !table.indexes.is_empty() {
                    context.push_str("Indexes:\n");
                    for idx in &table.indexes {
                        let unique = if idx.is_unique { "UNIQUE " } else { "" };
                        context.push_str(&format!(
                            "- {}{} on ({})\n",
                            unique,
                            idx.name,
                            idx.columns.join(", ")
                        ));
                    }
                }
                context.push('\n');
            }
        }
    }

    context.push_str(
        "\nPlease:\n\
         1. Explain what this query does\n\
         2. Identify any performance issues\n\
         3. Suggest optimizations\n\
         4. Recommend missing indexes if applicable\n",
    );

    // Copy to clipboard so user can paste into Zed's AI assistant
    cx.write_to_clipboard(ClipboardItem::new_string(context.clone()));

    // Show in result panel
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        workspace.open_panel::<ResultPanel>(window, cx);
        result_panel.update(cx, |panel, cx| {
            panel.show_ddl(
                format!(
                    "AI context copied to clipboard!\n\n\
                     Open Zed's AI assistant (Cmd+;) and paste to get an analysis.\n\n\
                     ---\n\n{context}"
                ),
                cx,
            );
        });
    }
}

const MIGRATION_DIRECTORIES: [&str; 8] = [
    "migrations",
    "db/migrations",
    "db/migrate",
    "prisma/migrations",
    "alembic/versions",
    "flyway/sql",
    "src/migrations",
    "database/migrations",
];

/// Migration source files under `cwd`, as `dir/file` paths in directory order. Runs on the
/// background executor, so the directory walk never blocks the UI thread.
pub(crate) fn scan_migration_files(cwd: &Path) -> Vec<String> {
    let mut found_migrations = Vec::new();
    for dir in MIGRATION_DIRECTORIES {
        let path = cwd.join(dir);
        if !path.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        let mut files: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| {
                name.ends_with(".sql")
                    || name.ends_with(".py")
                    || name.ends_with(".rb")
                    || name.ends_with(".ts")
                    || name.ends_with(".js")
            })
            .collect();
        files.sort();
        found_migrations.extend(files.into_iter().map(|file| format!("{dir}/{file}")));
    }
    found_migrations
}

/// Detect migration files in the project and display them in the result panel.
pub(crate) fn detect_migrations_action(
    _workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let cwd = std::env::current_dir().unwrap_or_default();
    cx.spawn_in(window, async move |workspace, cx| {
        let (cwd, found_migrations) = cx
            .background_executor()
            .spawn(async move {
                let found = scan_migration_files(&cwd);
                (cwd, found)
            })
            .await;
        workspace.update_in(cx, |workspace, window, cx| {
            show_migration_files(workspace, &cwd, found_migrations, window, cx);
        })
    })
    .detach_and_log_err(cx);
}

fn show_migration_files(
    workspace: &mut Workspace,
    cwd: &Path,
    found_migrations: Vec<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if found_migrations.is_empty() {
        if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
            workspace.open_panel::<ResultPanel>(window, cx);
            result_panel.update(cx, |panel, cx| {
                panel.show_ddl(
                    format!(
                        "No migration files found.\n\n\
                         Searched directories:\n{}\n\n\
                         Project root: {}",
                        MIGRATION_DIRECTORIES
                            .iter()
                            .map(|d| format!("  - {d}"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        cwd.display()
                    ),
                    cx,
                );
            });
        }
        return;
    }

    let columns = vec![pgblade_core::result::ColumnMeta {
        name: "File".into(),
        type_name: "text".into(),
        nullable: false,
    }];
    let rows: Vec<Vec<pgblade_core::result::CellValue>> = found_migrations
        .into_iter()
        .map(|f| vec![pgblade_core::result::CellValue::Text(f)])
        .collect();

    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| panel.show_results(columns, rows, cx));
    }
}

/// Generate a timestamped migration SQL template and insert it into the active editor.
pub(crate) fn generate_migration_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let timestamp = chrono::Utc::now().format("%Y%m%d%H%M%S");

    let sql = format!(
        "-- Migration: {timestamp}_description\n\
         -- Created: {}\n\n\
         -- UP\n\
         BEGIN;\n\n\
         -- Add your migration here\n\
         -- CREATE TABLE ...\n\
         -- ALTER TABLE ...\n\
         -- CREATE INDEX ...\n\n\
         COMMIT;\n\n\
         -- DOWN (rollback)\n\
         -- BEGIN;\n\
         -- DROP TABLE ...\n\
         -- ALTER TABLE ...\n\
         -- DROP INDEX ...\n\
         -- COMMIT;\n",
        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC")
    );

    insert_into_editor(workspace, &sql, window, cx);
}

pub(crate) const PERFORMANCE_ITERATIONS: usize = 3;
pub(crate) const PERFORMANCE_PAGE_SIZE: usize = 500;
pub(crate) const PERFORMANCE_SINGLE_STATEMENT_MESSAGE: &str =
    "Performance analysis needs exactly one statement. Place the cursor on it or select it.";
pub(crate) const PERFORMANCE_READ_ONLY_MESSAGE: &str =
    "Performance analysis only runs read-only queries";
const PERFORMANCE_BUSY_MESSAGE: &str =
    "Finish or close the current result before analyzing performance";

/// One timed execution of the analyzed query on the user connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PerformanceSample {
    pub(crate) elapsed_micros: u128,
    pub(crate) rows_returned: usize,
    pub(crate) has_more: bool,
}

/// The single statement to analyze. The analysis executes it several times, so anything
/// that is not a read-only query is refused.
pub(crate) fn performance_statement(statements: &[String]) -> Result<&str, &'static str> {
    let [statement] = statements else {
        return Err(PERFORMANCE_SINGLE_STATEMENT_MESSAGE);
    };
    if classify_sql(statement) != QueryClassification::Read {
        return Err(PERFORMANCE_READ_ONLY_MESSAGE);
    }
    Ok(statement.as_str())
}

/// Run the current query multiple times and present a performance analysis report.
pub(crate) fn analyze_query_performance_action(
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
    let statements = match resolve_run_statements(&editor, RunMode::Current, cx) {
        Ok(statements) => statement_texts(statements),
        Err(message) => {
            show_result_message(workspace, message, window, cx);
            return;
        }
    };
    let sql = match performance_statement(&statements) {
        Ok(sql) => sql.to_string(),
        Err(message) => {
            show_result_message(workspace, message, window, cx);
            return;
        }
    };

    let target = match resolve_editor_target(
        workspace,
        Some(&editor),
        analyze_query_performance_action,
        window,
        cx,
    ) {
        Ok(target) => target,
        Err(message) => {
            show_result_message(workspace, &message, window, cx);
            return;
        }
    };
    let session = target.session;
    let runtime = target.runtime;

    workspace.open_panel::<ResultPanel>(window, cx);
    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };
    // The analysis would replace the user connection's open cursor and collide with a running
    // statement, so it only starts when the result panel is idle.
    if result_panel.read(cx).is_busy_or_owns_cursor() {
        show_result_message(workspace, PERFORMANCE_BUSY_MESSAGE, window, cx);
        return;
    }

    // Always asks first, since every sample re-runs the query. The statement is read-only
    // (checked above), so the write-confirmation rules never apply to it.
    let detail = confirmation_detail(std::slice::from_ref(&sql));
    let answer = window.prompt(
        PromptLevel::Warning,
        &performance_confirmation_reason(PERFORMANCE_ITERATIONS),
        Some(&detail),
        &["Execute", "Cancel"],
        cx,
    );
    cx.spawn(async move |_, cx| {
        if matches!(answer.await, Ok(0)) {
            cx.update(|app| {
                result_panel.update(app, |panel, cx| {
                    panel.start_performance_analysis(sql, session, runtime, cx);
                });
            });
        }
    })
    .detach();
}

pub(crate) fn performance_confirmation_reason(iterations: usize) -> String {
    format!(
        "Performance analysis runs this query {iterations} times. Functions with side effects will run each time."
    )
}

pub(crate) fn performance_report(sql: &str, samples: &[PerformanceSample]) -> String {
    let mut timings: Vec<u128> = samples.iter().map(|sample| sample.elapsed_micros).collect();
    timings.sort_unstable();
    let (Some(&min), Some(&max)) = (timings.first(), timings.last()) else {
        return "No timing samples were collected.".to_string();
    };
    let avg = timings.iter().sum::<u128>() / timings.len() as u128;
    let median = timings.get(timings.len() / 2).copied().unwrap_or(min);
    let row_count = samples.last().map_or(0, |sample| sample.rows_returned);
    let more_rows_note = if samples.iter().any(|sample| sample.has_more) {
        format!(" (first page of {PERFORMANCE_PAGE_SIZE}, more rows available)")
    } else {
        String::new()
    };

    let mut report = format!(
        "=== Query Performance Report ===\n\n\
         Query: {}\n\n\
         Iterations: {}\n\
         Rows returned: {}{}\n\n\
         Timing (microseconds):\n\
         - Min:    {} us ({:.2} ms)\n\
         - Max:    {} us ({:.2} ms)\n\
         - Avg:    {} us ({:.2} ms)\n\
         - Median: {} us ({:.2} ms)\n\n",
        sql.chars().take(200).collect::<String>(),
        samples.len(),
        row_count,
        more_rows_note,
        min,
        min as f64 / 1000.0,
        max,
        max as f64 / 1000.0,
        avg,
        avg as f64 / 1000.0,
        median,
        median as f64 / 1000.0,
    );

    report.push_str("Recommendations:\n");
    if avg > 1_000_000 {
        report.push_str("- SLOW: Query takes >1s. Consider adding indexes or rewriting.\n");
    } else if avg > 100_000 {
        report.push_str("- MODERATE: Query takes >100ms. May benefit from index optimization.\n");
    } else if avg > 10_000 {
        report.push_str("- ACCEPTABLE: Query takes >10ms. Good for most use cases.\n");
    } else {
        report.push_str("- FAST: Query takes <10ms. Excellent performance.\n");
    }

    if max > avg * 3 {
        report.push_str(
            "- HIGH VARIANCE: Max is 3x+ the average. \
             May indicate lock contention or cache misses.\n",
        );
    }

    if row_count > 1000 {
        report.push_str(&format!(
            "- LARGE RESULT SET: {} rows. Consider adding LIMIT or pagination.\n",
            row_count
        ));
    }

    report
}

/// Generate data profiling SQL for the selected table name and insert into the editor.
pub(crate) fn generate_data_profile_action(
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
    let Some(table_sql) = connection_panel::qualified_name_sql(&table) else {
        show_result_message(
            workspace,
            "Select a table name on one line to generate SQL",
            window,
            cx,
        );
        return;
    };

    // Try to get columns from schema
    let columns =
        editor_context_connection(workspace, Some(&editor), cx).and_then(|(cp, connection_id)| {
            let panel = cp.read(cx);
            let tree = panel.schema_tree(connection_id)?;
            for schema in &tree.schemas {
                for t in schema.tables.iter().chain(schema.views.iter()) {
                    if t.info.name == table || t.info.qualified_name() == table {
                        return Some(t.columns.clone());
                    }
                }
            }
            None
        });

    let mut sql = format!("-- Data Profile for {table_sql}\n\n");
    sql.push_str(&format!(
        "-- 1. Row count\nSELECT COUNT(*) AS total_rows FROM {table_sql};\n\n"
    ));

    if let Some(cols) = &columns {
        // Null percentage per column
        sql.push_str("-- 2. Null percentages\nSELECT\n");
        let null_exprs: Vec<String> = cols
            .iter()
            .map(|c| {
                let column = connection_panel::quoted_identifier(&c.name);
                let alias = connection_panel::quoted_identifier(&format!("{}_null_pct", c.name));
                format!(
                    "    ROUND(100.0 * COUNT(*) FILTER (WHERE {column} IS NULL) \
                     / NULLIF(COUNT(*), 0), 1) AS {alias}"
                )
            })
            .collect();
        sql.push_str(&null_exprs.join(",\n"));
        sql.push_str(&format!("\nFROM {table_sql};\n\n"));

        // Distinct counts
        sql.push_str("-- 3. Distinct value counts\nSELECT\n");
        let distinct_exprs: Vec<String> = cols
            .iter()
            .map(|c| {
                let column = connection_panel::quoted_identifier(&c.name);
                let alias = connection_panel::quoted_identifier(&format!("{}_distinct", c.name));
                format!("    COUNT(DISTINCT {column}) AS {alias}")
            })
            .collect();
        sql.push_str(&distinct_exprs.join(",\n"));
        sql.push_str(&format!("\nFROM {table_sql};\n\n"));
    } else {
        sql.push_str(
            "-- 2. Null percentages (replace with actual column names)\n\
             -- SELECT\n\
             --     ROUND(100.0 * COUNT(*) FILTER (WHERE col IS NULL) \
             / NULLIF(COUNT(*), 0), 1) AS col_null_pct\n\
             -- FROM table_name;\n\n",
        );
    }

    sql.push_str(&format!(
        "-- 4. Sample data\nSELECT * FROM {table_sql} ORDER BY RANDOM() LIMIT 10;\n"
    ));

    insert_into_editor(workspace, &sql, window, cx);
}

#[cfg(test)]
mod migration_scan_tests {
    use super::scan_migration_files;
    use std::fs;
    use std::path::PathBuf;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pgblade-migrations-{name}-{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("clear scratch dir");
        }
        fs::create_dir_all(dir.join("migrations")).expect("create scratch dir");
        dir
    }

    #[test]
    fn lists_migration_sources_sorted_by_directory_and_name() {
        let dir = scratch_dir("sorted");
        fs::write(dir.join("migrations/b.sql"), "").expect("write");
        fs::write(dir.join("migrations/a.sql"), "").expect("write");
        fs::write(dir.join("migrations/notes.txt"), "").expect("write");

        assert_eq!(
            scan_migration_files(&dir),
            vec![
                "migrations/a.sql".to_string(),
                "migrations/b.sql".to_string()
            ]
        );
    }
}
