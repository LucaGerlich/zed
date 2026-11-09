use rusqlite::params;
use rusqlite::types::Value;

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

        let ids = stmt.query_map(
            params![
                profile.host,
                profile.port as i64,
                profile.database,
                profile.username
            ],
            |row| row.get::<_, Value>(0),
        )?;

        // Rows with a NULL or non-UUID id are reported by load_connections; they must not
        // block saving a connection to the same target, so they are skipped here.
        for id in ids {
            let Value::Text(text) = id? else {
                continue;
            };
            if let Ok(connection_id) = parse_connection_id(&text) {
                return Ok(Some(connection_id));
            }
        }
        Ok(None)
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

    /// Loads every saved connection ordered by name. Each row is validated on its own:
    /// a row that cannot be read goes into `unreadable` and never fails the load.
    pub fn load_connections(&self) -> Result<LoadedConnections, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT rowid, id, name, host, port, database_name, username, environment, ssl_mode, read_only_default, ssh_config, ssl_root_cert
             FROM connections
             ORDER BY name",
        )?;

        let rows = stmt
            .query_map([], |row| {
                Ok(RawConnectionRow {
                    rowid: row.get(0)?,
                    id: row.get(1)?,
                    name: row.get(2)?,
                    host: row.get(3)?,
                    port: row.get(4)?,
                    database: row.get(5)?,
                    username: row.get(6)?,
                    environment: row.get(7)?,
                    ssl_mode: row.get(8)?,
                    read_only_default: row.get(9)?,
                    ssh_config: row.get(10)?,
                    ssl_root_cert: row.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut loaded = LoadedConnections::default();
        for row in &rows {
            match row.profile() {
                Ok(profile) => loaded.profiles.push(profile),
                Err(reason) => loaded.unreadable.push(UnreadableConnection {
                    rowid: row.rowid,
                    id: connection_id_from(&row.id).ok(),
                    name: display_name(&row.name),
                    reason,
                }),
            }
        }
        Ok(loaded)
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

    /// Deletes a row by rowid. Used for rows that cannot be loaded, including rows
    /// whose id is NULL.
    pub fn delete_connection_row(&self, rowid: i64) -> Result<(), StorageError> {
        let affected = self
            .conn
            .execute("DELETE FROM connections WHERE rowid = ?1", params![rowid])?;

        if affected == 0 {
            return Err(StorageError::NotFound);
        }

        Ok(())
    }
}

/// Result of loading the saved connections: readable profiles and rows that could not be read.
#[derive(Debug, Default)]
pub struct LoadedConnections {
    pub profiles: Vec<ConnectionProfile>,
    pub unreadable: Vec<UnreadableConnection>,
}

/// A saved row that cannot be turned into a profile. `rowid` is the key used to
/// delete it; `id` is set only when the stored id is a valid UUID.
#[derive(Debug, Clone)]
pub struct UnreadableConnection {
    pub rowid: i64,
    pub id: Option<ConnectionId>,
    pub name: String,
    pub reason: String,
}

/// One `connections` row with every column kept as stored, so a bad value in one
/// column cannot fail the whole query.
struct RawConnectionRow {
    rowid: i64,
    id: Value,
    name: Value,
    host: Value,
    port: Value,
    database: Value,
    username: Value,
    environment: Value,
    ssl_mode: Value,
    read_only_default: Value,
    ssh_config: Value,
    ssl_root_cert: Value,
}

impl RawConnectionRow {
    fn profile(&self) -> Result<ConnectionProfile, String> {
        Ok(ConnectionProfile {
            id: connection_id_from(&self.id)?,
            name: required_text(&self.name, "name")?,
            host: required_text(&self.host, "host")?,
            port: parse_port(&self.port)?,
            database: required_text(&self.database, "database")?,
            username: required_text(&self.username, "username")?,
            environment: parse_environment(&self.environment),
            ssl_mode: parse_ssl_mode(&self.ssl_mode)?,
            ssl_root_cert: parse_optional_text(&self.ssl_root_cert, "ssl_root_cert")?,
            read_only_default: parse_read_only(&self.read_only_default)?,
            ssh: parse_ssh_config(&self.ssh_config)?,
        })
    }
}

fn parse_connection_id(text: &str) -> Result<ConnectionId, StorageError> {
    uuid::Uuid::parse_str(text)
        .map(ConnectionId)
        .map_err(|_| StorageError::Corrupt(format!("connection id '{text}' is not a UUID")))
}

fn required_text(value: &Value, field: &str) -> Result<String, String> {
    match value {
        Value::Text(text) => Ok(text.clone()),
        Value::Null => Err(format!("{field} is missing")),
        _ => Err(format!("{field} is not text")),
    }
}

fn display_name(value: &Value) -> String {
    match value {
        Value::Text(text) => text.clone(),
        _ => "(unnamed)".to_string(),
    }
}

fn connection_id_from(value: &Value) -> Result<ConnectionId, String> {
    match value {
        Value::Text(text) => uuid::Uuid::parse_str(text)
            .map(ConnectionId)
            .map_err(|_| format!("id '{text}' is not a UUID")),
        Value::Null => Err("id is missing".to_string()),
        _ => Err("id is not text".to_string()),
    }
}

fn parse_port(value: &Value) -> Result<u16, String> {
    match value {
        Value::Integer(port) => u16::try_from(*port)
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| format!("port {port} is outside 1-65535")),
        _ => Err("port is not a number".to_string()),
    }
}

/// An unrecognised environment is treated as Production, so confirmations stay on.
fn parse_environment(value: &Value) -> Environment {
    match value {
        Value::Text(text) => match text.as_str() {
            "Local" => Environment::Local,
            "Development" => Environment::Development,
            "Staging" => Environment::Staging,
            _ => Environment::Production,
        },
        _ => Environment::Production,
    }
}

fn parse_ssl_mode(value: &Value) -> Result<SslMode, String> {
    match value {
        Value::Text(text) => match text.as_str() {
            "Disable" => Ok(SslMode::Disable),
            "Prefer" => Ok(SslMode::Prefer),
            "Require" => Ok(SslMode::Require),
            "VerifyCa" => Ok(SslMode::VerifyCa),
            "VerifyFull" => Ok(SslMode::VerifyFull),
            other => Err(format!("SSL mode '{other}' is not recognised")),
        },
        _ => Err("SSL mode is missing".to_string()),
    }
}

fn parse_read_only(value: &Value) -> Result<bool, String> {
    match value {
        Value::Integer(flag) => Ok(*flag != 0),
        _ => Err("read-only flag is not a number".to_string()),
    }
}

fn parse_optional_text(value: &Value, field: &str) -> Result<Option<String>, String> {
    match value {
        Value::Null => Ok(None),
        Value::Text(text) => Ok(Some(text.clone())),
        _ => Err(format!("{field} is not text")),
    }
}

/// Every save writes the full SSH configuration as JSON, so a NULL or blank value is never
/// legitimate and is reported as unreadable rather than as "SSH disabled". That would
/// silently connect without a tunnel the user configured. The bare `{}` is the column
/// default for rows created before the column existed; it carries no tunnel settings.
fn parse_ssh_config(value: &Value) -> Result<SshConfig, String> {
    match value {
        Value::Text(json) => match json.trim() {
            "" => Err("SSH configuration is missing".to_string()),
            "{}" => Ok(SshConfig::default()),
            trimmed => serde_json::from_str(trimmed)
                .map_err(|error| format!("SSH configuration is unreadable: {error}")),
        },
        Value::Null => Err("SSH configuration is missing".to_string()),
        _ => Err("SSH configuration is not text".to_string()),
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
        let loaded = storage.load_connections().unwrap().profiles;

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

        let loaded = storage.load_connections().unwrap().profiles;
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
        let text = |value: &str| Value::Text(value.to_string());
        assert_eq!(parse_environment(&text("Local")), Environment::Local);
        assert_eq!(
            parse_environment(&text("Production")),
            Environment::Production
        );
        assert_eq!(parse_environment(&text("Mars")), Environment::Production);
        assert_eq!(parse_environment(&Value::Null), Environment::Production);
    }

    #[test]
    fn parses_ssl_mode_variants() {
        let text = |value: &str| Value::Text(value.to_string());
        assert_eq!(parse_ssl_mode(&text("Disable")).unwrap(), SslMode::Disable);
        assert_eq!(parse_ssl_mode(&text("Require")).unwrap(), SslMode::Require);
        assert_eq!(
            parse_ssl_mode(&text("VerifyCa")).unwrap(),
            SslMode::VerifyCa
        );
        assert_eq!(
            parse_ssl_mode(&text("VerifyFull")).unwrap(),
            SslMode::VerifyFull
        );
        assert!(parse_ssl_mode(&text("unknown")).is_err());
    }

    #[test]
    fn round_trips_ssl_root_cert_and_verify_modes() {
        let storage = StorageManager::in_memory().unwrap();
        let mut profile = test_profile();
        profile.ssl_mode = SslMode::VerifyFull;
        profile.ssl_root_cert = Some("/etc/ssl/pgblade-ca.pem".to_string());

        storage.save_connection(&profile).unwrap();
        let loaded = storage.load_connections().unwrap().profiles;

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

    fn sample_profile(name: &str) -> ConnectionProfile {
        ConnectionProfile {
            id: ConnectionId::new(),
            name: name.into(),
            host: "db.example.com".into(),
            port: 5432,
            database: "app".into(),
            username: "app".into(),
            environment: Environment::Local,
            ssl_mode: SslMode::Prefer,
            ssl_root_cert: None,
            read_only_default: false,
            ssh: SshConfig::default(),
        }
    }

    #[test]
    fn corrupt_row_is_reported_and_good_rows_still_load() {
        let storage = StorageManager::in_memory().unwrap();
        storage.save_connection(&sample_profile("dev")).unwrap();
        storage.save_connection(&sample_profile("prod")).unwrap();
        storage
            .connection()
            .execute(
                "UPDATE connections SET ssh_config = 'not json' WHERE name = 'prod'",
                [],
            )
            .unwrap();

        let loaded = storage.load_connections().unwrap();

        assert_eq!(loaded.profiles.len(), 1);
        assert_eq!(loaded.profiles[0].name, "dev");
        assert_eq!(loaded.unreadable.len(), 1);
        assert_eq!(loaded.unreadable[0].name, "prod");
        assert!(loaded.unreadable[0].id.is_some());
    }

    #[test]
    fn unreadable_row_can_be_deleted_by_its_stored_id() {
        let storage = StorageManager::in_memory().unwrap();
        storage.save_connection(&sample_profile("prod")).unwrap();
        storage
            .connection()
            .execute("UPDATE connections SET ssh_config = 'not json'", [])
            .unwrap();
        let loaded = storage.load_connections().unwrap();

        storage
            .delete_connection_row(loaded.unreadable[0].rowid)
            .unwrap();

        let after = storage.load_connections().unwrap();
        assert!(after.profiles.is_empty());
        assert!(after.unreadable.is_empty());
    }

    #[test]
    fn unparseable_connection_id_is_an_error() {
        assert!(matches!(
            parse_connection_id("not-a-uuid"),
            Err(StorageError::Corrupt(_))
        ));
    }

    fn corrupt(storage: &StorageManager, name: &str, assignment: &str) {
        storage
            .connection()
            .execute(
                &format!("UPDATE connections SET {assignment} WHERE name = ?1"),
                params![name],
            )
            .unwrap();
    }

    #[test]
    fn each_row_is_validated_on_its_own() {
        let storage = StorageManager::in_memory().unwrap();
        for name in [
            "good",
            "null-id",
            "null-ssh",
            "bad-ssh",
            "text-port",
            "port-70000",
            "unknown-env",
            "unknown-ssl",
        ] {
            storage.save_connection(&sample_profile(name)).unwrap();
        }
        corrupt(&storage, "null-id", "id = NULL");
        corrupt(&storage, "null-ssh", "ssh_config = NULL");
        corrupt(&storage, "bad-ssh", "ssh_config = 'not json'");
        corrupt(&storage, "text-port", "port = 'abc'");
        corrupt(&storage, "port-70000", "port = 70000");
        corrupt(&storage, "unknown-env", "environment = 'Mars'");
        corrupt(&storage, "unknown-ssl", "ssl_mode = 'Sometimes'");

        let loaded = storage.load_connections().unwrap();

        let mut profile_names: Vec<&str> =
            loaded.profiles.iter().map(|p| p.name.as_str()).collect();
        profile_names.sort();
        assert_eq!(profile_names, ["good", "unknown-env"]);
        let mut unreadable_names: Vec<&str> =
            loaded.unreadable.iter().map(|u| u.name.as_str()).collect();
        unreadable_names.sort();
        assert_eq!(
            unreadable_names,
            [
                "bad-ssh",
                "null-id",
                "null-ssh",
                "port-70000",
                "text-port",
                "unknown-ssl"
            ]
        );
        let unknown_env = loaded
            .profiles
            .iter()
            .find(|p| p.name == "unknown-env")
            .unwrap();
        assert_eq!(unknown_env.environment, Environment::Production);
    }

    #[test]
    fn null_ssh_config_is_unreadable_not_disabled() {
        let storage = StorageManager::in_memory().unwrap();
        storage
            .save_connection(&sample_profile("nullable"))
            .unwrap();
        corrupt(&storage, "nullable", "ssh_config = NULL");

        let loaded = storage.load_connections().unwrap();

        assert!(loaded.profiles.is_empty());
        assert_eq!(loaded.unreadable.len(), 1);
        assert!(
            loaded.unreadable[0]
                .reason
                .contains("SSH configuration is missing")
        );
    }

    #[test]
    fn whitespace_only_ssh_config_is_unreadable() {
        let storage = StorageManager::in_memory().unwrap();
        storage.save_connection(&sample_profile("blank")).unwrap();
        corrupt(&storage, "blank", "ssh_config = '   '");

        let loaded = storage.load_connections().unwrap();

        assert!(loaded.profiles.is_empty());
        assert_eq!(loaded.unreadable.len(), 1);
        assert!(
            loaded.unreadable[0]
                .reason
                .contains("SSH configuration is missing")
        );
    }

    #[test]
    fn port_zero_row_is_unreadable() {
        let storage = StorageManager::in_memory().unwrap();
        storage
            .save_connection(&sample_profile("zero-port"))
            .unwrap();
        corrupt(&storage, "zero-port", "port = 0");

        let loaded = storage.load_connections().unwrap();

        assert!(loaded.profiles.is_empty());
        assert_eq!(loaded.unreadable.len(), 1);
        assert!(loaded.unreadable[0].reason.contains("outside 1-65535"));
    }

    #[test]
    fn empty_json_object_ssh_config_disables_ssh() {
        let storage = StorageManager::in_memory().unwrap();
        storage.save_connection(&sample_profile("plain")).unwrap();
        corrupt(&storage, "plain", "ssh_config = '{}'");

        let loaded = storage.load_connections().unwrap();

        assert_eq!(loaded.profiles.len(), 1);
        assert!(!loaded.profiles[0].ssh.enabled);
    }

    #[test]
    fn broken_id_rows_do_not_block_saving_the_same_target() {
        let storage = StorageManager::in_memory().unwrap();
        storage.save_connection(&sample_profile("null-id")).unwrap();
        storage.save_connection(&sample_profile("text-id")).unwrap();
        corrupt(&storage, "null-id", "id = NULL");
        corrupt(&storage, "text-id", "id = 'not-a-uuid'");

        let result = storage.find_duplicate(&sample_profile("new")).unwrap();

        assert_eq!(result, None);
    }

    #[test]
    fn find_duplicate_returns_valid_row_next_to_broken_one() {
        let storage = StorageManager::in_memory().unwrap();
        let valid = sample_profile("valid");
        storage.save_connection(&sample_profile("broken")).unwrap();
        storage.save_connection(&valid).unwrap();
        corrupt(&storage, "broken", "id = NULL");

        let result = storage.find_duplicate(&valid).unwrap();

        assert_eq!(result, Some(valid.id));
    }

    #[test]
    fn null_id_row_is_listed_and_deletable_by_rowid() {
        let storage = StorageManager::in_memory().unwrap();
        storage.save_connection(&sample_profile("orphan")).unwrap();
        corrupt(&storage, "orphan", "id = NULL");
        let loaded = storage.load_connections().unwrap();
        assert_eq!(loaded.unreadable.len(), 1);
        assert!(loaded.unreadable[0].id.is_none());

        storage
            .delete_connection_row(loaded.unreadable[0].rowid)
            .unwrap();

        let after = storage.load_connections().unwrap();
        assert!(after.profiles.is_empty());
        assert!(after.unreadable.is_empty());
    }
}
