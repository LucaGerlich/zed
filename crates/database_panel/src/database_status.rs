use editor::Editor;
use std::time::Duration;

use gpui::{
    App, Context, Empty, Entity, IntoElement, ParentElement, Render, Subscription, Task,
    WeakEntity, Window,
};
use language::{Buffer, BufferEvent};
use picker::Picker;
use ui::{ButtonLike, Color, Icon, IconName, IconSize, Label, LabelSize, Tooltip, prelude::*};
use workspace::notifications::NotificationId;
use workspace::{HideStatusItem, StatusItemView, Toast, Workspace, item::ItemHandle};

use pgblade_core::connection::ConnectionId;

use crate::connection_panel::ConnectionPanel;
use crate::connection_picker::{ConnectionPickerDelegate, environment_color};
use crate::editor_binding::{buffer_key, forget_buffer_path};

/// Status bar item showing the connection bound to the active editor. Clicking it opens
/// the connection picker, which binds the editor.
pub struct DatabaseStatusItem {
    workspace: WeakEntity<Workspace>,
    _observe_connection_panel: Option<Subscription>,
    // Follows the active editor's buffer so a save-as or rename re-keys its binding
    _buffer_subscription: Option<Subscription>,
    // The session's transaction state changes without notifying the UI, so the item re-reads it
    _refresh: Task<()>,
    last_transaction_state: Option<TransactionState>,
}

/// The session state the status item displays. Redrawn only when this changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TransactionState {
    connection_id: Option<ConnectionId>,
    transaction_open: bool,
    auto_commit: bool,
    transaction_aborted: bool,
}

fn transaction_state(panel: &ConnectionPanel) -> TransactionState {
    let connection_id = panel.active_editor_binding().map(|choice| choice.id);
    let session = connection_id.and_then(|id| panel.session(id));
    TransactionState {
        connection_id,
        transaction_open: session
            .as_ref()
            .is_some_and(|session| session.in_transaction()),
        auto_commit: connection_id.is_none_or(|id| panel.auto_commit(id)),
        transaction_aborted: session
            .as_ref()
            .is_some_and(|session| session.transaction_aborted()),
    }
}

/// Records `next` and reports whether it differs from the last state that was drawn.
fn refresh_is_redraw(last: &mut Option<TransactionState>, next: TransactionState) -> bool {
    let changed = *last != Some(next);
    *last = Some(next);
    changed
}

/// How often the status item re-reads the session's transaction state.
const TRANSACTION_REFRESH: Duration = Duration::from_millis(500);

