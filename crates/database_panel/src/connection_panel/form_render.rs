use super::ConnectionPanel;
use crate::connection_form::{plaintext_remote_host_warning, ssl_mode_uses_root_cert};
use editor::Editor;
use gpui::*;
use pgblade_core::connection::{Environment, SshAuth, SslMode};
use ui::prelude::*;
use ui::{Button, ButtonStyle, IconName, IconSize, Label, LabelSize, Tooltip};

impl ConnectionPanel {
    pub(super) fn render_editor_field(
        &self,
        label: &str,
        editor: &Entity<Editor>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap(px(4.))
            .child(
                Label::new(label.to_string())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .h(px(28.))
                    .px_1()
                    .bg(cx.theme().colors().editor_background)
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .rounded_sm()
                    .child(editor.clone()),
            )
    }

    pub(super) fn render_environment_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let environments = [
            (Environment::Local, "Local"),
            (Environment::Development, "Dev"),
            (Environment::Staging, "Staging"),
            (Environment::Production, "Prod"),
        ];

        let mut row = h_flex().gap_1();

        for (env, label) in environments {
            let is_selected = self.form_environment == env;
            row = row.child(
                Button::new(SharedString::from(format!("env-{label}")), label)
                    .label_size(LabelSize::XSmall)
                    .style(if is_selected {
                        ButtonStyle::Filled
                    } else {
                        ButtonStyle::Subtle
                    })
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.form_environment = env;
                        if env.is_production() {
                            this.form_read_only = true;
                        }
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap(px(4.))
            .child(
                Label::new("Environment")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(row)
    }

    pub(super) fn render_url_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap(px(4.))
            .child(
                Label::new("Paste URL")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .h(px(28.))
                            .px_1()
                            .bg(cx.theme().colors().editor_background)
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            .rounded_sm()
                            .child(self.url_editor.clone()),
                    )
                    .child(
                        Button::new("fill-from-url", "Fill")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_url_to_form(window, cx);
                            })),
                    ),
            )
    }

    pub(super) fn render_read_only_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_read_only = self.form_read_only;
        v_flex()
            .gap(px(4.))
            .child(
                Label::new("Access")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                Button::new(
                    "read-only-toggle",
                    if is_read_only {
                        "Read-only"
                    } else {
                        "Read-write"
                    },
                )
                .label_size(LabelSize::XSmall)
                .style(if is_read_only {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Subtle
                })
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.form_read_only = !this.form_read_only;
                    cx.notify();
                })),
            )
    }

    pub(super) fn render_ssl_mode_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let modes = [
            (SslMode::Disable, "Disable"),
            (SslMode::Prefer, "Prefer"),
            (SslMode::Require, "Require"),
            (SslMode::VerifyCa, "Verify CA"),
            (SslMode::VerifyFull, "Verify Full"),
        ];

        let mut row = h_flex().gap_1();

        for (mode, label) in modes {
            let is_selected = self.form_ssl_mode == mode;
            row = row.child(
                Button::new(SharedString::from(format!("ssl-{label}")), label)
                    .label_size(LabelSize::XSmall)
                    .style(if is_selected {
                        ButtonStyle::Filled
                    } else {
                        ButtonStyle::Subtle
                    })
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.form_ssl_mode = mode;
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap(px(4.))
            .child(
                Label::new("SSL Mode")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(row)
    }

    pub(super) fn render_ssh_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ssh_enabled = self.ssh_enabled;
        let ssh_auth = self.ssh_auth.clone();

        let mut section = v_flex().gap_2().child(
            h_flex()
                .id("ssh-toggle")
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.ssh_enabled = !this.ssh_enabled;
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(14.))
                        .h(px(14.))
                        .rounded_sm()
                        .border_1()
                        .border_color(cx.theme().colors().border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(ssh_enabled, |s| {
                            s.bg(cx.theme().colors().element_active).child(
                                Icon::new(IconName::Check)
                                    .size(IconSize::XSmall)
                                    .color(Color::Default),
                            )
                        }),
                )
                .child(Label::new("SSH Tunnel").size(LabelSize::Small)),
        );

        if self.ssh_enabled {
            section = section
                .child(self.render_editor_field("SSH Host", &self.ssh_host_editor, cx))
                .child(self.render_editor_field("SSH Port", &self.ssh_port_editor, cx))
                .child(self.render_editor_field("SSH Username", &self.ssh_username_editor, cx))
                .child(self.render_ssh_auth_selector(cx))
                .when(matches!(ssh_auth, SshAuth::KeyFile { .. }), |s| {
                    s.child(self.render_editor_field("Key File Path", &self.ssh_key_editor, cx))
                });
        }

        section
    }

    pub(super) fn render_ssh_auth_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_agent = matches!(self.ssh_auth, SshAuth::Agent);
        let is_keyfile = matches!(self.ssh_auth, SshAuth::KeyFile { .. });

        v_flex()
            .gap(px(4.))
            .child(
                Label::new("Auth Method")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("ssh-auth-agent", "Agent")
                            .label_size(LabelSize::XSmall)
                            .style(if is_agent {
                                ButtonStyle::Filled
                            } else {
                                ButtonStyle::Subtle
                            })
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.ssh_auth = SshAuth::Agent;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ssh-auth-keyfile", "Key File")
                            .label_size(LabelSize::XSmall)
                            .style(if is_keyfile {
                                ButtonStyle::Filled
                            } else {
                                ButtonStyle::Subtle
                            })
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.ssh_auth = SshAuth::KeyFile {
                                    path: String::new(),
                                };
                                cx.notify();
                            })),
                    ),
            )
    }

    pub(super) fn render_password_field(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hint = if self.editing_connection_id.is_some() {
            Some("Stored in the keychain. Leave empty to keep it.")
        } else if self.form_is_copy {
            Some("Not copied from the original. Enter the password for this connection.")
        } else {
            None
        };
        v_flex()
            .gap(px(4.))
            .child(self.render_editor_field("Password", &self.password_editor, cx))
            .children(hint.map(|text| Label::new(text).size(LabelSize::XSmall).color(Color::Muted)))
    }

    pub(super) fn render_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let form_title = if self.editing_connection_id.is_some() {
            "Edit Connection"
        } else {
            "New Connection"
        };
        let save_label = if self.editing_connection_id.is_some() {
            "Update & Connect"
        } else {
            "Save & Connect"
        };

        v_flex()
            .p_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().surface_background)
            .child(
                Label::new(form_title)
                    .size(LabelSize::Small)
                    .weight(FontWeight::SEMIBOLD),
            )
            .child(self.render_url_row(cx))
            .child(self.render_editor_field("Name", &self.name_editor, cx))
            .child(self.render_editor_field("Host", &self.host_editor, cx))
            .child(self.render_editor_field("Port", &self.port_editor, cx))
            .child(self.render_editor_field("Database", &self.database_editor, cx))
            .child(self.render_editor_field("Username", &self.username_editor, cx))
            .child(self.render_password_field(cx))
            .child(self.render_environment_selector(cx))
            .child(self.render_read_only_toggle(cx))
            .child(self.render_ssl_mode_selector(cx))
            .when_some(
                plaintext_remote_host_warning(
                    self.form_ssl_mode,
                    &self.host_editor.read(cx).text(cx),
                ),
                |form, warning| {
                    form.child(
                        Label::new(warning)
                            .size(LabelSize::XSmall)
                            .color(Color::Warning),
                    )
                },
            )
            .when(ssl_mode_uses_root_cert(self.form_ssl_mode), |form| {
                form.child(self.render_editor_field(
                    "Root certificate",
                    &self.ssl_root_cert_editor,
                    cx,
                ))
            })
            .child(self.render_ssh_section(cx))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("cancel", "Cancel")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.show_form = false;
                                this.editing_connection_id = None;
                                this.error_message = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("test-connection", "Test")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .tooltip(Tooltip::text("Test connection without saving"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.test_connection(window, cx);
                            })),
                    )
                    .child(
                        Button::new("save-connect", save_label)
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_connection(window, cx);
                            })),
                    ),
            )
    }
}
