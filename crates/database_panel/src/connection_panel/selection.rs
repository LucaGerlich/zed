use super::ConnectionPanel;
use crate::navigator_key::NodeKey;
use gpui::*;
use pgblade_core::connection::ConnectionId;
use pgblade_core::driver::DatabaseSession;
use std::sync::Arc;

impl ConnectionPanel {
    pub(super) fn toggle_node(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        if !self.expanded_nodes.remove(key) {
            self.expanded_nodes.insert(key.clone());
        }
        cx.notify();
    }

    /// Selects an open connection and points completions at its schema.
    pub fn select_connection(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        if !self.connections.select(connection_id) {
            return;
        }
        cx.notify();
    }

    /// The connection a workspace action acts on: the selected one, or the only
    /// open one. With several open and none selected, the user is asked to select.
    pub(super) fn target_connection(&mut self, cx: &mut Context<Self>) -> Option<ConnectionId> {
        if let Some(connection_id) = self.connections.active_id() {
            return Some(connection_id);
        }
        if self.connections.connected_ids().len() > 1 {
            self.report_error(
                "Select a connection in the navigator first.".to_string(),
                cx,
            );
        }
        None
    }

    pub fn disconnect_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(connection_id) = self.target_connection(cx) {
            self.request_disconnect(connection_id, window, cx);
        }
    }

    pub fn refresh_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(connection_id) = self.target_connection(cx) {
            self.fetch_schema(connection_id, cx);
        }
    }

    /// The open connection that owns `session`, if any.
    pub fn connection_for_session(
        &self,
        session: &Arc<dyn DatabaseSession>,
    ) -> Option<ConnectionId> {
        self.connections
            .connected_ids()
            .into_iter()
            .find(|connection_id| {
                self.session(*connection_id)
                    .is_some_and(|open| Arc::ptr_eq(&open, session))
            })
    }

    pub(super) fn is_expanded(&self, key: &NodeKey) -> bool {
        self.expanded_nodes.contains(key)
    }
}
