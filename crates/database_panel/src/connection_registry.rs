use std::collections::HashMap;

use pgblade_core::connection::ConnectionId;

/// The connections open at the same time, keyed by profile id, plus the
/// connection the navigator currently points at.
///
/// Generic over the entry so the state transitions can be tested without a
/// live database session.
pub struct ConnectionRegistry<Entry> {
    entries: HashMap<ConnectionId, Entry>,
    selected: Option<ConnectionId>,
}

impl<Entry> Default for ConnectionRegistry<Entry> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            selected: None,
        }
    }
}

impl<Entry> ConnectionRegistry<Entry> {
    /// Adds or replaces the entry for `id` and selects it. A replaced entry is
    /// dropped here, which tears down its session, tunnel and tasks.
    pub fn insert(&mut self, id: ConnectionId, entry: Entry) {
        self.selected = Some(id);
        self.entries.insert(id, entry);
    }

    /// Selects an open connection. Returns false, and changes nothing, when no
    /// entry exists for `id`.
    pub fn select(&mut self, id: ConnectionId) -> bool {
        if !self.entries.contains_key(&id) {
            return false;
        }
        self.selected = Some(id);
        true
    }

    /// Removes the entry for `id` (dropping it) and clears the selection if it pointed at it.
    pub fn remove(&mut self, id: ConnectionId) {
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.entries.remove(&id);
    }

    pub fn active(&self) -> Option<&Entry> {
        self.active_id().and_then(|id| self.entries.get(&id))
    }

    pub fn get(&self, id: ConnectionId) -> Option<&Entry> {
        self.entries.get(&id)
    }

    pub fn get_mut(&mut self, id: ConnectionId) -> Option<&mut Entry> {
        self.entries.get_mut(&id)
    }

    pub fn selected(&self) -> Option<ConnectionId> {
        self.selected
    }

    /// The selected connection when it is open, otherwise the only open
    /// connection. With several open and none selected there is no active one.
    pub fn active_id(&self) -> Option<ConnectionId> {
        if let Some(selected) = self.selected
            && self.entries.contains_key(&selected)
        {
            return Some(selected);
        }
        let mut ids = self.entries.keys();
        match (ids.next(), ids.next()) {
            (Some(only), None) => Some(*only),
            _ => None,
        }
    }

    pub fn connected_ids(&self) -> Vec<ConnectionId> {
        self.entries.keys().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connecting_two_connections_selects_the_latest() {
        let (first, second) = (ConnectionId::new(), ConnectionId::new());
        let mut registry = ConnectionRegistry::default();
        registry.insert(first, "a");
        registry.insert(second, "b");
        assert_eq!(registry.selected(), Some(second));
        assert_eq!(registry.active_id(), Some(second));
        assert_eq!(registry.connected_ids().len(), 2);
    }

    #[test]
    fn disconnecting_one_keeps_the_other() {
        let (first, second) = (ConnectionId::new(), ConnectionId::new());
        let mut registry = ConnectionRegistry::default();
        registry.insert(first, "a");
        registry.insert(second, "b");
        registry.remove(first);
        assert_eq!(registry.get(first), None);
        assert_eq!(registry.connected_ids(), vec![second]);
        assert_eq!(registry.get(second), Some(&"b"));
        assert_eq!(registry.active_id(), Some(second));
    }

    #[test]
    fn reconnecting_replaces_only_that_entry() {
        let (first, second) = (ConnectionId::new(), ConnectionId::new());
        let mut registry = ConnectionRegistry::default();
        registry.insert(first, "a1");
        registry.insert(second, "b");
        registry.insert(first, "a2");
        assert_eq!(registry.get(first), Some(&"a2"));
        assert_eq!(registry.get(second), Some(&"b"));
        assert_eq!(registry.connected_ids().len(), 2);
    }

    #[test]
    fn only_connection_is_active_without_a_selection() {
        let (first, second) = (ConnectionId::new(), ConnectionId::new());
        let mut registry = ConnectionRegistry::default();
        registry.insert(first, "a");
        registry.remove(first);
        registry.insert(second, "b");
        registry.selected = None;
        assert_eq!(registry.active_id(), Some(second));
    }

    #[test]
    fn several_connections_without_selection_have_no_active_one() {
        let (first, second) = (ConnectionId::new(), ConnectionId::new());
        let mut registry = ConnectionRegistry::default();
        registry.insert(first, "a");
        registry.insert(second, "b");
        registry.selected = None;
        assert_eq!(registry.active_id(), None);
    }

    #[test]
    fn removing_the_selected_connection_clears_the_selection() {
        let (first, second) = (ConnectionId::new(), ConnectionId::new());
        let mut registry = ConnectionRegistry::default();
        registry.insert(first, "a");
        registry.insert(second, "b");
        registry.remove(second);
        assert_eq!(registry.selected(), None);
        assert_eq!(registry.active_id(), Some(first));
    }

    #[test]
    fn select_only_accepts_open_connections() {
        let (open, unknown) = (ConnectionId::new(), ConnectionId::new());
        let mut registry = ConnectionRegistry::default();
        registry.insert(open, "a");
        registry.insert(unknown, "b");
        registry.remove(unknown);
        assert!(!registry.select(unknown));
        assert_eq!(registry.selected(), None);
        assert!(registry.select(open));
        assert_eq!(registry.selected(), Some(open));
    }

    #[test]
    fn removing_an_unknown_connection_changes_nothing() {
        let (first, unknown) = (ConnectionId::new(), ConnectionId::new());
        let mut registry = ConnectionRegistry::default();
        registry.insert(first, "a");
        registry.remove(unknown);
        assert_eq!(registry.selected(), Some(first));
        assert_eq!(registry.connected_ids(), vec![first]);
    }
}

#[cfg(test)]
mod active_entry_tests {
    use super::*;

    #[test]
    fn active_entry_follows_the_selection_and_closures() {
        let (first, second) = (ConnectionId::new(), ConnectionId::new());
        let mut registry = ConnectionRegistry::default();
        assert_eq!(registry.active(), None);
        registry.insert(first, "a");
        assert_eq!(registry.active(), Some(&"a"));
        registry.insert(second, "b");
        assert_eq!(registry.active(), Some(&"b"));
        registry.remove(second);
        assert_eq!(registry.active(), Some(&"a"));
        registry.remove(first);
        assert_eq!(registry.active(), None);
    }
}
