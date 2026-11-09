use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use editor::Editor;
use gpui::{App, Entity, EntityId};
use language::Buffer;
use pgblade_core::connection::ConnectionId;

/// What an editor is bound to. Files persist their binding by canonical path; untitled
/// buffers keep it for the session only.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EditorKey {
    File(PathBuf),
    Untitled(EntityId),
}

/// The connection an editor's binding points at, decided before any side effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionConnection {
    Open(ConnectionId),
    /// Saved but closed: it can be connected.
    Closed(ConnectionId),
    /// Stored, but its row cannot be loaded. It is neither connected nor deleted.
    Unreadable(ConnectionId),
    Unresolved,
}

/// What an editor action must do with its resolved connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionTarget {
    Run(ConnectionId),
    Connect(ConnectionId),
    Unreadable(ConnectionId),
    NoConnection,
}

/// Resolves the connection for an editor from its binding.
///
/// A binding wins while its connection is open, saved (so it can be connected) or
/// stored but unreadable. A binding whose row is gone is stale and is ignored. The
/// navigator's connection is the fallback. It is only usable while open, which is
/// why the navigator fallback never needs a connect.
pub fn resolve_editor_connection(
    binding: Option<ConnectionId>,
    saved: &[ConnectionId],
    unreadable: &[ConnectionId],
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
        if unreadable.contains(&bound) {
            return ActionConnection::Unreadable(bound);
        }
    }
    match navigator_active {
        Some(active) if open.contains(&active) => ActionConnection::Open(active),
        _ => ActionConnection::Unresolved,
    }
}

/// The action-side mapping of a resolution: run, connect first, or refuse.
pub fn action_target(resolution: ActionConnection) -> ActionTarget {
    match resolution {
        ActionConnection::Open(id) => ActionTarget::Run(id),
        ActionConnection::Closed(id) => ActionTarget::Connect(id),
        ActionConnection::Unreadable(id) => ActionTarget::Unreadable(id),
        ActionConnection::Unresolved => ActionTarget::NoConnection,
    }
}

/// The read-only mapping of a resolution, for completions and schema context. Only an
/// open connection has a schema to read; nothing is connected or bound on this path.
pub fn completion_target(resolution: ActionConnection) -> Option<ConnectionId> {
    match resolution {
        ActionConnection::Open(id) => Some(id),
        ActionConnection::Closed(_)
        | ActionConnection::Unreadable(_)
        | ActionConnection::Unresolved => None,
    }
}

/// The binding key for an editor. Multi-excerpt editors have no single buffer and cannot
/// be bound.
pub fn editor_key(editor: &Editor, cx: &App) -> Option<EditorKey> {
    let buffer = editor.buffer().read(cx).as_singleton()?;
    Some(buffer_key(&buffer, cx))
}

pub fn buffer_key(buffer: &Entity<Buffer>, cx: &App) -> EditorKey {
    let file = buffer.read(cx).file().cloned();
    match file {
        Some(file) => EditorKey::File(canonical_path(file.full_path(cx))),
        None => EditorKey::Untitled(buffer.entity_id()),
    }
}

/// One file gets one key even when it is reached through a symlink. A path that cannot be
/// canonicalized (for example one that was deleted) keeps the given form.
pub fn canonical_path(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path).unwrap_or(path)
}

/// The stored bindings of one canonical path, after duplicate aliases are resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingGroup {
    pub canonical: String,
    pub binding: ConnectionId,
    /// The rows as they were stored, so a failed repair can keep them in memory.
    pub stored: Vec<(String, ConnectionId)>,
    /// No stored row had the canonical path, so the survivor is written under it.
    pub save: bool,
    /// Stored rows to remove once the survivor is saved. Never the canonical path itself.
    pub deletes: Vec<String>,
    /// Paths whose bindings are discarded in favour of the survivor.
    pub dropped: Vec<String>,
}

