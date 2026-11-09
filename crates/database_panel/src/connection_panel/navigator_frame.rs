use super::ConnectionPanel;
use gpui::*;
use pgblade_core::connection::Environment;
use pgblade_core::storage::connections::UnreadableConnection;
use ui::prelude::*;
use ui::{
    ButtonStyle, ContextMenu, IconButton, IconName, IconSize, Label, LabelSize, ListItem,
    ListItemSpacing, Tooltip, right_click_menu,
};

impl ConnectionPanel {
    /// Render a compact toolbar with quick action icon buttons for common database tasks.
    /// Shown when connected, between the connection info bar and the schema tree.
    /// Row 1: Query/performance tools. Row 2: Server admin tools.
    pub(super) fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            // Row 1: Query tools
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        IconButton::new("tb-sessions", IconName::Person)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Active Sessions"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT pid, usename AS user_name, datname AS database, state, \
                                     CASE WHEN state = 'active' THEN (now() - query_start)::text ELSE '' END AS duration, \
                                     LEFT(query, 200) AS query \
                                     FROM pg_stat_activity WHERE datname IS NOT NULL ORDER BY state DESC, query_start",
                                    this.admin_result_label("Active Sessions"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-locks", IconName::Lock)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("View Locks"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT blocked_locks.pid AS blocked_pid, \
                                     LEFT(blocked_activity.query, 100) AS blocked_query, \
                                     blocking_locks.pid AS blocking_pid, \
                                     LEFT(blocking_activity.query, 100) AS blocking_query \
                                     FROM pg_catalog.pg_locks blocked_locks \
                                     JOIN pg_catalog.pg_stat_activity blocked_activity ON blocked_activity.pid = blocked_locks.pid \
                                     JOIN pg_catalog.pg_locks blocking_locks ON blocking_locks.locktype = blocked_locks.locktype \
                                         AND blocking_locks.database IS NOT DISTINCT FROM blocked_locks.database \
                                         AND blocking_locks.relation IS NOT DISTINCT FROM blocked_locks.relation \
                                         AND blocking_locks.pid != blocked_locks.pid \
                                     JOIN pg_catalog.pg_stat_activity blocking_activity ON blocking_activity.pid = blocking_locks.pid \
                                     WHERE NOT blocked_locks.granted",
                                    this.admin_result_label("View Locks"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-sizes", IconName::DatabaseZap)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Table Sizes"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT schemaname || '.' || tablename AS table_name, \
                                     pg_size_pretty(pg_total_relation_size(schemaname || '.' || tablename)) AS total_size, \
                                     (SELECT c.reltuples::bigint FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = pg_tables.schemaname AND c.relname = pg_tables.tablename) AS est_rows \
                                     FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema') \
                                     ORDER BY pg_total_relation_size(schemaname || '.' || tablename) DESC LIMIT 20",
                                    this.admin_result_label("Table Sizes"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-slow", IconName::Clock)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Slow Queries"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT pid, now() - query_start AS duration, usename, LEFT(query, 200) AS query \
                                     FROM pg_stat_activity WHERE state != 'idle' AND query NOT ILIKE '%pg_stat_activity%' \
                                     ORDER BY duration DESC LIMIT 10",
                                    this.admin_result_label("Slow Queries"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-bloat", IconName::Flame)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Table Bloat"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT schemaname || '.' || tablename AS table_name, \
                                     n_dead_tup AS dead_rows, n_live_tup AS live_rows, \
                                     CASE WHEN n_live_tup > 0 THEN round(100.0 * n_dead_tup / n_live_tup, 1) ELSE 0 END AS bloat_pct \
                                     FROM pg_stat_user_tables WHERE n_dead_tup > 100 ORDER BY n_dead_tup DESC LIMIT 10",
                                    this.admin_result_label("Table Bloat"),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            // Row 2: Admin tools
            .child(
                h_flex()
                    .px_2()
                    .pb_1()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        IconButton::new("tb-health", IconName::Info)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Health Check"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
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
                                    this.admin_result_label("Health Check"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-roles", IconName::Person)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Roles & Users"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT rolname AS role, rolsuper AS superuser, \
                                     rolcreaterole AS can_create_role, rolcreatedb AS can_create_db, \
                                     rolcanlogin AS can_login, rolconnlimit AS conn_limit \
                                     FROM pg_roles WHERE rolname NOT LIKE 'pg_%' ORDER BY rolname",
                                    this.admin_result_label("Roles & Users"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-settings", IconName::Filter)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Server Settings"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT name, setting, unit, short_desc \
                                     FROM pg_settings WHERE source != 'default' ORDER BY name",
                                    this.admin_result_label("Server Settings"),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
    }

    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let header = h_flex()
            .items_center()
            .justify_between()
            .px_2()
            .h(px(30.))
            .border_b_1()
            .border_color(cx.theme().colors().border);

        if let Some(profile) = self.active_profile() {
            // Connected: show database name + schema summary + disconnect/refresh buttons
            let profile_name = profile.name.clone();

            // Build schema summary string
            let schema_summary = self.active_schema_tree().map(|tree| {
                let mut table_count = 0;
                let mut view_count = 0;
                let mut func_count = 0;
                for schema in &tree.schemas {
                    table_count += schema.tables.len();
                    view_count += schema.views.len();
                    func_count += schema.functions.len();
                }
                format!(
                    "{} tables, {} views, {} functions",
                    table_count, view_count, func_count
                )
            });

            header
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded_full()
                                .bg(cx.theme().status().success),
                        )
                        .child(
                            Label::new(profile_name)
                                .size(LabelSize::Small)
                                .weight(FontWeight::SEMIBOLD),
                        )
                        .children(schema_summary.map(|summary| {
                            Label::new(summary)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                        })),
                )
                .child(
                    h_flex()
                        .gap_0p5()
                        .child(
                            IconButton::new("refresh-btn", IconName::RefreshTitle)
                                .icon_size(IconSize::XSmall)
                                .icon_color(Color::Muted)
                                .style(ButtonStyle::Subtle)
                                .tooltip(Tooltip::text("Refresh Schema"))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    if let Some(connection_id) = this.active_connection_id() {
                                        this.fetch_schema(connection_id, cx);
                                    }
                                })),
                        )
                        .child(
                            IconButton::new("disconnect-btn", IconName::XCircle)
                                .icon_size(IconSize::XSmall)
                                .icon_color(Color::Muted)
                                .style(ButtonStyle::Subtle)
                                .tooltip(Tooltip::text("Disconnect"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(connection_id) = this.active_connection_id() {
                                        this.request_disconnect(connection_id, window, cx);
                                    }
                                })),
                        )
                        .child(
                            IconButton::new("add-connection-btn", IconName::Plus)
                                .icon_size(IconSize::XSmall)
                                .icon_color(Color::Muted)
                                .style(ButtonStyle::Subtle)
                                .tooltip(Tooltip::text("New Connection"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_form(window, cx);
                                })),
                        ),
                )
        } else {
            // Not connected: show title + add button
            header
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Icon::new(IconName::DatabaseZap)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new("DATABASE")
                                .size(LabelSize::XSmall)
                                .weight(FontWeight::SEMIBOLD)
                                .color(Color::Muted),
                        ),
                )
                .child(
                    IconButton::new("add-connection-btn", IconName::Plus)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("New Connection"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_form(window, cx);
                        })),
                )
        }
    }

    /// Every saved connection as a top-level row. Connected ones expand into
    /// their schema tree. Saved rows that could not be read come last.
    pub(super) fn render_navigator(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex();
        if self.saved_connections.is_empty() && self.unreadable_connections.is_empty() {
            list = list.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .py_4()
                    .gap_2()
                    .child(
                        Icon::new(IconName::DatabaseZap)
                            .size(IconSize::Medium)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("No connections")
                            .size(LabelSize::Default)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("Click + to add a PostgreSQL connection")
                            .size(LabelSize::XSmall)
                            .color(Color::Disabled),
                    ),
            );
        }
        for (index, profile) in self.saved_connections.iter().enumerate() {
            list = list.child(self.render_connection_node(Some(index), profile, cx));
            for derived in self.derived_profiles_of(profile.id) {
                list = list.child(self.render_connection_node(None, &derived, cx));
            }
        }
        for (index, row) in self.unreadable_connections.iter().enumerate() {
            list = list.child(self.render_unreadable_node(index, row, cx));
        }
        list
    }

    pub(super) fn environment_label(environment: Environment) -> &'static str {
        match environment {
            Environment::Production => "PROD",
            Environment::Staging => "STG",
            Environment::Development => "DEV",
            Environment::Local => "LOCAL",
        }
    }

    pub(super) fn render_unreadable_node(
        &self,
        index: usize,
        row: &UnreadableConnection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let message = format!(
            "Cannot be loaded. Delete it and add it again. ({})",
            row.name
        );
        let unreadable_row = ListItem::new(SharedString::from(format!("unreadable-conn-{index}")))
            .spacing(ListItemSpacing::Dense)
            .inset(true)
            .start_slot(
                div()
                    .w(px(8.))
                    .h(px(8.))
                    .rounded_full()
                    .bg(cx.theme().status().error)
                    .flex_shrink_0(),
            )
            .end_slot_on_hover(
                IconButton::new(
                    SharedString::from(format!("del-unreadable-conn-{index}")),
                    IconName::Trash,
                )
                .icon_size(IconSize::XSmall)
                .icon_color(Color::Error)
                .style(ButtonStyle::Subtle)
                .tooltip(Tooltip::text("Delete Connection"))
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.delete_unreadable_connection(index, cx);
                })),
            )
            .child(
                v_flex()
                    .child(Label::new(row.name.clone()).size(LabelSize::Small))
                    .child(
                        Label::new(message)
                            .size(LabelSize::XSmall)
                            .color(Color::Error),
                    ),
            );

        let panel_handle = cx.entity().downgrade();
        right_click_menu(SharedString::from(format!("unreadable-ctx-{index}")))
            .trigger(move |_, _, _| unreadable_row)
            .menu(move |window, cx| {
                let delete_handle = panel_handle.clone();
                ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    menu.entry("Delete Connection", None, move |window, cx| {
                        Self::run_on_panel(&delete_handle, window, cx, |panel, _window, cx| {
                            panel.delete_unreadable_connection(index, cx);
                        });
                    })
                })
            })
            .into_any_element()
    }
}
