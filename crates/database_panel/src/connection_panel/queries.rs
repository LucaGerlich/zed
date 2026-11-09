use super::ActiveConnection;
use super::ConnectionPanel;
use crate::editor_binding::EditorKey;
use gpui::*;
use pgblade_core::connection::{ConnectionId, ConnectionProfile, Environment};
use pgblade_core::driver::DatabaseSession;
use pgblade_core::schema::SchemaTree;
use std::sync::Arc;
use tokio::runtime::Runtime;

impl ConnectionPanel {
    /// Returns true if there are saved connections in storage.
    pub fn has_saved_connections(&self) -> bool {
        !self.saved_connections.is_empty() || !self.unreadable_connections.is_empty()
    }

    /// The editor the workspace is showing, as a binding key.
    pub fn active_editor(&self) -> Option<EditorKey> {
        self.active_editor.clone()
    }

    pub fn active_connection_id(&self) -> Option<ConnectionId> {
        self.connections.active_id()
    }

    pub fn selected_connection(&self) -> Option<ConnectionId> {
        self.connections.selected()
    }

    pub fn connected_ids(&self) -> Vec<ConnectionId> {
        self.connections.connected_ids()
    }

    pub fn session(&self, connection_id: ConnectionId) -> Option<Arc<dyn DatabaseSession>> {
        self.connections
            .get(connection_id)
            .map(|connection| connection.session.clone())
    }

    pub fn profile(&self, connection_id: ConnectionId) -> Option<&ConnectionProfile> {
        self.connections
            .get(connection_id)
            .map(|connection| &connection.profile)
    }

    pub fn schema_error(&self, connection_id: ConnectionId) -> Option<&str> {
        self.connections
            .get(connection_id)
            .and_then(|connection| connection.schema_error.as_deref())
    }

    pub fn schema_tree(&self, connection_id: ConnectionId) -> Option<&SchemaTree> {
        self.connections
            .get(connection_id)
            .and_then(|connection| connection.schema_tree.as_ref())
    }

    pub fn environment(&self, connection_id: ConnectionId) -> Option<Environment> {
        self.profile(connection_id)
            .map(|profile| profile.environment)
    }

    pub fn active_session(&self) -> Option<Arc<dyn DatabaseSession>> {
        self.active_connection_id()
            .and_then(|connection_id| self.session(connection_id))
    }

    pub fn active_profile(&self) -> Option<&ConnectionProfile> {
        self.active_connection()
            .map(|connection| &connection.profile)
    }

    pub fn active_schema_tree(&self) -> Option<&SchemaTree> {
        self.active_connection()
            .and_then(|connection| connection.schema_tree.as_ref())
    }

    pub fn active_environment(&self) -> Option<Environment> {
        self.active_profile().map(|profile| profile.environment)
    }

    pub(super) fn active_connection(&self) -> Option<&ActiveConnection> {
        self.active_connection_id()
            .and_then(|connection_id| self.connections.get(connection_id))
    }

    /// Returns the tokio runtime used for database operations.
    pub fn runtime(&self) -> Arc<Runtime> {
        self.runtime.clone()
    }

    /// Save a query to the history store.
    pub fn save_to_history(&mut self, sql: &str, cx: &mut Context<Self>) {
        let database = self
            .active_profile()
            .map(|p| p.database.as_str())
            .unwrap_or("");
        let record = pgblade_core::query::QueryRecord {
            id: pgblade_core::query::QueryId::new(),
            sql: sql.to_string(),
            classification: pgblade_core::classifier::classify_sql(sql),
            executed_at: chrono::Utc::now(),
            duration_ms: None,
            row_count: None,
            error: None,
            database: database.to_string(),
        };
        if let Err(error) = self.storage.save_query(&record) {
            self.report_error(format!("Could not save query history: {error}"), cx);
        }
    }

    pub fn load_history(
        &self,
    ) -> Result<Vec<pgblade_core::query::QueryRecord>, pgblade_core::storage::StorageError> {
        self.storage.load_recent_history(100)
    }

    /// Saves the SQL as a bookmark, named by its first line (up to 50 chars).
    pub fn save_bookmark(&mut self, sql: &str, cx: &mut Context<Self>) {
        let name: String = sql
            .lines()
            .next()
            .unwrap_or("Query")
            .chars()
            .take(50)
            .collect();
        if let Err(error) = self.storage.save_bookmark(&name, sql) {
            self.report_error(format!("Could not save bookmark: {error}"), cx);
        }
    }

    pub fn load_bookmarks(
        &self,
    ) -> Result<Vec<(String, String, String, String)>, pgblade_core::storage::StorageError> {
        self.storage.load_bookmarks()
    }
}
