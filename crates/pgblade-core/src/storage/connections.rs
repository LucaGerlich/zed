use rusqlite::params;

use crate::connection::{ConnectionId, ConnectionProfile, Environment, SshConfig, SslMode};

use super::{StorageError, StorageManager};

impl StorageManager {
    /// Check if a connection with the same host, port, database, and username already exists.
    pub fn find_duplicate(
        &self,
        profile: &ConnectionProfile,
    ) -> Result<Option<ConnectionId>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM connections WHERE host = ?1 AND port = ?2 AND database_name = ?3 AND username = ?4",
        )?;

        let result = stmt.query_row(
            params![
                profile.host,
                profile.port as i64,
                profile.database,
                profile.username
            ],
            |row| row.get::<_, String>(0),
        );

        match result {
            Ok(id_text) => Ok(Some(parse_connection_id(&id_text)?)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Database(e)),
        }
    }

    /// Persists a connection profile, updating any existing entry with the same ID.
    /// Never touches the legacy `password` column or `created_at`.
    pub fn save_connection(&self, profile: &ConnectionProfile) -> Result<(), StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        let ssh_json = serde_json::to_string(&profile.ssh)?;
        self.conn.execute(
            "INSERT INTO connections
                (id, name, host, port, database_name, username, environment, ssl_mode, ssl_root_cert, read_only_default, ssh_config, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                host = excluded.host,
                port = excluded.port,
                database_name = excluded.database_name,
                username = excluded.username,
                environment = excluded.environment,
                ssl_mode = excluded.ssl_mode,
                ssl_root_cert = excluded.ssl_root_cert,
                read_only_default = excluded.read_only_default,
                ssh_config = excluded.ssh_config,
                updated_at = excluded.updated_at",
            params![
                profile.id.0.to_string(),
                profile.name,
                profile.host,
                profile.port as i64,
                profile.database,
                profile.username,
                format!("{:?}", profile.environment),
                format!("{:?}", profile.ssl_mode),
                profile.ssl_root_cert,
                profile.read_only_default as i64,
                ssh_json,
                now,
                now,
            ],
        )?;
        Ok(())
    }

    /// Loads all saved connection profiles ordered by name. A row with unreadable
    /// stored settings fails the whole load, so a profile is never returned without
    /// its SSH tunnel configuration.
    pub fn load_connections(&self) -> Result<Vec<ConnectionProfile>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, host, port, database_name, username, environment, ssl_mode, read_only_default, ssh_config, ssl_root_cert
             FROM connections
             ORDER BY name",
        )?;

        let rows = stmt
            .query_map([], |row| {
                Ok(StoredConnectionRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    host: row.get(2)?,
                    port: row.get(3)?,
                    database: row.get(4)?,
                    username: row.get(5)?,
                    environment: row.get(6)?,
                    ssl_mode: row.get(7)?,
                    read_only_default: row.get(8)?,
                    ssh_config: row.get(9)?,
                    ssl_root_cert: row.get(10)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        rows.into_iter()
            .map(StoredConnectionRow::into_profile)
            .collect()
    }

    /// Deletes a connection profile by its ID.
    pub fn delete_connection(&self, id: &ConnectionId) -> Result<(), StorageError> {
        let affected = self.conn.execute(
            "DELETE FROM connections WHERE id = ?1",
            params![id.0.to_string()],
        )?;

        if affected == 0 {
            return Err(StorageError::NotFound);
        }

        Ok(())
    }
}

/// One `connections` row before its text columns are parsed.
struct StoredConnectionRow {
    id: String,
    name: String,
    host: String,
    port: i64,
    database: String,
    username: String,
    environment: String,
    ssl_mode: String,
    read_only_default: i64,
    ssh_config: String,
    ssl_root_cert: Option<String>,
}

impl StoredConnectionRow {
    fn into_profile(self) -> Result<ConnectionProfile, StorageError> {
        let id = parse_connection_id(&self.id)?;
        let ssh = parse_ssh_config(&self.ssh_config, id)?;
        Ok(ConnectionProfile {
            id,
            name: self.name,
            host: self.host,
            port: self.port as u16,
            database: self.database,
            username: self.username,
            environment: parse_environment(&self.environment),
            ssl_mode: parse_ssl_mode(&self.ssl_mode),
            ssl_root_cert: self.ssl_root_cert,
            read_only_default: self.read_only_default != 0,
            ssh,
        })
    }
}

fn parse_connection_id(text: &str) -> Result<ConnectionId, StorageError> {
    uuid::Uuid::parse_str(text)
        .map(ConnectionId)
        .map_err(|_| StorageError::Corrupt(format!("connection id '{text}' is not a UUID")))
}

fn parse_ssh_config(json: &str, id: ConnectionId) -> Result<SshConfig, StorageError> {
    serde_json::from_str(json).map_err(|error| {
        StorageError::Corrupt(format!(
            "SSH settings of connection {} are unreadable: {error}",
            id.0
        ))
    })
}

/// Parses an environment string back into the `Environment` enum.
fn parse_environment(s: &str) -> Environment {
    match s {
        "Local" => Environment::Local,
        "Development" => Environment::Development,
        "Staging" => Environment::Staging,
        "Production" => Environment::Production,
        _ => Environment::Development,
    }
}

/// Parses an SSL mode string back into the `SslMode` enum.
fn parse_ssl_mode(s: &str) -> SslMode {
    match s {
        "Disable" => SslMode::Disable,
        "Prefer" => SslMode::Prefer,
        "Require" => SslMode::Require,
        "VerifyCa" => SslMode::VerifyCa,
        "VerifyFull" => SslMode::VerifyFull,
        _ => SslMode::Prefer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn saves_and_loads_connection() {
        let storage = StorageManager::in_memory().unwrap();
        let profile = test_profile();

        storage.save_connection(&profile).unwrap();
        let loaded = storage.load_connections().unwrap();

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "Test DB");
        assert_eq!(loaded[0].host, "localhost");
        assert_eq!(loaded[0].port, 5432);
        assert_eq!(loaded[0].environment, Environment::Development);
        assert_eq!(loaded[0].ssl_mode, SslMode::Prefer);
    }

    #[test]
    fn deletes_connection() {
        let storage = StorageManager::in_memory().unwrap();
        let profile = test_profile();
        let id = profile.id;

        storage.save_connection(&profile).unwrap();
        storage.delete_connection(&id).unwrap();

        let loaded = storage.load_connections().unwrap();
        assert!(loaded.is_empty());
    }

    #[test]
    fn delete_nonexistent_returns_not_found() {
        let storage = StorageManager::in_memory().unwrap();
        let result = storage.delete_connection(&ConnectionId::new());
        assert!(result.is_err());
    }

    #[test]
    fn parses_environment_variants() {
        assert_eq!(parse_environment("Local"), Environment::Local);
        assert_eq!(parse_environment("Production"), Environment::Production);
        assert_eq!(parse_environment("unknown"), Environment::Development);
    }

    #[test]
    fn parses_ssl_mode_variants() {
        assert_eq!(parse_ssl_mode("Disable"), SslMode::Disable);
        assert_eq!(parse_ssl_mode("Require"), SslMode::Require);
        assert_eq!(parse_ssl_mode("VerifyCa"), SslMode::VerifyCa);
        assert_eq!(parse_ssl_mode("VerifyFull"), SslMode::VerifyFull);
        assert_eq!(parse_ssl_mode("unknown"), SslMode::Prefer);
    }

    #[test]
    fn round_trips_ssl_root_cert_and_verify_modes() {
        let storage = StorageManager::in_memory().unwrap();
        let mut profile = test_profile();
        profile.ssl_mode = SslMode::VerifyFull;
        profile.ssl_root_cert = Some("/etc/ssl/pgblade-ca.pem".to_string());

        storage.save_connection(&profile).unwrap();
        let loaded = storage.load_connections().unwrap();

        assert_eq!(loaded[0].ssl_mode, SslMode::VerifyFull);
        assert_eq!(
            loaded[0].ssl_root_cert.as_deref(),
            Some("/etc/ssl/pgblade-ca.pem")
        );
    }

    #[test]
    fn find_duplicate_returns_existing_id() {
        let storage = StorageManager::in_memory().unwrap();
        let profile = test_profile();
        storage.save_connection(&profile).unwrap();

        let result = storage.find_duplicate(&profile).unwrap();
        assert_eq!(result, Some(profile.id));
    }

    #[test]
    fn find_duplicate_returns_none_when_no_match() {
        let storage = StorageManager::in_memory().unwrap();
        let profile = test_profile();

        let result = storage.find_duplicate(&profile).unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn find_duplicate_ignores_different_port() {
        let storage = StorageManager::in_memory().unwrap();
        let profile = test_profile();
        storage.save_connection(&profile).unwrap();

        let mut different = test_profile();
        different.port = 5433;
        let result = storage.find_duplicate(&different).unwrap();
        assert_eq!(result, None);
    }
}

#[cfg(test)]
mod corrupt_row_tests {
    use super::*;

    #[test]
    fn corrupt_ssh_settings_fail_the_load() {
        let storage = StorageManager::in_memory().unwrap();
        let profile = ConnectionProfile {
            id: ConnectionId::new(),
            name: "broken".into(),
            host: "db.example.com".into(),
            port: 5432,
            database: "app".into(),
            username: "app".into(),
            environment: Environment::Local,
            ssl_mode: SslMode::Prefer,
            ssl_root_cert: None,
            read_only_default: false,
            ssh: SshConfig::default(),
        };
        storage.save_connection(&profile).unwrap();
        storage
            .connection()
            .execute("UPDATE connections SET ssh_config = 'not json'", [])
            .unwrap();

        let error = storage.load_connections().unwrap_err();

        assert!(matches!(error, StorageError::Corrupt(_)));
    }

    #[test]
    fn unparseable_connection_id_is_an_error() {
        assert!(matches!(
            parse_connection_id("not-a-uuid"),
            Err(StorageError::Corrupt(_))
        ));
    }
}
