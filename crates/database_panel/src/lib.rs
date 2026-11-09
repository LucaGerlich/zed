mod action_registry;
mod admin_actions;
mod analysis_actions;
mod cell_viewer;
mod connection_form;
mod connection_panel;
mod connection_picker;
mod connection_registry;
mod copy_formats;
mod data_grid;
mod database_actions;
mod database_status;
mod derived_connection;
mod editor_binding;
mod editor_tools;
mod error_highlight;
mod explain_plan;
mod export;
mod generator_actions;
mod go_to_object;
mod import_export_actions;
mod navigator_key;
mod object_search;
mod quit_guard;
mod result_panel;
mod roles_actions;
mod security_actions;
mod server_actions;
mod sql_completion;
pub mod sql_completion_provider;
mod sql_error_position;
mod sql_format;
mod statement_run;
mod structure_view;
mod table_data_editor;
mod templates_actions;

pub use connection_panel::ConnectionPanel;
pub use database_status::DatabaseStatusItem;
use editor::Editor;
use gpui::{App, AppContext as _, Context, Window, actions};
pub use quit_guard::resolve_open_transactions_before_quit;
pub use result_panel::ResultPanel;
use result_panel::ResultPanelEvent;
pub use sql_completion_provider::{
    ConnectionPanelHandle, SqlCompletionProvider, wrap_completion_provider,
};
use std::rc::Rc;
use workspace::Workspace;

actions!(
    database_panel,
    [
        ExecuteQuery,
        ExecuteScript,
        CancelQuery,
        ViewSessions,
        ExplainAnalyze,
        Explain,
        FormatSql,
        ViewHistory,
        Disconnect,
        ToggleAutoCommit,
        CommitTransaction,
        RollbackTransaction,
        KillBackend,
        SearchObjects,
        SearchDatabaseObjects,
        GoToDatabaseObject,
        DatabaseInfo,
        TableSizes,
        SlowQueries,
        ViewLocks,
        IndexUsage,
        ERDiagram,
        ImportCsv,
        ImportCsvExecute,
        CompareSchemas,
        ViewExtensions,
        SqlComplete,
        ViewComments,
        DumpSchema,
        ViewPrivileges,
        ViewRoles,
        ViewTablespaces,
        ViewReplication,
        ViewDefinition,
        ColumnStats,
        VacuumProgress,
        CacheHitRatio,
        ViewSettings,
        SequenceValues,
        ViewDependencies,
        ConnectionStats,
        ViewCell,
        CopySelection,
        WalStatus,
        TableBloat,
        UnusedIndexes,
        MissingIndexes,
        ViewPartitions,
        AutovacuumStatus,
        ViewForeignTables,
        CreateFunction,
        CreateTrigger,
        ShowShortcuts,
        StatStatements,
        TableAccessStats,
        ActiveQueries,
        ConnectionLimits,
        MaintenanceRecommendations,
        DuplicateIndexes,
        SaveBookmark,
        ViewBookmarks,
        SnippetCte,
        SnippetWindowFunction,
        SnippetUpsert,
        SnippetPivot,
        SnippetRecursiveCte,
        SnippetJsonQuery,
        SnippetLateralJoin,
        SnippetSelectJoin,
        SnippetGroupSummary,
        TableStructure,
        GenerateAlterTable,
        HealthCheck,
        CopyQualifiedName,
        GenerateGrant,
        AdminCommands,
        DetectEnvDatabase,
        SetTimeout,
        RefreshSchema,
        LintSql,
        CompareExplain,
        ExplainQueryAI,
        DetectMigrations,
        GenerateMigration,
        AnalyzePerformance,
        GenerateDataProfile,
        CreateRole,
        AlterRole,
        RoleMemberships,
        RolePermissions,
        CreateDatabase,
        DatabaseActivity,
        CreateSchema,
        ObjectOwnership,
        TransferOwnership,
        RlsTemplate,
        ViewPolicies,
        SecurityAudit,
        GeneratePgDump,
        TableMaintenance,
        ConnectionAge,
        CheckpointStats,
        IoStats,
        ViewHbaRules,
        ConfigFiles,
        GenerateIndexPatterns,
        GenerateCrud,
        ViewEventTriggers,
        ViewPublications,
        ViewSubscriptions,
        GenerateConnectionStrings,
        PartitionTemplate
    ]
);

