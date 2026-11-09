use super::ConnectionPanel;
use super::close::CloseIntent;
use gpui::*;
use pgblade_core::connection::{ConnectionId, ConnectionProfile};

impl ConnectionPanel {
    /// A failed load keeps the previous list and shows the error. Unreadable rows
    /// are listed separately so the readable connections stay usable.
    pub(super) fn reload_saved_connections(&mut self, cx: &mut Context<Self>) {
        match self.storage.load_connections() {
            Ok(loaded) => {
                for row in &loaded.unreadable {
                    tracing::warn!(
                        "saved connection '{}' cannot be loaded: {}",
                        row.name,
                        row.reason
                    );
                }
                self.saved_connections = loaded.profiles;
                self.unreadable_connections = loaded.unreadable;
            }
            Err(error) => {
                self.report_error(format!("Could not load saved connections: {error}"), cx);
            }
        }
    }

    /// Deletes a saved connection after resolving its pending edits and open transaction, then
    /// asks for confirmation. The profile is captured by id, so the answer cannot delete a
    /// different row if the list changes while the prompt is open.
    pub(super) fn delete_connection(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.saved_connections.get(index) else {
            return;
        };
        let id = conn.id;
        self.resolve_before_close(id, CloseIntent::Delete, window, cx);
    }

    pub(super) fn confirm_delete(
        &mut self,
        id: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self
            .saved_connections
            .iter()
            .find(|conn| conn.id == id)
            .map(|conn| conn.name.clone())
        else {
            tracing::warn!("delete requested for a connection that no longer exists");
            return;
        };
        let message = format!("Delete connection '{name}'?");
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some("Its saved password will be removed from the keychain."),
            &["Delete", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if let Ok(0) = answer.await {
                this.update(cx, |panel, cx| panel.remove_connection(id, cx))
                    .ok();
            }
        })
        .detach();
    }

    pub(super) fn remove_connection(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        if let Err(error) = self.storage.delete_connection(&id) {
            self.error_message = Some(format!("Could not delete connection: {error}"));
            cx.notify();
            return;
        }
        self.reload_saved_connections(cx);
        if let Err(error) = self.storage.delete_editor_bindings_for_connection(&id) {
            self.report_error(
                format!("Could not remove the editor bindings of the deleted connection: {error}"),
                cx,
            );
        }
        self.editor_bindings.retain(|_, bound| *bound != id);
        self.pending_actions.remove(&id);
        self.close_connections(id);
        Self::delete_stored_password(id.credentials_url(), cx);
        cx.notify();
    }

    pub(super) fn delete_unreadable_connection(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.unreadable_connections.get(index).cloned() else {
            return;
        };
        if let Err(error) = self.storage.delete_connection_row(row.rowid) {
            self.report_error(
                format!("Could not delete connection '{}': {error}", row.name),
                cx,
            );
            return;
        }
        if let Some(id) = row.id {
            Self::delete_stored_password(id.credentials_url(), cx);
        }
        self.reload_saved_connections(cx);
        cx.notify();
    }

    pub(super) fn delete_stored_password(credentials_url: String, cx: &mut Context<Self>) {
        let provider = zed_credentials_provider::global(cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = provider.delete_credentials(&credentials_url, cx).await {
                tracing::warn!("failed to delete connection password: {error}");
                this.update(cx, |panel, cx| {
                    panel.error_message = Some(format!(
                        "Connection was deleted but its keychain password could not be removed: {error}"
                    ));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Child-row actions (SQL generation, previews, admin queries) run on the
    /// active connection, so they are offered only for it.
    pub(super) fn is_actionable(&self, connection_id: ConnectionId) -> bool {
        self.active_connection_id() == Some(connection_id)
    }

    pub(super) fn edit_connection(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.saved_connections.get(index).cloned() else {
            return;
        };
        self.prefill_form_from_profile(&profile, window, cx);
        self.form_is_copy = false;
        self.show_form = true;
        self.error_message = None;
        cx.notify();
    }

    /// Opens the form with a copy of a saved connection under a new id. The
    /// keychain password is not copied, so it has to be entered again.
    pub(super) fn duplicate_connection(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.saved_connections.get(index).cloned() else {
            return;
        };
        let copy = ConnectionProfile {
            id: ConnectionId::new(),
            name: format!("{} (copy)", profile.name),
            ..profile
        };
        self.prefill_form_from_profile(&copy, window, cx);
        self.editing_connection_id = None;
        self.form_is_copy = true;
        self.show_form = true;
        self.error_message = None;
        cx.notify();
    }
}
