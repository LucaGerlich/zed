use pgblade_core::connection::{ConnectionId, ConnectionProfile};

/// A connection that is open in the session, with the parent it was derived from
/// (`None` for a saved connection) and the database it targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenConnection {
    pub id: ConnectionId,
    pub parent: Option<ConnectionId>,
    pub database: String,
}

/// Clones `parent` onto another database of the same server. The clone gets a new,
/// never-saved id. Its password is still read from the parent's credentials entry,
/// which the caller does.
pub fn derive_profile(parent: &ConnectionProfile, database: &str) -> ConnectionProfile {
    ConnectionProfile {
        id: ConnectionId::new(),
        name: format!("{} / {database}", parent.name),
        database: database.to_string(),
        ..parent.clone()
    }
}

/// The open connection derived from `parent` that targets `database`, if any.
pub fn existing_derived(
    open: &[OpenConnection],
    parent: ConnectionId,
    database: &str,
) -> Option<ConnectionId> {
    open.iter()
        .find(|connection| connection.parent == Some(parent) && connection.database == database)
        .map(|connection| connection.id)
}

/// The connections that close with `target`: itself, then every connection derived from
/// it, transitively. `target` comes first.
pub fn connections_to_close(target: ConnectionId, open: &[OpenConnection]) -> Vec<ConnectionId> {
    let mut closing = vec![target];
    let mut index = 0;
    while index < closing.len() {
        let current = closing[index];
        for connection in open {
            if connection.parent == Some(current) && !closing.contains(&connection.id) {
                closing.push(connection.id);
            }
        }
        index += 1;
    }
    closing
}

/// Where a file binding is written. Only a saved connection persists; a derived one is
/// session-only, so the stored binding of the file is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileBindingWrite {
    Persist,
    SessionOnly,
    Refuse,
}

/// Decides how binding a file to `target` is stored. A target that is neither saved nor
/// open is refused, so a dangling id is never persisted.
pub fn file_binding_write(
    target: ConnectionId,
    saved: &[ConnectionId],
    open_derived: &[ConnectionId],
) -> FileBindingWrite {
    if saved.contains(&target) {
        FileBindingWrite::Persist
    } else if open_derived.contains(&target) {
        FileBindingWrite::SessionOnly
    } else {
        FileBindingWrite::Refuse
    }
}

/// What to do with a connect that finished. `parent_open` is whether the parent is still
/// saved and connected; `existing` is an open derived connection to the same database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LateConnect {
    Insert,
    Existing(ConnectionId),
    ParentClosed,
    ProfileRemoved,
}

impl LateConnect {
    /// The connection a queued action runs on once this connect is settled. `requested` is
    /// the connection the connect was started for. `None` means the action is dropped.
    pub fn queued_action_target(self, requested: ConnectionId) -> Option<ConnectionId> {
        match self {
            Self::Insert => Some(requested),
            Self::Existing(existing) => Some(existing),
            Self::ParentClosed | Self::ProfileRemoved => None,
        }
    }
}

/// `profile_saved` is whether the connection is still in the saved list. A saved connection
/// deleted while its connect was in flight must not reappear, so its result is dropped.
pub fn late_connect(
    parent: Option<ConnectionId>,
    profile_saved: bool,
    parent_open: bool,
    existing: Option<ConnectionId>,
) -> LateConnect {
    match parent {
        None if profile_saved => LateConnect::Insert,
        None => LateConnect::ProfileRemoved,
        Some(_) if !parent_open => LateConnect::ParentClosed,
        Some(_) => match existing {
            Some(existing) => LateConnect::Existing(existing),
            None => LateConnect::Insert,
        },
    }
}

#[cfg(test)]
mod tests {
    use pgblade_core::connection::{Environment, SshAuth, SshConfig, SslMode};

    use super::*;

    fn parent_profile() -> ConnectionProfile {
        ConnectionProfile {
            id: ConnectionId::new(),
            name: "Local".to_string(),
            host: "db.internal".to_string(),
            port: 6432,
            database: "pgblade_test".to_string(),
            username: "pgblade_test".to_string(),
            environment: Environment::Production,
            ssl_mode: SslMode::VerifyFull,
            ssl_root_cert: Some("/certs/root.pem".to_string()),
            read_only_default: true,
            ssh: SshConfig {
                enabled: true,
                host: "bastion.example".to_string(),
                port: 2222,
                username: "ops".to_string(),
                auth: SshAuth::Agent,
            },
        }
    }

    #[test]
    fn derived_profile_has_a_new_id_and_the_chosen_database() {
        let parent = parent_profile();
        let derived = derive_profile(&parent, "pgblade_test_2");
        assert_ne!(derived.id, parent.id);
        assert_eq!(derived.database, "pgblade_test_2");
    }

    #[test]
    fn derived_profile_is_named_after_its_parent_and_database() {
        let derived = derive_profile(&parent_profile(), "pgblade_test_2");
        assert_eq!(derived.name, "Local / pgblade_test_2");
    }

    #[test]
    fn derived_profile_keeps_server_environment_tls_and_ssh_settings() {
        let parent = parent_profile();
        let derived = derive_profile(&parent, "pgblade_test_2");
        assert_eq!(derived.host, parent.host);
        assert_eq!(derived.port, parent.port);
        assert_eq!(derived.username, parent.username);
        assert_eq!(derived.environment, Environment::Production);
        assert_eq!(derived.ssl_mode, SslMode::VerifyFull);
        assert_eq!(derived.ssl_root_cert, parent.ssl_root_cert);
        assert!(derived.read_only_default);
        assert_eq!(derived.ssh, parent.ssh);
    }

