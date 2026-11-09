mod cell_viewer;
mod connection_form;
mod connection_panel;
mod connection_picker;
mod connection_registry;
mod copy_formats;
mod data_grid;
mod database_status;
mod derived_connection;
mod editor_binding;
mod error_highlight;
mod explain_plan;
mod export;
mod go_to_object;
mod navigator_key;
mod object_search;
mod result_panel;
mod sql_completion;
pub mod sql_completion_provider;
mod sql_error_position;
mod sql_format;
mod table_data_editor;

use std::rc::Rc;
use std::sync::Arc;

use editor::{Editor, MultiBufferOffset};
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, Focusable as _, PromptLevel, Window,
    actions,
};
use picker::Picker;
use tokio::runtime::Runtime;
use workspace::Workspace;

use crate::connection_form::{env_load_note, form_prefill_from_url, parse_connection_url};
use crate::editor_binding::editor_key;
use crate::error_highlight::EditorRun;
use crate::sql_error_position::{ExplainMode, explain_analyze_sql, explain_error_in_user_text};
use pgblade_core::classifier::classify_sql;
use pgblade_core::connection::{ConnectionId, Environment};
use pgblade_core::driver::DatabaseSession;
use pgblade_core::query::QueryClassification;
use pgblade_core::result::ExecutionOutcome;
use pgblade_core::safety::{ConfirmationRequest, run_confirmation};
use result_panel::ResultPanelEvent;

