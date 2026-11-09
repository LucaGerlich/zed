use std::ops::Range;

use editor::{Anchor, Editor, HighlightKey, MultiBufferOffset, SelectionEffects};
use gpui::{App, Context, Entity, Focusable as _, Subscription, WeakEntity, Window};
use language::{Buffer, BufferEvent};

use crate::result_panel::ResultPanel;

// `version` is the buffer version the text was read at; after an edit the offsets are stale.
#[derive(Clone)]
pub(crate) struct EditorRun {
    pub(crate) editor: WeakEntity<Editor>,
    pub(crate) buffer: Entity<Buffer>,
    pub(crate) version: clock::Global,
}

impl EditorRun {
    pub(crate) fn new(editor: &Entity<Editor>, cx: &App) -> Option<Self> {
        let buffer = editor.read(cx).buffer().read(cx).as_singleton()?.clone();
        let version = buffer.read(cx).version();
        Some(Self {
            editor: editor.downgrade(),
            buffer,
            version,
        })
    }
}

// Cleared on the first edit: the error may no longer describe the text.
pub(crate) struct ErrorHighlight {
    editor: WeakEntity<Editor>,
    buffer: Entity<Buffer>,
    version: clock::Global,
    range: Range<Anchor>,
    pub(crate) tab_id: u64,
    _edit_subscription: Subscription,
}

pub(crate) fn show(
    run: &EditorRun,
    buffer_range: Range<usize>,
    tab_id: u64,
    cx: &mut Context<ResultPanel>,
) -> Option<ErrorHighlight> {
    let editor = run.editor.upgrade()?;
    if run.buffer.read(cx).version() != run.version {
        return None;
    }
    let range = editor.update(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let range = snapshot.anchor_before(MultiBufferOffset(buffer_range.start))
            ..snapshot.anchor_after(MultiBufferOffset(buffer_range.end));
        editor.highlight_background(
            HighlightKey::SqlErrorPosition,
            std::slice::from_ref(&range),
            |_, theme| theme.status().error_background.opacity(0.4),
            cx,
        );
        range
    });
    let edit_subscription = cx.subscribe(&run.buffer, |panel, buffer, event: &BufferEvent, cx| {
        let highlights_this_buffer = panel
            .error_highlight
            .as_ref()
            .is_some_and(|highlight| highlight.buffer == buffer);
        if highlights_this_buffer && matches!(event, BufferEvent::Edited { .. }) {
            panel.dismiss_error_highlight(cx);
        }
    });
    Some(ErrorHighlight {
        editor: run.editor.clone(),
        buffer: run.buffer.clone(),
        version: run.version.clone(),
        range,
        tab_id,
        _edit_subscription: edit_subscription,
    })
}

impl ErrorHighlight {
    pub(crate) fn is_current(&self, cx: &App) -> bool {
        self.editor.upgrade().is_some() && self.buffer.read(cx).version() == self.version
    }

    // Called from a deferred task: an edit inside the editor cannot update the editor again.
    pub(crate) fn clear(self, cx: &mut App) {
        if let Some(editor) = self.editor.upgrade() {
            editor.update(cx, |editor, cx| {
                editor.clear_background_highlights(HighlightKey::SqlErrorPosition, cx);
            });
        }
    }

    pub(crate) fn reveal(&self, window: &mut Window, cx: &mut App) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let range = self.range.clone();
        editor.update(cx, |editor, cx| {
            editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
                selections.select_anchor_ranges(vec![range]);
            });
            window.focus(&editor.focus_handle(cx), cx);
        });
    }
}
