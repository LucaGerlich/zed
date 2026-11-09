use super::ConnectionPanel;
use crate::derived_connection::connections_to_close;
use crate::table_data_editor::TableDataEditor;
use gpui::*;
use pgblade_core::connection::ConnectionId;

/// What a close (disconnect or delete) is for. Both first resolve pending edits and an open
/// transaction on the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CloseIntent {
    Disconnect,
    Delete,
}

/// What still has to be resolved before a connection closes. Pending edits come first: saving
/// them runs inside the open transaction, so the transaction prompt follows the edit prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClosePrompt {
    Clear,
    PendingEdits,
    OpenTransaction,
}

pub(super) fn next_close_prompt(
    has_pending_edits: bool,
    has_open_transaction: bool,
) -> ClosePrompt {
    match (has_pending_edits, has_open_transaction) {
        (true, _) => ClosePrompt::PendingEdits,
        (false, true) => ClosePrompt::OpenTransaction,
        (false, false) => ClosePrompt::Clear,
    }
}

pub(super) const SAVE_NOT_APPLIED: &str =
    "The table edits were not saved, so the connection stays open. The table editor shows why.";

/// Saves every editor and waits until each save has applied. A save that fails or is cancelled
/// drops its callback unsent, which the closed channel reports here.
pub(super) async fn save_editors_and_wait(
    editors: &[Entity<TableDataEditor>],
    cx: &mut AsyncWindowContext,
) -> bool {
    let mut applied = Vec::with_capacity(editors.len());
    for editor in editors {
        let (sender, receiver) = futures::channel::oneshot::channel::<()>();
        let started = editor.update_in(cx, |editor, window, cx| {
            editor.start_save(
                window,
                cx,
                Box::new(move |_: &mut App| {
                    if sender.send(()).is_err() {
                        tracing::warn!("save applied after the close prompt was dismissed");
                    }
                }),
            );
        });
        if let Err(error) = started {
            tracing::warn!(%error, "table editor closed before its save started");
        }
        applied.push(receiver);
    }
    let mut all_applied = true;
    for receiver in applied {
        if receiver.await.is_err() {
            all_applied = false;
        }
    }
    all_applied
}

impl ConnectionPanel {
    /// Closes one connection. Its session, SSH tunnel and background tasks are dropped.
    pub fn disconnect(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        self.close_connections(connection_id);
        self.show_form = false;
        self.ssh_enabled = false;
        // Reload saved connections so the list is fresh
        self.reload_saved_connections(cx);
        tracing::info!(
            "connection closed, {} still open",
            self.connections.connected_ids().len()
        );
        cx.notify();
    }

    /// Disconnects after resolving pending table edits and an open transaction on the connection.
    pub fn request_disconnect(
        &mut self,
        connection_id: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resolve_before_close(connection_id, CloseIntent::Disconnect, window, cx);
    }

    /// Runs the close that `intent` names once nothing blocks it. Pending table edits are saved
    /// or discarded first, then an open transaction is committed or rolled back. A failed save
    /// or transaction end keeps the connection open and reports why.
    pub(super) fn resolve_before_close(
        &mut self,
        connection_id: ConnectionId,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dirty = self.editors_with_pending_changes(connection_id, cx);
        let session = self.session(connection_id);
        let transaction_open = session
            .as_ref()
            .is_some_and(|session| session.in_transaction());
        match next_close_prompt(!dirty.is_empty(), transaction_open) {
            ClosePrompt::Clear => self.finish_close(connection_id, intent, window, cx),
            ClosePrompt::PendingEdits => {
                self.prompt_pending_edits(dirty, connection_id, intent, window, cx)
            }
            ClosePrompt::OpenTransaction => {
                let Some(session) = session else {
                    return;
                };
                let aborted = session.transaction_aborted();
                self.prompt_open_transaction(session, aborted, connection_id, intent, window, cx)
            }
        }
    }

    pub(super) fn editors_with_pending_changes(
        &self,
        connection_id: ConnectionId,
        cx: &App,
    ) -> Vec<Entity<TableDataEditor>> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Vec::new();
        };
        workspace
            .read(cx)
            .items_of_type::<TableDataEditor>(cx)
            .filter(|editor| editor.read(cx).has_pending_changes_on(connection_id))
            .collect()
    }

    pub(super) fn finish_close(
        &mut self,
        connection_id: ConnectionId,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match intent {
            CloseIntent::Disconnect => self.disconnect(connection_id, cx),
            CloseIntent::Delete => self.confirm_delete(connection_id, window, cx),
        }
    }

    pub(super) fn prompt_pending_edits(
        &mut self,
        dirty: Vec<Entity<TableDataEditor>>,
        connection_id: ConnectionId,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            "Table edits are pending on this connection",
            Some("Save them, discard them, or cancel."),
            &["Save", "Discard", "Cancel"],
            cx,
        );
        let panel = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let Ok(choice) = answer.await else {
                return;
            };
            match choice {
                0 => {
                    if !save_editors_and_wait(&dirty, cx).await {
                        if let Err(error) = panel.update(cx, |panel, cx| {
                            panel.report_error(SAVE_NOT_APPLIED.to_string(), cx)
                        }) {
                            tracing::warn!(%error, "connection panel closed before the save error was shown");
                        }
                        return;
                    }
                }
                1 => {
                    for editor in dirty {
                        editor.update(cx, |editor, cx| editor.discard_pending_changes(cx));
                    }
                }
                _ => return,
            }
            if let Err(error) = panel.update_in(cx, |panel, window, cx| {
                panel.resolve_before_close(connection_id, intent, window, cx);
            }) {
                tracing::warn!(%error, "connection panel closed before the close resumed");
            }
        })
        .detach();
    }

    /// Drops a connection and every connection derived from it. Derived connections are
    /// session-only, so their editor bindings are forgotten with them.
    pub(super) fn close_connections(&mut self, connection_id: ConnectionId) {
        for id in connections_to_close(connection_id, &self.open_connections()) {
            if self.is_derived(id) {
                self.editor_bindings.retain(|_, bound| *bound != id);
            }
            self.pending_actions.remove(&id);
            self.connections.remove(id);
            self.expanded_nodes.retain(|key| key.connection() != id);
        }
    }

    /// Returns a formatted status bar string for the active connection, showing its uptime.
    pub fn status_bar_text(&self) -> Option<String> {
        let connection = self.active_connection()?;
        let profile = &connection.profile;
        let secs = connection.connected_at.elapsed().as_secs();
        let uptime = if secs < 60 {
            format!("{secs}s")
        } else if secs < 3600 {
            format!("{}m", secs / 60)
        } else {
            format!("{}h", secs / 3600)
        };
        Some(format!("{}@{} ({uptime})", profile.database, profile.host))
    }
}