impl DatabaseStatusItem {
    pub fn new(workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let weak = workspace.weak_handle();
        let subscription = workspace
            .panel::<ConnectionPanel>(cx)
            .map(|panel| cx.observe(&panel, |_, _, cx| cx.notify()));

        let refresh = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TRANSACTION_REFRESH).await;
                if this
                    .update(cx, |this, cx| this.refresh_transaction_state(cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        Self {
            workspace: weak,
            _observe_connection_panel: subscription,
            _buffer_subscription: None,
            _refresh: refresh,
            last_transaction_state: None,
        }
    }

    fn refresh_transaction_state(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.connection_panel(cx) else {
            return;
        };
        let state = transaction_state(panel.read(cx));
        if refresh_is_redraw(&mut self.last_transaction_state, state) {
            cx.notify();
        }
    }

    fn end_transaction(
        &mut self,
        connection_id: ConnectionId,
        commit: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = self.connection_panel(cx) {
            panel.update(cx, |panel, cx| {
                panel.end_transaction(connection_id, commit, cx)
            });
        }
    }

    fn toggle_auto_commit(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        if let Some(panel) = self.connection_panel(cx) {
            panel.update(cx, |panel, cx| panel.toggle_auto_commit(connection_id, cx));
        }
    }

    fn connection_panel(&self, cx: &App) -> Option<Entity<ConnectionPanel>> {
        self.workspace
            .upgrade()?
            .read(cx)
            .panel::<ConnectionPanel>(cx)
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(panel) = self.connection_panel(cx) else {
            return;
        };
        let (editor, choices) = {
            let panel = panel.read(cx);
            (panel.active_editor(), panel.connection_choices())
        };
        let Some(editor) = editor else {
            workspace.update(cx, |workspace, cx| {
                workspace.show_toast(
                    Toast::new(
                        NotificationId::unique::<DatabaseStatusItem>(),
                        "Open a SQL editor to choose its connection.".to_string(),
                    ),
                    cx,
                );
            });
            return;
        };
        let weak_panel = panel.downgrade();
        workspace.update(cx, |workspace, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                let delegate = ConnectionPickerDelegate::new(choices, editor, weak_panel);
                Picker::uniform_list(delegate, window, cx)
            });
        });
    }

    fn bind_active_editor(&mut self, editor: Option<WeakEntity<Editor>>, cx: &mut Context<Self>) {
        let buffer = editor
            .and_then(|editor| editor.upgrade())
            .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton());
        let key = buffer.as_ref().map(|buffer| buffer_key(buffer, cx));
        self._buffer_subscription = buffer.as_ref().map(|buffer| {
            cx.subscribe(
                buffer,
                |this: &mut Self, buffer: Entity<Buffer>, event: &BufferEvent, cx| {
                    if matches!(event, BufferEvent::FileHandleChanged) {
                        forget_buffer_path(&buffer);
                        this.rekey_active_buffer(buffer, cx);
                    }
                },
            )
        });
        let Some(panel) = self.connection_panel(cx) else {
            return;
        };
        // Re-subscribe if the panel was not yet available when this item was created
        // (panels may initialize late).
        if self._observe_connection_panel.is_none() {
            self._observe_connection_panel = Some(cx.observe(&panel, |_, _, cx| cx.notify()));
        }
        panel.update(cx, |panel, cx| panel.set_active_editor(key, cx));
    }

    /// Called when the active editor's file changes (save-as, rename).
    fn rekey_active_buffer(&mut self, buffer: Entity<Buffer>, cx: &mut Context<Self>) {
        let Some(panel) = self.connection_panel(cx) else {
            return;
        };
        let key = buffer_key(&buffer, cx);
        panel.update(cx, |panel, cx| panel.rekey_active_editor(key, cx));
    }
}

impl Render for DatabaseStatusItem {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(panel) = self.connection_panel(cx) else {
            return Empty.into_any_element();
        };
        let binding = panel.read(cx).active_editor_binding();
        let TransactionState {
            connection_id,
            transaction_open,
            auto_commit,
            transaction_aborted,
        } = transaction_state(panel.read(cx));

        let (icon_color, text_color, label, tooltip) = match binding {
            Some(choice) => {
                let state = if choice.connected {
                    "Connected"
                } else {
                    "Not connected, running an action connects it"
                };
                let tooltip = format!(
                    "{state}: {} on {} ({})",
                    choice.name,
                    choice.database,
                    choice.environment.label()
                );
                (
                    environment_color(choice.environment),
                    Color::Default,
                    format!("{} / {}", choice.name, choice.database),
                    tooltip,
                )
            }
            None => (
                Color::Muted,
                Color::Muted,
                "No connection".to_string(),
                "This editor has no connection. Click to choose one.".to_string(),
            ),
        };

