pub mod connections;
pub mod editor_bindings;
pub mod history;

use std::cell::Cell;

use rusqlite::Connection;

/// Errors originating from the local storage layer.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("record not found")]
    NotFound,

    #[error("failed to serialize stored settings: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("stored data is corrupt: {0}")]
    Corrupt(String),
}

/// Manages the local SQLite database used for persisting connection
/// profiles, query history, and application state.
pub struct StorageManager {
    conn: Connection,
    /// Legacy rows erased since the last `scrub_legacy_copies`.
    legacy_rows_erased: Cell<usize>,
}

impl StorageManager {
    /// Initializes the storage manager with the default platform data directory.
    ///
    /// Creates the directory and database file if they do not exist,
    /// then runs migrations to ensure the schema is up to date.
    pub fn init() -> Result<Self, StorageError> {
        let path = Self::db_path()?;

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(&path)?;
        let manager = Self::with_connection(conn);
        manager.run_migrations()?;
        Ok(manager)
    }

    /// Creates an in-memory storage manager suitable for tests.
    pub fn in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        let manager = Self::with_connection(conn);
        manager.run_migrations()?;
        Ok(manager)
    }

    fn with_connection(conn: Connection) -> Self {
        Self {
            conn,
            legacy_rows_erased: Cell::new(0),
        }
    }

    /// Returns a reference to the underlying SQLite connection.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Resolves the default database file path using platform conventions.
    fn db_path() -> Result<std::path::PathBuf, StorageError> {
        let data_dir = dirs::data_dir().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "could not determine platform data directory",
            )
        })?;
        Ok(data_dir.join("pgblade").join("pgblade.db"))
    }

    /// Runs schema migrations to create or update tables.
    fn run_migrations(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS connections (
                id              TEXT PRIMARY KEY,
                name            TEXT NOT NULL,
                host            TEXT NOT NULL,
                port            INTEGER NOT NULL,
                database_name   TEXT NOT NULL,
                username        TEXT NOT NULL,
                environment     TEXT NOT NULL,
                ssl_mode        TEXT NOT NULL,
                read_only_default INTEGER NOT NULL DEFAULT 0,
                created_at      TEXT NOT NULL,
                updated_at      TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS query_history (
                id              TEXT PRIMARY KEY,
                connection_id   TEXT NOT NULL,
                sql_text        TEXT NOT NULL,
                classification  TEXT NOT NULL,
                executed_at     TEXT NOT NULL,
                duration_ms     INTEGER,
                row_count       INTEGER,
                error           TEXT,
                database_name   TEXT NOT NULL
            );
            ",
        )?;

        self.add_connections_column_if_missing("ssh_config", "TEXT DEFAULT '{}'")?;
        self.add_connections_column_if_missing("password", "TEXT DEFAULT ''")?;
        self.add_connections_column_if_missing("ssl_root_cert", "TEXT")?;

        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS bookmarks (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                sql_text TEXT NOT NULL,
                created_at TEXT NOT NULL
            )",
        )?;

        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS editor_bindings (
                path            TEXT PRIMARY KEY,
                connection_id   TEXT NOT NULL
            )",
        )?;

        Ok(())
    }

    /// SQLite has no `ADD COLUMN IF NOT EXISTS`, so the column is checked first.
    /// Any other failure while adding it is returned to the caller.
    fn add_connections_column_if_missing(
        &self,
        column: &str,
        definition: &str,
    ) -> Result<(), StorageError> {
        let existing: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('connections') WHERE name = ?1",
            rusqlite::params![column],
            |row| row.get(0),
        )?;
        if existing > 0 {
            return Ok(());
        }
        self.conn.execute(
            &format!("ALTER TABLE connections ADD COLUMN {column} {definition}"),
            [],
        )?;
        Ok(())
    }

    /// Save a SQL query as a named bookmark.
    pub fn save_bookmark(&self, name: &str, sql: &str) -> Result<(), StorageError> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO bookmarks (id, name, sql_text, created_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![id, name, sql, now],
        )?;
        Ok(())
    }

    /// Load all bookmarks ordered by most recent first.
    pub fn load_bookmarks(&self) -> Result<Vec<(String, String, String, String)>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, sql_text, created_at FROM bookmarks ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    /// Delete a bookmark by its ID.
    pub fn delete_bookmark(&self, id: &str) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM bookmarks WHERE id = ?1", rusqlite::params![id])?;
        Ok(())
    }

    /// Returns passwords still held in the legacy SQLite `password` column,
    /// decoded from base64. A row that cannot be decoded can never be migrated, so it is
    /// logged once and its value cleared; otherwise every launch would log it again.
    pub fn load_legacy_passwords(&self) -> Result<Vec<LegacyPassword>, StorageError> {
        let mut statement = self
            .conn
            .prepare("SELECT rowid, id, password FROM connections WHERE password <> ''")?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, rusqlite::types::Value>(1)?,
                    row.get::<_, rusqlite::types::Value>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut legacy = Vec::new();
        for (rowid, id, encoded) in &rows {
            match decode_legacy_row(id, encoded) {
                Ok(entry) => legacy.push(entry),
                Err(reason) => {
                    tracing::warn!(
                        rowid,
                        reason = %reason,
                        "discarding undecodable legacy password"
                    );
                    self.erase_legacy_password(
                        "UPDATE connections SET password = '' WHERE rowid = ?1",
                        rusqlite::params![rowid],
                    )?;
                }
            }
        }
        Ok(legacy)
    }

    /// Empties the legacy password column for a connection once its password
    /// has been moved to the OS credentials store.
    pub fn clear_legacy_password(
        &self,
        id: &crate::connection::ConnectionId,
    ) -> Result<(), StorageError> {
        self.erase_legacy_password(
            "UPDATE connections SET password = '' WHERE id = ?1",
            rusqlite::params![id.0.to_string()],
        )
    }

    /// `secure_delete` is a per-connection setting and is not compiled in by default, so it
    /// is enabled before the UPDATE; otherwise the replaced base64 bytes stay in free pages.
    fn erase_legacy_password<P: rusqlite::Params>(
        &self,
        sql: &str,
        params: P,
    ) -> Result<(), StorageError> {
        // The erase must happen even if the pragma is refused, so the pragma is best-effort.
        if let Err(error) = self.conn.pragma_update(None, "secure_delete", true) {
            tracing::warn!(%error, "could not enable secure_delete before erasing a legacy password");
        }
        let erased = self.conn.execute(sql, params)?;
        self.legacy_rows_erased
            .set(self.legacy_rows_erased.get() + erased);
        Ok(())
    }

    /// Removes older copies of erased passwords: earlier row versions in free pages and the
    /// WAL, which `secure_delete` does not reach. Only runs when rows were erased since the last
    /// call. Best-effort: a failure is logged and never blocks startup.
    pub fn scrub_legacy_copies(&self) {
        if self.legacy_rows_erased.replace(0) == 0 {
            return;
        }
        if let Err(error) = self.checkpoint_and_vacuum() {
            tracing::warn!(%error, "could not scrub erased legacy passwords from the database file");
        }
    }

    fn checkpoint_and_vacuum(&self) -> rusqlite::Result<()> {
        let journal_mode: String = self
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        if journal_mode.eq_ignore_ascii_case("wal") {
            self.conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        }
        self.conn.execute_batch("VACUUM")
    }
}