pub fn init(cx: &mut App) {
    let connection_panel_handle = ConnectionPanelHandle::default();

    // Each editor gets its own wrapper around the provider it already has (typically the
    // LSP-based Project provider); the wrappers share only the connection panel handle.
    let handle_for_editors = connection_panel_handle.clone();
    cx.observe_new(
        move |editor: &mut Editor, _window: Option<&mut Window>, _cx: &mut Context<Editor>| {
            let existing = editor.completion_provider();
            let wrapper = wrap_completion_provider(&handle_for_editors, existing);
            editor.set_completion_provider(Some(wrapper as Rc<dyn editor::CompletionProvider>));
        },
    )
    .detach();

    let handle_for_workspace = connection_panel_handle;
    cx.observe_new(
        move |workspace: &mut Workspace,
              window: Option<&mut Window>,
              cx: &mut Context<Workspace>| {
            connection_panel::register(workspace);
            result_panel::register(workspace);

            action_registry::register_actions(workspace);

            if let Some(window) = window {
                let workspace_weak = cx.weak_entity();
                let handle = handle_for_workspace.clone();
                let connection = match connection_panel::PanelServices::open() {
                    Ok(services) => {
                        let connection =
                            cx.new(|cx| ConnectionPanel::new(workspace_weak, services, window, cx));
                        handle.set(connection.downgrade());
                        workspace.add_panel(connection.clone(), window, cx);
                        Some(connection)
                    }
                    Err(error) => {
                        tracing::error!("connection panel unavailable: {error:#}");
                        let toast = workspace::Toast::new(
                            workspace::notifications::NotificationId::unique::<ConnectionPanel>(),
                            format!("Database panel unavailable: {error:#}"),
                        );
                        workspace.show_toast(toast, cx);
                        None
                    }
                };

                let export_directory = export::project_root_directory(workspace.project(), cx);
                let results = cx.new(ResultPanel::new);
                results.update(cx, |panel, _cx| {
                    panel.set_export_directory(export_directory)
                });

                // Subscribe to ResultPanel events for schema change detection (Feature 4)
                cx.subscribe_in(
                    &results,
                    window,
                    |workspace: &mut Workspace, _panel, event: &ResultPanelEvent, window, cx| {
                        match event {
                            ResultPanelEvent::SchemaChanged(session) => {
                                if let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) {
                                    conn_panel.update(cx, |panel, cx| {
                                        if let Some(connection_id) =
                                            panel.connection_for_session(session)
                                        {
                                            panel.fetch_schema(connection_id, cx);
                                        }
                                    });
                                }
                            }
                            ResultPanelEvent::OpenDataEditor {
                                session,
                                schema,
                                table,
                            } => {
                                let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx)
                                else {
                                    return;
                                };
                                let source = {
                                    let panel = conn_panel.read(cx);
                                    panel.connection_for_session(session).and_then(
                                        |connection_id| {
                                            panel.data_editor_source(connection_id, schema, table)
                                        },
                                    )
                                };
                                if let Some(source) = source {
                                    table_data_editor::open_table_data_editor(
                                        workspace,
                                        source,
                                        Some(conn_panel),
                                        window,
                                        cx,
                                    );
                                }
                            }
                        }
                    },
                )
                .detach();

                workspace.add_panel(results, window, cx);

                // Auto-open the connection panel if there are saved connections
                let has_saved = connection
                    .as_ref()
                    .is_some_and(|panel| panel.read(cx).has_saved_connections());
                if has_saved {
                    workspace.open_panel::<ConnectionPanel>(window, cx);
                }
            }
        },
    )
    .detach();
}

