use super::ConnectionPanel;
use crate::export::EXPORT_FORMAT_CHOICES;
use crate::navigator_key::{Category, NodeKey};
use gpui::*;
use pgblade_core::connection::ConnectionId;
use pgblade_core::schema::{FunctionInfo, TableEntry, TableKind};
use ui::prelude::*;
use ui::{
    Button, ButtonStyle, ContextMenu, IconButton, IconName, IconSize, Label, LabelSize, ListItem,
    ListItemSpacing, Tooltip, right_click_menu,
};

impl ConnectionPanel {
    /// Render a trigger row with a SRC button that fetches the trigger definition.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_trigger_row(
        &self,
        key: &NodeKey,
        label: &str,
        trigger_name: &str,
        table_name: &str,
        schema_name: &str,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let actionable = self.is_actionable(key.connection());
        let connection_id = key.connection();
        let node_id = key.element_id();
        let id = SharedString::from(format!("tree-{node_id}"));
        let trigger_for_src = trigger_name.to_string();
        let table_for_src = table_name.to_string();
        let schema_for_src = schema_name.to_string();

        ListItem::new(id)
            .indent_level(depth)
            .indent_step_size(px(12.))
            .spacing(ListItemSpacing::ExtraDense)
            .when(actionable, |item| {
                item.end_slot_on_hover(
                    IconButton::new(SharedString::from(format!("src-{node_id}")), IconName::Code)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("View Source"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show_trigger_source(
                                connection_id,
                                &trigger_for_src,
                                &table_for_src,
                                &schema_for_src,
                                window,
                                cx,
                            );
                        })),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(IconName::DatabaseZap)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(Label::new(label.to_string()).size(LabelSize::Small)),
            )
            .into_any_element()
    }

    pub(super) fn render_tree_row(
        &self,
        key: &NodeKey,
        label: &str,
        depth: usize,
        has_children: bool,
        icon: Option<IconName>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node_id = key.element_id();
        let is_expanded = self.expanded_nodes.contains(key);
        let id = SharedString::from(format!("tree-{node_id}"));
        let key_owned = key.clone();

        ListItem::new(id)
            .indent_level(depth)
            .indent_step_size(px(12.))
            .spacing(ListItemSpacing::ExtraDense)
            .toggle(has_children.then_some(is_expanded))
            .on_toggle(cx.listener({
                let node_id = key_owned.clone();
                move |this, _, _window, cx| {
                    this.toggle_node(&node_id, cx);
                }
            }))
            .on_click(cx.listener(move |this, _, _window, cx| {
                if has_children {
                    this.toggle_node(&key_owned, cx);
                }
            }))
            .child(
                h_flex()
                    .gap_1()
                    .children(icon.map(|i| Icon::new(i).size(IconSize::XSmall).color(Color::Muted)))
                    .child(Label::new(label.to_string()).size(LabelSize::Small)),
            )
            .into_any_element()
    }

    /// Render a function row with a SRC button that fetches the function source code.
    pub(super) fn render_function_row(
        &self,
        key: &NodeKey,
        label: &str,
        function: &FunctionInfo,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let actionable = self.is_actionable(key.connection());
        let connection_id = key.connection();
        let node_id = key.element_id();
        let id = SharedString::from(format!("tree-{node_id}"));
        let func_for_src = function.name.clone();
        let schema_for_src = function.schema.clone();
        let arguments_for_src = function.arguments.clone();

        ListItem::new(id)
            .indent_level(depth)
            .indent_step_size(px(12.))
            .spacing(ListItemSpacing::ExtraDense)
            .when(actionable, |item| {
                item.end_slot_on_hover(
                    IconButton::new(SharedString::from(format!("src-{node_id}")), IconName::Code)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("View Source"))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.show_function_source(
                                connection_id,
                                &func_for_src,
                                &schema_for_src,
                                &arguments_for_src,
                                cx,
                            );
                        })),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(IconName::Code)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(Label::new(label.to_string()).size(LabelSize::Small)),
            )
            .into_any_element()
    }

    /// Format a number with K/M suffixes for display.
    pub(super) fn format_number(n: i64) -> String {
        if n >= 1_000_000 {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        } else if n >= 1_000 {
            format!("{:.1}K", n as f64 / 1_000.0)
        } else {
            n.to_string()
        }
    }

    /// Render a table row that expands on click AND triggers data preview.
    /// Also includes action buttons visible on hover.
    /// For views/materialized views, a DEF button is shown to fetch the view definition.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_table_row(
        &self,
        key: &NodeKey,
        label: &str,
        table_name: &str,
        schema_name: &str,
        columns: &[String],
        kind: TableKind,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let connection_id = key.connection();
        let node_id = key.element_id();
        let is_expanded = self.expanded_nodes.contains(key);
        let id = SharedString::from(format!("tree-{node_id}"));
        let actionable = self.is_actionable(key.connection());
        let key_owned = key.clone();
        let schema_owned = schema_name.to_string();
        let table_owned = table_name.to_string();

        // Build hover action buttons
        let schema_for_sql = schema_name.to_string();
        let table_for_sql = table_name.to_string();
        let schema_for_ins = schema_name.to_string();
        let table_for_ins = table_name.to_string();
        let cols_for_ins = columns.to_vec();
        let schema_for_upd = schema_name.to_string();
        let table_for_upd = table_name.to_string();
        let cols_for_upd = columns.to_vec();
        let schema_for_idx = schema_name.to_string();
        let table_for_idx = table_name.to_string();
        let cols_for_idx = columns.to_vec();
        let schema_for_ddl = schema_name.to_string();
        let table_for_ddl = table_name.to_string();
        let schema_for_cnt = schema_name.to_string();
        let table_for_cnt = table_name.to_string();
        let schema_for_trunc = schema_name.to_string();
        let table_for_trunc = table_name.to_string();
        let schema_for_vac = schema_name.to_string();
        let table_for_vac = table_name.to_string();
        let schema_for_def = schema_name.to_string();
        let table_for_def = table_name.to_string();
        let schema_for_ref = schema_name.to_string();
        let table_for_ref = table_name.to_string();
        let show_def_button = matches!(kind, TableKind::View | TableKind::MaterializedView);
        let show_ref_button = matches!(kind, TableKind::MaterializedView);

        let icon = match kind {
            TableKind::View | TableKind::MaterializedView => IconName::Eye,
            TableKind::Table => IconName::ListTree,
        };

        let mut hover_actions = h_flex().gap_0p5();

        hover_actions = hover_actions
            .child(
                Button::new(SharedString::from(format!("sql-{node_id}")), "SEL")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.generate_select(&schema_for_sql, &table_for_sql, window, cx);
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("ins-{node_id}")), "INS")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.generate_insert(
                            &schema_for_ins,
                            &table_for_ins,
                            &cols_for_ins,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("upd-{node_id}")), "UPD")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.generate_update(
                            &schema_for_upd,
                            &table_for_upd,
                            &cols_for_upd,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("idx-{node_id}")), "IDX")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.generate_create_index(
                            &schema_for_idx,
                            &table_for_idx,
                            &cols_for_idx,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("ddl-{node_id}")), "DDL")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_ddl(connection_id, &schema_for_ddl, &table_for_ddl, window, cx);
                    })),
            );

        if show_def_button {
            hover_actions = hover_actions.child(
                Button::new(SharedString::from(format!("def-{node_id}")), "DEF")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_view_definition(
                            connection_id,
                            &schema_for_def,
                            &table_for_def,
                            window,
                            cx,
                        );
                    })),
            );
        }

        if show_ref_button {
            hover_actions = hover_actions.child(
                Button::new(SharedString::from(format!("ref-{node_id}")), "REF")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.refresh_materialized_view(
                            connection_id,
                            &schema_for_ref,
                            &table_for_ref,
                            window,
                            cx,
                        );
                    })),
            );
        }

        hover_actions = hover_actions
            .child(
                Button::new(SharedString::from(format!("cnt-{node_id}")), "CNT")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.count_table(
                            connection_id,
                            &schema_for_cnt,
                            &table_for_cnt,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("trunc-{node_id}")), "TRC")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.truncate_table(
                            connection_id,
                            &schema_for_trunc,
                            &table_for_trunc,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("vac-{node_id}")), "VAC")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.vacuum_table(
                            connection_id,
                            &schema_for_vac,
                            &table_for_vac,
                            window,
                            cx,
                        );
                    })),
            );

        let table_row = ListItem::new(id)
            .indent_level(depth)
            .indent_step_size(px(12.))
            .spacing(ListItemSpacing::ExtraDense)
            .toggle(Some(is_expanded))
            .on_toggle(cx.listener({
                let node_id = key_owned.clone();
                move |this, _, _window, cx| {
                    this.toggle_node(&node_id, cx);
                }
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() >= 2 && actionable {
                    this.open_data_editor(
                        key_owned.connection(),
                        &schema_owned,
                        &table_owned,
                        window,
                        cx,
                    );
                } else {
                    this.toggle_node(&key_owned, cx);
                }
            }))
            .when(actionable, |item| item.end_slot_on_hover(hover_actions))
            .child(
                h_flex()
                    .gap_1()
                    .child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
                    .child(Label::new(label.to_string()).size(LabelSize::Small)),
            );

        if !actionable {
            return table_row.into_any_element();
        }

        let panel_handle = cx.entity().downgrade();
        let menu_schema = schema_name.to_string();
        let menu_table = table_name.to_string();
        right_click_menu(SharedString::from(format!("table-ctx-{node_id}")))
            .trigger(move |_, _, _| table_row)
            .menu(move |window, cx| {
                let open_handle = panel_handle.clone();
                let schema = menu_schema.clone();
                let table = menu_table.clone();
                ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    let export_handle = open_handle.clone();
                    let export_schema = schema.clone();
                    let export_table = table.clone();
                    let structure_handle = open_handle.clone();
                    let structure_schema = schema.clone();
                    let structure_table = table.clone();
                    menu.entry("Structure", None, move |window, cx| {
                        Self::run_on_panel(&structure_handle, window, cx, |panel, window, cx| {
                            panel.open_structure_view(
                                connection_id,
                                &structure_schema,
                                &structure_table,
                                window,
                                cx,
                            );
                        });
                    })
                    .entry("Open data", None, move |window, cx| {
                        Self::run_on_panel(&open_handle, window, cx, |panel, window, cx| {
                            panel.open_data_editor(connection_id, &schema, &table, window, cx);
                        });
                    })
                    .submenu("Export data", move |submenu, _window, _cx| {
                        EXPORT_FORMAT_CHOICES
                            .iter()
                            .fold(submenu, |submenu, &(label, format)| {
                                let handle = export_handle.clone();
                                let schema = export_schema.clone();
                                let table = export_table.clone();
                                submenu.entry(label, None, move |window, cx| {
                                    Self::run_on_panel(&handle, window, cx, |panel, window, cx| {
                                        panel.export_table(
                                            connection_id,
                                            &schema,
                                            &table,
                                            format,
                                            window,
                                            cx,
                                        );
                                    });
                                })
                            })
                    })
                })
            })
            .into_any_element()
    }

    pub(super) fn category_label(category: Category) -> (&'static str, IconName) {
        match category {
            Category::Tables => ("Tables", IconName::ListTree),
            Category::Views => ("Views", IconName::Eye),
            Category::MaterializedViews => ("Materialized Views", IconName::Eye),
            Category::Functions => ("Functions", IconName::Code),
            Category::Sequences => ("Sequences", IconName::Hash),
        }
    }

    pub(super) fn render_schema_rows(
        &self,
        connection_id: ConnectionId,
        schema: &pgblade_core::schema::SchemaEntry,
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let schema_name = schema.info.name.as_str();
        let schema_key = NodeKey::Schema {
            connection: connection_id,
            schema: schema_name.to_string(),
        };
        rows.push(self.render_tree_row(
            &schema_key,
            schema_name,
            2,
            true,
            Some(IconName::Folder),
            cx,
        ));
        if !self.is_expanded(&schema_key) {
            return;
        }
        for (category, tables) in [
            (Category::Tables, &schema.tables),
            (Category::Views, &schema.views),
            (Category::MaterializedViews, &schema.materialized_views),
        ] {
            self.render_table_category(connection_id, schema_name, category, tables, rows, cx);
        }
        self.render_function_category(connection_id, schema_name, &schema.functions, rows, cx);
        self.render_sequence_category(connection_id, schema_name, &schema.sequences, rows, cx);
    }

    pub(super) fn render_table_category(
        &self,
        connection_id: ConnectionId,
        schema_name: &str,
        category: Category,
        tables: &[TableEntry],
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let key = NodeKey::Category {
            connection: connection_id,
            schema: schema_name.to_string(),
            category,
        };
        let (label, icon) = Self::category_label(category);
        rows.push(self.render_tree_row(
            &key,
            &format!("{label} ({})", tables.len()),
            3,
            !tables.is_empty(),
            Some(icon),
            cx,
        ));
        if self.is_expanded(&key) {
            for table in tables {
                self.render_table_entry(connection_id, table, schema_name, 4, rows, cx);
            }
        }
    }

    pub(super) fn render_function_category(
        &self,
        connection_id: ConnectionId,
        schema_name: &str,
        functions: &[pgblade_core::schema::FunctionInfo],
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let key = NodeKey::Category {
            connection: connection_id,
            schema: schema_name.to_string(),
            category: Category::Functions,
        };
        let (label, icon) = Self::category_label(Category::Functions);
        rows.push(self.render_tree_row(
            &key,
            &format!("{label} ({})", functions.len()),
            3,
            !functions.is_empty(),
            Some(icon),
            cx,
        ));
        if !self.is_expanded(&key) {
            return;
        }
        for func in functions {
            let label = format!("{}({}) -> {}", func.name, func.arguments, func.return_type);
            let func_key = NodeKey::Object {
                connection: connection_id,
                path: vec![
                    "function".to_string(),
                    schema_name.to_string(),
                    func.name.clone(),
                    func.arguments.clone(),
                ],
            };
            rows.push(self.render_function_row(&func_key, &label, func, 4, cx));
        }
    }

    pub(super) fn render_sequence_category(
        &self,
        connection_id: ConnectionId,
        schema_name: &str,
        sequences: &[pgblade_core::schema::SequenceInfo],
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let key = NodeKey::Category {
            connection: connection_id,
            schema: schema_name.to_string(),
            category: Category::Sequences,
        };
        let (label, icon) = Self::category_label(Category::Sequences);
        rows.push(self.render_tree_row(
            &key,
            &format!("{label} ({})", sequences.len()),
            3,
            !sequences.is_empty(),
            Some(icon),
            cx,
        ));
        if !self.is_expanded(&key) {
            return;
        }
        for seq in sequences {
            let seq_key = NodeKey::Object {
                connection: connection_id,
                path: vec![
                    "sequence".to_string(),
                    schema_name.to_string(),
                    seq.name.clone(),
                ],
            };
            rows.push(self.render_tree_row(&seq_key, &seq.name, 4, false, Some(icon), cx));
        }
    }
}
