use super::*;

impl ResultPanel {
    /// Render the filter bar shown above the table when filter is active.
    fn render_filter_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(24.))
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().surface_background)
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(if self.filter_text.is_empty() {
                        cx.theme().colors().text_disabled
                    } else {
                        cx.theme().colors().text
                    })
                    .child(if self.filter_text.is_empty() {
                        "Type to filter rows...".to_string()
                    } else {
                        self.filter_text.clone()
                    }),
            )
            .when(!self.filter_text.is_empty(), |el| {
                el.child(
                    IconButton::new("clear-filter", IconName::XCircle)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("Clear filter (Escape)"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.filter_text.clear();
                            cx.notify();
                        })),
                )
            })
    }

    pub(super) fn render_results(
        &self,
        grid: &DataGrid,
        visible: Arc<Vec<usize>>,
        duration_ms: u128,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let visible_count = visible.len();
        let this = cx.entity().downgrade();
        let on_sort: GridCallback = {
            let this = this.clone();
            Rc::new(move |column: usize, _window: &mut Window, cx: &mut App| {
                this.update(cx, |panel, cx| panel.sort_active_column(column, cx))
                    .ok();
            })
        };
        let on_begin_column_drag: ColumnPointerCallback = {
            let this = this.clone();
            Rc::new(
                move |column: usize, pointer_x: Pixels, _window: &mut Window, cx: &mut App| {
                    this.update(cx, |panel, cx| {
                        panel.begin_column_drag(column, pointer_x, cx)
                    })
                    .ok();
                },
            )
        };
        let on_resize_column: ColumnPointerCallback = {
            let this = this.clone();
            Rc::new(
                move |column: usize, pointer_x: Pixels, _window: &mut Window, cx: &mut App| {
                    this.update(cx, |panel, cx| panel.resize_column(column, pointer_x, cx))
                        .ok();
                },
            )
        };
        let on_fit_column: GridCallback = {
            let this = this.clone();
            Rc::new(move |column: usize, _window: &mut Window, cx: &mut App| {
                this.update(cx, |panel, cx| panel.fit_column(column, cx))
                    .ok();
            })
        };
        let on_cell_click: CellCallback = {
            let this = this.clone();
            Rc::new(
                move |row_index: usize,
                      column_index: usize,
                      click: CellClick,
                      _window: &mut Window,
                      cx: &mut App| {
                    this.update(cx, |panel, cx| {
                        panel.click_cell(row_index, column_index, click.shift, cx)
                    })
                    .ok();
                },
            )
        };
        let on_cell_menu: CellMenuCallback = {
            let this = this.clone();
            Rc::new(
                move |row_index: usize,
                      column_index: usize,
                      action: CellMenuAction,
                      window: &mut Window,
                      cx: &mut App| {
                    this.update(cx, |panel, cx| {
                        panel.cell_menu_action(row_index, column_index, action, window, cx)
                    })
                    .ok();
                },
            )
        };
        let on_select: GridCallback =
            Rc::new(move |position: usize, _window: &mut Window, cx: &mut App| {
                this.update(cx, |panel, cx| panel.select_row(position, cx))
                    .ok();
            });
        let table = render_table(
            grid,
            visible,
            TableOptions {
                interaction: self.table_interaction.clone(),
                masking_enabled: self.data_masking_enabled,
                overrides: None,
                on_sort,
                on_begin_column_drag,
                on_resize_column,
                on_fit_column,
                on_select,
                on_cell_click: Some(on_cell_click),
                on_cell_menu: Some(on_cell_menu),
            },
            cx,
        );

        v_flex()
            .size_full()
            .child(self.render_filter_bar(cx))
            .child(table)
            .child(self.render_footer(
                grid.row_count(),
                visible_count,
                duration_ms,
                grid.visible_selection(&self.filter_text),
                cx,
            ))
    }

    fn render_footer(
        &self,
        total_row_count: usize,
        visible_row_count: usize,
        duration_ms: u128,
        selected: Option<usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row_word = if total_row_count == 1 { "row" } else { "rows" };
        let has_selected = selected.is_some();
        let active = self.tabs.get(self.active_tab);
        let has_more = active.is_some_and(|t| t.has_more);
        let grid_truncated = active.is_some_and(|t| t.grid_truncated);
        let owns_cursor = active.is_some_and(|t| Some(t.id) == self.cursor_owner);
        let is_filtered = !self.filter_text.is_empty();

        // Left: row count + timing (indicate truncation when has_more)
        let is_metadata = active.is_some_and(|t| t.origin == QueryOrigin::Metadata);
        let left_info = if grid_truncated && is_metadata {
            format!("showing first {METADATA_ROW_CAP} rows in {duration_ms}ms")
        } else if grid_truncated {
            format!("{total_row_count}+ rows (truncated at {MAX_GRID_ROWS}) in {duration_ms}ms")
        } else if has_more && is_filtered {
            format!(
                "{visible_row_count}/{total_row_count}+ rows (filtered, limited) in {duration_ms}ms"
            )
        } else if has_more {
            format!("{total_row_count}+ rows (limited) in {duration_ms}ms")
        } else if is_filtered {
            format!(
                "{visible_row_count}/{total_row_count} {row_word} (filtered) in {duration_ms}ms"
            )
        } else {
            format!("{total_row_count} {row_word} in {duration_ms}ms")
        };
        // Center: tab indicator
        let center_info = format!("Tab {} / {}", self.active_tab + 1, self.tabs.len());
        // Selected row info
        let selected_info = selected
            .map(|row_index| format!("Row {}", row_index + 1))
            .unwrap_or_default();

        let mut footer = h_flex()
            .items_center()
            .h(px(30.))
            .px_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().title_bar_background);
        if let Some(message) = &self.copy_error {
            footer = footer.child(
                Label::new(message.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Error),
            );
        }

        // Left side: row count + timing
        footer = footer.child(
            h_flex()
                .flex_1()
                .gap_2()
                .child(
                    Label::new(left_info)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .when(!selected_info.is_empty(), |s| {
                    s.child(
                        Label::new(selected_info)
                            .size(LabelSize::XSmall)
                            .color(Color::Accent),
                    )
                }),
        );

        // Center: tab info
        footer = footer.child(
            Label::new(center_info)
                .size(LabelSize::XSmall)
                .color(Color::Disabled),
        );

        // Only the tab that owns the open cursor can fetch more; other tabs need a re-run
        if has_more && owns_cursor {
            footer = footer.child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("load-more", format!("Load {PAGE_SIZE} more"))
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, _window, cx| this.load_more(cx))),
                    )
                    .child(
                        Button::new("load-all", "Load All")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, _window, cx| this.load_all(cx))),
                    ),
            );
        } else if has_more {
            footer = footer.child(
                Label::new("Re-run to load more")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        }

        // Right side: action buttons
        let mut buttons = h_flex().flex_1().justify_end().gap_0p5();

        // Show Edit Row and Delete Row buttons when a row is selected
        if has_selected {
            buttons = buttons
                .child(
                    IconButton::new("edit-row-btn", IconName::Pencil)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("Edit Row"))
                        .on_click(cx.listener(|this, _, _window, cx| this.edit_selected_row(cx))),
                )
                .child(
                    IconButton::new("delete-row-btn", IconName::Trash)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Error)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("Delete Row"))
                        .on_click(cx.listener(|this, _, _window, cx| this.delete_selected_row(cx))),
                );
        }

        let edit_data_target = active.and_then(|tab| {
            let (schema, table) = tab.source_table.clone()?;
            Some((tab.session.clone()?, schema, table))
        });
        if let Some((session, schema, table)) = edit_data_target {
            buttons = buttons.child(
                Button::new("edit-data-btn", "Edit data")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |_, _, _window, cx| {
                        cx.emit(ResultPanelEvent::OpenDataEditor {
                            session: session.clone(),
                            schema: schema.clone(),
                            table: table.clone(),
                        });
                    })),
            );
        }

        let masking_active = self.data_masking_enabled;
        buttons = buttons
            .child(
                Button::new(
                    "toggle-masking",
                    if masking_active {
                        "Mask: ON"
                    } else {
                        "Mask: OFF"
                    },
                )
                .style(ButtonStyle::Subtle)
                .label_size(LabelSize::XSmall)
                .tooltip(Tooltip::text(
                    "Toggle data masking for sensitive columns (passwords, tokens, emails, etc.)",
                ))
                .on_click(cx.listener(|this, _, _window, cx| this.toggle_data_masking(cx))),
            )
            .child(
                IconButton::new("refresh-btn", IconName::RefreshTitle)
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Muted)
                    .style(ButtonStyle::Subtle)
                    .tooltip(Tooltip::text("Refresh"))
                    .on_click(cx.listener(|this, _, _window, cx| this.refresh_current_tab(cx))),
            )
            .child(
                IconButton::new("clear-btn", IconName::Eraser)
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Muted)
                    .style(ButtonStyle::Subtle)
                    .tooltip(Tooltip::text("Clear All Tabs"))
                    .on_click(cx.listener(|this, _, _window, cx| this.clear_all(cx))),
            )
            .child(self.render_copy_as_menu(cx))
            .child(self.render_export_menu(cx))
            .child(
                Button::new("save-csv", "Save CSV")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Save CSV to ~/Downloads"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_csv_to_file(cx))),
            )
            .child(
                Button::new("save-json", "Save JSON")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Save JSON to ~/Downloads"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_json_to_file(cx))),
            )
            .child(
                Button::new("export-update", "UPD")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Copy as UPDATE"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_update(cx))),
            )
            .child(
                Button::new("export-delete", "DEL")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text("Copy as DELETE"))
                    .on_click(cx.listener(|this, _, _window, cx| this.export_delete(cx))),
            );

        footer = footer.child(buttons);
        footer
    }
}