    #[test]
    fn existing_derived_matches_only_the_same_parent_and_database() {
        let (root, other_root, derived, other_database, other_parent) = (
            ConnectionId::new(),
            ConnectionId::new(),
            ConnectionId::new(),
            ConnectionId::new(),
            ConnectionId::new(),
        );
        let open = vec![
            OpenConnection {
                id: root,
                parent: None,
                database: "pgblade_test".to_string(),
            },
            OpenConnection {
                id: derived,
                parent: Some(root),
                database: "pgblade_test_2".to_string(),
            },
            OpenConnection {
                id: other_database,
                parent: Some(root),
                database: "postgres".to_string(),
            },
            OpenConnection {
                id: other_parent,
                parent: Some(other_root),
                database: "pgblade_test_2".to_string(),
            },
        ];
        assert_eq!(
            existing_derived(&open, root, "pgblade_test_2"),
            Some(derived)
        );
        assert_eq!(existing_derived(&open, root, "missing"), None);
        assert_eq!(existing_derived(&open, other_root, "postgres"), None);
    }

    #[test]
    fn closing_a_parent_closes_its_derived_connections_only() {
        let (root, derived_a, derived_b, other_root, other_derived) = (
            ConnectionId::new(),
            ConnectionId::new(),
            ConnectionId::new(),
            ConnectionId::new(),
            ConnectionId::new(),
        );
        let open = vec![
            OpenConnection {
                id: root,
                parent: None,
                database: "pgblade_test".to_string(),
            },
            OpenConnection {
                id: derived_a,
                parent: Some(root),
                database: "pgblade_test_2".to_string(),
            },
            OpenConnection {
                id: derived_b,
                parent: Some(root),
                database: "postgres".to_string(),
            },
            OpenConnection {
                id: other_root,
                parent: None,
                database: "pgblade_test".to_string(),
            },
            OpenConnection {
                id: other_derived,
                parent: Some(other_root),
                database: "pgblade_test_2".to_string(),
            },
        ];
        let closing = connections_to_close(root, &open);
        assert_eq!(closing.first(), Some(&root));
        assert_eq!(closing.len(), 3);
        assert!(closing.contains(&derived_a));
        assert!(closing.contains(&derived_b));
    }

    #[test]
    fn closing_a_derived_connection_closes_only_itself() {
        let (root, derived) = (ConnectionId::new(), ConnectionId::new());
        let open = vec![
            OpenConnection {
                id: root,
                parent: None,
                database: "pgblade_test".to_string(),
            },
            OpenConnection {
                id: derived,
                parent: Some(root),
                database: "pgblade_test_2".to_string(),
            },
        ];
        assert_eq!(connections_to_close(derived, &open), vec![derived]);
    }

    #[test]
    fn saved_connection_binding_is_persisted() {
        let saved = ConnectionId::new();
        assert_eq!(
            file_binding_write(saved, &[saved], &[]),
            FileBindingWrite::Persist
        );
    }

    #[test]
    fn derived_connection_binding_is_session_only() {
        let (root, derived) = (ConnectionId::new(), ConnectionId::new());
        assert_eq!(
            file_binding_write(derived, &[root], &[derived]),
            FileBindingWrite::SessionOnly
        );
    }

    #[test]
    fn unknown_connection_binding_is_refused() {
        let (root, derived, unknown) = (
            ConnectionId::new(),
            ConnectionId::new(),
            ConnectionId::new(),
        );
        assert_eq!(
            file_binding_write(unknown, &[root], &[derived]),
            FileBindingWrite::Refuse
        );
    }

    #[test]
    fn late_connect_for_a_closed_parent_is_dropped() {
        let parent = ConnectionId::new();
        assert_eq!(
            late_connect(Some(parent), false, false, None),
            LateConnect::ParentClosed
        );
        assert_eq!(
            late_connect(Some(parent), false, false, Some(ConnectionId::new())),
            LateConnect::ParentClosed
        );
    }

    #[test]
    fn late_connect_with_an_open_parent_inserts_or_focuses_existing() {
        let (parent, existing) = (ConnectionId::new(), ConnectionId::new());
        assert_eq!(
            late_connect(Some(parent), false, true, None),
            LateConnect::Insert
        );
        assert_eq!(
            late_connect(Some(parent), false, true, Some(existing)),
            LateConnect::Existing(existing)
        );
    }

    #[test]
    fn queued_action_follows_the_connection_it_resolved_to() {
        let (requested, existing) = (ConnectionId::new(), ConnectionId::new());
        assert_eq!(
            LateConnect::Insert.queued_action_target(requested),
            Some(requested)
        );
        assert_eq!(
            LateConnect::Existing(existing).queued_action_target(requested),
            Some(existing)
        );
        assert_eq!(
            LateConnect::ParentClosed.queued_action_target(requested),
            None
        );
        assert_eq!(
            LateConnect::ProfileRemoved.queued_action_target(requested),
            None
        );
    }

    #[test]
    fn late_saved_connect_inserts_only_while_the_profile_is_saved() {
        assert_eq!(late_connect(None, true, false, None), LateConnect::Insert);
        assert_eq!(
            late_connect(None, false, false, None),
            LateConnect::ProfileRemoved
        );
    }
}
