use crate::{
    ActiveQueries, AdminCommands, AlterRole, AnalyzePerformance, AutovacuumStatus, CacheHitRatio,
    CancelQuery, CheckpointStats, ColumnStats, CommitTransaction, CompareExplain, CompareSchemas,
    ConfigFiles, ConnectionAge, ConnectionLimits, ConnectionPanel, ConnectionStats,
    CopyQualifiedName, CreateDatabase, CreateFunction, CreateRole, CreateSchema, CreateTrigger,
    DatabaseActivity, DatabaseInfo, DetectEnvDatabase, DetectMigrations, Disconnect, DumpSchema,
    DuplicateIndexes, ERDiagram, ExecuteQuery, ExecuteScript, Explain, ExplainAnalyze,
    ExplainQueryAI, FormatSql, GenerateAlterTable, GenerateConnectionStrings, GenerateCrud,
    GenerateDataProfile, GenerateGrant, GenerateIndexPatterns, GenerateMigration, GeneratePgDump,
    GoToDatabaseObject, HealthCheck, ImportCsv, ImportCsvExecute, IndexUsage, IoStats, KillBackend,
    LintSql, MaintenanceRecommendations, MissingIndexes, ObjectOwnership, PartitionTemplate,
    RefreshSchema, ResultPanel, RlsTemplate, RoleMemberships, RolePermissions, RollbackTransaction,
    RunMode, SaveBookmark, SearchDatabaseObjects, SearchObjects, SecurityAudit, SequenceValues,
    SetTimeout, ShowShortcuts, SlowQueries, SnippetCte, SnippetGroupSummary, SnippetJsonQuery,
    SnippetLateralJoin, SnippetPivot, SnippetRecursiveCte, SnippetSelectJoin, SnippetUpsert,
    SnippetWindowFunction, SqlComplete, StatStatements, TableAccessStats, TableBloat,
    TableMaintenance, TableSizes, TableStructure, ToggleAutoCommit, TransferOwnership,
    UnusedIndexes, VacuumProgress, ViewBookmarks, ViewCell, ViewComments, ViewDefinition,
    ViewDependencies, ViewEventTriggers, ViewExtensions, ViewForeignTables, ViewHbaRules,
    ViewHistory, ViewLocks, ViewPartitions, ViewPolicies, ViewPrivileges, ViewPublications,
    ViewReplication, ViewRoles, ViewSessions, ViewSettings, ViewSubscriptions, ViewTablespaces,
    WalStatus, active_queries_action, admin_commands_action, alter_role_action,
    analyze_query_performance_action, autovacuum_status_action, cache_hit_ratio_action,
    cell_viewer, checkpoint_stats_action, column_stats_action, compare_explain_action,
    compare_schemas_action, config_files_action, connection_age_action, connection_limits_action,
    connection_stats_action, copy_qualified_name_action, create_database_action,
    create_function_action, create_role_action, create_schema_action, create_trigger_action,
    database_activity_action, database_info_action, detect_env_database_action,
    detect_migrations_action, dump_schema_action, duplicate_indexes_action, editor_connection,
    er_diagram_action, execute_query_action, explain_analyze_action, explain_estimate_action,
    explain_query_ai_action, format_sql_action, generate_alter_table_action,
    generate_connection_strings_action, generate_crud_action, generate_data_profile_action,
    generate_grant_action, generate_index_patterns_action, generate_migration_action,
    generate_pgdump_action, go_to_object, health_check_action, import_csv_action,
    import_csv_execute_action, index_usage_action, io_stats_action, kill_backend_action,
    lint_sql_action, maintenance_recommendations_action, missing_indexes_action,
    notify_no_connection, object_ownership_action, object_search, partition_template_action,
    rls_template_action, role_memberships_action, role_permissions_action, save_bookmark_action,
    search_objects_action, security_audit_action, sequence_values_action, set_timeout_action,
    show_shortcuts_action, slow_queries_action, snippet_cte_action, snippet_group_summary_action,
    snippet_json_query_action, snippet_lateral_join_action, snippet_pivot_action,
    snippet_recursive_cte_action, snippet_select_join_action, snippet_upsert_action,
    snippet_window_function_action, sql_complete_action, stat_statements_action, structure_view,
    table_access_stats_action, table_bloat_action, table_maintenance_action, table_sizes_action,
    transfer_ownership_action, unused_indexes_action, vacuum_progress_action,
    view_bookmarks_action, view_comments_action, view_definition_action, view_dependencies_action,
    view_event_triggers_action, view_extensions_action, view_foreign_tables_action,
    view_hba_rules_action, view_history_action, view_locks_action, view_partitions_action,
    view_policies_action, view_privileges_action, view_publications_action,
    view_replication_action, view_roles_action, view_sessions_action, view_settings_action,
    view_subscriptions_action, view_tablespaces_action, wal_status_action,
};
use workspace::Workspace;

pub(crate) fn register_actions(workspace: &mut Workspace) {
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
        structure_view::table_structure_action(workspace, window, cx);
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
}
