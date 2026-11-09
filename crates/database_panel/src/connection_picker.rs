use std::sync::Arc;

use gpui::*;
use picker::{Picker, PickerDelegate};
use ui::prelude::*;

use pgblade_core::connection::{ConnectionId, Environment};

use crate::connection_panel::ConnectionPanel;
use crate::editor_binding::EditorKey;

/// One saved connection offered by the editor connection picker.
#[derive(Debug, Clone)]
pub struct ConnectionChoice {
    pub id: ConnectionId,
    pub name: String,
    pub database: String,
    pub environment: Environment,
    pub connected: bool,
}

/// The colour that marks a connection's environment in the status bar and the picker.
pub fn environment_color(environment: Environment) -> Color {
    match environment {
        Environment::Production => Color::Error,
        Environment::Staging => Color::Warning,
        Environment::Local | Environment::Development => Color::Success,
    }
}

/// Lists saved connections, connected ones first, and binds the editor to the
/// one that is confirmed.
pub struct ConnectionPickerDelegate {
    choices: Vec<ConnectionChoice>,
    filtered: Vec<usize>,
    selected: usize,
    editor: EditorKey,
    panel: WeakEntity<ConnectionPanel>,
}

impl ConnectionPickerDelegate {
    pub fn new(
        mut choices: Vec<ConnectionChoice>,
        editor: EditorKey,
        panel: WeakEntity<ConnectionPanel>,
    ) -> Self {
        choices.sort_by(|left, right| {
            right
                .connected
                .cmp(&left.connected)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
        let filtered = (0..choices.len()).collect();
        Self {
            choices,
            filtered,
            selected: 0,
            editor,
            panel,
        }
    }
}

impl PickerDelegate for ConnectionPickerDelegate {
    type ListItem = ui::ListItem;

    fn name() -> &'static str {
        "EditorConnection"
    }

    fn match_count(&self) -> usize {
        self.filtered.len()
    }

    fn selected_index(&self) -> usize {
        self.selected
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected = ix;
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Bind this editor to a connection...".into()
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query_lower = query.to_lowercase();
        self.filtered = self
            .choices
            .iter()
            .enumerate()
            .filter(|(_, choice)| {
                query_lower.is_empty()
                    || choice.name.to_lowercase().contains(&query_lower)
                    || choice.database.to_lowercase().contains(&query_lower)
            })
            .map(|(index, _)| index)
            .collect();
        self.selected = 0;
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(&index) = self.filtered.get(self.selected) else {
            return;
        };
        let connection_id = self.choices[index].id;
        if let Some(panel) = self.panel.upgrade() {
            let editor = self.editor.clone();
            panel.update(cx, |panel, cx| {
                panel.bind_editor(editor, Some(connection_id), cx);
            });
        }
        cx.emit(DismissEvent);
    }

    fn dismissed(&mut self, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {}

    fn render_match(
        &self,
        row_index: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let &index = self.filtered.get(row_index)?;
        let choice = &self.choices[index];
        let detail = if choice.connected {
            format!("{} (connected)", choice.database)
        } else {
            choice.database.clone()
        };

        Some(
            ui::ListItem::new(SharedString::from(format!("editor-connection-{row_index}")))
                .inset(true)
                .spacing(ui::ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .gap_2()
                        .w_full()
                        .child(
                            ui::Icon::new(ui::IconName::DatabaseZap)
                                .size(ui::IconSize::Small)
                                .color(environment_color(choice.environment)),
                        )
                        .child(ui::Label::new(choice.name.clone()).size(ui::LabelSize::Small))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().colors().text_muted)
                                .child(detail),
                        ),
                ),
        )
    }
}