/// Groups stored binding rows by canonical path. A stored row at the canonical path wins;
/// otherwise the alias that sorts first is renamed to it. The rows are sorted first, so the
/// result does not depend on the order they were stored in.
pub fn repair_stored_bindings(
    stored: &[(String, ConnectionId)],
    canonicalize: impl Fn(&Path) -> PathBuf,
) -> Vec<BindingGroup> {
    let mut groups: BTreeMap<String, Vec<(String, ConnectionId)>> = BTreeMap::new();
    for (path, id) in stored {
        let canonical = canonicalize(Path::new(path))
            .to_str()
            .map_or_else(|| path.clone(), str::to_string);
        groups
            .entry(canonical)
            .or_default()
            .push((path.clone(), *id));
    }
    groups
        .into_iter()
        .filter_map(|(canonical, mut rows)| {
            rows.sort_by(|left, right| left.0.cmp(&right.0));
            let survivor = rows
                .iter()
                .find(|(path, _)| *path == canonical)
                .or_else(|| rows.first())?
                .clone();
            Some(BindingGroup {
                save: survivor.0 != canonical,
                deletes: rows
                    .iter()
                    .filter(|(path, _)| *path != canonical)
                    .map(|(path, _)| path.clone())
                    .collect(),
                dropped: rows
                    .iter()
                    .filter(|(path, _)| *path != survivor.0)
                    .map(|(path, _)| path.clone())
                    .collect(),
                canonical,
                binding: survivor.1,
                stored: rows,
            })
        })
        .collect()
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
            resolve_editor_connection(Some(bound), &open, &[], &open, Some(navigator)),
            ActionConnection::Open(bound)
        );
    }

    #[test]
    fn saved_but_closed_binding_is_connected_not_replaced() {
        let (bound, navigator, _) = ids();
        assert_eq!(
            resolve_editor_connection(Some(bound), &[bound], &[], &[navigator], Some(navigator)),
            ActionConnection::Closed(bound)
        );
    }

    #[test]
    fn unreadable_binding_is_not_treated_as_deleted() {
        let (bound, navigator, _) = ids();
        assert_eq!(
            resolve_editor_connection(Some(bound), &[], &[bound], &[navigator], Some(navigator)),
            ActionConnection::Unreadable(bound)
        );
    }

    #[test]
    fn deleted_binding_falls_back_to_navigator() {
        let (deleted, navigator, _) = ids();
        assert_eq!(
            resolve_editor_connection(Some(deleted), &[], &[], &[navigator], Some(navigator)),
            ActionConnection::Open(navigator)
        );
    }

    #[test]
    fn unbound_editor_uses_navigator_selection() {
        let (navigator, other, _) = ids();
        assert_eq!(
            resolve_editor_connection(None, &[other], &[], &[navigator, other], Some(navigator)),
            ActionConnection::Open(navigator)
        );
    }

    #[test]
    fn unbound_editor_without_selection_is_unresolved() {
        let (saved, open, _) = ids();
        assert_eq!(
            resolve_editor_connection(None, &[saved], &[], &[open], None),
            ActionConnection::Unresolved
        );
    }

    #[test]
    fn deleted_binding_without_selection_is_unresolved() {
        let (deleted, open, _) = ids();
        assert_eq!(
            resolve_editor_connection(Some(deleted), &[], &[], &[open], None),
            ActionConnection::Unresolved
        );
    }

    #[test]
    fn navigator_selection_that_is_not_open_is_not_used() {
        let (navigator, _, _) = ids();
        assert_eq!(
            resolve_editor_connection(None, &[], &[], &[], Some(navigator)),
            ActionConnection::Unresolved
        );
    }

    #[test]
    fn action_maps_each_resolution_to_one_target() {
        let (id, _, _) = ids();
        assert_eq!(
            action_target(ActionConnection::Open(id)),
            ActionTarget::Run(id)
        );
        assert_eq!(
            action_target(ActionConnection::Closed(id)),
            ActionTarget::Connect(id)
        );
        assert_eq!(
            action_target(ActionConnection::Unreadable(id)),
            ActionTarget::Unreadable(id)
        );
        assert_eq!(
            action_target(ActionConnection::Unresolved),
            ActionTarget::NoConnection
        );
    }

    #[test]
    fn completion_only_reads_an_open_connection() {
        let (id, _, _) = ids();
        assert_eq!(completion_target(ActionConnection::Open(id)), Some(id));
        assert_eq!(completion_target(ActionConnection::Closed(id)), None);
        assert_eq!(completion_target(ActionConnection::Unreadable(id)), None);
        assert_eq!(completion_target(ActionConnection::Unresolved), None);
    }

    #[test]
    fn missing_path_keeps_its_given_form() {
        let missing = PathBuf::from("/definitely/not/here/query.sql");
        assert_eq!(canonical_path(missing.clone()), missing);
    }

    fn link_to_real(path: &Path) -> PathBuf {
        match path.to_str() {
            Some("/link/a.sql") => PathBuf::from("/real/a.sql"),
            _ => path.to_path_buf(),
        }
    }

    #[test]
    fn repair_keeps_the_canonical_row_and_drops_the_alias_in_either_order() {
        let alias_id = ConnectionId::new();
        let canonical_id = ConnectionId::new();
        let alias = ("/link/a.sql".to_string(), alias_id);
        let canonical = ("/real/a.sql".to_string(), canonical_id);
        let expected = vec![BindingGroup {
            canonical: "/real/a.sql".to_string(),
            binding: canonical_id,
            stored: vec![alias.clone(), canonical.clone()],
            save: false,
            deletes: vec!["/link/a.sql".to_string()],
            dropped: vec!["/link/a.sql".to_string()],
        }];
        for stored in [
            vec![alias.clone(), canonical.clone()],
            vec![canonical.clone(), alias.clone()],
        ] {
            assert_eq!(repair_stored_bindings(&stored, link_to_real), expected);
        }
    }

    #[test]
    fn repair_renames_an_alias_when_no_canonical_row_is_stored() {
        let alias_id = ConnectionId::new();
        let stored = vec![("/link/a.sql".to_string(), alias_id)];
        assert_eq!(
            repair_stored_bindings(&stored, link_to_real),
            vec![BindingGroup {
                canonical: "/real/a.sql".to_string(),
                binding: alias_id,
                stored: stored.clone(),
                save: true,
                deletes: vec!["/link/a.sql".to_string()],
                dropped: Vec::new(),
            }]
        );
    }
}