pub(crate) use admin_actions::{
    admin_commands_action, copy_qualified_name_action, detect_env_database_action,
    generate_grant_action, health_check_action, lint_sql_action, set_timeout_action,
    snippet_group_summary_action, snippet_select_join_action,
};
pub(crate) use analysis_actions::{
    MULTI_EXCERPT_RUN_MESSAGE, PERFORMANCE_ITERATIONS, PERFORMANCE_PAGE_SIZE, PerformanceSample,
    analyze_query_performance_action, compare_explain_action, detect_migrations_action,
    explain_query_ai_action, generate_data_profile_action, generate_migration_action,
    performance_report,
};
pub(crate) use database_actions::{
    cache_hit_ratio_action, column_stats_action, compare_schemas_action, database_info_action,
    dump_schema_action, er_diagram_action, import_csv_action, index_usage_action,
    kill_backend_action, sequence_values_action, slow_queries_action, sql_complete_action,
    table_sizes_action, vacuum_progress_action, view_comments_action, view_definition_action,
    view_extensions_action, view_locks_action, view_privileges_action, view_replication_action,
    view_roles_action, view_settings_action, view_tablespaces_action,
};
pub(crate) use editor_tools::{
    execute_system_query, explain_analyze_action, explain_estimate_action, focused_editor,
    format_sql_action, search_objects_action, view_history_action, view_sessions_action,
};
pub(crate) use generator_actions::{
    generate_connection_strings_action, generate_crud_action, generate_index_patterns_action,
    partition_template_action, view_event_triggers_action, view_publications_action,
    view_subscriptions_action,
};
pub(crate) use import_export_actions::{
    csv_delimiter, csv_insert_statement, import_csv_execute_action, parse_csv_records,
};
pub(crate) use roles_actions::{
    alter_role_action, create_database_action, create_role_action, create_schema_action,
    database_activity_action, object_ownership_action, role_memberships_action,
    role_permissions_action, transfer_ownership_action,
};
pub(crate) use security_actions::{
    checkpoint_stats_action, config_files_action, connection_age_action, generate_pgdump_action,
    io_stats_action, rls_template_action, security_audit_action, table_maintenance_action,
    view_hba_rules_action, view_policies_action,
};
pub(crate) use server_actions::{
    active_queries_action, autovacuum_status_action, connection_limits_action,
    connection_stats_action, create_function_action, create_trigger_action,
    duplicate_indexes_action, maintenance_recommendations_action, missing_indexes_action,
    show_shortcuts_action, stat_statements_action, table_access_stats_action, table_bloat_action,
    unused_indexes_action, view_dependencies_action, view_foreign_tables_action,
    view_partitions_action, wal_status_action,
};
pub(crate) use statement_run::{
    RunMode, StatementToRun, buffer_is_sql, confirm_request, confirmation_detail,
    editor_connection, editor_context_connection, execute_query_action, get_sql_from_editor,
    is_sql_editor, metadata_result_label, notify_no_connection, resolve_editor_target,
    resolve_run_statements, run_metadata_for_editor, run_metadata_on, run_with_confirmation,
    show_result_message, statement_source_from_editor, statement_texts,
};
pub(crate) use templates_actions::{
    generate_alter_table_action, insert_into_editor, save_bookmark_action, snippet_cte_action,
    snippet_json_query_action, snippet_lateral_join_action, snippet_pivot_action,
    snippet_recursive_cte_action, snippet_upsert_action, snippet_window_function_action,
    view_bookmarks_action,
};

