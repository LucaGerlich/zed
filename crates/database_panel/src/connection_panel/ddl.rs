use super::ConnectionPanel;
use super::sql::{
    index_method_sql, qualified_table_name, quoted_identifier, sql_string_literal, table_ddl,
};
use crate::ResultPanel;
use crate::navigator_key::NodeKey;
use crate::object_search::{ObjectAction, ObjectKind};
use gpui::*;
use pgblade_core::connection::ConnectionId;
use pgblade_core::schema::{TableEntry, TableKind};

impl ConnectionPanel {
    /// The CREATE statement for a table, view, or materialized view of `connection_id`, from
    /// that connection's schema tree.
    pub(crate) fn table_ddl(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
    ) -> Option<String> {
        table_ddl(self.schema_tree(connection_id)?, schema, table)
    }

    /// Show DDL for a table of `connection_id`. Each connection has its own schema tree, so
    /// the object's own connection is used rather than the active one.
    pub(super) fn show_ddl(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ddl) = self.table_ddl(connection_id, schema, table) else {
            return;
        };

        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.open_panel::<ResultPanel>(window, cx);
                if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                    result_panel.update(cx, |panel, cx| {
                        panel.show_ddl(ddl, cx);
                    });
                }
            });
        }
    }

    /// Show the SQL definition of a view or materialized view.
    pub(super) fn show_view_definition(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        view_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let safe_schema = sql_string_literal(schema);
        let safe_name = sql_string_literal(view_name);
        let sql = format!(
            "SELECT definition FROM pg_views WHERE schemaname = {safe_schema} AND viewname = {safe_name} \
             UNION ALL \
             SELECT definition FROM pg_matviews WHERE schemaname = {safe_schema} AND matviewname = {safe_name}"
        );
        self.execute_metadata_on_connection(connection_id, &sql, None, window, cx);
    }

    /// Shows the source of one overload. The identity arguments select it, because overloads
    /// share a name.
    pub(crate) fn show_function_source(
        &self,
        connection_id: ConnectionId,
        func_name: &str,
        schema: &str,
        arguments: &str,
        cx: &mut Context<Self>,
    ) {
        let sql =
            pgblade_postgres::introspection::function_definition_sql(schema, func_name, arguments);
        let subject = format!("the source of {schema}.{func_name}({arguments})");
        let header = format!(
            "-- Function: {schema}.{func_name}({arguments})\n\
             -- Edit below and execute with Cmd+Enter to update\n\n"
        );
        self.show_definition(connection_id, sql, subject, header, cx);
    }

    /// Runs the action chosen in the database object search. Each action names its own
    /// connection, so a search across databases never acts on the active one by accident.
    pub(crate) fn perform_object_action(
        &mut self,
        action: ObjectAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ObjectAction::OpenData {
                connection_id,
                schema,
                name,
            } => self.open_data_editor(connection_id, &schema, &name, window, cx),
            ObjectAction::ShowSource {
                connection_id,
                schema,
                name,
                arguments,
            } => self.show_function_source(connection_id, &name, &schema, &arguments, cx),
            ObjectAction::ShowDdl {
                connection_id,
                schema,
                name,
            } => self.show_sequence_ddl(connection_id, &schema, &name, cx),
            ObjectAction::Reveal {
                connection_id,
                schema,
                kind,
            } => self.reveal_object(connection_id, &schema, kind, cx),
        }
    }

    /// Sequence DDL is read from the connection's own catalog, so it works for any open
    /// connection, not only the active one.
    pub(crate) fn show_sequence_ddl(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let sql = format!(
            "SELECT format('CREATE SEQUENCE %I.%I AS %s START WITH %s INCREMENT BY %s \
             MINVALUE %s MAXVALUE %s CACHE %s%s;', schemaname, sequencename, data_type, \
             start_value, increment_by, min_value, max_value, cache_size, \
             CASE WHEN cycle THEN ' CYCLE' ELSE '' END) AS definition \
             FROM pg_sequences WHERE schemaname = {} AND sequencename = {}",
            sql_string_literal(schema),
            sql_string_literal(name),
        );
        let subject = format!("the DDL of sequence {schema}.{name}");
        self.show_definition(connection_id, sql, subject, String::new(), cx);
    }

    /// Runs a definition query on `connection_id` and shows the text in the result panel.
    /// Every failure is reported to the user, not only logged.
    pub(super) fn show_definition(
        &self,
        connection_id: ConnectionId,
        sql: String,
        subject: String,
        header: String,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            self.notify_failure(
                format!("Could not load {subject}: the connection is not open."),
                cx,
            );
            return;
        };
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .spawn(async move { session.execute(&sql).await })
                .await;
            let outcome = match result {
                Ok(Ok(result_set)) => match result_set.rows.first().and_then(|row| row.first()) {
                    Some(cell) => Ok(format!("{header}{}", cell.display())),
                    None => Err(format!("No definition was returned for {subject}.")),
                },
                Ok(Err(error)) => Err(format!("Could not load {subject}: {error}")),
                Err(error) => Err(format!("Could not load {subject}: {error}")),
            };
            this.update(&mut *cx, |panel, cx| match outcome {
                Ok(ddl) => panel.show_in_result_panel(ddl, cx),
                Err(message) => panel.notify_failure(message, cx),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn show_in_result_panel(&self, ddl: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            tracing::error!("workspace closed before the definition could be shown");
            return;
        };
        workspace.update(cx, |workspace, cx| {
            match workspace.panel::<ResultPanel>(cx) {
                Some(result_panel) => {
                    result_panel.update(cx, |panel, cx| panel.show_ddl(ddl, cx));
                }
                None => {
                    workspace.show_toast(
                        workspace::Toast::new(
                            workspace::notifications::NotificationId::unique::<Self>(),
                            "The result panel is not available to show this definition."
                                .to_string(),
                        ),
                        cx,
                    );
                }
            }
        });
    }

    /// Logs a failure and shows it in a workspace toast.
    pub(super) fn notify_failure(&self, message: String, cx: &mut Context<Self>) {
        tracing::error!("{message}");
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.show_toast(
                    workspace::Toast::new(
                        workspace::notifications::NotificationId::unique::<Self>(),
                        message,
                    ),
                    cx,
                );
            });
        }
    }

    /// Makes `connection_id` the active connection and expands its navigator path down to the
    /// category of `kind`. The navigator has no row selection, so expanding is the reveal.
    pub(super) fn reveal_object(
        &mut self,
        connection_id: ConnectionId,
        schema: &str,
        kind: ObjectKind,
        cx: &mut Context<Self>,
    ) {
        self.select_connection(connection_id, cx);
        self.expanded_nodes
            .insert(NodeKey::Connection(connection_id));
        self.expanded_nodes.insert(NodeKey::Database(connection_id));
        self.expanded_nodes.insert(NodeKey::Schema {
            connection: connection_id,
            schema: schema.to_string(),
        });
        self.expanded_nodes.insert(NodeKey::Category {
            connection: connection_id,
            schema: schema.to_string(),
            category: kind.category(),
        });
        cx.notify();
    }

    /// Show the source code of a trigger as DDL in the result panel.
    pub(super) fn show_trigger_source(
        &self,
        connection_id: ConnectionId,
        trigger_name: &str,
        table_name: &str,
        schema: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        let runtime = self.runtime.clone();
        let safe_trigger = sql_string_literal(trigger_name);
        let safe_table = sql_string_literal(table_name);
        let safe_schema = sql_string_literal(schema);
        let sql = format!(
            "SELECT pg_get_triggerdef(t.oid, true) AS definition \
             FROM pg_trigger t \
             JOIN pg_class c ON c.oid = t.tgrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE t.tgname = {safe_trigger} \
             AND c.relname = {safe_table} \
             AND n.nspname = {safe_schema}"
        );
        let trigger_display = format!("{schema}.{table_name}.{trigger_name}");

        cx.spawn(async move |this, cx| {
            let result = runtime
                .spawn(async move { session.execute(&sql).await })
                .await;

            match result {
                Ok(Ok(result_set)) => {
                    let definition = result_set
                        .rows
                        .first()
                        .and_then(|row| row.first())
                        .map(|cell| cell.display())
                        .unwrap_or_else(|| {
                            format!("-- Could not fetch definition for {trigger_display}")
                        });

                    let ddl = format!(
                        "-- Trigger: {trigger_display}\n\
                         -- Edit below and execute with Cmd+Enter to update\n\n\
                         {definition}"
                    );

                    this.update(&mut *cx, |panel, cx| {
                        if let Some(workspace) = panel.workspace.upgrade() {
                            workspace.update(cx, |workspace, cx| {
                                if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                                    result_panel.update(cx, |rpanel, cx| {
                                        rpanel.show_ddl(ddl, cx);
                                    });
                                }
                            });
                        }
                    })
                    .ok();
                }
                Ok(Err(e)) => {
                    tracing::error!("failed to fetch trigger source: {e}");
                }
                Err(e) => {
                    tracing::error!("runtime error fetching trigger source: {e}");
                }
            }
        })
        .detach();
    }

    /// Generate CREATE TABLE DDL from introspected schema information.
    pub fn generate_ddl(table: &TableEntry) -> String {
        let kind_keyword = match table.info.kind {
            TableKind::View => "VIEW",
            TableKind::MaterializedView => "MATERIALIZED VIEW",
            TableKind::Table => "TABLE",
        };

        if matches!(
            table.info.kind,
            TableKind::View | TableKind::MaterializedView
        ) {
            // For views we don't have the SELECT definition, show a placeholder. The name stays out
            // of the comment line, where a newline in it would turn the rest into live SQL.
            return format!(
                "-- DDL for {kind_keyword} (view definition not available via introspection)\n\
                 CREATE {kind_keyword} {qualified} AS\n  SELECT ...;\n",
                qualified = qualified_table_name(&table.info.schema, &table.info.name),
            );
        }

        let mut ddl = format!(
            "CREATE TABLE {} (\n",
            qualified_table_name(&table.info.schema, &table.info.name)
        );

        let col_count = table.columns.len();
        for (i, col) in table.columns.iter().enumerate() {
            let not_null = if col.nullable { "" } else { " NOT NULL" };
            let default = col
                .default_value
                .as_ref()
                .map(|d| format!(" DEFAULT {d}"))
                .unwrap_or_default();
            let trailing_comma = if i + 1 < col_count { "," } else { "" };
            ddl.push_str(&format!(
                "    {} {}{}{}{}\n",
                quoted_identifier(&col.name),
                col.data_type,
                not_null,
                default,
                trailing_comma
            ));
        }

        // Primary key constraint
        let pk_cols: Vec<&str> = table
            .columns
            .iter()
            .filter(|c| c.is_primary_key)
            .map(|c| c.name.as_str())
            .collect();
        if !pk_cols.is_empty() {
            let pk_list = pk_cols
                .iter()
                .map(|c| quoted_identifier(c))
                .collect::<Vec<_>>()
                .join(", ");
            // Add comma after last column if we have a PK
            if col_count > 0 {
                // Replace last newline to add comma
                if ddl.ends_with('\n') {
                    ddl.pop();
                    // Find and replace the last non-comma character before newline
                    if !ddl.ends_with(',') {
                        ddl.push(',');
                    }
                    ddl.push('\n');
                }
            }
            ddl.push_str(&format!(
                "    CONSTRAINT {} PRIMARY KEY ({})\n",
                quoted_identifier(&format!("{}_pkey", table.info.name)),
                pk_list
            ));
        }

        ddl.push_str(");\n");

        // Indexes (non-PK)
        for idx in &table.indexes {
            let unique = if idx.is_unique { "UNIQUE " } else { "" };
            let cols = idx
                .columns
                .iter()
                .map(|c| quoted_identifier(c))
                .collect::<Vec<_>>()
                .join(", ");
            ddl.push_str(&format!(
                "\nCREATE {}INDEX {} ON {} USING {} ({});",
                unique,
                quoted_identifier(&idx.name),
                qualified_table_name(&table.info.schema, &table.info.name),
                index_method_sql(&idx.index_type),
                cols
            ));
        }

        if !table.indexes.is_empty() {
            ddl.push('\n');
        }

        ddl
    }
}
