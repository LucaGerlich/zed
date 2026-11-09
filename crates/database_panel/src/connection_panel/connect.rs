use super::ConnectionPanel;
use super::{ActiveConnection, PendingAction};
use crate::derived_connection::{LateConnect, existing_derived, late_connect};
use crate::navigator_key::NodeKey;
use gpui::*;
use pgblade_core::connection::{ConnectionId, ConnectionProfile};
use pgblade_core::driver::DatabaseDriver;
use pgblade_core::driver::DatabaseSession;
use pgblade_core::ssh::SshTunnel;
use pgblade_core::storage::LegacyPassword;
use std::collections::HashSet;
use std::sync::Arc;
use workspace::dock::PanelEvent;

/// A password still held in the legacy SQLite column, with the profile data
/// needed to write it into the credentials store.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct LegacyPasswordMigration {
    pub(super) id: pgblade_core::connection::ConnectionId,
    pub(super) credentials_url: String,
    pub(super) username: String,
    pub(super) password: String,
}

impl std::fmt::Debug for LegacyPasswordMigration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyPasswordMigration")
            .field("id", &self.id)
            .field("credentials_url", &self.credentials_url)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// A connect is in flight from the moment its stored password is read until its connect task
/// ends. Navigator and editor connects are refused alike while one is in flight.
pub(super) fn connect_in_flight(
    connecting: &HashSet<ConnectionId>,
    reading_passwords: &HashSet<ConnectionId>,
    connection_id: ConnectionId,
) -> bool {
    connecting.contains(&connection_id) || reading_passwords.contains(&connection_id)
}

/// Reserves the stored-password read for a connect. Refused while the same connection is
/// connecting or its password is already being read, so every connect path shares one guard.
pub(super) fn reserve_password_read(
    connecting: &HashSet<ConnectionId>,
    reading_passwords: &mut HashSet<ConnectionId>,
    connection_id: ConnectionId,
) -> bool {
    if connect_in_flight(connecting, reading_passwords, connection_id) {
        return false;
    }
    reading_passwords.insert(connection_id);
    true
}

/// Pairs each legacy password with its saved profile. Entries without a
/// profile, with an empty password, or whose keychain password the user already
/// wrote this session need no migration.
pub(super) fn legacy_password_migrations(
    profiles: &[ConnectionProfile],
    legacy: &[LegacyPassword],
    user_written: &HashSet<ConnectionId>,
) -> Vec<LegacyPasswordMigration> {
    legacy
        .iter()
        .filter(|entry| !entry.password.is_empty())
        .filter(|entry| !user_written.contains(&entry.id))
        .filter_map(|entry| {
            let profile = profiles.iter().find(|profile| profile.id == entry.id)?;
            Some(LegacyPasswordMigration {
                id: entry.id,
                credentials_url: profile.credentials_url(),
                username: profile.username.clone(),
                password: entry.password.clone(),
            })
        })
        .collect()
}

impl ConnectionPanel {
    pub(super) fn start_legacy_password_migration(&mut self, cx: &mut Context<Self>) {
        let loaded = self.storage.load_legacy_passwords();
        // Loading discards undecodable rows, so their old copies are scrubbed right away. The
        // VACUUM runs synchronously because the connections database is tiny; it belongs on a
        // background connection if that database ever grows.
        self.storage.scrub_legacy_copies();
        match loaded {
            Ok(legacy) => {
                let migrations = legacy_password_migrations(
                    &self.saved_connections,
                    &legacy,
                    &self.user_written_connection_ids,
                );
                if !migrations.is_empty() {
                    Self::spawn_legacy_password_migration(migrations, cx);
                }
            }
            Err(error) => {
                self.report_error(format!("Could not read legacy passwords: {error}"), cx);
            }
        }
    }

