use super::ConnectionPanel;
use crate::derived_connection::{OpenConnection, derive_profile, existing_derived};
use crate::navigator_key::{Category, NodeKey};
use gpui::*;
use pgblade_core::connection::{ConnectionId, ConnectionProfile};
use pgblade_core::driver::DatabaseSession;
use pgblade_core::schema::{DatabaseInfo, SchemaTree};
use std::sync::Arc;

impl ConnectionPanel {
    /// Snapshot of the open connections for the derived-connection rules.
    pub(super) fn open_connections(&self) -> Vec<OpenConnection> {
        self.connections
            .connected_ids()
            .into_iter()
            .filter_map(|id| {
                self.connections.get(id).map(|entry| OpenConnection {
                    id,
                    parent: entry.parent,
                    database: entry.profile.database.clone(),
                })
            })
            .collect()
    }

    /// Open connections derived from the saved connection `parent`, sorted by name.
    pub(super) fn derived_profiles_of(&self, parent: ConnectionId) -> Vec<ConnectionProfile> {
        let mut profiles: Vec<ConnectionProfile> = self
            .connections
            .connected_ids()
            .into_iter()
            .filter_map(|id| self.connections.get(id))
            .filter(|entry| entry.parent == Some(parent))
            .map(|entry| entry.profile.clone())
            .collect();
        profiles.sort_by(|left, right| left.name.cmp(&right.name));
        profiles
    }

    pub(super) fn is_derived(&self, connection_id: ConnectionId) -> bool {
        self.connections
            .get(connection_id)
            .is_some_and(|entry| entry.parent.is_some())
    }

    /// The saved connection itself, or the connection a derived one was opened from.
    pub(super) fn root_connection_id(&self, connection_id: ConnectionId) -> ConnectionId {
        self.connections
            .get(connection_id)
            .and_then(|entry| entry.parent)
            .unwrap_or(connection_id)
    }

    /// Lists the databases on the server of one open connection. A result arriving after
    /// that connection was closed or replaced is dropped.
    pub fn fetch_databases(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        let Some(entry) = self.connections.get(connection_id) else {
            return;
        };
        let session = entry.session.clone();
        let expected_session = session.clone();
        let runtime = self.runtime.clone();

        let task = cx.spawn(async move |this, cx| {
            let result = runtime
                .spawn(async move { session.list_databases().await })
                .await;
            let outcome = match result {
                Ok(Ok(databases)) => Ok(databases),
                Ok(Err(e)) => Err(format!("Could not list databases: {e}")),
                Err(e) => Err(format!("Could not list databases: runtime error: {e}")),
            };
            this.update(cx, |panel, cx| {
                panel.apply_databases(connection_id, &expected_session, outcome, cx);
            })
            .ok();
        });

        if let Some(entry) = self.connections.get_mut(connection_id) {
            entry.databases_task = Some(task);
        }
    }

    pub(super) fn apply_databases(
        &mut self,
        connection_id: ConnectionId,
        expected_session: &Arc<dyn DatabaseSession>,
        outcome: Result<Vec<DatabaseInfo>, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.connections.get_mut(connection_id) else {
            return;
        };
        if !Arc::ptr_eq(&entry.session, expected_session) {
            return;
        }
        match outcome {
            Ok(databases) => {
                entry.databases = Some(databases);
                entry.database_error = None;
            }
            Err(message) => {
                entry.databases = None;
                entry.database_error = Some(message);
            }
        }
        cx.notify();
    }

