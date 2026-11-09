use super::ConnectionPanel;
use super::sql::{
    create_index_template_sql, insert_template_sql, qualified_table_name, select_preview_sql,
    update_template_sql,
};
use crate::ResultPanel;
use crate::export::{ExportFormat, project_root_directory};
use crate::result_panel::ExportJob;
use crate::table_data_editor::{EditorSource, TableMeta, TableTarget, open_table_data_editor};
use editor::Editor;
use gpui::*;
use pgblade_core::connection::{ConnectionId, Environment};

impl ConnectionPanel {
    /// What a table's data editor reads from this panel's connection for `connection_id`. None
    /// while that connection is not open.
    pub(crate) fn data_editor_source(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
    ) -> Option<EditorSource> {
        let session = self.session(connection_id)?;
        Some(EditorSource {
            target: TableTarget {
                connection_id,
                schema: schema.to_string(),
                table: table.to_string(),
            },
            connection_name: self.connection_name(connection_id),
            // An unknown environment is treated as production, so saves always confirm.
            environment: self
                .environment(connection_id)
                .unwrap_or(Environment::Production),
            session,
            runtime: self.runtime(),
            meta: TableMeta::for_table(self.schema_tree(connection_id), schema, table),
        })
    }

    /// Opens the data editor for a table on `connection_id`, or focuses the one already open.
    pub(crate) fn open_data_editor(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(source) = self.data_editor_source(connection_id, schema, table) else {
            return;
        };
        let panel = cx.entity();
        workspace.update(cx, |workspace, cx| {
            open_table_data_editor(workspace, source, Some(panel), window, cx);
        });
    }

    /// Opens the structure view for a table on `connection_id`, or focuses the one already open.
    pub(crate) fn open_structure_view(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(source) = self.structure_source(connection_id, schema, table) else {
            return;
        };
        let panel = cx.entity();
        workspace.update(cx, |workspace, cx| {
            crate::structure_view::open_structure_view(workspace, source, Some(panel), window, cx);
        });
    }

