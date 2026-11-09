use super::*;

impl ResultPanel {
    pub(super) fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(30.))
            .items_center()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().tab_bar_background)
            .overflow_hidden()
            .children(self.tabs.iter().enumerate().map(|(i, tab)| {
                let is_active = i == self.active_tab;
                let is_pinned = tab.pinned;
                let bg = if is_active {
                    cx.theme().colors().tab_active_background
                } else {
                    cx.theme().colors().tab_inactive_background
                };
                let idx = i;
                // Truncate label to 25 chars for preview (Unicode-safe)
                let display_label: String = if tab.label.chars().count() > 25 {
                    let truncated: String = tab.label.chars().take(25).collect();
                    format!("{truncated}...")
                } else {
                    tab.label.clone()
                };

                h_flex()
                    .id(SharedString::from(format!("result-tab-{i}")))
                    .h_full()
                    .px_2()
                    .items_center()
                    .gap_1()
                    .bg(bg)
                    .cursor_pointer()
                    .when(is_active, |s| {
                        s.border_b_2().border_color(cx.theme().colors().text_accent)
                    })
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.activate_tab(idx);
                        cx.notify();
                    }))
                    .child(
                        Label::new(display_label)
                            .size(LabelSize::XSmall)
                            .color(if is_active {
                                Color::Default
                            } else {
                                Color::Muted
                            }),
                    )
                    .child(
                        IconButton::new(SharedString::from(format!("pin-tab-{i}")), IconName::Pin)
                            .icon_size(IconSize::XSmall)
                            .icon_color(if is_pinned {
                                Color::Accent
                            } else {
                                Color::Disabled
                            })
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text(if is_pinned {
                                "Unpin tab"
                            } else {
                                "Pin tab"
                            }))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if let Some(tab) = this.tabs.get_mut(idx) {
                                    tab.pinned = !tab.pinned;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        IconButton::new(
                            SharedString::from(format!("close-result-tab-{i}")),
                            IconName::XCircle,
                        )
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.listener(
                            move |this, _, _window, cx| {
                                this.close_tab(idx, cx);
                            },
                        )),
                    )
            }))
    }

    pub(super) fn render_empty(&self, _cx: &Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::ListTree)
                            .size(IconSize::Medium)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("No query results")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("Execute a query with Cmd+Enter to see results here")
                            .size(LabelSize::XSmall)
                            .color(Color::Disabled),
                    ),
            )
    }

    /// Status line shown while a query runs, with Cancel for user-connection work.
    pub(super) fn render_operation_bar(
        &self,
        operation: &ActiveOperation,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .h(px(30.))
            .px_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().tab_bar_background)
            .child(
                Icon::new(IconName::LoadCircle)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                Label::new(operation.status.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .when(operation.cancellable, |bar| {
                bar.child(
                    Button::new("cancel-query", "Cancel")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .on_click(cx.listener(|this, _, _window, cx| this.cancel_active(cx))),
                )
            })
    }

    pub(super) fn render_loading(&self, _cx: &Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::LoadCircle)
                            .size(IconSize::Medium)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("Executing query...")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
    }

    pub(super) fn render_exported(&self, rows: u64, path: &Path) -> impl IntoElement {
        let reveal_path = path.to_path_buf();
        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                Label::new(format!("Exported {rows} rows to {}", path.display()))
                    .size(LabelSize::Small),
            )
            .child(
                Button::new("reveal-export", "Reveal")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(move |_, _window, cx| cx.reveal_path(&reveal_path)),
            )
    }

    pub(super) fn render_export_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        export_popover(
            "export-menu",
            cx.entity().downgrade(),
            |panel, format, cx| {
                panel.export_current_tab(format, cx);
            },
        )
    }

    pub(super) fn render_copy_as_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        copy_as_popover(
            "copy-as-menu",
            cx.entity().downgrade(),
            |panel, format, cx| {
                panel.copy_as(format, None, cx);
            },
        )
    }
}
