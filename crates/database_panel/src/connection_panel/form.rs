use super::ConnectionPanel;
use crate::connection_form::{
    DEFAULT_SSL_MODE, FormPrefill, SaveIdentity, TargetFields, parse_connection_url, parse_port,
    password_for_test, resolve_save_identity, stored_root_cert, validate_target,
};
use gpui::*;
use pgblade_core::connection::{ConnectionId, ConnectionProfile, Environment, SshAuth, SshConfig};
use pgblade_core::driver::DatabaseDriver;

pub(super) const DEFAULT_SSH_PORT: u16 = 22;

impl ConnectionPanel {
    pub(super) fn toggle_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_form = !self.show_form;
        if self.show_form {
            // Clear editing state for a fresh new connection form
            self.editing_connection_id = None;
            // Reset editors to defaults
            self.host_editor.update(cx, |editor, cx| {
                editor.set_text("localhost", window, cx);
            });
            self.port_editor.update(cx, |editor, cx| {
                editor.set_text("5432", window, cx);
            });
            self.database_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.username_editor.update(cx, |editor, cx| {
                editor.set_text("postgres", window, cx);
            });
            self.password_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.name_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.ssl_root_cert_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.url_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.form_environment = Environment::Local;
            self.form_ssl_mode = DEFAULT_SSL_MODE;
            self.form_read_only = false;
            self.form_is_copy = false;

            // Reset SSH fields
            self.ssh_enabled = false;
            self.ssh_host_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.ssh_port_editor.update(cx, |editor, cx| {
                editor.set_text("22", window, cx);
            });
            self.ssh_username_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.ssh_key_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.ssh_auth = SshAuth::Agent;
        }
        cx.notify();
    }

    /// Fills the form from a pasted URL. The name and environment keep their current values.
    pub(super) fn apply_url_to_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.url_editor.read(cx).text(cx);
        let url = match parse_connection_url(&input) {
            Ok(url) => url,
            Err(message) => {
                self.report_error(message, cx);
                return;
            }
        };
        self.host_editor
            .update(cx, |e, cx| e.set_text(url.host, window, cx));
        self.port_editor
            .update(cx, |e, cx| e.set_text(url.port.to_string(), window, cx));
        self.database_editor
            .update(cx, |e, cx| e.set_text(url.database, window, cx));
        self.username_editor
            .update(cx, |e, cx| e.set_text(url.username, window, cx));
        self.password_editor
            .update(cx, |e, cx| e.set_text(url.password, window, cx));
        self.ssl_root_cert_editor
            .update(cx, |e, cx| e.set_text(url.ssl_root_cert, window, cx));
        self.form_ssl_mode = url.ssl_mode;
        self.url_editor
            .update(cx, |e, cx| e.set_text("", window, cx));
        self.error_message = None;
        cx.notify();
    }

    pub(super) fn save_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_editor.read(cx).text(cx);
        let host = self.host_editor.read(cx).text(cx);
        let port_text = self.port_editor.read(cx).text(cx);
        let database = self.database_editor.read(cx).text(cx);
        let username = self.username_editor.read(cx).text(cx);
        let password = self.password_editor.read(cx).text(cx);
        let ssl_root_cert = self.ssl_root_cert_editor.read(cx).text(cx);

        let port = match validate_target(&TargetFields {
            host: &host,
            port: &port_text,
            database: &database,
            username: &username,
            ssl_mode: self.form_ssl_mode,
            ssl_root_cert: &ssl_root_cert,
        }) {
            Ok(port) => port,
            Err(message) => {
                self.report_error(message, cx);
                return;
            }
        };
        let ssh = match self.form_ssh_config(cx) {
            Ok(ssh) => ssh,
            Err(message) => {
                self.report_error(message, cx);
                return;
            }
        };

        let editing_id = self.editing_connection_id;
        let host = host.trim().to_string();
        let database = database.trim().to_string();
        let name = match name.trim() {
            "" => format!("{database}@{host}"),
            trimmed => trimmed.to_string(),
        };

        let profile = ConnectionProfile {
            id: ConnectionId::new(),
            name,
            host,
            port,
            database,
            username: username.trim().to_string(),
            environment: self.form_environment,
            ssl_mode: self.form_ssl_mode,
            ssl_root_cert: stored_root_cert(self.form_ssl_mode, &ssl_root_cert),
            read_only_default: self.form_read_only,
            ssh,
        };

        // Only a new connection is checked against existing profiles
        let same_target_name = if editing_id.is_none() && !self.form_is_copy {
            match self.storage.find_duplicate(&profile) {
                Ok(Some(existing_id)) => Some(
                    self.saved_connections
                        .iter()
                        .find(|saved| saved.id == existing_id)
                        .map_or_else(
                            || "another connection".to_string(),
                            |saved| saved.name.clone(),
                        ),
                ),
                Ok(None) => None,
                Err(error) => {
                    self.report_error(
                        format!("Could not check for existing connections: {error}"),
                        cx,
                    );
                    return;
                }
            }
        } else {
            None
        };
        let identity =
            match resolve_save_identity(editing_id, self.form_is_copy, same_target_name.as_deref())
            {
                Ok(identity) => identity,
                Err(message) => {
                    self.report_error(message, cx);
                    return;
                }
            };
        let profile = ConnectionProfile {
            id: match identity {
                SaveIdentity::Edit(id) => id,
                SaveIdentity::Duplicate | SaveIdentity::New => profile.id,
            },
            ..profile
        };

        if let Err(error) = self.storage.save_connection(&profile) {
            self.report_error(format!("Could not save connection: {error}"), cx);
            return;
        }

        self.editing_connection_id = None;
        self.form_is_copy = false;
        self.reload_saved_connections(cx);

        match (identity, password.is_empty()) {
            // An empty password on an edit keeps the keychain entry as it is
            (SaveIdentity::Edit(_), true) => {
                self.show_form = false;
                self.connect_with_stored_password(profile, window, cx);
            }
            // A copy with no password writes no keychain entry; the empty value is connected as is
            (SaveIdentity::Duplicate, true) => {
                self.show_form = false;
                self.connect(profile, String::new(), None, cx);
            }
            _ => self.store_password_and_connect(profile, password, cx),
        }
    }

    /// Reads the SSH section of the form. Fails with a message on an invalid port.
    pub(super) fn form_ssh_config(&self, cx: &App) -> Result<SshConfig, String> {
        if !self.ssh_enabled {
            return Ok(SshConfig::default());
        }
        let key_path = self.ssh_key_editor.read(cx).text(cx);
        let auth = match &self.ssh_auth {
            SshAuth::KeyFile { .. } if !key_path.trim().is_empty() => SshAuth::KeyFile {
                path: key_path.trim().to_string(),
            },
            _ => SshAuth::Agent,
        };
        let port = parse_port(&self.ssh_port_editor.read(cx).text(cx), DEFAULT_SSH_PORT)?;
        Ok(SshConfig {
            enabled: true,
            host: self.ssh_host_editor.read(cx).text(cx),
            port,
            username: self.ssh_username_editor.read(cx).text(cx),
            auth,
        })
    }

    pub(super) fn test_connection(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host_editor.read(cx).text(cx);
        let port_str = self.port_editor.read(cx).text(cx);
        let database = self.database_editor.read(cx).text(cx);
        let username = self.username_editor.read(cx).text(cx);
        let password = self.password_editor.read(cx).text(cx);
        let ssl_root_cert = self.ssl_root_cert_editor.read(cx).text(cx);

        let port = match validate_target(&TargetFields {
            host: &host,
            port: &port_str,
            database: &database,
            username: &username,
            ssl_mode: self.form_ssl_mode,
            ssl_root_cert: &ssl_root_cert,
        }) {
            Ok(port) => port,
            Err(message) => {
                self.report_error(message, cx);
                return;
            }
        };

        // An empty password on an edit means the keychain copy, as it does on save
        let editing = self.editing_connection_id.is_some();
        let stored_credentials_url = self
            .editing_connection_id
            .filter(|_| password.is_empty())
            .map(|id| id.credentials_url());
        let provider = zed_credentials_provider::global(cx);

        let profile = ConnectionProfile {
            id: ConnectionId::new(),
            name: "test".to_string(),
            host,
            port,
            database,
            username,
            environment: self.form_environment,
            ssl_mode: self.form_ssl_mode,
            ssl_root_cert: stored_root_cert(self.form_ssl_mode, &ssl_root_cert),
            read_only_default: false,
            ssh: SshConfig::default(),
        };

        let driver = self.driver.clone();
        let runtime = self.runtime.clone();

        self.error_message = Some("Testing connection...".to_string());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let resolved = match stored_credentials_url {
                Some(credentials_url) if password.is_empty() => {
                    match provider.read_credentials(&credentials_url, cx).await {
                        Ok(entry) => {
                            password_for_test(password, editing, entry.map(|(_, bytes)| bytes))
                        }
                        Err(error) => Err(format!(
                            "Could not read the password from the keychain: {error}"
                        )),
                    }
                }
                _ => password_for_test(password, editing, None),
            };
            let password = match resolved {
                Ok(password) => password,
                Err(message) => {
                    this.update(cx, |panel, cx| {
                        panel.error_message = Some(message);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };

            let result = runtime
                .spawn(async move { driver.connect(&profile, &password).await })
                .await;

            this.update(cx, |panel, cx| {
                match result {
                    Ok(Ok(session)) => {
                        let version = session.server_version().to_string();
                        panel.error_message =
                            Some(format!("Connection successful! Server: {version}"));
                        // Don't store the session -- just testing
                        drop(session);
                    }
                    Ok(Err(e)) => {
                        panel.error_message = Some(format!("Connection failed: {e}"));
                    }
                    Err(e) => {
                        panel.error_message = Some(format!("Runtime error: {e}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn prefill_form_from_profile(
        &mut self,
        profile: &ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_connection_id = Some(profile.id);
        let host = profile.host.clone();
        let port = profile.port.to_string();
        let database = profile.database.clone();
        let username = profile.username.clone();
        let name = profile.name.clone();
        let ssl_root_cert = profile.ssl_root_cert.clone().unwrap_or_default();
        self.name_editor
            .update(cx, |e, cx| e.set_text(name, window, cx));
        self.ssl_root_cert_editor
            .update(cx, |e, cx| e.set_text(ssl_root_cert, window, cx));
        self.url_editor
            .update(cx, |e, cx| e.set_text("", window, cx));
        self.host_editor
            .update(cx, |e, cx| e.set_text(host, window, cx));
        self.port_editor
            .update(cx, |e, cx| e.set_text(port, window, cx));
        self.database_editor
            .update(cx, |e, cx| e.set_text(database, window, cx));
        self.username_editor
            .update(cx, |e, cx| e.set_text(username, window, cx));
        self.password_editor
            .update(cx, |e, cx| e.set_text("", window, cx));
        self.form_environment = profile.environment;
        self.form_ssl_mode = profile.ssl_mode;
        self.form_read_only = profile.read_only_default;

        if profile.ssh.enabled {
            self.ssh_enabled = true;
            let ssh_host = profile.ssh.host.clone();
            let ssh_port = profile.ssh.port.to_string();
            let ssh_username = profile.ssh.username.clone();
            self.ssh_host_editor
                .update(cx, |e, cx| e.set_text(ssh_host, window, cx));
            self.ssh_port_editor
                .update(cx, |e, cx| e.set_text(ssh_port, window, cx));
            self.ssh_username_editor
                .update(cx, |e, cx| e.set_text(ssh_username, window, cx));
            self.ssh_auth = profile.ssh.auth.clone();
            if let SshAuth::KeyFile { ref path } = profile.ssh.auth {
                let key_path = path.clone();
                self.ssh_key_editor
                    .update(cx, |e, cx| e.set_text(key_path, window, cx));
            }
        } else {
            self.ssh_enabled = false;
        }
    }

    /// Opens the form filled from a project-file URL. Nothing connects here; the user
    /// reviews the values and runs Test or Save, which validate them.
    pub fn open_form_from_env(
        &mut self,
        prefill: FormPrefill,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_connection_id = None;
        self.form_is_copy = false;
        self.url_editor
            .update(cx, |e, cx| e.set_text("", window, cx));
        self.name_editor
            .update(cx, |e, cx| e.set_text(prefill.name, window, cx));
        self.host_editor
            .update(cx, |e, cx| e.set_text(prefill.host, window, cx));
        self.port_editor
            .update(cx, |e, cx| e.set_text(prefill.port.to_string(), window, cx));
        self.database_editor
            .update(cx, |e, cx| e.set_text(prefill.database, window, cx));
        self.username_editor
            .update(cx, |e, cx| e.set_text(prefill.username, window, cx));
        self.password_editor
            .update(cx, |e, cx| e.set_text(prefill.password, window, cx));
        self.ssl_root_cert_editor
            .update(cx, |e, cx| e.set_text(prefill.ssl_root_cert, window, cx));
        self.form_ssl_mode = prefill.ssl_mode;
        self.form_environment = if prefill.is_production {
            Environment::Production
        } else {
            Environment::Development
        };
        self.form_read_only = prefill.is_production;
        self.ssh_enabled = false;
        self.show_form = true;
        self.error_message = None;
        cx.notify();
    }
}