    /// Writes the password to the OS credentials store, then connects. The form
    /// stays open with an error if the store refuses the write.
    pub(super) fn store_password_and_connect(
        &mut self,
        profile: ConnectionProfile,
        password: String,
        cx: &mut Context<Self>,
    ) {
        let provider = zed_credentials_provider::global(cx);
        cx.spawn(async move |this, cx| {
            let written = provider
                .write_credentials(
                    &profile.credentials_url(),
                    &profile.username,
                    password.as_bytes(),
                    cx,
                )
                .await;
            this.update(cx, |panel, cx| match written {
                Ok(()) => {
                    panel.user_written_connection_ids.insert(profile.id);
                    // The keychain now holds the authoritative password; drop the stale legacy copy.
                    let legacy_cleared = panel.storage.clear_legacy_password(&profile.id);
                    panel.storage.scrub_legacy_copies();
                    panel.show_form = false;
                    panel.connect(profile, password, None, cx);
                    if let Err(error) = legacy_cleared {
                        panel.report_error(
                            format!(
                                "Password saved, but the old copy could not be cleared: {error}"
                            ),
                            cx,
                        );
                    }
                }
                Err(error) => {
                    tracing::error!("failed to store connection password: {error}");
                    panel.report_error(
                        format!("Could not store the password in the keychain: {error}"),
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    /// Moves legacy SQLite passwords into the credentials store. A row is only
    /// cleared after its write succeeds, so a failed write is retried next launch.
    pub(super) fn spawn_legacy_password_migration(
        migrations: Vec<LegacyPasswordMigration>,
        cx: &mut Context<Self>,
    ) {
        let provider = zed_credentials_provider::global(cx);
        cx.spawn(async move |this, cx| {
            for migration in migrations {
                let Ok(user_written) = this.update(cx, |panel, _| {
                    panel.user_written_connection_ids.contains(&migration.id)
                }) else {
                    break;
                };
                if user_written {
                    continue;
                }
                // Create-only write: if a credential already exists it is newer than this legacy copy.
                let written = provider
                    .write_credentials_if_not_exists(
                        &migration.credentials_url,
                        &migration.username,
                        migration.password.as_bytes(),
                        cx,
                    )
                    .await;
                if let Err(error) = written {
                    tracing::warn!(
                        connection_id = %migration.id.0,
                        "keeping legacy password for retry: {error}"
                    );
                    continue;
                }
                let cleared = this.update(cx, |panel, cx| {
                    if let Err(error) = panel.storage.clear_legacy_password(&migration.id) {
                        panel.report_error(
                            format!("Could not clear a migrated legacy password: {error}"),
                            cx,
                        );
                    }
                });
                if cleared.is_err() {
                    break;
                }
            }
            this.update(cx, |panel, _| panel.storage.scrub_legacy_copies())
                .ok();
        })
        .detach();
    }

    pub(super) fn connect_saved(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.saved_connections.get(index).cloned() else {
            return;
        };
        self.connect_with_stored_password(profile, window, cx);
    }

    /// Connects with the password held in the keychain. Opens the form to ask for it when none is stored.
    pub(super) fn connect_with_stored_password(
        &mut self,
        profile: ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !reserve_password_read(&self.connecting, &mut self.reading_passwords, profile.id) {
            self.report_error(
                format!("Connecting to {} is already in progress.", profile.name),
                cx,
            );
            return;
        }
        let provider = zed_credentials_provider::global(cx);
        let credentials_url = profile.credentials_url();
        cx.spawn_in(window, async move |this, cx| {
            let stored = provider.read_credentials(&credentials_url, cx).await;
            this.update_in(cx, |panel, window, cx| {
                panel.finish_connect_saved(profile, stored, window, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn finish_connect_saved(
        &mut self,
        profile: ConnectionProfile,
        stored: anyhow::Result<Option<(String, Vec<u8>)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reading_passwords.remove(&profile.id);
        match stored {
            Ok(Some((_, password_bytes))) => match String::from_utf8(password_bytes) {
                Ok(password) if !password.is_empty() => self.connect(profile, password, None, cx),
                _ => {
                    self.pending_actions.remove(&profile.id);
                    self.prompt_for_password(&profile, window, cx);
                }
            },
            Ok(None) => {
                self.pending_actions.remove(&profile.id);
                self.prompt_for_password(&profile, window, cx);
            }
            Err(error) => {
                self.pending_actions.remove(&profile.id);
                tracing::error!("failed to read connection password: {error}");
                self.error_message = Some(format!(
                    "Could not read the password from the keychain: {error}"
                ));
                cx.notify();
            }
        }
    }

    /// Opens the form for a connection whose password is missing from the store.
    pub(super) fn prompt_for_password(
        &mut self,
        profile: &ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefill_form_from_profile(profile, window, cx);
        self.show_form = true;
        self.error_message = Some(format!(
            "No saved password for {}. Enter it to connect.",
            profile.name
        ));
        cx.notify();
    }

    /// Opens a connection. `parent` is set for a database opened from the navigator; such a
    /// connection is never saved.
    pub fn connect(
        &mut self,
        profile: ConnectionProfile,
        password: String,
        parent: Option<ConnectionId>,
        cx: &mut Context<Self>,
    ) {
        if !self.connecting.insert(profile.id) {
            self.report_error(
                format!("Connecting to {} is already in progress.", profile.name),
                cx,
            );
            return;
        }
        self.error_message = None;
        // A result that arrives later must not steal a selection the user made meanwhile
        let selected_when_requested = self.connections.selected();

        let tunnel_task = profile.ssh.enabled.then(|| {
            let ssh_config = profile.ssh.clone();
            let original_host = profile.host.clone();
            let original_port = profile.port;
            cx.background_spawn(async move {
                SshTunnel::start(&ssh_config, &original_host, original_port)
            })
        });
        let driver = self.driver.clone();
        let runtime = self.runtime.clone();
        let connection_id = profile.id;

        cx.spawn(async move |this, cx| {
            let mut connect_profile = profile;
            let tunnel = match tunnel_task {
                Some(task) => match task.await {
                    Ok(tunnel) => {
                        tracing::info!(
                            "SSH tunnel established: localhost:{} -> {}:{}",
                            tunnel.local_port(),
                            connect_profile.host,
                            connect_profile.port
                        );
                        connect_profile.host = "127.0.0.1".to_string();
                        connect_profile.port = tunnel.local_port();
                        Some(tunnel)
                    }
                    Err(error) => {
                        tracing::error!("SSH tunnel failed: {error}");
                        this.update(cx, |panel, cx| {
                            panel.end_connect_attempt(connection_id);
                            panel.error_message = Some(format!("SSH tunnel failed: {error}"));
                            cx.notify();
                        })
                        .ok();
                        return;
                    }
                },
                None => None,
            };

            let driver_profile = connect_profile.clone();
            let result = runtime
                .spawn(async move { driver.connect(&driver_profile, &password).await })
                .await;

            match result {
                Ok(Ok(session)) => {
                    let session: Arc<dyn DatabaseSession> = Arc::from(session);
                    let pending = this
                        .update(cx, |panel, cx| {
                            // A second open of the same derived database can finish while the
                            // first is in flight; keep the existing node and drop this session.
                            let open = panel.open_connections();
                            let existing = parent.and_then(|parent_id| {
                                existing_derived(&open, parent_id, &connect_profile.database)
                            });
                            let parent_open = parent.is_some_and(|parent_id| {
                                panel
                                    .saved_connections
                                    .iter()
                                    .any(|profile| profile.id == parent_id)
                                    && panel.connections.get(parent_id).is_some()
                            });
                            let profile_saved = panel
                                .saved_connections
                                .iter()
                                .any(|profile| profile.id == connection_id);
                            let late = late_connect(parent, profile_saved, parent_open, existing);
                            // Dropping the session and tunnel on these early returns closes them
                            match late {
                                LateConnect::ProfileRemoved => {
                                    panel.error_message = Some(format!(
                                        "{} is no longer saved, so it was not opened. Save it again to connect.",
                                        connect_profile.name
                                    ));
                                    cx.notify();
                                    return panel.finish_late_connect(connection_id, late);
                                }
                                LateConnect::ParentClosed => {
                                    panel.error_message =
                                        Some("Parent connection was closed".to_string());
                                    cx.notify();
                                    return panel.finish_late_connect(connection_id, late);
                                }
                                LateConnect::Existing(existing) => {
                                    panel
                                        .connections
                                        .select_for_request(existing, selected_when_requested);
                                    cx.notify();
                                    return panel.finish_late_connect(connection_id, late);
                                }
                                LateConnect::Insert => {}
                            }
                            // Replacing an entry drops its old session, tunnel and tasks.
                            panel.connections.insert_for_request(
                                connection_id,
                                ActiveConnection {
                                    profile: connect_profile,
                                    session,
                                    auto_commit: true,
                                    _ssh_tunnel: tunnel,
                                    schema_tree: None,
                                    connected_at: std::time::Instant::now(),
                                    health_check_task: None,
                                    schema_task: None,
                                    databases_task: None,
                                    schema_error: None,
                                    databases: None,
                                    database_error: None,
                                    parent,
                                },
                                selected_when_requested,
                            );
                            tracing::info!("database connection established");
                            panel
                                .expanded_nodes
                                .insert(NodeKey::Connection(connection_id));
                            panel
                                .expanded_nodes
                                .insert(NodeKey::Databases(connection_id));
                            cx.emit(PanelEvent::Activate);
                            cx.notify();
                            panel.fetch_schema(connection_id, cx);
                            panel.start_health_check(connection_id, cx);
                            panel.end_connect_attempt(connection_id)
                        })
                        .ok()
                        .flatten();
                    if let Some(pending) = pending {
                        Self::run_pending_action(this.clone(), pending, cx);
                    }
                }
                Ok(Err(e)) => {
                    tracing::error!("connection failed: {e}");
                    this.update(cx, |panel, cx| {
                        panel.end_connect_attempt(connection_id);
                        panel.error_message = Some(format!("Connection failed: {e}"));
                        cx.notify();
                    })
                    .ok();
                }
                Err(e) => {
                    tracing::error!("runtime error: {e}");
                    this.update(cx, |panel, cx| {
                        panel.end_connect_attempt(connection_id);
                        panel.error_message = Some(format!("Runtime error: {e}"));
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    /// Ends a connect attempt on every exit. Returns the action that waited for it, if any.
    pub(super) fn end_connect_attempt(
        &mut self,
        connection_id: ConnectionId,
    ) -> Option<PendingAction> {
        self.connecting.remove(&connection_id);
        self.pending_actions.remove(&connection_id)
    }

    /// Ends a connect whose result was matched to an existing or refused state. The queued
    /// action still runs when the connection it waited for is open.
    pub(super) fn finish_late_connect(
        &mut self,
        connection_id: ConnectionId,
        late: LateConnect,
    ) -> Option<PendingAction> {
        let pending = self.end_connect_attempt(connection_id);
        let target = late.queued_action_target(connection_id)?;
        pending.map(|pending| PendingAction { target, ..pending })
    }

    /// Starts connecting a saved profile. Returns false when no such profile is saved.
    pub(super) fn connect_saved_by_id(
        &mut self,
        connection_id: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match self
            .saved_connections
            .iter()
            .position(|profile| profile.id == connection_id)
        {
            Some(index) => {
                self.connect_saved(index, window, cx);
                true
            }
            None => false,
        }
    }

    /// Runs an action that waited for its connection, if its editor is still the active one.
    pub(super) fn run_pending_action(
        panel: WeakEntity<Self>,
        pending: PendingAction,
        cx: &mut AsyncApp,
    ) {
        let PendingAction {
            window,
            editor,
            rerun,
            target,
        } = pending;
        let Ok((still_active, workspace, target_open)) = panel.read_with(cx, |panel, _| {
            (
                panel.active_editor.as_ref() == Some(&editor),
                panel.workspace.clone(),
                panel.session(target).is_some(),
            )
        }) else {
            return;
        };
        if !still_active {
            if let Err(error) = panel.update(cx, |panel, cx| {
                panel.report_error(
                    "The editor changed while its connection was opening, so the action did not run. Run it again."
                        .to_string(),
                    cx,
                );
            }) {
                tracing::error!("could not report a skipped action: {error}");
            }
            return;
        }
        if !target_open {
            if let Err(error) = panel.update(cx, |panel, cx| {
                panel.report_error(
                    "The connection for this action closed before it could run. Run it again."
                        .to_string(),
                    cx,
                );
            }) {
                tracing::error!("could not report a closed connection: {error}");
            }
            return;
        }
        // The rerun resolves its connection through the editor binding, so bind it first.
        // A derived target is bound for this session only.
        if let Err(error) = panel.update(cx, |panel, cx| {
            panel.bind_editor(editor.clone(), Some(target), cx);
        }) {
            tracing::error!("could not bind the editor to the action's connection: {error}");
            return;
        }
        let result = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| rerun(workspace, window, cx))
        });
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) | Err(error) => {
                tracing::error!("could not run the action after connecting: {error}");
            }
        }
    }
}

#[cfg(test)]
mod legacy_migration_tests {
    use super::LegacyPasswordMigration;
    use pgblade_core::connection::ConnectionId;

    #[test]
    fn debug_output_never_contains_the_password() {
        let migration = LegacyPasswordMigration {
            id: ConnectionId::new(),
            credentials_url: "postgres://db.example.com:5432/app".to_string(),
            username: "app".to_string(),
            password: "hunter2-secret".to_string(),
        };
        let rendered = format!("{migration:?}");
        assert!(!rendered.contains("hunter2-secret"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }
}