#[cfg(test)]
pub(crate) use admin_actions::{grant_template, statement_timeout_value};
#[cfg(test)]
pub(crate) use analysis_actions::{
    PERFORMANCE_READ_ONLY_MESSAGE, PERFORMANCE_SINGLE_STATEMENT_MESSAGE,
    performance_confirmation_reason, performance_statement,
};
#[cfg(test)]
pub(crate) use editor_tools::format_target_range;
#[cfg(test)]
pub(crate) use generator_actions::{crud_templates, index_pattern_template, partition_object_sql};
#[cfg(test)]
pub(crate) use import_export_actions::{CsvCell, CsvError};
#[cfg(test)]
pub(crate) use statement_run::{
    empty_run_message, is_sql_buffer, sql_text_for_buffer, statements_to_run,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_target_prefers_selection_then_cursor_statement_then_single_buffer() {
        let text = "select 1; select 2";
        assert_eq!(format_target_range(text, Some(2..5), 0), Some(2..5));
        assert_eq!(format_target_range(text, None, 12), Some(10..18));
        assert_eq!(format_target_range("select 1", None, 99), Some(0..8));
        assert_eq!(format_target_range("select 1\n\n", None, 10), Some(0..10));
    }

    const THREE_STATEMENTS: &str = "SELECT 1;\nSELECT 2;\nSELECT 3;";

    fn texts(statements: &[StatementToRun]) -> Vec<String> {
        statements
            .iter()
            .map(|statement| statement.text.clone())
            .collect()
    }

    #[test]
    fn current_statement_reports_its_buffer_range() {
        let cursor = THREE_STATEMENTS.find("SELECT 2").unwrap() + 3;
        let statements = statements_to_run(THREE_STATEMENTS, None, cursor, RunMode::Current, true);
        let start = THREE_STATEMENTS.find("SELECT 2").unwrap();
        assert_eq!(
            statements[0].buffer_range,
            Some(start..start + "SELECT 2".len())
        );
    }

    #[test]
    fn script_statements_report_their_own_ranges() {
        let statements = statements_to_run(THREE_STATEMENTS, None, 0, RunMode::Script, true);
        for statement in &statements {
            let range = statement.buffer_range.clone().unwrap();
            assert_eq!(&THREE_STATEMENTS[range], statement.text);
        }
    }

    #[test]
    fn selection_ranges_are_offset_by_the_selection_start() {
        let start = THREE_STATEMENTS.find("SELECT 2").unwrap();
        let end = THREE_STATEMENTS.len();
        let statements = statements_to_run(
            THREE_STATEMENTS,
            Some(start..end),
            start,
            RunMode::Current,
            true,
        );
        let ranges: Vec<_> = statements
            .iter()
            .map(|statement| statement.buffer_range.clone())
            .collect();
        assert_eq!(
            ranges,
            vec![
                Some(start..start + "SELECT 2".len()),
                Some(end - "SELECT 3;".len()..end - 1),
            ]
        );
    }

    #[test]
    fn altered_non_sql_selection_has_no_buffer_range() {
        let source = "cur.execute(\"\"\"SELECT id FROM users;\"\"\")";
        let start = source.find("\"\"\"").unwrap();
        let end = source.rfind("\"\"\"").unwrap() + 3;
        let statements =
            statements_to_run(source, Some(start..end), start, RunMode::Current, false);
        assert_eq!(statements.len(), 1);
        assert_eq!(statements[0].buffer_range, None);
    }

    #[test]
    fn current_mode_picks_statement_under_cursor() {
        let cursor = THREE_STATEMENTS.find("SELECT 2").unwrap() + 3;
        let statements = statements_to_run(THREE_STATEMENTS, None, cursor, RunMode::Current, true);
        assert_eq!(texts(&statements), vec!["SELECT 2".to_string()]);
    }

    #[test]
    fn selection_spanning_two_statements_runs_both() {
        let start = THREE_STATEMENTS.find("SELECT 1").unwrap();
        let end = THREE_STATEMENTS.find("SELECT 2").unwrap() + "SELECT 2;".len();
        let statements = statements_to_run(
            THREE_STATEMENTS,
            Some(start..end),
            start,
            RunMode::Current,
            true,
        );
        assert_eq!(
            texts(&statements),
            vec!["SELECT 1".to_string(), "SELECT 2".to_string()]
        );
    }

    #[test]
    fn script_mode_without_selection_runs_whole_buffer() {
        let statements = statements_to_run(THREE_STATEMENTS, None, 0, RunMode::Script, true);
        assert_eq!(statements.len(), 3);
        assert_eq!(statements[2].text, "SELECT 3");
    }

    #[test]
    fn script_mode_prefers_selection() {
        let start = THREE_STATEMENTS.find("SELECT 3").unwrap();
        let statements = statements_to_run(
            THREE_STATEMENTS,
            Some(start..THREE_STATEMENTS.len()),
            0,
            RunMode::Script,
            true,
        );
        assert_eq!(texts(&statements), vec!["SELECT 3".to_string()]);
    }

    #[test]
    fn python_triple_quoted_sql_is_unwrapped_in_non_sql_buffer() {
        let source = "cur.execute(\"\"\"SELECT id FROM users;\"\"\")";
        let start = source.find("\"\"\"").unwrap();
        let end = source.rfind("\"\"\"").unwrap() + 3;
        let statements =
            statements_to_run(source, Some(start..end), start, RunMode::Current, false);
        assert_eq!(texts(&statements), vec!["SELECT id FROM users".to_string()]);
    }

    #[test]
    fn sql_buffer_with_escaped_newline_stays_byte_identical() {
        let source = "SELECT 'a\\nb';";
        let statements = statements_to_run(source, None, 0, RunMode::Script, true);
        assert_eq!(texts(&statements), vec!["SELECT 'a\\nb'".to_string()]);
    }

    #[test]
    fn empty_buffer_yields_no_statements() {
        assert!(statements_to_run("", None, 0, RunMode::Script, true).is_empty());
        assert!(statements_to_run("", None, 0, RunMode::Current, true).is_empty());
    }

    #[test]
    fn cursor_on_blank_line_between_statements_yields_nothing() {
        // Two blank lines form a gap; a single blank line attaches to a neighbouring statement.
        let source = "SELECT 1;\n\n\n\nSELECT 2;";
        let cursor = source.find("\n\n\n\n").unwrap() + 2;
        assert!(statements_to_run(source, None, cursor, RunMode::Current, true).is_empty());
    }

    #[test]
    fn empty_selection_falls_back_to_cursor() {
        let cursor = THREE_STATEMENTS.find("SELECT 3").unwrap();
        let statements = statements_to_run(
            THREE_STATEMENTS,
            Some(cursor..cursor),
            cursor,
            RunMode::Current,
            true,
        );
        assert_eq!(texts(&statements), vec!["SELECT 3".to_string()]);
    }

    #[test]
    fn sql_buffer_detection_by_language_extension_and_scratch() {
        assert!(is_sql_buffer(Some("SQL"), None, true));
        assert!(is_sql_buffer(Some("sql"), None, true));
        assert!(is_sql_buffer(None, Some("PSQL"), true));
        assert!(is_sql_buffer(None, Some("pgsql"), true));
        assert!(is_sql_buffer(None, None, false));
        assert!(!is_sql_buffer(Some("Python"), Some("py"), true));
        assert!(!is_sql_buffer(Some("Rust"), Some("rs"), true));
        assert!(!is_sql_buffer(None, None, true));
        assert!(!is_sql_buffer(Some("Python"), None, false));
    }

    #[test]
    fn sql_buffer_text_is_never_altered() {
        let source = "SELECT 'a\\nb' || \" +\" || 'c\\td';";
        assert_eq!(
            sql_text_for_buffer(source.to_string(), true),
            Some(source.to_string())
        );
    }

    #[test]
    fn non_sql_selection_is_unwrapped_for_get_sql() {
        assert_eq!(
            sql_text_for_buffer("\"\"\"SELECT 1;\"\"\"".to_string(), false),
            Some("SELECT 1;".to_string())
        );
    }

    #[test]
    fn whitespace_only_text_yields_no_sql() {
        assert_eq!(sql_text_for_buffer("  \n ".to_string(), true), None);
        assert_eq!(sql_text_for_buffer("  \n ".to_string(), false), None);
    }

    #[test]
    fn non_sql_buffer_without_selection_yields_nothing() {
        let source = "cur.execute(\"\"\"SELECT id FROM users;\"\"\")";
        let cursor = source.find("SELECT").unwrap() + 2;
        assert!(statements_to_run(source, None, cursor, RunMode::Current, false).is_empty());
        assert!(statements_to_run(source, None, cursor, RunMode::Script, false).is_empty());
    }

    #[test]
    fn empty_run_message_asks_for_selection_in_non_sql_files() {
        assert_eq!(
            empty_run_message(false, false),
            "Select the SQL to run (non-SQL file)"
        );
        assert_eq!(empty_run_message(false, true), "No SQL statement at cursor");
        assert_eq!(empty_run_message(true, false), "No SQL statement at cursor");
    }

    #[test]
    fn index_patterns_use_quoted_names_and_a_sanitized_index_stem() {
        let table_sql = connection_panel::qualified_table_name("pub\"lic", "we\"ird");
        let sql = index_pattern_template(&table_sql, "we_ird");
        assert!(
            sql.contains(
                "CREATE INDEX idx_we_ird_column ON \"pub\"\"lic\".\"we\"\"ird\" (column_name);"
            ),
            "sql was: {sql}"
        );
        assert!(!sql.contains("\"pub\"lic\""), "sql was: {sql}");
    }

    #[test]
    fn partition_names_keep_the_schema_and_suffix_the_table() {
        let qualified = vec!["public".to_string(), "users".to_string()];
        assert_eq!(
            partition_object_sql(&qualified, "_partitioned"),
            "\"public\".\"users_partitioned\""
        );
        let bare = vec!["we\"ird".to_string()];
        assert_eq!(
            partition_object_sql(&bare, "_2026_q1"),
            "\"we\"\"ird_2026_q1\""
        );
    }

    #[test]
    fn grant_template_uses_the_quoted_table_reference() {
        let table_sql = connection_panel::qualified_table_name("pub\"lic", "we\"ird");
        let sql = grant_template(&table_sql);
        assert!(sql.contains("GRANT SELECT ON \"pub\"\"lic\".\"we\"\"ird\" TO role_name;"));
        assert!(!sql.contains("ON \"pub\"lic\""), "sql was: {sql}");
    }

    #[test]
    fn crud_templates_quote_table_and_column_names_with_quotes() {
        let columns = vec![pgblade_core::schema::ColumnInfo {
            name: "co\"l".to_string(),
            data_type: "int4".to_string(),
            nullable: false,
            is_primary_key: true,
            default_value: None,
            ordinal_position: 1,
            identity: false,
            identity_always: false,
            generated: false,
        }];
        let table_sql = connection_panel::qualified_table_name("pub\"lic", "we\"ird");
        let sql = crud_templates("we\"ird", &table_sql, Some(&columns));
        assert!(
            sql.contains("FROM \"pub\"\"lic\".\"we\"\"ird\""),
            "sql was: {sql}"
        );
        assert!(sql.contains("WHERE \"co\"\"l\" = $1"), "sql was: {sql}");
        assert!(sql.contains("ON CONFLICT (\"co\"\"l\")"), "sql was: {sql}");
        assert!(!sql.contains("\"co\"l\""), "sql was: {sql}");
    }

    #[test]
    fn performance_prompt_states_how_often_the_query_runs() {
        assert_eq!(
            performance_confirmation_reason(3),
            "Performance analysis runs this query 3 times. Functions with side effects will run each time."
        );
    }

    fn csv_text(value: &str) -> CsvCell {
        Some(value.to_string())
    }

    #[test]
    fn csv_parser_keeps_quotes_delimiters_and_line_breaks_inside_fields() {
        let records = parse_csv_records("a,b\n\"x,1\",\"line\nbreak\"\"q\"\n", ',').expect("parse");
        assert_eq!(
            records,
            vec![
                vec![csv_text("a"), csv_text("b")],
                vec![csv_text("x,1"), csv_text("line\nbreak\"q")],
            ]
        );
    }

    #[test]
    fn csv_parser_drops_a_leading_byte_order_mark() {
        let records = parse_csv_records("\u{feff}id,name\n1,x\n", ',').expect("parse");
        assert_eq!(records[0], vec![csv_text("id"), csv_text("name")]);
    }

    #[test]
    fn csv_parser_accepts_crlf_and_skips_blank_lines() {
        let records = parse_csv_records("a,b\r\n1,2\r\n\r\n3,4", ',').expect("parse");
        assert_eq!(
            records,
            vec![
                vec![csv_text("a"), csv_text("b")],
                vec![csv_text("1"), csv_text("2")],
                vec![csv_text("3"), csv_text("4")],
            ]
        );
    }

    #[test]
    fn csv_parser_maps_only_an_unquoted_backslash_n_to_null() {
        let records = parse_csv_records("a,b\n\\N,\"\\N\"\n", ',').expect("parse");
        assert_eq!(records[1], vec![None, csv_text("\\N")]);
    }

    #[test]
    fn csv_parser_keeps_empty_unquoted_fields_as_empty_text() {
        let records = parse_csv_records("a,b\n,x\n", ',').expect("parse");
        assert_eq!(records[1], vec![csv_text(""), csv_text("x")]);
    }

    #[test]
    fn csv_parser_reports_unclosed_quotes_and_text_after_a_quote() {
        assert_eq!(
            parse_csv_records("a\n\"open", ',').err(),
            Some(CsvError::UnterminatedQuote)
        );
        assert_eq!(
            parse_csv_records("a\n\"x\"y", ',').err(),
            Some(CsvError::TextAfterClosingQuote { record: 2 })
        );
    }

    #[test]
    fn csv_insert_is_one_multi_row_statement_with_quoted_names() {
        let records = parse_csv_records("id,na me\n1,\"o'brien\"\n2,\\N\n", ',').expect("parse");
        let table = connection_panel::qualified_table_name("pub", "we\"ird");
        let statement = csv_insert_statement(&table, &records)
            .expect("statement")
            .expect("data rows");
        assert_eq!(
            statement,
            "INSERT INTO \"pub\".\"we\"\"ird\" (\"id\", \"na me\") VALUES\n    \
             ('1', 'o''brien'),\n    ('2', NULL);"
        );
        let spans = pgblade_core::sql_split::split_statements(&statement);
        assert_eq!(spans.len(), 1, "statement was: {statement}");
    }

    #[test]
    fn csv_header_line_break_stays_inside_the_quoted_identifier() {
        let records = parse_csv_records("\"a\nDROP TABLE x; --\",b\n1,2\n", ',').expect("parse");
        let statement = csv_insert_statement("t", &records)
            .expect("statement")
            .expect("data rows");
        assert_eq!(
            statement,
            "INSERT INTO t (\"a\nDROP TABLE x; --\", \"b\") VALUES\n    ('1', '2');"
        );
        let spans = pgblade_core::sql_split::split_statements(&statement);
        assert_eq!(spans.len(), 1, "statement was: {statement}");
    }

    #[test]
    fn csv_insert_refuses_ragged_rows_and_skips_header_only_input() {
        let ragged = parse_csv_records("a,b\n1,2\n3\n", ',').expect("parse");
        assert_eq!(
            csv_insert_statement("t", &ragged),
            Err(CsvError::RaggedRow {
                record: 3,
                found: 1,
                expected: 2,
            })
        );
        let header_only = parse_csv_records("a,b\n", ',').expect("parse");
        assert_eq!(csv_insert_statement("t", &header_only), Ok(None));
    }

    #[test]
    fn statement_timeout_accepts_numbers_and_postgres_units_only() {
        assert_eq!(statement_timeout_value("30").as_deref(), Some("30s"));
        assert_eq!(statement_timeout_value("500ms").as_deref(), Some("500ms"));
        assert_eq!(statement_timeout_value("5min").as_deref(), Some("5min"));
        assert_eq!(statement_timeout_value("1h").as_deref(), Some("1h"));
        assert_eq!(statement_timeout_value("'; DROP TABLE t; --"), None);
        assert_eq!(statement_timeout_value("30s; SELECT 1"), None);
        assert_eq!(statement_timeout_value("min"), None);
        assert_eq!(statement_timeout_value(""), None);
    }

    #[test]
    fn performance_statement_accepts_a_single_read_query() {
        let statements = vec!["SELECT 1".to_string()];
        assert_eq!(performance_statement(&statements), Ok("SELECT 1"));
    }

    #[test]
    fn performance_statement_refuses_writes() {
        let statements = vec!["DELETE FROM users".to_string()];
        assert_eq!(
            performance_statement(&statements),
            Err(PERFORMANCE_READ_ONLY_MESSAGE)
        );
    }

    #[test]
    fn performance_statement_refuses_explain_analyze_of_a_write() {
        let statements = vec!["EXPLAIN ANALYZE DELETE FROM users".to_string()];
        assert_eq!(
            performance_statement(&statements),
            Err(PERFORMANCE_READ_ONLY_MESSAGE)
        );
    }

    #[test]
    fn performance_statement_requires_exactly_one_statement() {
        let none: Vec<String> = Vec::new();
        assert_eq!(
            performance_statement(&none),
            Err(PERFORMANCE_SINGLE_STATEMENT_MESSAGE)
        );
        let two = vec!["SELECT 1".to_string(), "SELECT 2".to_string()];
        assert_eq!(
            performance_statement(&two),
            Err(PERFORMANCE_SINGLE_STATEMENT_MESSAGE)
        );
    }

    #[test]
    fn performance_report_summarizes_samples() {
        let samples = [30_u128, 10, 20].map(|elapsed_micros| PerformanceSample {
            elapsed_micros,
            rows_returned: 5,
            has_more: false,
        });
        let report = performance_report("SELECT 1", &samples);
        assert!(report.contains("- Min:    10 us"));
        assert!(report.contains("- Max:    30 us"));
        assert!(report.contains("- Avg:    20 us"));
        assert!(report.contains("- Median: 20 us"));
        assert!(report.contains("Rows returned: 5\n"));
    }

    #[test]
    fn performance_report_notes_partial_first_page() {
        let samples = [PerformanceSample {
            elapsed_micros: 5,
            rows_returned: PERFORMANCE_PAGE_SIZE,
            has_more: true,
        }];
        let report = performance_report("SELECT 1", &samples);
        assert!(report.contains("more rows available"));
    }

    #[test]
    fn performance_report_handles_no_samples() {
        assert_eq!(
            performance_report("SELECT 1", &[]),
            "No timing samples were collected."
        );
    }
}
