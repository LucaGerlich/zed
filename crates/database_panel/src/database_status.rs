use editor::Editor;
use gpui::{
    App, Context, Empty, Entity, IntoElement, ParentElement, Render, Subscription, WeakEntity,
    Window,
};
use picker::Picker;
use ui::{ButtonLike, Color, Icon, IconName, IconSize, Label, LabelSize, Tooltip, prelude::*};
use workspace::{HideStatusItem, StatusItemView, Workspace, item::ItemHandle};

use pgblade_core::connection::Environment;

use crate::connection_panel::ConnectionPanel;
use crate::connection_picker::ConnectionPickerDelegate;
use crate::editor_binding::editor_key;

/// Status bar item showing the connection bound to the active editor. Clicking it opens
/// the connection picker, which binds the editor.
pub struct DatabaseStatusItem {
    workspace: WeakEntity<Workspace>,
    _observe_connection_panel: Option<Subscription>,
}

impl DatabaseStatusItem {
    pub fn new(workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let weak = workspace.weak_handle();
        let subscription = workspace
            .panel::<ConnectionPanel>(cx)
            .map(|panel| cx.observe(&panel, |_, _, cx| cx.notify()));

        Self {
            workspace: weak,
            _observe_connection_panel: subscription,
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
}

impl Render for DatabaseStatusItem {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(panel) = self.connection_panel(cx) else {
            return Empty.into_any_element();
        };
        let binding = panel.read(cx).active_editor_binding();

        let (icon_color, text_color, label, tooltip) = match binding {
            Some(choice) => {
                let icon_color = match choice.environment {
                    Environment::Production => Color::Error,
                    Environment::Staging => Color::Warning,
                    _ => Color::Success,
                };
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
                    icon_color,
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

        ButtonLike::new("database-status")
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
            .on_click(cx.listener(|this, _event, window, cx| this.open_picker(window, cx)))
            .into_any_element()
    }
}

impl StatusItemView for DatabaseStatusItem {
    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }

    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Re-subscribe to the connection panel if it was not yet available
        // when this status item was first created (panels may initialize late).
        if self._observe_connection_panel.is_none()
            && let Some(panel) = self.connection_panel(cx)
        {
            self._observe_connection_panel = Some(cx.observe(&panel, |_, _, cx| cx.notify()));
        }

        let editor = active_pane_item.and_then(|item| item.act_as::<Editor>(cx));
        let key = editor.and_then(|editor| editor_key(editor.read(cx), cx));
        if let Some(panel) = self.connection_panel(cx) {
            panel.update(cx, |panel, cx| panel.set_active_editor(key, cx));
        }
        cx.notify();
    }
}
