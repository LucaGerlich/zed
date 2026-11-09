use std::ops::Range;

use editor::{Anchor, Editor, HighlightKey, MultiBufferOffset, SelectionEffects};
use gpui::{App, Context, Entity, Focusable as _, Subscription, WeakEntity, Window};
use language::{Buffer, BufferEvent};

use crate::result_panel::ResultPanel;

/// Where a statement run from an editor came from. `version` is the buffer version the
/// statement text was read at: once the buffer changes, buffer offsets no longer locate it.
#[derive(Clone)]
pub(crate) struct EditorRun {
    pub(crate) editor: WeakEntity<Editor>,
    pub(crate) buffer: Entity<Buffer>,
    pub(crate) version: clock::Global,
}

impl EditorRun {
    /// None unless the editor shows a single buffer, which is the only kind a run reads from.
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

/// The server error shown in an editor. Its anchors follow edits, but the highlight is cleared
/// on the first edit because the error may no longer describe the text.
pub(crate) struct ErrorHighlight {
    editor: WeakEntity<Editor>,
    buffer: Entity<Buffer>,
    version: clock::Global,
    range: Range<Anchor>,
    pub(crate) tab_id: u64,
    _edit_subscription: Subscription,
}

/// Highlights `buffer_range` in the run's editor. None when the editor is gone or the buffer
/// was edited after the statement was read, since the offsets are then stale.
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
    /// True while the editor is alive and its buffer has not changed since the error arrived.
    pub(crate) fn is_current(&self, cx: &App) -> bool {
        self.editor.upgrade().is_some() && self.buffer.read(cx).version() == self.version
    }

    /// Clears the highlight from the editor. The caller must not hold the editor's lease, so
    /// a clear triggered by an edit inside the editor is deferred.
    pub(crate) fn clear(self, cx: &mut App) {
        if let Some(editor) = self.editor.upgrade() {
            editor.update(cx, |editor, cx| {
                editor.clear_background_highlights(HighlightKey::SqlErrorPosition, cx);
            });
        }
    }

    /// Focuses the editor and selects the highlighted error.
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
