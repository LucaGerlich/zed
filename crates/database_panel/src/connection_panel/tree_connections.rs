use super::ConnectionPanel;
use crate::connection_picker::environment_color;
use crate::navigator_key::{NodeKey, Section};
use gpui::*;
use pgblade_core::connection::{ConnectionId, ConnectionProfile};
use pgblade_core::schema::TableEntry;
use ui::prelude::*;
use ui::{
    ButtonStyle, ContextMenu, IconButton, IconName, IconSize, Label, LabelSize, ListItem,
    ListItemSpacing, Tooltip, right_click_menu,
};

impl ConnectionPanel {
    pub(super) fn render_table_entry(
        &self,
        connection_id: ConnectionId,
        table: &TableEntry,
        schema_name: &str,
        depth: usize,
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let relation_key = NodeKey::Relation {
            connection: connection_id,
            schema: schema_name.to_string(),
            name: table.info.name.clone(),
        };
        let col_names: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
        let row_estimate = table
            .info
            .row_estimate
            .map(|r| format!(" (~{})", Self::format_number(r)))
            .unwrap_or_default();
        let label = format!("{}{}", table.info.name, row_estimate);
        rows.push(self.render_table_row(
            &relation_key,
            &label,
            &table.info.name,
            schema_name,
            &col_names,
            table.info.kind,
            depth,
            cx,
        ));
        if self.is_expanded(&relation_key) {
            self.render_table_sections(connection_id, table, schema_name, depth, rows, cx);
        }
    }

    pub(super) fn render_table_sections(
        &self,
        connection_id: ConnectionId,
        table: &TableEntry,
        schema_name: &str,
        depth: usize,
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let table_name = table.info.name.as_str();
        let section_key = |section: Section| NodeKey::Section {
            connection: connection_id,
            schema: schema_name.to_string(),
            relation: table_name.to_string(),
            section,
        };
        let object_key = |path: &[&str]| NodeKey::Object {
            connection: connection_id,
            path: path.iter().map(|part| part.to_string()).collect(),
        };

        let columns_key = section_key(Section::Columns);
        rows.push(self.render_tree_row(
            &columns_key,
            &format!("Columns ({})", table.columns.len()),
            depth + 1,
            !table.columns.is_empty(),
            Some(IconName::ListTree),
            cx,
        ));
        if self.is_expanded(&columns_key) {
            for col in &table.columns {
                let col_icon = if col.is_primary_key {
                    IconName::Lock
                } else {
                    IconName::Dash
                };
                let null = if col.nullable { "?" } else { "" };
                rows.push(self.render_tree_row(
                    &object_key(&["column", schema_name, table_name, col.name.as_str()]),
                    &format!("{} ({}){null}", col.name, col.data_type),
                    depth + 2,
                    false,
                    Some(col_icon),
                    cx,
                ));
            }
        }

        let constraints_key = section_key(Section::Constraints);
        rows.push(self.render_tree_row(
            &constraints_key,
            &format!("Constraints ({})", table.constraints.len()),
            depth + 1,
            !table.constraints.is_empty(),
            Some(IconName::Lock),
            cx,
        ));
        if self.is_expanded(&constraints_key) {
            for constraint in &table.constraints {
                rows.push(self.render_tree_row(
                    &object_key(&[
                        "constraint",
                        schema_name,
                        table_name,
                        constraint.name.as_str(),
                    ]),
                    &format!("{} ({})", constraint.name, constraint.kind.label()),
                    depth + 2,
                    false,
                    Some(IconName::Lock),
                    cx,
                ));
            }
        }

        let fk_key = section_key(Section::ForeignKeys);
        rows.push(self.render_tree_row(
            &fk_key,
            &format!("Foreign Keys ({})", table.foreign_keys.len()),
            depth + 1,
            !table.foreign_keys.is_empty(),
            Some(IconName::Link),
            cx,
        ));
        if self.is_expanded(&fk_key) {
            for fk in &table.foreign_keys {
                rows.push(self.render_tree_row(
                    &object_key(&["foreign_key", schema_name, table_name, fk.name.as_str()]),
                    &format!("{} -> {}", fk.name, fk.referenced_table),
                    depth + 2,
                    false,
                    Some(IconName::Link),
                    cx,
                ));
            }
        }

        let index_key = section_key(Section::Indexes);
        rows.push(self.render_tree_row(
            &index_key,
            &format!("Indexes ({})", table.indexes.len()),
            depth + 1,
            !table.indexes.is_empty(),
            Some(IconName::Filter),
            cx,
        ));
        if self.is_expanded(&index_key) {
            for idx in &table.indexes {
                let unique = if idx.is_unique { ", unique" } else { "" };
                rows.push(self.render_tree_row(
                    &object_key(&["index", schema_name, table_name, idx.name.as_str()]),
                    &format!("{} ({}{})", idx.name, idx.index_type, unique),
                    depth + 2,
                    false,
                    Some(IconName::Filter),
                    cx,
                ));
            }
        }

        let trigger_key = section_key(Section::Triggers);
        rows.push(self.render_tree_row(
            &trigger_key,
            &format!("Triggers ({})", table.triggers.len()),
            depth + 1,
            !table.triggers.is_empty(),
            Some(IconName::DatabaseZap),
            cx,
        ));
        if self.is_expanded(&trigger_key) {
            for trigger in &table.triggers {
                rows.push(self.render_trigger_row(
                    &object_key(&["trigger", schema_name, table_name, trigger.name.as_str()]),
                    &format!("{} ({} {})", trigger.name, trigger.timing, trigger.event),
                    &trigger.name,
                    table_name,
                    schema_name,
                    depth + 2,
                    cx,
                ));
            }
        }
    }