        let status = ButtonLike::new("database-status")
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(IconName::DatabaseZap)
                            .size(IconSize::Small)
                            .color(icon_color),
                    )
                    .child(Label::new(label).size(LabelSize::Small).color(text_color)),
            )
            .tooltip(Tooltip::text(tooltip))
            .on_click(cx.listener(|this, _event, window, cx| this.open_picker(window, cx)));

        let Some(connection_id) = connection_id else {
            return status.into_any_element();
        };
        let mode = if auto_commit {
            ButtonLike::new("database-auto-commit")
                .child(Label::new("Auto-commit").size(LabelSize::Small))
                .tooltip(Tooltip::text(
                    "Each statement commits on its own. Click to switch to manual commit.",
                ))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.toggle_auto_commit(connection_id, cx)
                }))
        } else {
            ButtonLike::new("database-auto-commit")
                .child(Label::new("Manual commit").size(LabelSize::Small).color(Color::Warning))
                .tooltip(Tooltip::text(
                    "Statements stay in one transaction until committed or rolled back. Click to switch to auto-commit.",
                ))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.toggle_auto_commit(connection_id, cx)
                }))
        };

        let mut row = h_flex().gap_1().child(status).child(mode);
        if transaction_aborted {
            row = row.child(
                Label::new("\u{25CF} Transaction aborted")
                    .size(LabelSize::Small)
                    .color(Color::Error),
            );
        } else if transaction_open {
            row = row.child(
                Label::new("\u{25CF} Transaction")
                    .size(LabelSize::Small)
                    .color(Color::Warning),
            );
        }
        if transaction_open {
            // An aborted transaction cannot commit: offering Commit would only fail
            if !transaction_aborted {
                row = row.child(
                    ButtonLike::new("database-commit")
                        .child(Label::new("Commit").size(LabelSize::Small))
                        .tooltip(Tooltip::text("Commit the open transaction"))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.end_transaction(connection_id, true, cx)
                        })),
                );
            }
            row = row.child(
                ButtonLike::new("database-rollback")
                    .child(Label::new("Rollback").size(LabelSize::Small))
                    .tooltip(Tooltip::text("Roll back the open transaction"))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.end_transaction(connection_id, false, cx)
                    })),
            );
        }
        row.into_any_element()
    }
}

impl StatusItemView for DatabaseStatusItem {
    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }

    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The status bar calls this from inside Workspace::update, where the workspace and the
        // item cannot be read, so the item is only held weakly until that update has ended.
        let weak_item = active_pane_item.map(|item| item.downgrade_item());
        cx.defer_in(window, move |this, _window, cx| {
            let editor = weak_item
                .and_then(|item| item.upgrade())
                .and_then(|item| item.act_as::<Editor>(cx))
                .map(|editor| editor.downgrade());
            this.bind_active_editor(editor, cx);
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};
    use project::{FakeFs, Project};
    use workspace::{AppState, Workspace};

    use super::DatabaseStatusItem;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            AppState::test(cx);
            editor::init(cx);
        });
    }

    #[gpui::test]
    async fn adding_the_status_item_while_the_workspace_is_leased_does_not_panic(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let window = cx.add_window(|window, cx| Workspace::test_new(project.clone(), window, cx));
        window
            .update(cx, |workspace, window, cx| {
                let item = cx.new(|cx| DatabaseStatusItem::new(workspace, cx));
                workspace.status_bar().update(cx, |status_bar, cx| {
                    status_bar.add_right_item(item, window, cx);
                });
            })
            .expect("workspace window");
        cx.run_until_parked();
    }
}

#[cfg(test)]
mod redraw_tests {
    use super::*;

    fn state(transaction_open: bool, transaction_aborted: bool) -> TransactionState {
        TransactionState {
            connection_id: None,
            transaction_open,
            auto_commit: true,
            transaction_aborted,
        }
    }

    #[test]
    fn unchanged_transaction_state_does_not_request_a_redraw() {
        let mut last = None;
        assert!(refresh_is_redraw(&mut last, state(false, false)));
        assert!(!refresh_is_redraw(&mut last, state(false, false)));
        assert!(!refresh_is_redraw(&mut last, state(false, false)));
    }

    #[test]
    fn changed_transaction_state_requests_one_redraw() {
        let mut last = Some(state(false, false));
        assert!(refresh_is_redraw(&mut last, state(true, false)));
        assert!(!refresh_is_redraw(&mut last, state(true, false)));
        assert!(refresh_is_redraw(&mut last, state(true, true)));
    }
}