/// A password that an older build wrote into the SQLite `password` column.
#[derive(Clone, PartialEq, Eq)]
pub struct LegacyPassword {
    pub id: crate::connection::ConnectionId,
    pub password: String,
}

impl std::fmt::Debug for LegacyPassword {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyPassword")
            .field("id", &self.id)
            .field("password", &"<redacted>")
            .finish()
    }
}

fn decode_legacy_row(
    id: &rusqlite::types::Value,
    encoded: &rusqlite::types::Value,
) -> Result<LegacyPassword, String> {
    use base64::Engine;
    use rusqlite::types::Value;

    let Value::Text(id_text) = id else {
        return Err("connection id is not text".to_string());
    };
    let Value::Text(encoded_text) = encoded else {
        return Err("stored password is not text".to_string());
    };
    let uuid = uuid::Uuid::parse_str(id_text)
        .map_err(|error| format!("connection id is not a UUID: {error}"))?;
    // Decoder errors can echo the offending input (base64 names the bad symbol), so
    // these messages stay fixed to keep password material out of the logs.
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded_text)
        .map_err(|_| "stored password is not base64".to_string())?;
    let password =
        String::from_utf8(bytes).map_err(|_| "stored password is not UTF-8".to_string())?;
    Ok(LegacyPassword {
        id: crate::connection::ConnectionId(uuid),
        password,
    })
}

#[cfg(test)]
mod tests {
    use base64::Engine;

    use crate::connection::{ConnectionId, ConnectionProfile, Environment, SshConfig, SslMode};

    use super::StorageManager;

    fn test_profile() -> ConnectionProfile {
        ConnectionProfile {
            id: ConnectionId::new(),
            name: "Test DB".to_string(),
            host: "localhost".to_string(),
            port: 5432,
            database: "testdb".to_string(),
            username: "postgres".to_string(),
            environment: Environment::Development,
            ssl_mode: SslMode::Prefer,
            ssl_root_cert: None,
            read_only_default: false,
            ssh: SshConfig::default(),
        }
    }

