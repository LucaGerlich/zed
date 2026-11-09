use pgblade_core::connection::ConnectionId;

/// One row of the navigator tree.
///
/// Names are stored as separate fields rather than joined into a string, so a
/// name containing `:` or `.` cannot collide with another row. Keys are hashed
/// into the expanded set and formatted into element ids.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NodeKey {
    Connection(ConnectionId),
    Database(ConnectionId),
    /// The "Databases" group listing the other databases on the server.
    Databases(ConnectionId),
    Schema {
        connection: ConnectionId,
        schema: String,
    },
    Category {
        connection: ConnectionId,
        schema: String,
        category: Category,
    },
    Relation {
        connection: ConnectionId,
        schema: String,
        name: String,
    },
    Section {
        connection: ConnectionId,
        schema: String,
        relation: String,
        section: Section,
    },
    /// A leaf row that never expands. `path` starts with the object kind.
    Object {
        connection: ConnectionId,
        path: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Tables,
    Views,
    MaterializedViews,
    Functions,
    Sequences,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    Columns,
    Constraints,
    ForeignKeys,
    Indexes,
    Triggers,
}

impl NodeKey {
    pub fn connection(&self) -> ConnectionId {
        match self {
            Self::Connection(connection)
            | Self::Database(connection)
            | Self::Databases(connection)
            | Self::Schema { connection, .. }
            | Self::Category { connection, .. }
            | Self::Relation { connection, .. }
            | Self::Section { connection, .. }
            | Self::Object { connection, .. } => *connection,
        }
    }

    /// Debug formatting quotes and escapes every name, so distinct keys always
    /// produce distinct element ids.
    pub fn element_id(&self) -> String {
        format!("{self:?}")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn names_with_separators_do_not_collide() {
        let connection = ConnectionId::new();
        let joined_schema = NodeKey::Schema {
            connection,
            schema: "a:b".to_string(),
        };
        let split_schema = NodeKey::Schema {
            connection,
            schema: "a".to_string(),
        };
        let dotted_relation = NodeKey::Relation {
            connection,
            schema: "a.b".to_string(),
            name: "c".to_string(),
        };
        let dotted_name = NodeKey::Relation {
            connection,
            schema: "a".to_string(),
            name: "b.c".to_string(),
        };

        let keys: HashSet<NodeKey> = [
            joined_schema.clone(),
            split_schema.clone(),
            dotted_relation.clone(),
            dotted_name.clone(),
        ]
        .into_iter()
        .collect();
        assert_eq!(keys.len(), 4);
        assert_ne!(joined_schema.element_id(), split_schema.element_id());
        assert_ne!(dotted_relation.element_id(), dotted_name.element_id());
    }

    #[test]
    fn same_name_under_two_connections_is_two_rows() {
        let (first, second) = (ConnectionId::new(), ConnectionId::new());
        let first_key = NodeKey::Schema {
            connection: first,
            schema: "public".to_string(),
        };
        let second_key = NodeKey::Schema {
            connection: second,
            schema: "public".to_string(),
        };
        assert_ne!(first_key, second_key);
        assert_eq!(first_key.connection(), first);
        assert_eq!(second_key.connection(), second);
    }

    #[test]
    fn every_variant_reports_its_connection() {
        let connection = ConnectionId::new();
        let keys = [
            NodeKey::Connection(connection),
            NodeKey::Database(connection),
            NodeKey::Databases(connection),
            NodeKey::Category {
                connection,
                schema: "public".to_string(),
                category: Category::Tables,
            },
            NodeKey::Section {
                connection,
                schema: "public".to_string(),
                relation: "users".to_string(),
                section: Section::Columns,
            },
            NodeKey::Object {
                connection,
                path: vec!["column".to_string(), "id".to_string()],
            },
        ];
        assert!(keys.iter().all(|key| key.connection() == connection));
    }
}