    /// Generate a SELECT statement for a table and insert it into the active editor.
    pub(super) fn generate_select(
        &self,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = select_preview_sql(schema, table);

        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                if let Some(active_item) = workspace.active_item(cx)
                    && let Some(editor) = active_item.act_as::<Editor>(cx)
                {
                    editor.update(cx, |editor, cx| {
                        let text = editor.text(cx);
                        let insert_text = if text.is_empty() {
                            sql
                        } else {
                            format!("\n\n{sql}")
                        };
                        editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
                        editor.insert(&insert_text, window, cx);
                    });
                }
            });
        }
    }

    /// Generate an INSERT statement template for a table and insert it into the active editor.
    pub(super) fn generate_insert(
        &self,
        schema: &str,
        table: &str,
        columns: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = insert_template_sql(schema, table, columns);
        self.insert_sql_into_editor(&sql, window, cx);
    }

    /// Generate an UPDATE statement template for a table and insert it into the active editor.
    pub(super) fn generate_update(
        &self,
        schema: &str,
        table: &str,
        columns: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = update_template_sql(schema, table, columns);
        self.insert_sql_into_editor(&sql, window, cx);
    }

    /// Generate a CREATE INDEX template for a table and insert it into the active editor.
    pub(super) fn generate_create_index(
        &self,
        schema: &str,
        table: &str,
        columns: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = create_index_template_sql(schema, table, columns);
        self.insert_sql_into_editor(&sql, window, cx);
    }

    /// Insert SQL text into the active editor at the end.
    pub(super) fn insert_sql_into_editor(
        &self,
        sql: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(workspace) = self.workspace.upgrade() {
            let sql = sql.to_string();
            workspace.update(cx, |workspace, cx| {
                if let Some(active_item) = workspace.active_item(cx)
                    && let Some(editor) = active_item.act_as::<Editor>(cx)
                {
                    editor.update(cx, |editor, cx| {
                        let text = editor.text(cx);
                        let prefix = if text.is_empty() { "" } else { "\n\n" };
                        editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
                        editor.insert(&format!("{prefix}{sql}"), window, cx);
                    });
                }
            });
        }
    }

    /// The result tab label for an admin action on the active connection.
    pub(super) fn admin_result_label(&self, title: &str) -> Option<String> {
        let connection_id = self.active_connection_id()?;
        Some(crate::metadata_result_label(
            title,
            &self.connection_name(connection_id),
        ))
    }

    /// Run a catalog or admin query on the active connection and show it in the result panel.
    pub(super) fn execute_metadata_in_result_panel(
        &self,
        sql: &str,
        label: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection_id) = self.active_connection_id() else {
            return;
        };
        self.execute_metadata_on_connection(connection_id, sql, label, window, cx);
    }

    /// Exports every row of a table through the save dialog, on the table's connection.
    pub(super) fn export_table(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let job = ExportJob {
            session,
            runtime: self.runtime.clone(),
            sql: format!("SELECT * FROM {}", qualified_table_name(schema, table)),
            format,
            source_table: Some((schema.to_string(), table.to_string())),
            directory: project_root_directory(workspace.read(cx).project(), cx),
        };
        workspace.update(cx, |workspace, cx| {
            workspace.open_panel::<ResultPanel>(window, cx);
            if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                result_panel.update(cx, |panel, cx| panel.start_export(job, cx));
            }
        });
    }

    /// Run a catalog or admin query on the given connection and show it in the result panel.
    pub(super) fn execute_metadata_on_connection(
        &self,
        connection_id: ConnectionId,
        sql: &str,
        label: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        let runtime = self.runtime.clone();
        let sql = sql.to_string();
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.open_panel::<ResultPanel>(window, cx);
                if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                    result_panel.update(cx, |panel, cx| {
                        panel.run_metadata_query(sql, label, session, runtime, cx);
                    });
                }
            });
        }
    }

    /// Run a write action on the given connection. The statement goes through the same
    /// confirmation prompt as the run commands, using that connection's environment.
    pub(super) fn run_write_action(
        &self,
        connection_id: ConnectionId,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let runtime = self.runtime.clone();
        let environment = self
            .environment(connection_id)
            .unwrap_or(Environment::Production);

        let result_panel = workspace.update(cx, |workspace, cx| {
            workspace.open_panel::<ResultPanel>(window, cx);
            workspace.panel::<ResultPanel>(cx)
        });
        let Some(result_panel) = result_panel else {
            return;
        };

        let statements = vec![sql];
        let confirmed_statements = statements.clone();
        crate::run_with_confirmation(&statements, environment, false, window, cx, move |app| {
            result_panel.update(app, |panel, cx| {
                panel.run_statements(confirmed_statements, session, runtime, None, cx);
            });
        });
    }

    /// Run SELECT COUNT(*) for a table and show the result.
    pub(super) fn count_table(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!(
            "SELECT COUNT(*) AS row_count FROM {}",
            qualified_table_name(schema, table)
        );
        self.execute_metadata_on_connection(connection_id, &sql, None, window, cx);
    }

    /// Run TRUNCATE TABLE for a table.
    pub(super) fn truncate_table(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!("TRUNCATE TABLE {}", qualified_table_name(schema, table));
        self.run_write_action(connection_id, sql, window, cx);
    }

    /// Run ANALYZE for a table (VACUUM cannot run inside a transaction).
    pub(super) fn vacuum_table(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!("ANALYZE {}", qualified_table_name(schema, table));
        self.run_write_action(connection_id, sql, window, cx);
    }

    /// Refresh a materialized view.
    pub(super) fn refresh_materialized_view(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!(
            "REFRESH MATERIALIZED VIEW {}",
            qualified_table_name(schema, name)
        );
        self.run_write_action(connection_id, sql, window, cx);
    }
}