    fn set_legacy_password(storage: &StorageManager, profile: &ConnectionProfile, password: &str) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(password);
        storage
            .connection()
            .execute(
                "UPDATE connections SET password = ?1 WHERE id = ?2",
                rusqlite::params![encoded, profile.id.0.to_string()],
            )
            .unwrap();
    }

    #[test]
    fn re_saving_a_connection_preserves_its_legacy_password() {
        let storage = StorageManager::in_memory().unwrap();
        let mut profile = test_profile();
        storage.save_connection(&profile).unwrap();
        set_legacy_password(&storage, &profile, "s3cret");

        profile.port = 6432;
        storage.save_connection(&profile).unwrap();

        let legacy = storage.load_legacy_passwords().unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].password, "s3cret");
        let loaded = storage.load_connections().unwrap().profiles;
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].port, 6432);
    }

    #[test]
    fn new_connection_starts_without_a_legacy_password() {
        let storage = StorageManager::in_memory().unwrap();
        storage.save_connection(&test_profile()).unwrap();

        assert!(storage.load_legacy_passwords().unwrap().is_empty());
    }

    #[test]
    fn user_write_path_clears_the_legacy_password_while_keeping_the_profile() {
        let storage = StorageManager::in_memory().unwrap();
        let profile = test_profile();
        storage.save_connection(&profile).unwrap();
        set_legacy_password(&storage, &profile, "stale");

        // Mirrors the form-save path: the keychain write succeeded, so the legacy copy goes.
        storage.clear_legacy_password(&profile.id).unwrap();
        storage.save_connection(&profile).unwrap();

        assert!(storage.load_legacy_passwords().unwrap().is_empty());
        assert_eq!(storage.load_connections().unwrap().profiles.len(), 1);
    }

    #[test]
    fn legacy_password_is_listed_decoded_and_then_cleared() {
        let storage = StorageManager::in_memory().unwrap();
        let profile = test_profile();
        storage.save_connection(&profile).unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode("s3cret");
        storage
            .connection()
            .execute(
                "UPDATE connections SET password = ?1 WHERE id = ?2",
                rusqlite::params![encoded, profile.id.0.to_string()],
            )
            .unwrap();

        let legacy = storage.load_legacy_passwords().unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].id, profile.id);
        assert_eq!(legacy[0].password, "s3cret");

        storage.clear_legacy_password(&profile.id).unwrap();

        assert!(storage.load_legacy_passwords().unwrap().is_empty());
        let column: String = storage
            .connection()
            .query_row("SELECT password FROM connections", [], |row| row.get(0))
            .unwrap();
        assert_eq!(column, "");
    }

    #[test]
    fn undecodable_legacy_password_is_skipped() {
        let storage = StorageManager::in_memory().unwrap();
        let profile = test_profile();
        storage.save_connection(&profile).unwrap();
        storage
            .connection()
            .execute(
                "UPDATE connections SET password = '!!not base64!!' WHERE id = ?1",
                rusqlite::params![profile.id.0.to_string()],
            )
            .unwrap();

        assert!(storage.load_legacy_passwords().unwrap().is_empty());
        let column: String = storage
            .connection()
            .query_row("SELECT password FROM connections", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            column, "",
            "the undecodable value is discarded after it is logged"
        );
        assert!(storage.load_legacy_passwords().unwrap().is_empty());
    }

    #[test]
    fn legacy_decode_errors_do_not_echo_password_bytes() {
        use rusqlite::types::Value;

        let id = Value::Text(ConnectionId::new().0.to_string());
        let reason = super::decode_legacy_row(&id, &Value::Text("s3cret!".to_string()))
            .err()
            .unwrap();

        assert_eq!(reason, "stored password is not base64");
        assert!(!reason.contains('!'));
    }

    #[test]
    fn legacy_password_debug_output_redacts_the_password() {
        let legacy = super::LegacyPassword {
            id: ConnectionId::new(),
            password: "pgblade-debug-marker".to_string(),
        };

        let rendered = format!("{legacy:?}");

        assert!(!rendered.contains("pgblade-debug-marker"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn cleared_legacy_password_is_not_left_in_the_database_file() {
        let marker = "pgblade-freed-page-marker-5c1e";
        let encoded = base64::engine::general_purpose::STANDARD.encode(marker);
        let path =
            std::env::temp_dir().join(format!("pgblade-legacy-{}.db", ConnectionId::new().0));
        let profile = test_profile();
        {
            let storage =
                StorageManager::with_connection(rusqlite::Connection::open(&path).unwrap());
            storage.run_migrations().unwrap();
            storage.save_connection(&profile).unwrap();
            storage
                .connection()
                .execute(
                    "UPDATE connections SET password = ?1 WHERE id = ?2",
                    rusqlite::params![encoded, profile.id.0.to_string()],
                )
                .unwrap();
            storage.clear_legacy_password(&profile.id).unwrap();
            storage.scrub_legacy_copies();
        }

        let mut files = vec![path.clone()];
        for suffix in ["-journal", "-wal"] {
            files.push(std::path::PathBuf::from(format!(
                "{}{suffix}",
                path.display()
            )));
        }
        for file in &files {
            if let Ok(bytes) = std::fs::read(file) {
                assert!(
                    !bytes
                        .windows(encoded.len())
                        .any(|window| window == encoded.as_bytes()),
                    "the encoded legacy password must not survive in {}",
                    file.display()
                );
            }
        }
        for file in &files {
            std::fs::remove_file(file).ok();
        }
    }

    #[test]
    fn running_migrations_again_keeps_existing_data() {
        let storage = StorageManager::in_memory().unwrap();
        storage.save_connection(&test_profile()).unwrap();

        storage.run_migrations().unwrap();

        assert_eq!(storage.load_connections().unwrap().profiles.len(), 1);
    }
}
