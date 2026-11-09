//! The SQL preview and the multi-line cell viewer, shown in place of the grid.

use editor::Editor;
use gpui::{AppContext, Context, Window};

use pgblade_core::data_edit::{CellTarget, generate_statements};

use super::TableDataEditor;
use super::editing::Overlay;
use super::pending::sql_preview;

const VIEWER_NOTE: &str =
    "Long or multi-line values are edited here. The full cell viewer arrives in M4.";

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

    pub(super) fn open_viewer(
        &mut self,
        target: CellTarget,
        column: usize,
        prefill: String,
        original: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = cx.new(|cx| Editor::multi_line(window, cx));
        editor.update(cx, |editor, cx| {
            editor.set_text(prefill.as_str(), window, cx)
        });
        self.overlay = Some(Overlay::Viewer {
            editor,
            target,
            column,
            prefill,
            original,
        });
        self.edit_message = Some(VIEWER_NOTE.to_string());
        cx.notify();
    }

    pub(super) fn commit_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (editor, target, column, prefill, original) = match self.overlay.as_ref() {
            Some(Overlay::Viewer {
                editor,
                target,
                column,
                prefill,
                original,
            }) => (
                editor.clone(),
                target.clone(),
                *column,
                prefill.clone(),
                original.clone(),
            ),
            _ => return,
        };
        let text = editor.read(cx).text(cx);
        match self.commit_text(target, column, &prefill, original.as_deref(), text) {
            Ok(()) => {
                self.overlay = None;
                self.edit_message = None;
            }
            Err(message) => self.edit_message = Some(message),
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }
}