    /// Opens another database on the server of `connection_id` as a derived connection,
    /// or focuses the one already open. The password is the saved parent's.
    pub fn open_database(
        &mut self,
        connection_id: ConnectionId,
        database: &str,
        cx: &mut Context<Self>,
    ) {
        let root_id = self.root_connection_id(connection_id);
        let Some(root_profile) = self
            .saved_connections
            .iter()
            .find(|profile| profile.id == root_id)
            .cloned()
        else {
            self.report_error("This connection is no longer saved.".to_string(), cx);
            return;
        };

        if root_profile.database == database {
            self.select_connection(root_id, cx);
            return;
        }
        if let Some(existing) = existing_derived(&self.open_connections(), root_id, database) {
            self.select_connection(existing, cx);
            return;
        }

        // A derived connection snapshots the parent profile at open time. Edits to the saved
        // parent reach it only when it is opened again; its password is read from the parent.
        let derived = derive_profile(&root_profile, database);
        let provider = zed_credentials_provider::global(cx);
        let credentials_url = root_profile.credentials_url();
        cx.spawn(async move |this, cx| {
            let stored = provider.read_credentials(&credentials_url, cx).await;
            this.update(cx, |panel, cx| {
                panel.finish_open_database(root_id, derived, stored, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn finish_open_database(
        &mut self,
        root_id: ConnectionId,
        derived: ConnectionProfile,
        stored: anyhow::Result<Option<(String, Vec<u8>)>>,
        cx: &mut Context<Self>,
    ) {
        match stored {
            Ok(Some((_, password_bytes))) => match String::from_utf8(password_bytes) {
                Ok(password) if !password.is_empty() => {
                    self.connect(derived, password, Some(root_id), cx);
                }
                _ => self.report_missing_password_for_database(cx),
            },
            Ok(None) => self.report_missing_password_for_database(cx),
            Err(error) => {
                tracing::error!("failed to read connection password: {error}");
                self.error_message = Some(format!(
                    "Could not read the password from the keychain: {error}"
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn report_missing_password_for_database(&mut self, cx: &mut Context<Self>) {
        self.error_message = Some(
            "No saved password for this server. Save it in Edit Connection to open other databases."
                .to_string(),
        );
        cx.notify();
    }

    /// Introspects the schema of one open connection. A result arriving after
    /// that connection was closed or replaced is dropped.
    pub fn fetch_schema(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        self.fetch_databases(connection_id, cx);
        let Some(entry) = self.connections.get(connection_id) else {
            return;
        };
        let session = entry.session.clone();
        let expected_session = session.clone();
        let runtime = self.runtime.clone();

        let task = cx.spawn(async move |this, cx| {
            let result = runtime
                .spawn(async move { session.load_schema_tree().await })
                .await;

            match result {
                Ok(Ok(tree)) => {
                    this.update(cx, |panel, cx| {
                        panel.apply_schema_tree(connection_id, &expected_session, tree, cx);
                    })
                    .ok();
                }
                Ok(Err(e)) => {
                    let message = format!("Could not load the schema: {e}");
                    this.update(cx, |panel, cx| {
                        panel.apply_schema_failure(connection_id, &expected_session, message, cx);
                    })
                    .ok();
                }
                Err(e) => {
                    let message = format!("Could not load the schema: runtime error: {e}");
                    this.update(cx, |panel, cx| {
                        panel.apply_schema_failure(connection_id, &expected_session, message, cx);
                    })
                    .ok();
                }
            }
        });

        if let Some(entry) = self.connections.get_mut(connection_id) {
            entry.schema_task = Some(task);
            entry.schema_error = None;
        }
    }

    pub(super) fn apply_schema_tree(
        &mut self,
        connection_id: ConnectionId,
        expected_session: &Arc<dyn DatabaseSession>,
        tree: SchemaTree,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.connections.get_mut(connection_id) else {
            return;
        };
        if !Arc::ptr_eq(&entry.session, expected_session) {
            return;
        }
        self.expanded_nodes
            .insert(NodeKey::Connection(connection_id));
        self.expanded_nodes.insert(NodeKey::Database(connection_id));
        for schema in &tree.schemas {
            if schema.info.is_default {
                self.expanded_nodes.insert(NodeKey::Schema {
                    connection: connection_id,
                    schema: schema.info.name.clone(),
                });
                self.expanded_nodes.insert(NodeKey::Category {
                    connection: connection_id,
                    schema: schema.info.name.clone(),
                    category: Category::Tables,
                });
            }
        }
        entry.schema_tree = Some(tree);
        entry.schema_error = None;
        cx.notify();
    }

    /// Drops the schema of a connection whose introspection failed, so completions
    /// stop offering objects that may no longer be current.
    pub(super) fn apply_schema_failure(
        &mut self,
        connection_id: ConnectionId,
        expected_session: &Arc<dyn DatabaseSession>,
        message: String,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.connections.get_mut(connection_id) else {
            return;
        };
        if !Arc::ptr_eq(&entry.session, expected_session) {
            return;
        }
        entry.schema_tree = None;
        entry.schema_error = Some(message.clone());
        self.report_error(message, cx);
    }
}
