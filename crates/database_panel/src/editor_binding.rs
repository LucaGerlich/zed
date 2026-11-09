use std::path::PathBuf;

use editor::Editor;
use gpui::{App, EntityId};
use pgblade_core::connection::ConnectionId;

/// What an editor is bound to. Files persist their binding by path; untitled
/// buffers keep it for the session only.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EditorKey {
    File(PathBuf),
    Untitled(EntityId),
}

/// Where an editor action runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionConnection {
    /// Open: run on it.
    Open(ConnectionId),
    /// Saved but closed: connect it first, then run again.
    Closed(ConnectionId),
    /// Nothing bound and no navigator selection.
    Unresolved,
}

/// Resolves the connection for an editor action from its binding.
///
/// A binding wins while its connection is open, or saved and so can be
/// connected. A binding to a deleted connection is ignored. Otherwise the
/// navigator's active connection is used.
pub fn resolve_editor_connection(
    binding: Option<ConnectionId>,
    saved: &[ConnectionId],
    open: &[ConnectionId],
    navigator_active: Option<ConnectionId>,
) -> ActionConnection {
    if let Some(bound) = binding {
        if open.contains(&bound) {
            return ActionConnection::Open(bound);
        }
        if saved.contains(&bound) {
            return ActionConnection::Closed(bound);
        }
    }
    match navigator_active {
        Some(active) if open.contains(&active) => ActionConnection::Open(active),
        _ => ActionConnection::Unresolved,
    }
}

/// The binding key for an editor. Multi-excerpt editors have no single buffer
/// and cannot be bound.
pub fn editor_key(editor: &Editor, cx: &App) -> Option<EditorKey> {
    let buffer = editor.buffer().read(cx).as_singleton()?;
    let file = buffer.read(cx).file().cloned();
    match file {
        Some(file) => Some(EditorKey::File(file.full_path(cx))),
        None => Some(EditorKey::Untitled(buffer.entity_id())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> (ConnectionId, ConnectionId, ConnectionId) {
        (
            ConnectionId::new(),
            ConnectionId::new(),
            ConnectionId::new(),
        )
    }

    #[test]
    fn open_binding_wins_over_navigator_selection() {
        let (bound, navigator, _) = ids();
        let open = [bound, navigator];
        assert_eq!(
            resolve_editor_connection(Some(bound), &open, &open, Some(navigator)),
            ActionConnection::Open(bound)
        );
    }

    #[test]
    fn saved_but_closed_binding_must_be_connected_first() {
        let (bound, navigator, _) = ids();
        assert_eq!(
            resolve_editor_connection(Some(bound), &[bound], &[navigator], Some(navigator)),
            ActionConnection::Closed(bound)
        );
    }

    #[test]
    fn deleted_binding_falls_back_to_navigator() {
        let (deleted, navigator, _) = ids();
        assert_eq!(
            resolve_editor_connection(Some(deleted), &[], &[navigator], Some(navigator)),
            ActionConnection::Open(navigator)
        );
    }

    #[test]
    fn unbound_editor_uses_navigator_selection() {
        let (navigator, other, _) = ids();
        assert_eq!(
            resolve_editor_connection(None, &[other], &[navigator, other], Some(navigator)),
            ActionConnection::Open(navigator)
        );
    }

    #[test]
    fn unbound_editor_without_selection_is_unresolved() {
        let (saved, open, _) = ids();
        assert_eq!(
            resolve_editor_connection(None, &[saved], &[open], None),
            ActionConnection::Unresolved
        );
    }

    #[test]
    fn deleted_binding_without_selection_is_unresolved() {
        let (deleted, open, _) = ids();
        assert_eq!(
            resolve_editor_connection(Some(deleted), &[], &[open], None),
            ActionConnection::Unresolved
        );
    }

    #[test]
    fn stale_navigator_selection_is_not_used() {
        let (navigator, _, _) = ids();
        assert_eq!(
            resolve_editor_connection(None, &[], &[], Some(navigator)),
            ActionConnection::Unresolved
        );
    }
}
