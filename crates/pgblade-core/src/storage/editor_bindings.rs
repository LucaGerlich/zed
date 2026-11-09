use rusqlite::params;

use crate::connection::ConnectionId;

use super::{StorageError, StorageManager};

impl StorageManager {
    /// Returns every saved editor-to-connection binding, keyed by file path.
    /// Rows whose connection id is not a UUID are logged and skipped.
    pub fn load_editor_bindings(&self) -> Result<Vec<(String, ConnectionId)>, StorageError> {
        let mut statement = self
            .conn
            .prepare("SELECT path, connection_id FROM editor_bindings")?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut bindings = Vec::new();
        for (path, connection_text) in rows {
            match uuid::Uuid::parse_str(&connection_text) {
                Ok(uuid) => bindings.push((path, ConnectionId(uuid))),
                Err(_) => tracing::warn!(
                    path = %path,
                    "skipping editor binding with an invalid connection id"
                ),
            }
        }
        Ok(bindings)
    }

    /// Binds a file to a connection, replacing any earlier binding for the file.
    pub fn save_editor_binding(&self, path: &str, id: &ConnectionId) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO editor_bindings (path, connection_id) VALUES (?1, ?2)",
            params![path, id.0.to_string()],
        )?;
        Ok(())
    }

    /// Removes the binding for a file, if any.
    pub fn delete_editor_binding(&self, path: &str) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM editor_bindings WHERE path = ?1", params![path])?;
        Ok(())
    }

    /// Writes `save` (if any) and removes `deletes` in one transaction, so a repair never
    /// leaves the canonical row written while its alias is still stored.
    pub fn repair_editor_bindings(
        &self,
        save: Option<(&str, &ConnectionId)>,
        deletes: &[String],
    ) -> Result<(), StorageError> {
        let transaction = self.conn.unchecked_transaction()?;
        if let Some((path, id)) = save {
            transaction.execute(
                "INSERT OR REPLACE INTO editor_bindings (path, connection_id) VALUES (?1, ?2)",
                params![path, id.0.to_string()],
            )?;
        }
        for path in deletes {
            transaction.execute("DELETE FROM editor_bindings WHERE path = ?1", params![path])?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Removes every file binding that points at a deleted connection.
    pub fn delete_editor_bindings_for_connection(
        &self,
        id: &ConnectionId,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM editor_bindings WHERE connection_id = ?1",
            params![id.0.to_string()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_binding_is_loaded_and_replaced() {
        let storage = StorageManager::in_memory().unwrap();
        let (first, second) = (ConnectionId::new(), ConnectionId::new());
        storage.save_editor_binding("/work/a.sql", &first).unwrap();
        storage.save_editor_binding("/work/a.sql", &second).unwrap();
        let loaded = storage.load_editor_bindings().unwrap();
        assert_eq!(loaded, vec![("/work/a.sql".to_string(), second)]);
    }

    #[test]
    fn deleted_binding_is_not_loaded() {
        let storage = StorageManager::in_memory().unwrap();
        let id = ConnectionId::new();
        storage.save_editor_binding("/work/a.sql", &id).unwrap();
        storage.delete_editor_binding("/work/a.sql").unwrap();
        assert!(storage.load_editor_bindings().unwrap().is_empty());
    }

    #[test]
    fn deleting_a_connection_drops_only_its_bindings() {
        let storage = StorageManager::in_memory().unwrap();
        let (gone, kept) = (ConnectionId::new(), ConnectionId::new());
        storage.save_editor_binding("/work/a.sql", &gone).unwrap();
        storage.save_editor_binding("/work/b.sql", &kept).unwrap();
        storage
            .delete_editor_bindings_for_connection(&gone)
            .unwrap();
        let loaded = storage.load_editor_bindings().unwrap();
        assert_eq!(loaded, vec![("/work/b.sql".to_string(), kept)]);
    }

    #[test]
    fn invalid_connection_id_row_is_skipped() {
        let storage = StorageManager::in_memory().unwrap();
        let good = ConnectionId::new();
        storage
            .save_editor_binding("/work/good.sql", &good)
            .unwrap();
        storage
            .connection()
            .execute(
                "INSERT INTO editor_bindings (path, connection_id) VALUES ('/work/bad.sql', 'not-a-uuid')",
                [],
            )
            .unwrap();
        let loaded = storage.load_editor_bindings().unwrap();
        assert_eq!(loaded, vec![("/work/good.sql".to_string(), good)]);
    }
}
