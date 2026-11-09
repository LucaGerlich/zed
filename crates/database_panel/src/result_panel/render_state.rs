use super::*;

impl ResultPanel {
    pub(super) fn render_error(&self, message: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let sql_preview = self
            .tabs
            .get(self.active_tab)
            .and_then(|tab| tab.sql.as_ref())
            .map(|s| {
                let preview: String = s.chars().take(200).collect();
                if s.len() > 200 {
                    format!("{preview}...")
                } else {
                    preview
                }
            });

        let suggestion = if message.contains("42P01") {
            Some("Table not found. Check the table name and schema.")
        } else if message.contains("42703") {
            Some("Column not found. Check column names.")
        } else if message.contains("42601") {
            Some("Syntax error. Check your SQL syntax.")
        } else if message.contains("28P01") || message.contains("authentication") {
            Some("Authentication failed. Check username and password.")
        } else if message.contains("08") {
            Some("Connection issue. The database may be unreachable.")
        } else if message.contains("23505") {
            Some("Unique constraint violation. A duplicate value exists.")
        } else if message.contains("23503") {
            Some("Foreign key violation. Referenced record doesn't exist.")
        } else {
            None
        };

        let error_text = message.to_string();
        let can_go_to_error = self.tabs.get(self.active_tab).is_some_and(|tab| {
            self.error_highlight
                .as_ref()
                .is_some_and(|highlight| highlight.tab_id == tab.id && highlight.is_current(cx))
        });

        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(IconName::XCircle)
                            .size(IconSize::Small)
                            .color(Color::Error),
                    )
                    .child(
                        Label::new("Query Error")
                            .size(LabelSize::Default)
                            .weight(FontWeight::SEMIBOLD)
                            .color(Color::Error),
                    ),
            )
            .child(
                div()
                    .p_2()
                    .rounded_sm()
                    .bg(cx.theme().colors().surface_background)
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        Label::new(message.to_string())
                            .size(LabelSize::Small)
                            .color(Color::Default),
                    ),
            )
            .children(suggestion.map(|s| {
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(IconName::Info)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(Label::new(s).size(LabelSize::XSmall).color(Color::Muted))
            }))
            .children(sql_preview.map(|sql| {
                div()
                    .mt_1()
                    .p_2()
                    .rounded_sm()
                    .bg(cx.theme().colors().editor_background)
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .child(Label::new(sql).size(LabelSize::XSmall).color(Color::Muted))
            }))
            .child(
                h_flex()
                    .mt_1()
                    .gap_1()
                    .child(
                        Button::new("copy-error", "Copy Error")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click({
                                let err = error_text.clone();
                                cx.listener(move |_this, _, _window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(err.clone()));
                                })
                            }),
                    )
                    .when(can_go_to_error, |row| {
                        row.child(
                            Button::new("go-to-error", "Go to error")
                                .style(ButtonStyle::Subtle)
                                .label_size(LabelSize::XSmall)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.go_to_error(window, cx);
                                })),
                        )
                    }),
            )
    }

    pub(super) fn render_ddl(&self, ddl: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let _ddl_text = ddl.to_string();
        v_flex()
            .size_full()
            .overflow_hidden()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .h(px(30.))
                    .px_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().title_bar_background)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Icon::new(IconName::FileCode)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new("Table DDL")
                                    .size(LabelSize::Small)
                                    .weight(FontWeight::SEMIBOLD),
                            ),
                    )
                    .child(
                        IconButton::new("copy-ddl", IconName::Copy)
                            .icon_size(IconSize::XSmall)
                            .icon_color(Color::Muted)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Copy DDL"))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if let Some(tab) = this.tabs.get(this.active_tab)
                                    && let ResultState::Ddl(ref ddl) = tab.state
                                {
                                    cx.write_to_clipboard(ClipboardItem::new_string(ddl.clone()));
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .id("ddl-scroll-container")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .child(
                        div()
                            .text_xs()
                            .font_family("monospace")
                            .text_color(cx.theme().colors().text)
                            .whitespace_nowrap()
                            .child(ddl.to_string()),
                    ),
            )
    }
}
