//! The SQL preview, shown in place of the grid.

use editor::Editor;
use gpui::{AppContext, Context, Window};

use pgblade_core::data_edit::generate_statements;

use super::TableDataEditor;
use super::editing::Overlay;
use super::pending::sql_preview;

impl TableDataEditor {
    pub(super) fn preview_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match generate_statements(&self.table_ref(), &self.pending) {
            Ok(statements) => {
                let text = sql_preview(&statements);
                let editor = cx.new(|cx| Editor::multi_line(window, cx));
                editor.update(cx, |editor, cx| {
                    editor.set_text(text.as_str(), window, cx);
                    editor.set_read_only(true);
                });
                self.overlay = Some(Overlay::Preview { editor });
                self.edit_message = None;
            }
            Err(error) => self.edit_message = Some(error.to_string()),
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn preview_text(&self, cx: &gpui::App) -> Option<String> {
        match &self.overlay {
            Some(Overlay::Preview { editor }) => Some(editor.read(cx).text(cx)),
            _ => None,
        }
    }

    pub(super) fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }
}