pub use connection_panel::ConnectionPanel;
pub use database_status::DatabaseStatusItem;
pub use result_panel::ResultPanel;
pub use sql_completion_provider::SqlCompletionProvider;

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
    let provider = Rc::new(SqlCompletionProvider::new());

    // Observe new editors and install the SQL completion provider as a wrapper
    // around any existing provider (typically the LSP-based Project provider).
    let provider_for_editors = provider.clone();
    cx.observe_new(
        move |editor: &mut Editor, _window: Option<&mut Window>, _cx: &mut Context<Editor>| {
            let existing = editor.completion_provider();
            let wrapper = provider_for_editors.clone();
            wrapper.set_inner(existing);
            editor.set_completion_provider(Some(wrapper as Rc<dyn editor::CompletionProvider>));
        },
    )
    .detach();

    let provider_for_workspace = provider;
    cx.observe_new(
        move |workspace: &mut Workspace,
              window: Option<&mut Window>,
              cx: &mut Context<Workspace>| {
            connection_panel::register(workspace);
            result_panel::register(workspace);

            // Register the ExecuteQuery action on the workspace
            workspace.register_action(|workspace, _: &ExecuteQuery, window, cx| {
                execute_query_action(workspace, RunMode::Current, window, cx);
            });

            workspace.register_action(|workspace, _: &ExecuteScript, window, cx| {
                execute_query_action(workspace, RunMode::Script, window, cx);
            });

            workspace.register_action(|workspace, _: &CancelQuery, _window, cx| {
                if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                    result_panel.update(cx, |panel, cx| panel.cancel_active(cx));
                }
            });

            workspace.register_action(|workspace, _: &ViewCell, window, cx| {
                cell_viewer::view_cell(workspace, window, cx);
            });

            // Register the ViewSessions action on the workspace
            workspace.register_action(|workspace, _: &ViewSessions, window, cx| {
                view_sessions_action(workspace, window, cx);
            });

            // Register the ExplainAnalyze action on the workspace
            workspace.register_action(|workspace, _: &ExplainAnalyze, window, cx| {
                explain_analyze_action(workspace, window, cx);
            });

            // Register the Explain action on the workspace (estimate-only, never executes)
            workspace.register_action(|workspace, _: &Explain, window, cx| {
                explain_estimate_action(workspace, window, cx);
            });

            // Register the FormatSql action on the workspace
            workspace.register_action(|workspace, _: &FormatSql, _window, cx| {
                format_sql_action(workspace, cx);
            });

            // Register the ViewHistory action on the workspace
            workspace.register_action(|workspace, _: &ViewHistory, window, cx| {
                view_history_action(workspace, window, cx);
            });

            // Register the Disconnect action on the workspace
            workspace.register_action(|workspace, _: &Disconnect, window, cx| {
                if let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) {
                    conn_panel.update(cx, |panel, cx| panel.disconnect_selected(window, cx));
                }
            });

            workspace.register_action(|workspace, _: &ToggleAutoCommit, _window, cx| {
                let Some(connection_id) = editor_connection(workspace, cx) else {
                    notify_no_connection(workspace, cx);
                    return;
                };
                if let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) {
                    conn_panel.update(cx, |panel, cx| panel.toggle_auto_commit(connection_id, cx));
                }
            });

            workspace.register_action(|workspace, _: &CommitTransaction, _window, cx| {
                let Some(connection_id) = editor_connection(workspace, cx) else {
                    notify_no_connection(workspace, cx);
                    return;
                };
                if let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) {
                    conn_panel.update(cx, |panel, cx| {
                        panel.end_transaction(connection_id, true, cx)
                    });
                }
            });

            workspace.register_action(|workspace, _: &RollbackTransaction, _window, cx| {
                let Some(connection_id) = editor_connection(workspace, cx) else {
                    notify_no_connection(workspace, cx);
                    return;
                };
                if let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) {
                    conn_panel.update(cx, |panel, cx| {
                        panel.end_transaction(connection_id, false, cx)
                    });
                }
            });

            // Register the KillBackend action on the workspace
            workspace.register_action(|workspace, _: &KillBackend, window, cx| {
                kill_backend_action(workspace, window, cx);
            });

            // Register the SearchObjects action on the workspace
            workspace.register_action(|workspace, _: &SearchObjects, window, cx| {
                search_objects_action(workspace, window, cx);
            });

            // Register the SearchDatabaseObjects action on the workspace
            workspace.register_action(|workspace, _: &SearchDatabaseObjects, window, cx| {
                object_search::open(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &GoToDatabaseObject, window, cx| {
                go_to_object::go_to_object_action(workspace, window, cx);
            });

            // Register the DatabaseInfo action on the workspace
            workspace.register_action(|workspace, _: &DatabaseInfo, window, cx| {
                database_info_action(workspace, window, cx);
            });

            // Register the TableSizes action on the workspace
            workspace.register_action(|workspace, _: &TableSizes, window, cx| {
                table_sizes_action(workspace, window, cx);
            });

            // Register the SlowQueries action on the workspace
            workspace.register_action(|workspace, _: &SlowQueries, window, cx| {
                slow_queries_action(workspace, window, cx);
            });

            // Register the ViewLocks action on the workspace
            workspace.register_action(|workspace, _: &ViewLocks, window, cx| {
                view_locks_action(workspace, window, cx);
            });

            // Register the IndexUsage action on the workspace
            workspace.register_action(|workspace, _: &IndexUsage, window, cx| {
                index_usage_action(workspace, window, cx);
            });

            // Register the ERDiagram action on the workspace
            workspace.register_action(|workspace, _: &ERDiagram, window, cx| {
                er_diagram_action(workspace, window, cx);
            });

            // Register the ImportCsv action on the workspace
            workspace.register_action(|workspace, _: &ImportCsv, window, cx| {
                import_csv_action(workspace, window, cx);
            });

            // Register the CompareSchemas action on the workspace
            workspace.register_action(|workspace, _: &CompareSchemas, window, cx| {
                compare_schemas_action(workspace, window, cx);
            });

            // Register the ViewExtensions action on the workspace
            workspace.register_action(|workspace, _: &ViewExtensions, window, cx| {
                view_extensions_action(workspace, window, cx);
            });

            // Register the SqlComplete action on the workspace
            workspace.register_action(|workspace, _: &SqlComplete, window, cx| {
                sql_complete_action(workspace, window, cx);
            });

            // Register the ViewComments action on the workspace
            workspace.register_action(|workspace, _: &ViewComments, window, cx| {
                view_comments_action(workspace, window, cx);
            });

            // Register the DumpSchema action on the workspace
            workspace.register_action(|workspace, _: &DumpSchema, window, cx| {
                dump_schema_action(workspace, window, cx);
            });

            // Register the ViewPrivileges action on the workspace
            workspace.register_action(|workspace, _: &ViewPrivileges, window, cx| {
                view_privileges_action(workspace, window, cx);
            });

            // Register the ViewRoles action on the workspace
            workspace.register_action(|workspace, _: &ViewRoles, window, cx| {
                view_roles_action(workspace, window, cx);
            });

            // Register the ViewTablespaces action on the workspace
            workspace.register_action(|workspace, _: &ViewTablespaces, window, cx| {
                view_tablespaces_action(workspace, window, cx);
            });

            // Register the ViewReplication action on the workspace
            workspace.register_action(|workspace, _: &ViewReplication, window, cx| {
                view_replication_action(workspace, window, cx);
            });

            // Register the ViewDefinition action on the workspace
            workspace.register_action(|workspace, _: &ViewDefinition, window, cx| {
                view_definition_action(workspace, window, cx);
            });

            // Register the ColumnStats action on the workspace
            workspace.register_action(|workspace, _: &ColumnStats, window, cx| {
                column_stats_action(workspace, window, cx);
            });

            // Register the VacuumProgress action on the workspace
            workspace.register_action(|workspace, _: &VacuumProgress, window, cx| {
                vacuum_progress_action(workspace, window, cx);
            });

            // Register the CacheHitRatio action on the workspace
            workspace.register_action(|workspace, _: &CacheHitRatio, window, cx| {
                cache_hit_ratio_action(workspace, window, cx);
            });

            // Register the ViewSettings action on the workspace
            workspace.register_action(|workspace, _: &ViewSettings, window, cx| {
                view_settings_action(workspace, window, cx);
            });

            // Register the SequenceValues action on the workspace
            workspace.register_action(|workspace, _: &SequenceValues, window, cx| {
                sequence_values_action(workspace, window, cx);
            });

            // Register the ViewDependencies action on the workspace
            workspace.register_action(|workspace, _: &ViewDependencies, window, cx| {
                view_dependencies_action(workspace, window, cx);
            });

            // Register the ConnectionStats action on the workspace
            workspace.register_action(|workspace, _: &ConnectionStats, window, cx| {
                connection_stats_action(workspace, window, cx);
            });

            // Register the WalStatus action on the workspace
            workspace.register_action(|workspace, _: &WalStatus, window, cx| {
                wal_status_action(workspace, window, cx);
            });

            // Register the TableBloat action on the workspace
            workspace.register_action(|workspace, _: &TableBloat, window, cx| {
                table_bloat_action(workspace, window, cx);
            });

            // Register the UnusedIndexes action on the workspace
            workspace.register_action(|workspace, _: &UnusedIndexes, window, cx| {
                unused_indexes_action(workspace, window, cx);
            });

            // Register the MissingIndexes action on the workspace
            workspace.register_action(|workspace, _: &MissingIndexes, window, cx| {
                missing_indexes_action(workspace, window, cx);
            });

            // Register the ViewPartitions action on the workspace
            workspace.register_action(|workspace, _: &ViewPartitions, window, cx| {
                view_partitions_action(workspace, window, cx);
            });

            // Register the AutovacuumStatus action on the workspace
            workspace.register_action(|workspace, _: &AutovacuumStatus, window, cx| {
                autovacuum_status_action(workspace, window, cx);
            });

            // Register the ViewForeignTables action on the workspace
            workspace.register_action(|workspace, _: &ViewForeignTables, window, cx| {
                view_foreign_tables_action(workspace, window, cx);
            });

            // Register the CreateFunction action on the workspace
            workspace.register_action(|workspace, _: &CreateFunction, window, cx| {
                create_function_action(workspace, window, cx);
            });

            // Register the CreateTrigger action on the workspace
            workspace.register_action(|workspace, _: &CreateTrigger, window, cx| {
                create_trigger_action(workspace, window, cx);
            });

            // Register the ShowShortcuts action on the workspace
            workspace.register_action(|workspace, _: &ShowShortcuts, window, cx| {
                show_shortcuts_action(workspace, window, cx);
            });

            // Register the StatStatements action on the workspace
            workspace.register_action(|workspace, _: &StatStatements, window, cx| {
                stat_statements_action(workspace, window, cx);
            });

            // Register the TableAccessStats action on the workspace
            workspace.register_action(|workspace, _: &TableAccessStats, window, cx| {
                table_access_stats_action(workspace, window, cx);
            });

            // Register the ActiveQueries action on the workspace
            workspace.register_action(|workspace, _: &ActiveQueries, window, cx| {
                active_queries_action(workspace, window, cx);
            });

            // Register the ConnectionLimits action on the workspace
            workspace.register_action(|workspace, _: &ConnectionLimits, window, cx| {
                connection_limits_action(workspace, window, cx);
            });

            // Register the MaintenanceRecommendations action on the workspace
            workspace.register_action(|workspace, _: &MaintenanceRecommendations, window, cx| {
                maintenance_recommendations_action(workspace, window, cx);
            });

            // Register the DuplicateIndexes action on the workspace
            workspace.register_action(|workspace, _: &DuplicateIndexes, window, cx| {
                duplicate_indexes_action(workspace, window, cx);
            });

            // Register the SaveBookmark action on the workspace
            workspace.register_action(|workspace, _: &SaveBookmark, _window, cx| {
                save_bookmark_action(workspace, cx);
            });

            // Register the ViewBookmarks action on the workspace
            workspace.register_action(|workspace, _: &ViewBookmarks, window, cx| {
                view_bookmarks_action(workspace, window, cx);
            });

            // Register SQL snippet actions on the workspace
            workspace.register_action(|workspace, _: &SnippetCte, window, cx| {
                snippet_cte_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &SnippetWindowFunction, window, cx| {
                snippet_window_function_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &SnippetUpsert, window, cx| {
                snippet_upsert_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &SnippetPivot, window, cx| {
                snippet_pivot_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &SnippetRecursiveCte, window, cx| {
                snippet_recursive_cte_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &SnippetJsonQuery, window, cx| {
                snippet_json_query_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &SnippetLateralJoin, window, cx| {
                snippet_lateral_join_action(workspace, window, cx);
            });

            // Register the TableStructure action on the workspace
            workspace.register_action(|workspace, _: &TableStructure, window, cx| {
                table_structure_action(workspace, window, cx);
            });

            // Register the GenerateAlterTable action on the workspace
            workspace.register_action(|workspace, _: &GenerateAlterTable, window, cx| {
                generate_alter_table_action(workspace, window, cx);
            });

            // Register the ImportCsvExecute action on the workspace
            workspace.register_action(|workspace, _: &ImportCsvExecute, window, cx| {
                import_csv_execute_action(workspace, window, cx);
            });

            // Register the SnippetSelectJoin action on the workspace
            workspace.register_action(|workspace, _: &SnippetSelectJoin, window, cx| {
                snippet_select_join_action(workspace, window, cx);
            });

            // Register the SnippetGroupSummary action on the workspace
            workspace.register_action(|workspace, _: &SnippetGroupSummary, window, cx| {
                snippet_group_summary_action(workspace, window, cx);
            });

            // Register the HealthCheck action on the workspace
            workspace.register_action(|workspace, _: &HealthCheck, window, cx| {
                health_check_action(workspace, window, cx);
            });

            // Register the CopyQualifiedName action on the workspace
            workspace.register_action(|workspace, _: &CopyQualifiedName, _window, cx| {
                copy_qualified_name_action(workspace, cx);
            });

            // Register the GenerateGrant action on the workspace
            workspace.register_action(|workspace, _: &GenerateGrant, window, cx| {
                generate_grant_action(workspace, window, cx);
            });

            // Register the AdminCommands action on the workspace
            workspace.register_action(|workspace, _: &AdminCommands, window, cx| {
                admin_commands_action(workspace, window, cx);
            });

            // Register the DetectEnvDatabase action on the workspace
            workspace.register_action(|workspace, _: &DetectEnvDatabase, window, cx| {
                detect_env_database_action(workspace, window, cx);
            });

            // Register the SetTimeout action on the workspace
            workspace.register_action(|workspace, _: &SetTimeout, window, cx| {
                set_timeout_action(workspace, window, cx);
            });

            // Register the RefreshSchema action on the workspace
            workspace.register_action(|workspace, _: &RefreshSchema, _window, cx| {
                if let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) {
                    conn_panel.update(cx, |panel, cx| panel.refresh_selected(cx));
                }
            });

            // Register the LintSql action on the workspace
            workspace.register_action(|workspace, _: &LintSql, window, cx| {
                lint_sql_action(workspace, window, cx);
            });

            // Register the CompareExplain action on the workspace
            workspace.register_action(|workspace, _: &CompareExplain, window, cx| {
                compare_explain_action(workspace, window, cx);
            });

            // Register the ExplainQueryAI action on the workspace
            workspace.register_action(|workspace, _: &ExplainQueryAI, window, cx| {
                explain_query_ai_action(workspace, window, cx);
            });

            // Register the DetectMigrations action on the workspace
            workspace.register_action(|workspace, _: &DetectMigrations, window, cx| {
                detect_migrations_action(workspace, window, cx);
            });

            // Register the GenerateMigration action on the workspace
            workspace.register_action(|workspace, _: &GenerateMigration, window, cx| {
                generate_migration_action(workspace, window, cx);
            });

            // Register the AnalyzePerformance action on the workspace
            workspace.register_action(|workspace, _: &AnalyzePerformance, window, cx| {
                analyze_query_performance_action(workspace, window, cx);
            });

            // Register the GenerateDataProfile action on the workspace
            workspace.register_action(|workspace, _: &GenerateDataProfile, window, cx| {
                generate_data_profile_action(workspace, window, cx);
            });

            // Register server administration actions
            workspace.register_action(|workspace, _: &CreateRole, window, cx| {
                create_role_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &AlterRole, window, cx| {
                alter_role_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &RoleMemberships, window, cx| {
                role_memberships_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &RolePermissions, window, cx| {
                role_permissions_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &CreateDatabase, window, cx| {
                create_database_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &DatabaseActivity, window, cx| {
                database_activity_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &CreateSchema, window, cx| {
                create_schema_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &ObjectOwnership, window, cx| {
                object_ownership_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &TransferOwnership, window, cx| {
                transfer_ownership_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &RlsTemplate, window, cx| {
                rls_template_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &ViewPolicies, window, cx| {
                view_policies_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &SecurityAudit, window, cx| {
                security_audit_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &GeneratePgDump, window, cx| {
                generate_pgdump_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &TableMaintenance, window, cx| {
                table_maintenance_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &ConnectionAge, window, cx| {
                connection_age_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &CheckpointStats, window, cx| {
                checkpoint_stats_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &IoStats, window, cx| {
                io_stats_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &ViewHbaRules, window, cx| {
                view_hba_rules_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &ConfigFiles, window, cx| {
                config_files_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &GenerateIndexPatterns, window, cx| {
                generate_index_patterns_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &GenerateCrud, window, cx| {
                generate_crud_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &ViewEventTriggers, window, cx| {
                view_event_triggers_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &ViewPublications, window, cx| {
                view_publications_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &ViewSubscriptions, window, cx| {
                view_subscriptions_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &GenerateConnectionStrings, window, cx| {
                generate_connection_strings_action(workspace, window, cx);
            });

            workspace.register_action(|workspace, _: &PartitionTemplate, window, cx| {
                partition_template_action(workspace, window, cx);
            });

            if let Some(window) = window {
                let workspace_weak = cx.weak_entity();
                let provider_clone = provider_for_workspace.clone();
                let connection = match connection_panel::PanelServices::open() {
                    Ok(services) => {
                        let connection =
                            cx.new(|cx| ConnectionPanel::new(workspace_weak, services, window, cx));
                        provider_clone.set_connection_panel(connection.downgrade());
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

/// The connection bound to the active editor, which the transaction actions act on.
fn editor_connection(
    workspace: &Workspace,
    cx: &App,
) -> Option<pgblade_core::connection::ConnectionId> {
    workspace
        .panel::<ConnectionPanel>(cx)?
        .read(cx)
        .active_editor_binding()
        .map(|choice| choice.id)
}

fn notify_no_connection(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        workspace::Toast::new(
            workspace::notifications::NotificationId::unique::<ConnectionPanel>(),
            "This editor has no connection. Choose one in the status bar first.".to_string(),
        ),
        cx,
    );
}

fn get_sql_from_editor(editor: &Entity<Editor>, cx: &mut Context<Workspace>) -> Option<String> {
    let is_sql = is_sql_editor(editor.read(cx), cx);
    let sql = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        let selections = editor.selections.all::<language::Point>(&snapshot);
        let buffer = editor.buffer().read(cx).read(cx);

        // Use selected text if any selection has content, otherwise full buffer
        let selected: String = selections
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| buffer.text_for_range(s.start..s.end).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        if selected.trim().is_empty() {
            editor.text(cx)
        } else {
            selected
        }
    });

    sql_text_for_buffer(sql, is_sql)
}

/// SQL buffers are used verbatim. Other files may hold SQL inside string literals, so
/// their delimiters and concatenation artifacts are removed.
fn sql_text_for_buffer(text: String, is_sql_buffer: bool) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    if is_sql_buffer {
        return Some(text);
    }
    Some(strip_string_delimiters(text.trim()))
}

/// Strip common string delimiters so SQL selected inside Python, JS, Rust, Go,
/// etc. source files can be executed directly.
fn strip_string_delimiters(s: &str) -> String {
    let trimmed = s.trim();

    // Triple-quoted strings (Python, etc.)
    if trimmed.starts_with("\"\"\"") && trimmed.ends_with("\"\"\"") && trimmed.len() >= 6 {
        return trimmed[3..trimmed.len() - 3].trim().to_string();
    }
    if trimmed.starts_with("'''") && trimmed.ends_with("'''") && trimmed.len() >= 6 {
        return trimmed[3..trimmed.len() - 3].trim().to_string();
    }

    // Rust raw strings: r##"..."## (check before r#"..."#)
    if trimmed.starts_with("r##\"") && trimmed.ends_with("\"##") && trimmed.len() >= 7 {
        return trimmed[4..trimmed.len() - 3].trim().to_string();
    }
    if trimmed.starts_with("r#\"") && trimmed.ends_with("\"#") && trimmed.len() >= 5 {
        return trimmed[3..trimmed.len() - 2].trim().to_string();
    }

    // Template literals / Go raw strings (backticks)
    if trimmed.starts_with('`') && trimmed.ends_with('`') && trimmed.len() >= 2 {
        return trimmed[1..trimmed.len() - 1].trim().to_string();
    }

    // Regular double or single quotes
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return trimmed[1..trimmed.len() - 1].trim().to_string();
    }

    // Strip common string concatenation artifacts
    trimmed
        .replace("\\n", "\n")
        .replace("\\t", "\t")
        .replace("\" +", "")
        .replace("+ \"", "")
        .replace("\" &", "")
        .replace("& \"", "")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunMode {
    Current,
    Script,
}

/// A statement ready to run. `buffer_range` locates `text` in the buffer it came from, so a
/// server error can be pointed back at the editor. None when the text was altered first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatementToRun {
    pub text: String,
    pub buffer_range: Option<std::ops::Range<usize>>,
}

/// `selection` is a byte range into `text`; an empty range is treated as no selection.
/// Non-SQL buffers (Python, JS, ...) only run an explicit selection, which is unquoted
/// before splitting, because surrounding source code is not SQL. SQL buffers are never
/// altered.
pub(crate) fn statements_to_run(
    text: &str,
    selection: Option<std::ops::Range<usize>>,
    cursor: usize,
    mode: RunMode,
    is_sql_buffer: bool,
) -> Vec<StatementToRun> {
    let selection = selection.filter(|range| !range.is_empty());
    if let Some(range) = selection.clone()
        && let Some(selected) = text.get(range.clone())
    {
        return statements_from_source(selected, range.start, is_sql_buffer);
    }
    if !is_sql_buffer {
        return Vec::new();
    }

    match mode {
        RunMode::Script => statements_from_source(text, 0, is_sql_buffer),
        RunMode::Current => pgblade_core::sql_split::statement_at(text, cursor)
            .map(|span| statements_from_source(span.text(text), span.range.start, is_sql_buffer))
            .unwrap_or_default(),
    }
}

// Altered text no longer maps to buffer offsets, so only unaltered text keeps its range.
fn statements_from_source(
    source: &str,
    source_start: usize,
    is_sql_buffer: bool,
) -> Vec<StatementToRun> {
    let prepared = if is_sql_buffer {
        source.to_string()
    } else {
        strip_string_delimiters(source)
    };
    let unaltered = prepared == source;
    pgblade_core::sql_split::split_statements(&prepared)
        .iter()
        .map(|span| StatementToRun {
            text: span.text(&prepared).to_string(),
            buffer_range: unaltered
                .then(|| source_start + span.range.start..source_start + span.range.end),
        })
        .collect()
}

fn is_sql_buffer(language_name: Option<&str>, extension: Option<&str>, has_file: bool) -> bool {
    let sql_language = language_name.is_some_and(|name| name.eq_ignore_ascii_case("SQL"));
    let sql_extension = extension.is_some_and(|ext| {
        ext.eq_ignore_ascii_case("sql")
            || ext.eq_ignore_ascii_case("pgsql")
            || ext.eq_ignore_ascii_case("psql")
    });
    let scratch = !has_file && language_name.is_none();
    sql_language || sql_extension || scratch
}

pub(crate) fn buffer_is_sql(buffer: &language::Buffer) -> bool {
    let language_name = buffer.language().map(|language| language.name());
    let extension = buffer.file().and_then(|file| file.path().extension());
    is_sql_buffer(
        language_name.as_ref().map(|name| name.as_ref()),
        extension,
        buffer.file().is_some(),
    )
}

fn is_sql_editor(editor: &Editor, cx: &App) -> bool {
    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
        return false;
    };
    buffer_is_sql(buffer.read(cx))
}

/// The message shown when a run command resolves to no statements.
fn empty_run_message(is_sql_buffer: bool, has_selection: bool) -> &'static str {
    if !is_sql_buffer && !has_selection {
        "Select the SQL to run (non-SQL file)"
    } else {
        "No SQL statement at cursor"
    }
}

/// The cursor is the head of the newest selection.
fn statement_source_from_editor(
    editor: &Entity<Editor>,
    cx: &mut Context<Workspace>,
) -> (String, Option<std::ops::Range<usize>>, usize, bool) {
    editor.update(cx, |editor, cx| {
        let display_snapshot = editor.display_snapshot(cx);
        let newest = editor
            .selections
            .newest::<language::Point>(&display_snapshot);
        let buffer_snapshot = editor.buffer().read(cx).read(cx);

        let text = buffer_snapshot.text();
        let selection_range = newest.range();
        let selection = if selection_range.start == selection_range.end {
            None
        } else {
            Some(
                buffer_snapshot.point_to_offset(selection_range.start).0
                    ..buffer_snapshot.point_to_offset(selection_range.end).0,
            )
        };
        let cursor = buffer_snapshot.point_to_offset(newest.head()).0;

        let is_sql = is_sql_editor(editor, cx);

        (text, selection, cursor, is_sql)
    })
}

fn statement_texts(statements: Vec<StatementToRun>) -> Vec<String> {
    statements
        .into_iter()
        .map(|statement| statement.text)
        .collect()
}

fn resolve_run_statements(
    editor: &Entity<Editor>,
    mode: RunMode,
    cx: &mut Context<Workspace>,
) -> Result<Vec<StatementToRun>, &'static str> {
    if editor.read(cx).buffer().read(cx).as_singleton().is_none() {
        return Err(MULTI_EXCERPT_RUN_MESSAGE);
    }
    let (text, selection, cursor, is_sql) = statement_source_from_editor(editor, cx);
    let has_selection = selection.is_some();
    let statements = statements_to_run(&text, selection, cursor, mode, is_sql);
    if statements.is_empty() {
        Err(empty_run_message(is_sql, has_selection))
    } else {
        Ok(statements)
    }
}

fn show_result_message(
    workspace: &mut Workspace,
    message: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| {
            panel.show_ddl(message.to_string(), cx);
        });
    }
}

fn execute_query_action(
    workspace: &mut Workspace,
    mode: RunMode,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let statements = match resolve_run_statements(&editor, mode, cx) {
        Ok(statements) => statements,
        Err(message) => {
            show_result_message(workspace, message, window, cx);
            return;
        }
    };
    let Some(editor_run) = EditorRun::new(&editor, cx) else {
        return;
    };

    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let target = match resolve_editor_target(
        workspace,
        Some(&editor),
        move |workspace, window, cx| execute_query_action(workspace, mode, window, cx),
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
    let environment = target.environment;
    let from_non_sql_buffer = !is_sql_editor(editor.read(cx), cx);

    workspace.open_panel::<ResultPanel>(window, cx);

    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };

    let texts: Vec<String> = statements
        .iter()
        .map(|statement| statement.text.clone())
        .collect();
    let history_entry = texts.join(";\n");
    run_with_confirmation(
        &texts,
        environment,
        from_non_sql_buffer,
        window,
        cx,
        move |app| {
            conn_panel.update(app, |panel, cx| panel.save_to_history(&history_entry, cx));
            result_panel.update(app, |panel, cx| {
                panel.run_editor_statements(statements, editor_run, session, runtime, cx);
            });
        },
    );
}

/// What an action run from an editor executes against.
struct EditorTarget {
    connection_id: ConnectionId,
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    environment: Environment,
    connection_name: String,
}

/// Resolves the connection an editor-originated action runs on: the editor's binding, or the
/// navigator's connection when there is no editor. A saved binding is connected here, and
/// `rerun` runs the action again once it is open. The error text is shown to the user.
fn resolve_editor_target(
    workspace: &mut Workspace,
    editor: Option<&Entity<Editor>>,
    rerun: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<EditorTarget, String> {
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return Err(connection_panel::NOT_CONNECTED_MESSAGE.to_string());
    };
    let key = editor.and_then(|editor| editor_key(editor.read(cx), cx));
    let connection_id = conn_panel.update(cx, |panel, cx| {
        panel.connection_for_action(key, Box::new(rerun), window, cx)
    })?;
    let panel = conn_panel.read(cx);
    let Some(session) = panel.session(connection_id) else {
        return Err("The bound connection is not open.".to_string());
    };
    Ok(EditorTarget {
        connection_id,
        session,
        runtime: panel.runtime(),
        environment: panel
            .environment(connection_id)
            .unwrap_or(Environment::Production),
        connection_name: panel.connection_name(connection_id),
    })
}

/// The connection an editor's schema context comes from. It only reads: nothing is connected
/// or bound, so these callers never start a connect.
fn editor_context_connection(
    workspace: &Workspace,
    editor: Option<&Entity<Editor>>,
    cx: &App,
) -> Option<(Entity<ConnectionPanel>, ConnectionId)> {
    let conn_panel = workspace.panel::<ConnectionPanel>(cx)?;
    let key = editor.and_then(|editor| editor_key(editor.read(cx), cx));
    let connection_id = conn_panel.read(cx).connection_for_context(key)?;
    Some((conn_panel, connection_id))
}

/// Runs a metadata query on the connection the editor is bound to.
fn run_metadata_for_editor(
    workspace: &mut Workspace,
    editor: &Entity<Editor>,
    sql: &str,
    rerun: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match resolve_editor_target(workspace, Some(editor), rerun, window, cx) {
        Ok(target) => run_metadata_on(
            workspace,
            target.session,
            target.runtime,
            None,
            sql,
            window,
            cx,
        ),
        Err(message) => show_result_message(workspace, &message, window, cx),
    }
}

/// Opens the result panel and runs a metadata query on the given session. `label` names the
/// result tab; `None` keeps the label derived from the SQL.
fn run_metadata_on(
    workspace: &mut Workspace,
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    label: Option<String>,
    sql: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.open_panel::<ResultPanel>(window, cx);
    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };
    result_panel.update(cx, |panel, cx| {
        panel.run_metadata_query(sql.to_string(), label, session, runtime, cx);
    });
}

/// The result tab label of an admin or DBA action, naming the connection it ran on.
pub(crate) fn metadata_result_label(title: &str, connection_name: &str) -> String {
    format!("{title} — {connection_name}")
}

/// Runs `on_confirmed` right away when the statements need no confirmation. Otherwise
/// shows the prompt and runs `on_confirmed` only if the user picks "Execute".
pub(crate) fn run_with_confirmation<T: 'static>(
    statements: &[String],
    environment: Environment,
    from_non_sql_buffer: bool,
    window: &mut Window,
    cx: &mut Context<T>,
    on_confirmed: impl FnOnce(&mut App) + 'static,
) {
    confirm_request(
        run_confirmation(statements, environment, from_non_sql_buffer),
        window,
        cx,
        on_confirmed,
    );
}

/// Runs `on_confirmed` right away when `request` is None. Otherwise shows the prompt and runs
/// `on_confirmed` only if the user picks "Execute".
fn confirm_request<T: 'static>(
    request: Option<ConfirmationRequest>,
    window: &mut Window,
    cx: &mut Context<T>,
    on_confirmed: impl FnOnce(&mut App) + 'static,
) {
    let Some(request) = request else {
        on_confirmed(cx);
        return;
    };

    let detail = confirmation_detail(&request.statements);
    let answer = window.prompt(
        PromptLevel::Warning,
        &request.reason,
        Some(&detail),
        &["Execute", "Cancel"],
        cx,
    );
    cx.spawn(async move |_, cx| {
        // A prompt that is dismissed without an answer (for example its window closed)
        // resolves to Err, which is treated as Cancel.
        if matches!(answer.await, Ok(0)) {
            cx.update(on_confirmed);
        }
    })
    .detach();
}

const CONFIRMATION_STATEMENT_CHAR_LIMIT: usize = 200;

fn confirmation_detail(statements: &[String]) -> String {
    statements
        .iter()
        .map(|statement| {
            if statement.chars().count() <= CONFIRMATION_STATEMENT_CHAR_LIMIT {
                statement.clone()
            } else {
                let truncated: String = statement
                    .chars()
                    .take(CONFIRMATION_STATEMENT_CHAR_LIMIT)
                    .collect();
                format!("{truncated}…")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn view_sessions_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT pid, datname AS database, usename AS user, \
               application_name AS app, state, \
               CASE WHEN state = 'active' THEN (now() - query_start)::text ELSE '' END AS duration, \
               COALESCE(LEFT(query, 200), '') AS query, \
               COALESCE(wait_event_type || ': ' || wait_event, '') AS wait_event \
               FROM pg_stat_activity WHERE datname IS NOT NULL ORDER BY state DESC, query_start";

    execute_system_query(workspace, "Active sessions", sql, window, cx);
}

fn explain_analyze_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    run_explain(
        workspace,
        window,
        cx,
        ExplainMode::Analyze,
        explain_analyze_action,
    );
}

fn explain_estimate_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    run_explain(
        workspace,
        window,
        cx,
        ExplainMode::Estimate,
        explain_estimate_action,
    );
}

/// ANALYZE executes the statement, so it goes through the same confirmation as a normal run.
/// The estimate-only plan never executes it and runs without a prompt.
fn run_explain(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    mode: ExplainMode,
    rerun: fn(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let statements = match resolve_run_statements(&editor, RunMode::Current, cx) {
        Ok(statements) => statements,
        Err(message) => {
            show_result_message(workspace, message, window, cx);
            return;
        }
    };
    let Some(statement) = statements.into_iter().next() else {
        return;
    };
    let Some(editor_run) = EditorRun::new(&editor, cx) else {
        return;
    };
    let sql = statement.text.clone();
    let explain_sql = mode.sql(&sql);

    // Get session from ConnectionPanel
    let target = match resolve_editor_target(workspace, Some(&editor), rerun, window, cx) {
        Ok(target) => target,
        Err(message) => {
            show_result_message(workspace, &message, window, cx);
            return;
        }
    };
    let session = target.session;
    let runtime = target.runtime;
    let environment = target.environment;

    // Open and update the result panel with explain view
    workspace.open_panel::<ResultPanel>(window, cx);

    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };

    let run = move |app: &mut App| {
        result_panel.update(app, |panel, cx| {
            panel.execute_explain(
                mode,
                explain_sql,
                session,
                runtime,
                Some((editor_run, statement)),
                cx,
            );
        });
    };
    match mode {
        ExplainMode::Analyze => run_with_confirmation(
            std::slice::from_ref(&sql),
            environment,
            false,
            window,
            cx,
            run,
        ),
        ExplainMode::Estimate => run(cx),
    }
}

/// Formats the selection, else the statement at the cursor, else the whole buffer when it
/// holds exactly one statement. Only that byte range is replaced, in one edit, so undo
/// restores it. Refused formats leave the buffer untouched.
fn format_sql_action(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    if !is_sql_editor(editor.read(cx), cx) {
        return;
    }

    let (text, selection, cursor, _) = statement_source_from_editor(&editor, cx);
    let Some(range) = format_target_range(&text, selection, cursor) else {
        workspace.show_toast(
            workspace::Toast::new(
                workspace::notifications::NotificationId::unique::<sql_format::FormatRefusal>(),
                "No SQL statement to format at cursor".to_string(),
            ),
            cx,
        );
        return;
    };
    let Some(target) = text.get(range.clone()) else {
        return;
    };
    let formatted = match sql_format::format_statement(target) {
        Ok(formatted) => formatted,
        Err(refusal) => {
            workspace.show_toast(
                workspace::Toast::new(
                    workspace::notifications::NotificationId::unique::<sql_format::FormatRefusal>(),
                    refusal.to_string(),
                ),
                cx,
            );
            return;
        }
    };

    editor.update(cx, |editor, cx| {
        editor.edit(
            [(
                MultiBufferOffset(range.start)..MultiBufferOffset(range.end),
                formatted,
            )],
            cx,
        );
    });
}

/// `selection` is a non-empty byte range; otherwise the cursor's statement, or the whole
/// buffer when it is a single statement.
fn format_target_range(
    text: &str,
    selection: Option<std::ops::Range<usize>>,
    cursor: usize,
) -> Option<std::ops::Range<usize>> {
    if let Some(range) = selection {
        return Some(range);
    }
    if let Some(span) = pgblade_core::sql_split::statement_at(text, cursor) {
        return Some(span.range);
    }
    (pgblade_core::sql_split::split_statements(text).len() == 1).then_some(0..text.len())
}

/// Show recent query history in the result panel.
fn view_history_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let history = match conn_panel.read(cx).load_history() {
        Ok(history) => history,
        Err(error) => {
            conn_panel.update(cx, |panel, cx| {
                panel.report_error(format!("Could not load query history: {error}"), cx);
            });
            return;
        }
    };

    let columns = vec![
        pgblade_core::result::ColumnMeta {
            name: "Time".to_string(),
            type_name: "timestamp".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "SQL".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "Type".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "Duration".to_string(),
            type_name: "text".to_string(),
            nullable: true,
        },
        pgblade_core::result::ColumnMeta {
            name: "Database".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
    ];

    let rows: Vec<Vec<pgblade_core::result::CellValue>> = history
        .iter()
        .map(|r| {
            vec![
                pgblade_core::result::CellValue::Text(
                    r.executed_at.format("%Y-%m-%d %H:%M:%S").to_string(),
                ),
                pgblade_core::result::CellValue::Text(r.sql.chars().take(200).collect()),
                pgblade_core::result::CellValue::Text(r.classification.label().to_string()),
                r.duration_ms
                    .map(|d| pgblade_core::result::CellValue::Text(format!("{d}ms")))
                    .unwrap_or(pgblade_core::result::CellValue::Null),
                pgblade_core::result::CellValue::Text(r.database.clone()),
            ]
        })
        .collect();

    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| {
            panel.show_results(columns, rows, cx);
        });
    }
}

/// Runs a system query and displays the result in the ResultPanel. `title` names the action in
/// the result tab label. When the workspace's active item is an editor, the query runs on that
/// editor's connection, so an editor command never reaches a different database.
fn execute_system_query(
    workspace: &mut Workspace,
    title: &str,
    sql: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(editor) = focused_editor(workspace, window, cx) {
        run_system_query_on_editor(workspace, &editor, title, sql, window, cx);
        return;
    }
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let panel = conn_panel.read(cx);
    let Some(session) = panel.active_session() else {
        tracing::warn!("system query: no active database connection");
        return;
    };
    let runtime = panel.runtime();
    let label = panel
        .active_connection_id()
        .map(|id| metadata_result_label(title, &panel.connection_name(id)));
    run_metadata_on(workspace, session, runtime, label, sql, window, cx);
}

/// The SQL editor the user is working in: the active item, when it holds window focus. Palette
/// commands restore focus to the element they were opened from before they dispatch, so they
/// still count as used from the editor.
pub(crate) fn focused_editor(
    workspace: &Workspace,
    window: &Window,
    cx: &App,
) -> Option<Entity<Editor>> {
    let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
    if !is_sql_editor(editor.read(cx), cx) {
        return None;
    }
    editor
        .focus_handle(cx)
        .contains_focused(window, cx)
        .then_some(editor)
}

/// Runs a system query on the connection bound to `editor`, connecting it first when needed.
fn run_system_query_on_editor(
    workspace: &mut Workspace,
    editor: &Entity<Editor>,
    title: &str,
    sql: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let rerun_editor = editor.downgrade();
    let rerun_title = title.to_string();
    let rerun_sql = sql.to_string();
    let target = resolve_editor_target(
        workspace,
        Some(editor),
        move |workspace, window, cx| {
            if let Some(editor) = rerun_editor.upgrade() {
                run_system_query_on_editor(
                    workspace,
                    &editor,
                    &rerun_title,
                    &rerun_sql,
                    window,
                    cx,
                );
            }
        },
        window,
        cx,
    );
    match target {
        Ok(target) => {
            let label = metadata_result_label(title, &target.connection_name);
            run_metadata_on(
                workspace,
                target.session,
                target.runtime,
                Some(label),
                sql,
                window,
                cx,
            );
        }
        Err(message) => show_result_message(workspace, &message, window, cx),
    }
}

/// Search database objects (tables, columns, functions) matching the selected text.
fn search_objects_action(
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
    let Some(search_term) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let term = search_term.trim();
    if term.is_empty() {
        return;
    }

    // Sanitize the search term to prevent SQL injection
    let safe_term = connection_panel::escape_sql_like(term);

    let sql = format!(
        "SELECT 'TABLE' as type, table_schema as schema, table_name as name, '' as detail \
         FROM information_schema.tables \
         WHERE table_name ILIKE '%{safe_term}%' ESCAPE '\\' AND table_schema NOT IN ('pg_catalog', 'information_schema') \
         UNION ALL \
         SELECT 'COLUMN', table_schema, table_name || '.' || column_name, data_type \
         FROM information_schema.columns \
         WHERE column_name ILIKE '%{safe_term}%' ESCAPE '\\' AND table_schema NOT IN ('pg_catalog', 'information_schema') \
         UNION ALL \
         SELECT 'FUNCTION', n.nspname, p.proname, pg_get_function_result(p.oid) \
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE p.proname ILIKE '%{safe_term}%' ESCAPE '\\' AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
         ORDER BY type, name \
         LIMIT 50"
    );

    run_metadata_for_editor(workspace, &editor, &sql, search_objects_action, window, cx);
}

/// Terminate a PostgreSQL backend by PID. Reads the PID from the active editor selection.
fn kill_backend_action(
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
fn database_info_action(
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
fn table_sizes_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn slow_queries_action(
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
fn view_locks_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn index_usage_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn er_diagram_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn import_csv_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn compare_schemas_action(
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
fn view_extensions_action(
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
fn sql_complete_action(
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
fn view_comments_action(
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
fn view_privileges_action(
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
fn view_roles_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn view_tablespaces_action(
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
fn view_replication_action(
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
fn dump_schema_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn view_definition_action(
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
fn column_stats_action(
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
fn vacuum_progress_action(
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
fn cache_hit_ratio_action(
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
fn view_settings_action(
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
fn sequence_values_action(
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

/// Show table dependencies (what depends on the selected table).
/// Reads the table name from the selected text in the active editor.
fn view_dependencies_action(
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
fn connection_stats_action(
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
fn wal_status_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn table_bloat_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn unused_indexes_action(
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
fn missing_indexes_action(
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
fn view_partitions_action(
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
fn autovacuum_status_action(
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
fn view_foreign_tables_action(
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
fn create_function_action(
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
fn show_shortcuts_action(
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
fn stat_statements_action(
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
fn table_access_stats_action(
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
fn active_queries_action(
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
fn connection_limits_action(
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
fn maintenance_recommendations_action(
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
fn duplicate_indexes_action(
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
fn create_trigger_action(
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

/// Save the current editor SQL as a bookmark.
fn save_bookmark_action(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(sql) = get_sql_from_editor(&editor, cx) else {
        return;
    };

    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    conn_panel.update(cx, |panel, cx| panel.save_bookmark(&sql, cx));
}

/// Display all saved bookmarks in the result panel.
fn view_bookmarks_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let bookmarks = match conn_panel.read(cx).load_bookmarks() {
        Ok(bookmarks) => bookmarks,
        Err(error) => {
            conn_panel.update(cx, |panel, cx| {
                panel.report_error(format!("Could not load bookmarks: {error}"), cx);
            });
            return;
        }
    };

    let columns = vec![
        pgblade_core::result::ColumnMeta {
            name: "Name".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "SQL".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "Created".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
    ];
    let rows: Vec<Vec<pgblade_core::result::CellValue>> = bookmarks
        .iter()
        .map(|(_id, name, sql, created)| {
            vec![
                pgblade_core::result::CellValue::Text(name.clone()),
                pgblade_core::result::CellValue::Text(sql.chars().take(200).collect()),
                pgblade_core::result::CellValue::Text(created.clone()),
            ]
        })
        .collect();

    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| {
            panel.show_results(columns, rows, cx);
        });
    }
}

/// Shared helper to insert SQL text into the active editor.
fn insert_into_editor(
    workspace: &mut Workspace,
    sql: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(active_item) = workspace.active_item(cx)
        && let Some(editor) = active_item.act_as::<Editor>(cx)
    {
        editor.update(cx, |editor, cx| {
            let prefix = if editor.text(cx).is_empty() {
                ""
            } else {
                "\n\n"
            };
            editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
            editor.insert(&format!("{prefix}{sql}"), window, cx);
        });
    }
}

/// Insert a CTE snippet into the active editor.
fn snippet_cte_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let sql = "WITH cte AS (\n    SELECT column1, column2\n    FROM table_name\n    WHERE condition\n)\nSELECT * FROM cte;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a window function snippet into the active editor.
fn snippet_window_function_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT\n    column1,\n    ROW_NUMBER() OVER (PARTITION BY column2 ORDER BY column3 DESC) AS row_num,\n    SUM(column4) OVER (PARTITION BY column2) AS total\nFROM table_name;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert an UPSERT snippet into the active editor.
fn snippet_upsert_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "INSERT INTO table_name (column1, column2)\nVALUES ($1, $2)\nON CONFLICT (column1)\nDO UPDATE SET column2 = EXCLUDED.column2\nRETURNING *;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a pivot/FILTER snippet into the active editor.
fn snippet_pivot_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT\n    category,\n    COUNT(*) FILTER (WHERE status = 'active') AS active,\n    COUNT(*) FILTER (WHERE status = 'inactive') AS inactive,\n    COUNT(*) AS total\nFROM table_name\nGROUP BY category\nORDER BY total DESC;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a recursive CTE snippet into the active editor.
fn snippet_recursive_cte_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "WITH RECURSIVE tree AS (\n    -- Base case\n    SELECT id, parent_id, name, 1 AS depth\n    FROM categories\n    WHERE parent_id IS NULL\n    \n    UNION ALL\n    \n    -- Recursive case\n    SELECT c.id, c.parent_id, c.name, t.depth + 1\n    FROM categories c\n    JOIN tree t ON c.parent_id = t.id\n)\nSELECT * FROM tree ORDER BY depth, name;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a JSONB query snippet into the active editor.
fn snippet_json_query_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT\n    id,\n    data->>'name' AS name,\n    data->'address'->>'city' AS city,\n    jsonb_array_length(data->'tags') AS tag_count\nFROM documents\nWHERE data @> '{\"type\": \"user\"}'\nORDER BY data->>'name';";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a LATERAL JOIN snippet into the active editor.
fn snippet_lateral_join_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT u.id, u.name, recent.*\nFROM users u\nCROSS JOIN LATERAL (\n    SELECT *\n    FROM orders o\n    WHERE o.user_id = u.id\n    ORDER BY o.created_at DESC\n    LIMIT 3\n) recent\nORDER BY u.name;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Show the detailed structure of a table (columns, types, constraints).
/// Reads the table name from the selected text in the active editor.
fn table_structure_action(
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
            "Select a table name on one line to show its columns",
            window,
            cx,
        );
        return;
    };

    let sql = format!(
        "SELECT \
            c.column_name, \
            c.data_type, \
            c.character_maximum_length, \
            c.is_nullable, \
            c.column_default, \
            col_description((c.table_schema || '.' || c.table_name)::regclass, c.ordinal_position) AS comment, \
            CASE WHEN pk.column_name IS NOT NULL THEN 'YES' ELSE 'NO' END AS is_primary_key \
        FROM information_schema.columns c \
        LEFT JOIN ( \
            SELECT kcu.column_name \
            FROM information_schema.table_constraints tc \
            JOIN information_schema.key_column_usage kcu \
                ON tc.constraint_name = kcu.constraint_name AND kcu.table_schema = tc.table_schema \
            WHERE tc.constraint_type = 'PRIMARY KEY' \
                AND tc.table_schema = {schema} AND tc.table_name = {table} \
        ) pk ON pk.column_name = c.column_name \
        WHERE c.table_schema = {schema} AND c.table_name = {table} \
        ORDER BY c.ordinal_position"
    );
    run_metadata_for_editor(workspace, &editor, &sql, table_structure_action, window, cx);
}

/// Generate ALTER TABLE templates for the selected table name.
/// Reads the table name from the selected text in the active editor.
fn generate_alter_table_action(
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
    let table_name = selected.trim();
    let Some(table_sql) = connection_panel::qualified_name_sql(table_name) else {
        show_result_message(
            workspace,
            "Select a table name on one line to generate SQL",
            window,
            cx,
        );
        return;
    };

    let sql = format!(
        "-- Add column\n\
         ALTER TABLE {table_sql} ADD COLUMN new_column VARCHAR(255);\n\n\
         -- Modify column type\n\
         ALTER TABLE {table_sql} ALTER COLUMN column_name TYPE INTEGER USING column_name::integer;\n\n\
         -- Set/drop NOT NULL\n\
         ALTER TABLE {table_sql} ALTER COLUMN column_name SET NOT NULL;\n\
         ALTER TABLE {table_sql} ALTER COLUMN column_name DROP NOT NULL;\n\n\
         -- Set default\n\
         ALTER TABLE {table_sql} ALTER COLUMN column_name SET DEFAULT 'value';\n\n\
         -- Drop column\n\
         ALTER TABLE {table_sql} DROP COLUMN column_name;\n\n\
         -- Rename column\n\
         ALTER TABLE {table_sql} RENAME COLUMN old_name TO new_name;\n\n\
         -- Add constraint\n\
         ALTER TABLE {table_sql} ADD CONSTRAINT constraint_name UNIQUE (column_name);\n\n\
         -- Add foreign key\n\
         ALTER TABLE {table_sql} ADD CONSTRAINT fk_name FOREIGN KEY (column_name) REFERENCES other_table(id);"
    );

    insert_into_editor(workspace, &sql, window, cx);
}

/// A CSV cell. `None` is SQL NULL, which only an unquoted `\N` produces.
type CsvCell = Option<String>;

#[derive(Debug, PartialEq, Eq)]
enum CsvError {
    UnterminatedQuote,
    TextAfterClosingQuote {
        record: usize,
    },
    RaggedRow {
        record: usize,
        found: usize,
        expected: usize,
    },
}

impl std::fmt::Display for CsvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnterminatedQuote => {
                write!(formatter, "CSV has a quoted field that is never closed")
            }
            Self::TextAfterClosingQuote { record } => {
                write!(
                    formatter,
                    "CSV record {record} has text after a closing quote"
                )
            }
            Self::RaggedRow {
                record,
                found,
                expected,
            } => write!(
                formatter,
                "CSV record {record} has {found} fields, expected {expected}"
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CsvFieldEnd {
    Delimiter,
    RecordEnd,
    Input,
}

struct CsvField {
    cell: CsvCell,
    unquoted_empty: bool,
    end: CsvFieldEnd,
}

/// Tab-separated when the first line contains a tab, comma-separated otherwise.
fn csv_delimiter(text: &str) -> char {
    if text.lines().next().unwrap_or_default().contains('\t') {
        '\t'
    } else {
        ','
    }
}

/// RFC 4180 records. Quoted fields may hold delimiters, line breaks and `""` escapes, and records
/// end at CRLF or LF. Unquoted fields are trimmed; quoted fields keep their text as written.
/// Blank lines are skipped.
fn parse_csv_records(text: &str, delimiter: char) -> Result<Vec<Vec<CsvCell>>, CsvError> {
    // Spreadsheet exports often start with a byte order mark that would otherwise end up in the
    // first column name.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut chars = text.chars().peekable();
    let mut records: Vec<Vec<CsvCell>> = Vec::new();
    while chars.peek().is_some() {
        let mut fields: Vec<CsvCell> = Vec::new();
        loop {
            let field = parse_csv_field(&mut chars, delimiter, records.len() + 1)?;
            if fields.is_empty() && field.unquoted_empty && field.end == CsvFieldEnd::RecordEnd {
                break;
            }
            fields.push(field.cell);
            if field.end != CsvFieldEnd::Delimiter {
                break;
            }
        }
        if !fields.is_empty() {
            records.push(fields);
        }
    }
    Ok(records)
}

fn parse_csv_field(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    delimiter: char,
    record: usize,
) -> Result<CsvField, CsvError> {
    if chars.peek() == Some(&'"') {
        chars.next();
        let text = read_quoted_csv_text(chars)?;
        let end = match chars.next() {
            None => CsvFieldEnd::Input,
            Some('\n') => CsvFieldEnd::RecordEnd,
            Some('\r') if chars.peek() == Some(&'\n') => {
                chars.next();
                CsvFieldEnd::RecordEnd
            }
            Some(character) if character == delimiter => CsvFieldEnd::Delimiter,
            Some(_) => return Err(CsvError::TextAfterClosingQuote { record }),
        };
        return Ok(CsvField {
            cell: Some(text),
            unquoted_empty: false,
            end,
        });
    }

    let mut text = String::new();
    let end = loop {
        match chars.next() {
            None => break CsvFieldEnd::Input,
            Some('\n') => break CsvFieldEnd::RecordEnd,
            Some('\r') if chars.peek() == Some(&'\n') => {
                chars.next();
                break CsvFieldEnd::RecordEnd;
            }
            Some(character) if character == delimiter => break CsvFieldEnd::Delimiter,
            Some(character) => text.push(character),
        }
    };
    let trimmed = text.trim();
    Ok(CsvField {
        cell: if trimmed == "\\N" {
            None
        } else {
            Some(trimmed.to_string())
        },
        unquoted_empty: trimmed.is_empty(),
        end,
    })
}

fn read_quoted_csv_text(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Result<String, CsvError> {
    let mut text = String::new();
    loop {
        match chars.next().ok_or(CsvError::UnterminatedQuote)? {
            '"' if chars.peek() == Some(&'"') => {
                chars.next();
                text.push('"');
            }
            '"' => return Ok(text),
            character => text.push(character),
        }
    }
}

/// The parenthesised column list from a header record. A header has no NULL, so an unquoted
/// `\N` names the column literally.
fn csv_column_list(header: &[CsvCell]) -> String {
    header
        .iter()
        .map(|cell| connection_panel::quoted_identifier(cell.as_deref().unwrap_or("\\N")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One multi-row INSERT for every data record, so the import is atomic on its own. `None` when
/// there are no data records. Empty fields are empty text, not NULL.
fn csv_insert_statement(
    table_sql: &str,
    records: &[Vec<CsvCell>],
) -> Result<Option<String>, CsvError> {
    let Some((header, data_records)) = records.split_first() else {
        return Ok(None);
    };
    if data_records.is_empty() {
        return Ok(None);
    }
    let mut value_rows = Vec::with_capacity(data_records.len());
    for (index, record) in data_records.iter().enumerate() {
        if record.len() != header.len() {
            return Err(CsvError::RaggedRow {
                record: index + 2,
                found: record.len(),
                expected: header.len(),
            });
        }
        let values = record
            .iter()
            .map(|cell| match cell {
                Some(text) => connection_panel::sql_string_literal(text),
                None => "NULL".to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        value_rows.push(format!("({values})"));
    }
    Ok(Some(format!(
        "INSERT INTO {table_sql} ({}) VALUES\n    {};",
        csv_column_list(header),
        value_rows.join(",\n    ")
    )))
}

/// Import CSV data from the clipboard and execute the INSERT statements directly.
/// Reads the target table name from the editor selection.
fn import_csv_execute_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(clipboard) = cx.read_from_clipboard() else {
        tracing::warn!("ImportCsvExecute: clipboard is empty");
        return;
    };
    let Some(text) = clipboard.text() else {
        tracing::warn!("ImportCsvExecute: clipboard has no text content");
        return;
    };
    if text.trim().is_empty() {
        tracing::warn!("ImportCsvExecute: clipboard text is empty");
        return;
    }

    // Read table name from editor selection
    let table_name = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx))
        .and_then(|editor| get_sql_from_editor(&editor, cx))
        .unwrap_or_else(|| "your_table".to_string());
    let table_name = table_name.trim().to_string();
    let Some(table_sql) = connection_panel::qualified_name_sql(&table_name) else {
        show_result_message(
            workspace,
            "Select a table name on one line to import into",
            window,
            cx,
        );
        return;
    };

    let parsed = parse_csv_records(&text, csv_delimiter(&text))
        .and_then(|records| csv_insert_statement(&table_sql, &records));
    let statements = match parsed {
        Ok(Some(statement)) => vec![statement],
        Ok(None) => return,
        Err(error) => {
            show_result_message(workspace, &error.to_string(), window, cx);
            return;
        }
    };

    let active_editor = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx));
    let target = match resolve_editor_target(
        workspace,
        active_editor.as_ref(),
        import_csv_execute_action,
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
    let environment = target.environment;

    workspace.open_panel::<ResultPanel>(window, cx);
    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };
    let confirmed_statements = statements.clone();
    run_with_confirmation(&statements, environment, false, window, cx, move |app| {
        result_panel.update(app, |panel, cx| {
            panel.run_statements(confirmed_statements, session, runtime, None, cx);
        });
    });
}

/// Generate a SELECT query with JOINs based on foreign keys from the schema tree.
fn snippet_select_join_action(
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
fn snippet_group_summary_action(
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
fn health_check_action(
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
fn copy_qualified_name_action(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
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
fn generate_grant_action(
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
fn grant_template(table_sql: &str) -> String {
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
fn admin_commands_action(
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

/// Detect DATABASE_URL from .env files in the current working directory and open the connection
/// form prefilled with it. Nothing is connected.
fn detect_env_database_action(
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

    let env_files = [".env", ".env.local", ".env.development", ".env.production"];
    let db_keys = [
        "DATABASE_URL",
        "DB_URL",
        "POSTGRES_URL",
        "PG_URL",
        "POSTGRESQL_URL",
    ];

    let mut database_urls: Vec<(String, String, String)> = Vec::new();

    for env_file in &env_files {
        let env_path = cwd.join(env_file);
        if let Ok(content) = std::fs::read_to_string(&env_path) {
            for line in content.lines() {
                let line = line.trim();
                if line.starts_with('#') || line.is_empty() {
                    continue;
                }

                for key in &db_keys {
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
    }

    if database_urls.is_empty() {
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
    }

    let (file, key, url) = &database_urls[0];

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
fn set_timeout_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn statement_timeout_value(input: &str) -> Option<String> {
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
fn lint_sql_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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

/// Run EXPLAIN ANALYZE on two queries separated by `---` and show both plans
/// side by side for comparison.
fn compare_explain_action(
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

const MULTI_EXCERPT_RUN_MESSAGE: &str = "Open the SQL file in a single editor to run it";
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
fn explain_query_ai_action(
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

/// Detect migration files in the project and display them in the result panel.
fn detect_migrations_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let cwd = std::env::current_dir().unwrap_or_default();

    // Check common migration directories
    let migration_dirs = [
        "migrations",
        "db/migrations",
        "db/migrate",
        "prisma/migrations",
        "alembic/versions",
        "flyway/sql",
        "src/migrations",
        "database/migrations",
    ];

    let mut found_migrations = Vec::new();

    for dir in &migration_dirs {
        let path = cwd.join(dir);
        if path.is_dir()
            && let Ok(entries) = std::fs::read_dir(&path)
        {
            let mut files: Vec<String> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| {
                    n.ends_with(".sql")
                        || n.ends_with(".py")
                        || n.ends_with(".rb")
                        || n.ends_with(".ts")
                        || n.ends_with(".js")
                })
                .collect();
            files.sort();

            for file in &files {
                found_migrations.push(format!("{}/{}", dir, file));
            }
        }
    }

    if found_migrations.is_empty() {
        if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
            workspace.open_panel::<ResultPanel>(window, cx);
            result_panel.update(cx, |panel, cx| {
                panel.show_ddl(
                    format!(
                        "No migration files found.\n\n\
                         Searched directories:\n{}\n\n\
                         Project root: {}",
                        migration_dirs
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
        .iter()
        .map(|f| vec![pgblade_core::result::CellValue::Text(f.clone())])
        .collect();

    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| panel.show_results(columns, rows, cx));
    }
}

/// Generate a timestamped migration SQL template and insert it into the active editor.
fn generate_migration_action(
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

const PERFORMANCE_ITERATIONS: usize = 3;
const PERFORMANCE_PAGE_SIZE: usize = 500;
const PERFORMANCE_SINGLE_STATEMENT_MESSAGE: &str =
    "Performance analysis needs exactly one statement. Place the cursor on it or select it.";
const PERFORMANCE_READ_ONLY_MESSAGE: &str = "Performance analysis only runs read-only queries";
const PERFORMANCE_BUSY_MESSAGE: &str =
    "Finish or close the current result before analyzing performance";

/// One timed execution of the analyzed query on the user connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PerformanceSample {
    elapsed_micros: u128,
    rows_returned: usize,
    has_more: bool,
}

/// The single statement to analyze. The analysis executes it several times, so anything
/// that is not a read-only query is refused.
fn performance_statement(statements: &[String]) -> Result<&str, &'static str> {
    let [statement] = statements else {
        return Err(PERFORMANCE_SINGLE_STATEMENT_MESSAGE);
    };
    if classify_sql(statement) != QueryClassification::Read {
        return Err(PERFORMANCE_READ_ONLY_MESSAGE);
    }
    Ok(statement.as_str())
}

/// Run the current query multiple times and present a performance analysis report.
fn analyze_query_performance_action(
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

fn performance_confirmation_reason(iterations: usize) -> String {
    format!(
        "Performance analysis runs this query {iterations} times. Functions with side effects will run each time."
    )
}

fn performance_report(sql: &str, samples: &[PerformanceSample]) -> String {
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
fn generate_data_profile_action(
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

// ---------------------------------------------------------------------------
// Server Administration Actions
// ---------------------------------------------------------------------------

/// Insert a CREATE ROLE template into the active editor.
fn create_role_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let sql = "-- Create a new role\n\
        CREATE ROLE role_name WITH\n\
        \tLOGIN\n\
        \tPASSWORD 'secure_password'\n\
        \tCONNECTION LIMIT 10\n\
        \tVALID UNTIL '2027-01-01'\n\
        \tIN ROLE parent_role;\n\n\
        -- Common role options:\n\
        -- SUPERUSER | NOSUPERUSER\n\
        -- CREATEDB | NOCREATEDB\n\
        -- CREATEROLE | NOCREATEROLE\n\
        -- INHERIT | NOINHERIT\n\
        -- REPLICATION | NOREPLICATION\n\
        -- BYPASSRLS | NOBYPASSRLS";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert an ALTER ROLE template for the selected role name.
fn alter_role_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(selected) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let role = selected.trim();
    let role_sql = connection_panel::quoted_identifier(role);

    let sql = format!(
        "-- Alter role {role_sql}\n\
         ALTER ROLE {role_sql} WITH PASSWORD 'new_password';\n\
         ALTER ROLE {role_sql} WITH CONNECTION LIMIT 20;\n\
         ALTER ROLE {role_sql} WITH VALID UNTIL '2027-12-31';\n\n\
         -- Grant/revoke capabilities\n\
         ALTER ROLE {role_sql} CREATEDB;\n\
         ALTER ROLE {role_sql} NOCREATEDB;\n\
         ALTER ROLE {role_sql} CREATEROLE;\n\
         ALTER ROLE {role_sql} NOCREATEROLE;\n\n\
         -- Rename\n\
         ALTER ROLE {role_sql} RENAME TO new_name;\n\n\
         -- Drop (must reassign owned objects first)\n\
         -- REASSIGN OWNED BY {role_sql} TO postgres;\n\
         -- DROP OWNED BY {role_sql};\n\
         -- DROP ROLE {role_sql};"
    );
    insert_into_editor(workspace, &sql, window, cx);
}

/// Show role memberships across all non-system roles.
fn role_memberships_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        r.rolname AS role, \
        m.rolname AS member_of, \
        g.rolname AS granted_by, \
        am.admin_option \
    FROM pg_auth_members am \
    JOIN pg_roles r ON r.oid = am.member \
    JOIN pg_roles m ON m.oid = am.roleid \
    LEFT JOIN pg_roles g ON g.oid = am.grantor \
    WHERE r.rolname NOT LIKE 'pg_%' \
    ORDER BY r.rolname, m.rolname";
    execute_system_query(workspace, "Role memberships", sql, window, cx);
}

/// Show permissions for the selected role on all objects.
fn role_permissions_action(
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
    let role = connection_panel::sql_string_literal(selected.trim());

    let sql = format!(
        "SELECT \
            table_schema AS schema, \
            table_name AS object, \
            string_agg(privilege_type, ', ' ORDER BY privilege_type) AS privileges \
        FROM information_schema.table_privileges \
        WHERE grantee = {role} \
        GROUP BY table_schema, table_name \
        ORDER BY table_schema, table_name"
    );
    run_metadata_for_editor(
        workspace,
        &editor,
        &sql,
        role_permissions_action,
        window,
        cx,
    );
}

/// Insert a CREATE DATABASE template into the active editor.
fn create_database_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "-- Create a new database\n\
        CREATE DATABASE new_database\n\
        \tWITH\n\
        \tOWNER = postgres\n\
        \tENCODING = 'UTF8'\n\
        \tLC_COLLATE = 'en_US.UTF-8'\n\
        \tLC_CTYPE = 'en_US.UTF-8'\n\
        \tTEMPLATE = template0\n\
        \tCONNECTION LIMIT = -1;\n\n\
        -- Add comment\n\
        COMMENT ON DATABASE new_database IS 'Description here';";
    insert_into_editor(workspace, sql, window, cx);
}

/// Show database activity summary from pg_stat_database.
fn database_activity_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        datname AS database, \
        numbackends AS connections, \
        xact_commit AS commits, \
        xact_rollback AS rollbacks, \
        blks_read AS disk_reads, \
        blks_hit AS cache_hits, \
        CASE WHEN blks_read + blks_hit > 0 \
            THEN round(100.0 * blks_hit / (blks_read + blks_hit), 2) \
            ELSE 0 END AS cache_hit_pct, \
        tup_returned AS rows_returned, \
        tup_fetched AS rows_fetched, \
        tup_inserted AS rows_inserted, \
        tup_updated AS rows_updated, \
        tup_deleted AS rows_deleted, \
        conflicts, \
        deadlocks, \
        temp_files, \
        pg_size_pretty(temp_bytes) AS temp_bytes, \
        stats_reset \
    FROM pg_stat_database \
    WHERE datname NOT LIKE 'template%' \
    ORDER BY numbackends DESC";
    execute_system_query(workspace, "Database activity", sql, window, cx);
}

/// Insert a CREATE SCHEMA template into the active editor.
fn create_schema_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "-- Create a new schema\n\
        CREATE SCHEMA IF NOT EXISTS schema_name\n\
        \tAUTHORIZATION owner_role;\n\n\
        -- Set default privileges for the schema\n\
        ALTER DEFAULT PRIVILEGES IN SCHEMA schema_name\n\
        \tGRANT SELECT ON TABLES TO read_role;\n\
        ALTER DEFAULT PRIVILEGES IN SCHEMA schema_name\n\
        \tGRANT INSERT, UPDATE, DELETE ON TABLES TO write_role;\n\
        ALTER DEFAULT PRIVILEGES IN SCHEMA schema_name\n\
        \tGRANT USAGE ON SEQUENCES TO write_role;\n\n\
        -- Grant usage on the schema\n\
        GRANT USAGE ON SCHEMA schema_name TO read_role;\n\
        GRANT ALL ON SCHEMA schema_name TO write_role;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Show ownership of all user objects (tables, views, sequences).
fn object_ownership_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        n.nspname AS schema, \
        c.relname AS object_name, \
        CASE c.relkind \
            WHEN 'r' THEN 'table' \
            WHEN 'v' THEN 'view' \
            WHEN 'm' THEN 'materialized view' \
            WHEN 'S' THEN 'sequence' \
            WHEN 'i' THEN 'index' \
        END AS type, \
        pg_catalog.pg_get_userbyid(c.relowner) AS owner \
    FROM pg_catalog.pg_class c \
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
        AND c.relkind IN ('r', 'v', 'm', 'S') \
    ORDER BY n.nspname, c.relkind, c.relname";
    execute_system_query(workspace, "Object ownership", sql, window, cx);
}

/// Insert a REASSIGN OWNED / transfer ownership template for the selected role.
fn transfer_ownership_action(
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
    let role = selected.trim();
    let role_sql = connection_panel::quoted_identifier(role);

    let sql = format!(
        "-- Transfer all objects owned by {role_sql}\n\n\
         -- Reassign all objects to a new owner\n\
         REASSIGN OWNED BY {role_sql} TO new_owner;\n\n\
         -- Or transfer specific objects:\n\
         -- ALTER TABLE table_name OWNER TO new_owner;\n\
         -- ALTER VIEW view_name OWNER TO new_owner;\n\
         -- ALTER SEQUENCE seq_name OWNER TO new_owner;\n\
         -- ALTER FUNCTION func_name() OWNER TO new_owner;\n\
         -- ALTER SCHEMA schema_name OWNER TO new_owner;\n\
         -- ALTER DATABASE db_name OWNER TO new_owner;"
    );
    insert_into_editor(workspace, &sql, window, cx);
}

/// Insert a Row Level Security template for the selected table.
fn rls_template_action(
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
fn view_policies_action(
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
fn security_audit_action(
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
fn generate_pgdump_action(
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
fn table_maintenance_action(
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
fn connection_age_action(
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
fn checkpoint_stats_action(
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
fn io_stats_action(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
fn view_hba_rules_action(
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
fn config_files_action(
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

/// Generate common index patterns for a table name selected in the editor.
fn generate_index_patterns_action(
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
fn index_pattern_template(table_sql: &str, table_short: &str) -> String {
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
fn generate_crud_action(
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
fn crud_templates(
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
fn view_event_triggers_action(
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
fn view_publications_action(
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
fn view_subscriptions_action(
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
fn generate_connection_strings_action(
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
fn partition_object_sql(table_parts: &[String], suffix: &str) -> String {
    let mut parts = table_parts.to_vec();
    if let Some(last) = parts.last_mut() {
        last.push_str(suffix);
    }
    connection_panel::join_quoted_parts(&parts)
}

/// Generate partition management templates for a table name selected in the editor.
fn partition_template_action(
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