    /// The schema tree of one open connection, shown below its navigator row.
    pub(super) fn render_connection_subtree(
        &self,
        connection_id: ConnectionId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        if !self.is_expanded(&NodeKey::Connection(connection_id)) {
            return rows;
        }
        let databases_key = NodeKey::Databases(connection_id);
        rows.push(self.render_tree_row(
            &databases_key,
            "Databases",
            1,
            true,
            Some(IconName::DatabaseZap),
            cx,
        ));
        if self.is_expanded(&databases_key) {
            rows.extend(self.render_database_rows(connection_id, cx));
        }
        let Some(tree) = self.schema_tree(connection_id) else {
            let status = match self.schema_error(connection_id) {
                Some(message) => div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().status().error)
                    .child(message.to_string()),
                None => div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().colors().text_disabled)
                    .child("Loading schema..."),
            };
            rows.push(status.into_any_element());
            return rows;
        };
        let Some(profile) = self.profile(connection_id) else {
            return rows;
        };

        let database_key = NodeKey::Database(connection_id);
        rows.push(self.render_tree_row(
            &database_key,
            &profile.database,
            1,
            true,
            Some(IconName::Server),
            cx,
        ));
        if self.is_expanded(&database_key) {
            for schema in &tree.schemas {
                self.render_schema_rows(connection_id, schema, &mut rows, cx);
            }
        }

        if self.is_actionable(connection_id) {
            // Server admin section divider and nodes
            rows.push(
                div()
                    .h(px(1.))
                    .w_full()
                    .my_1()
                    .bg(cx.theme().colors().border)
                    .into_any_element(),
            );

            rows.push(
                div()
                    .px_2()
                    .py_1()
                    .child(
                        Label::new("SERVER")
                            .size(LabelSize::XSmall)
                            .weight(FontWeight::SEMIBOLD)
                            .color(Color::Muted),
                    )
                    .into_any_element(),
            );

            let admin_items: Vec<(&str, &str, IconName, &str)> = vec![
                (
                    "admin:roles",
                    "Roles & Users",
                    IconName::Person,
                    "SELECT rolname AS role, rolsuper AS superuser, \
                     rolcreaterole AS can_create_role, rolcreatedb AS can_create_db, \
                     rolcanlogin AS can_login, rolconnlimit AS conn_limit \
                     FROM pg_roles WHERE rolname NOT LIKE 'pg_%' ORDER BY rolname",
                ),
                (
                    "admin:sessions",
                    "Active Sessions",
                    IconName::Clock,
                    "SELECT pid, usename AS user_name, datname AS database, state, \
                     CASE WHEN state = 'active' THEN (now() - query_start)::text \
                     ELSE '' END AS duration, LEFT(query, 200) AS query \
                     FROM pg_stat_activity WHERE datname IS NOT NULL \
                     ORDER BY state DESC, query_start",
                ),
                (
                    "admin:settings",
                    "Server Settings",
                    IconName::Filter,
                    "SELECT name, setting, unit, short_desc \
                     FROM pg_settings WHERE source != 'default' ORDER BY name",
                ),
                (
                    "admin:extensions",
                    "Extensions",
                    IconName::Plus,
                    "SELECT extname AS name, extversion AS version, \
                     n.nspname AS schema \
                     FROM pg_extension e \
                     JOIN pg_namespace n ON n.oid = e.extnamespace \
                     ORDER BY extname",
                ),
                (
                    "admin:tablespaces",
                    "Tablespaces",
                    IconName::Server,
                    "SELECT spcname AS tablespace, \
                     pg_size_pretty(pg_tablespace_size(spcname)) AS size, \
                     spcowner::regrole AS owner \
                     FROM pg_tablespace ORDER BY spcname",
                ),
                (
                    "admin:locks",
                    "Lock Monitor",
                    IconName::Lock,
                    "SELECT blocked_locks.pid AS blocked_pid, \
                     LEFT(blocked_activity.query, 100) AS blocked_query, \
                     blocking_locks.pid AS blocking_pid, \
                     LEFT(blocking_activity.query, 100) AS blocking_query \
                     FROM pg_catalog.pg_locks blocked_locks \
                     JOIN pg_catalog.pg_stat_activity blocked_activity \
                         ON blocked_activity.pid = blocked_locks.pid \
                     JOIN pg_catalog.pg_locks blocking_locks \
                         ON blocking_locks.locktype = blocked_locks.locktype \
                         AND blocking_locks.database IS NOT DISTINCT FROM blocked_locks.database \
                         AND blocking_locks.relation IS NOT DISTINCT FROM blocked_locks.relation \
                         AND blocking_locks.pid != blocked_locks.pid \
                     JOIN pg_catalog.pg_stat_activity blocking_activity \
                         ON blocking_activity.pid = blocking_locks.pid \
                     WHERE NOT blocked_locks.granted",
                ),
                (
                    "admin:activity",
                    "Database Activity",
                    IconName::DatabaseZap,
                    "SELECT datname AS database, numbackends AS connections, \
                     xact_commit AS commits, xact_rollback AS rollbacks, \
                     blks_read AS disk_reads, blks_hit AS cache_hits, \
                     CASE WHEN blks_read + blks_hit > 0 \
                     THEN round(100.0 * blks_hit / (blks_read + blks_hit), 2) \
                     ELSE 0 END AS cache_hit_pct, \
                     tup_inserted + tup_updated + tup_deleted AS dml_ops \
                     FROM pg_stat_database WHERE datname NOT LIKE 'template%' \
                     ORDER BY numbackends DESC",
                ),
                (
                    "admin:health",
                    "Health Check",
                    IconName::Info,
                    "WITH db_size AS (\
                         SELECT pg_size_pretty(pg_database_size(current_database())) AS database_size\
                     ), connections AS (\
                         SELECT count(*) AS total, \
                         count(*) FILTER (WHERE state = 'active') AS active, \
                         count(*) FILTER (WHERE state = 'idle') AS idle \
                         FROM pg_stat_activity WHERE datname = current_database()\
                     ), cache AS (\
                         SELECT CASE WHEN sum(blks_hit) + sum(blks_read) > 0 \
                         THEN round(100.0 * sum(blks_hit) / (sum(blks_hit) + sum(blks_read)), 2) \
                         ELSE 0 END AS hit_pct \
                         FROM pg_stat_database WHERE datname = current_database()\
                     ), tables AS (\
                         SELECT count(*) AS total, sum(n_dead_tup) AS dead_tuples \
                         FROM pg_stat_user_tables\
                     ) \
                     SELECT 'Size' AS metric, database_size AS value FROM db_size \
                     UNION ALL SELECT 'Connections', total::text FROM connections \
                     UNION ALL SELECT 'Active', active::text FROM connections \
                     UNION ALL SELECT 'Cache Hit %', hit_pct::text FROM cache \
                     UNION ALL SELECT 'Tables', total::text FROM tables \
                     UNION ALL SELECT 'Dead Tuples', dead_tuples::text FROM tables",
                ),
            ];

            for (id, label, icon, sql) in &admin_items {
                let sql_owned = sql.to_string();

                rows.push(
                    ListItem::new(SharedString::from(format!("tree-{id}")))
                        .indent_level(1)
                        .indent_step_size(px(12.))
                        .spacing(ListItemSpacing::ExtraDense)
                        .child(
                            h_flex()
                                .gap_1()
                                .child(Icon::new(*icon).size(IconSize::XSmall).color(Color::Muted))
                                .child(Label::new(label.to_string()).size(LabelSize::Small)),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.execute_metadata_in_result_panel(&sql_owned, None, window, cx);
                        }))
                        .into_any_element(),
                );
            }
        }
        rows
    }

    /// The rows of the "Databases" group. The current database and databases the role
    /// cannot connect to are shown without an open action.
    pub(super) fn render_database_rows(
        &self,
        connection_id: ConnectionId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(entry) = self.connections.get(connection_id) else {
            return Vec::new();
        };
        if let Some(message) = &entry.database_error {
            return vec![
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().status().error)
                    .child(message.clone())
                    .into_any_element(),
            ];
        }
        let Some(databases) = &entry.databases else {
            return vec![
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().colors().text_disabled)
                    .child("Loading databases...")
                    .into_any_element(),
            ];
        };
        databases
            .iter()
            .map(|database| {
                let name = database.name.clone();
                let label_color = if database.can_connect {
                    Color::Default
                } else {
                    Color::Disabled
                };
                let mut row = ListItem::new(SharedString::from(format!(
                    "db-{}-{}",
                    connection_id.0, database.name
                )))
                .indent_level(2)
                .indent_step_size(px(12.))
                .spacing(ListItemSpacing::ExtraDense)
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Icon::new(IconName::Server)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(database.name.clone())
                                .size(LabelSize::Small)
                                .color(label_color),
                        )
                        .when(database.is_current, |this| {
                            this.child(
                                Label::new("current")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        })
                        .when(!database.can_connect, |this| {
                            this.child(
                                Label::new("no access")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Disabled),
                            )
                        }),
                );
                if database.can_connect && !database.is_current {
                    row = row.on_click(cx.listener(move |this, _, _window, cx| {
                        this.open_database(connection_id, &name, cx);
                    }));
                }
                row.into_any_element()
            })
            .collect()
    }

    /// One connection row. `index` is the saved row; `None` marks a derived connection,
    /// which is never saved, so its row only disconnects instead of editing or deleting.
    pub(super) fn render_connection_node(
        &self,
        index: Option<usize>,
        profile: &ConnectionProfile,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let connection_id = profile.id;
        let row_id = match index {
            Some(index) => format!("conn-{index}"),
            None => format!("derived-conn-{}", connection_id.0),
        };
        let connected = self.connections.get(connection_id).is_some();
        let expanded = self.is_expanded(&NodeKey::Connection(connection_id));
        let env_color = environment_color(profile.environment).color(cx);
        let host_info = format!("{}:{} / {}", profile.host, profile.port, profile.database);
        let badge_bg = env_color;
        let faded_bg = Hsla {
            a: 0.15,
            ..badge_bg
        };
        let end_button = match index {
            Some(index) => {
                IconButton::new(SharedString::from(format!("del-{row_id}")), IconName::Trash)
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Error)
                    .style(ButtonStyle::Subtle)
                    .tooltip(Tooltip::text("Delete Connection"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.delete_connection(index, window, cx);
                    }))
            }
            None => IconButton::new(
                SharedString::from(format!("disconnect-{row_id}")),
                IconName::XCircle,
            )
            .icon_size(IconSize::XSmall)
            .icon_color(Color::Muted)
            .style(ButtonStyle::Subtle)
            .tooltip(Tooltip::text("Disconnect"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.request_disconnect(connection_id, window, cx);
            })),
        };
        let connection_row = ListItem::new(SharedString::from(row_id.clone()))
            .spacing(ListItemSpacing::Dense)
            .inset(true)
            .toggle(connected.then_some(expanded))
            .on_toggle(cx.listener(move |this, _, _window, cx| {
                this.toggle_node(&NodeKey::Connection(connection_id), cx);
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                if connected {
                    this.toggle_node(&NodeKey::Connection(connection_id), cx);
                } else if let Some(index) = index {
                    this.connect_saved(index, window, cx);
                }
            }))
            .start_slot(
                div()
                    .w(px(8.))
                    .h(px(8.))
                    .rounded_full()
                    .bg(env_color)
                    .flex_shrink_0(),
            )
            .end_slot_on_hover(end_button)
            .child(
                v_flex()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Label::new(profile.name.clone()).size(LabelSize::Small))
                            .child(
                                div()
                                    .px(px(4.))
                                    .py(px(1.))
                                    .rounded(px(3.))
                                    .bg(faded_bg)
                                    .child(
                                        Label::new(Self::environment_label(profile.environment))
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    ),
                            ),
                    )
                    .child(
                        Label::new(host_info)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .when(connected, |this| {
                        this.child(
                            Label::new("Connected")
                                .size(LabelSize::XSmall)
                                .color(Color::Success),
                        )
                    }),
            );

        let panel_handle = cx.entity().downgrade();
        let menu_row = right_click_menu(SharedString::from(format!("ctx-{row_id}")))
            .trigger(move |_, _, _| connection_row)
            .menu(move |window, cx| {
                let connect_handle = panel_handle.clone();
                let disconnect_handle = panel_handle.clone();
                let refresh_handle = panel_handle.clone();
                let menu_panel_handle = panel_handle.clone();
                ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    let menu = if connected {
                        menu.entry("Disconnect", None, move |window, cx| {
                            Self::run_on_panel(
                                &disconnect_handle,
                                window,
                                cx,
                                |panel, window, cx| {
                                    panel.request_disconnect(connection_id, window, cx);
                                },
                            );
                        })
                        .entry(
                            "Refresh Schema",
                            None,
                            move |window, cx| {
                                Self::run_on_panel(
                                    &refresh_handle,
                                    window,
                                    cx,
                                    |panel, _window, cx| {
                                        panel.fetch_schema(connection_id, cx);
                                    },
                                );
                            },
                        )
                    } else if let Some(index) = index {
                        menu.entry("Connect", None, move |window, cx| {
                            Self::run_on_panel(&connect_handle, window, cx, |panel, window, cx| {
                                panel.connect_saved(index, window, cx);
                            });
                        })
                    } else {
                        menu
                    };
                    match index {
                        Some(index) => {
                            let edit_handle = menu_panel_handle.clone();
                            let duplicate_handle = menu_panel_handle.clone();
                            let delete_handle = menu_panel_handle.clone();
                            menu.entry("Edit Connection", None, move |window, cx| {
                                Self::run_on_panel(
                                    &edit_handle,
                                    window,
                                    cx,
                                    |panel, window, cx| {
                                        panel.edit_connection(index, window, cx);
                                    },
                                );
                            })
                            .entry("Duplicate Connection", None, move |window, cx| {
                                Self::run_on_panel(
                                    &duplicate_handle,
                                    window,
                                    cx,
                                    |panel, window, cx| {
                                        panel.duplicate_connection(index, window, cx);
                                    },
                                );
                            })
                            .separator()
                            .entry(
                                "Delete Connection",
                                None,
                                move |window, cx| {
                                    Self::run_on_panel(
                                        &delete_handle,
                                        window,
                                        cx,
                                        |panel, window, cx| {
                                            panel.delete_connection(index, window, cx);
                                        },
                                    );
                                },
                            )
                        }
                        None => menu,
                    }
                })
            });

        // Only the header row selects: rows of the schema tree below never
        // change the selection, so a query cannot silently run on another connection.
        let header = if connected {
            div().child(menu_row).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.select_connection(connection_id, cx);
                }),
            )
        } else {
            div().child(menu_row)
        };
        let mut node = v_flex().child(header);
        if connected {
            node = node.children(self.render_connection_subtree(connection_id, cx));
        }
        node.into_any_element()
    }
}
