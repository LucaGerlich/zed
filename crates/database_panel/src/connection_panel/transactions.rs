use super::ConnectionPanel;
use super::close::CloseIntent;
use gpui::*;
use pgblade_core::connection::ConnectionId;
use pgblade_core::driver::DatabaseSession;
use std::sync::Arc;

impl ConnectionPanel {
    /// An aborted transaction cannot commit, so the prompt offers Rollback and Cancel only.
    pub(super) fn prompt_open_transaction(
        &mut self,
        session: Arc<dyn DatabaseSession>,
        aborted: bool,
        connection_id: ConnectionId,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, detail, labels): (&str, &str, &[&str]) = if aborted {
            (
                "The open transaction failed and cannot commit",
                "Roll it back, or cancel the close.",
                &["Rollback", "Cancel"],
            )
        } else {
            (
                "A transaction is open on this connection",
                "Commit it, roll it back, or cancel.",
                &["Commit", "Rollback", "Cancel"],
            )
        };
        let answer = window.prompt(PromptLevel::Warning, title, Some(detail), labels, cx);
        let panel = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let Ok(choice) = answer.await else {
                return;
            };
            let commit = match (aborted, choice) {
                (false, 0) => true,
                (false, 1) | (true, 0) => false,
                _ => return,
            };
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if commit {
                        session.commit().await
                    } else {
                        session.rollback().await
                    }
                })
                .await;
            match outcome {
                Ok(()) => {
                    if let Err(error) = panel.update_in(cx, |panel, window, cx| {
                        panel.resolve_before_close(connection_id, intent, window, cx);
                    }) {
                        tracing::warn!(%error, "connection panel closed before the close resumed");
                    }
                }
                Err(error) => {
                    if let Err(update_error) = panel.update(cx, |panel, cx| {
                        panel.report_error(format!("Could not end the transaction: {error}"), cx)
                    }) {
                        tracing::warn!(%update_error, "connection panel closed before the error was shown");
                    }
                }
            }
        })
        .detach();
    }

    /// Whether the connection commits each statement itself (auto-commit) or keeps one
    /// transaction open until it is committed or rolled back.
    pub fn auto_commit(&self, connection_id: ConnectionId) -> bool {
        self.connections
            .get(connection_id)
            .is_some_and(|connection| connection.auto_commit)
    }

    pub fn toggle_auto_commit(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        let Some(connection) = self.connections.get(connection_id) else {
            return;
        };
        // Auto-commit would apply the next statement inside the open transaction without saying so
        if !connection.auto_commit && connection.session.in_transaction() {
            self.report_error(
                "Commit or roll back the open transaction first".to_string(),
                cx,
            );
            return;
        }
        let Some(connection) = self.connections.get_mut(connection_id) else {
            return;
        };
        connection.auto_commit = !connection.auto_commit;
        connection.session.set_auto_commit(connection.auto_commit);
        cx.notify();
    }

    /// Commits or rolls back the open transaction of a connection. A failure is reported
    /// and leaves the transaction as the session tracks it.
    pub fn end_transaction(
        &mut self,
        connection_id: ConnectionId,
        commit: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if commit {
                        session.commit().await
                    } else {
                        session.rollback().await
                    }
                })
                .await;
            if let Err(error) = outcome {
                this.update(cx, |panel, cx| {
                    panel.report_error(format!("Could not end the transaction: {error}"), cx)
                })
                .ok();
            }
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }
}
