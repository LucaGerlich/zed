use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use native_tls::{Certificate, TlsConnector};
use postgres_native_tls::MakeTlsConnector;
use tokio::runtime::Runtime;
use tokio_postgres::config::SslMode as PgSslMode;
use tokio_postgres::{Client, Config, Connection, NoTls};

use pgblade_core::connection::{ConnectionProfile, SslMode};
use pgblade_core::driver::DatabaseDriver;
use pgblade_core::error::ConnectionError;

use crate::error_map::map_connection_error;
use crate::session::PostgresSession;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const APPLICATION_NAME: &str = "PgBlade";

/// PostgreSQL driver implementation.
///
/// Holds a reference to the tokio runtime where the background
/// connection tasks run. Each session opens a metadata and a user connection.
#[derive(Clone)]
pub struct PostgresDriver {
    runtime: Arc<Runtime>,
}

/// Which certificate checks the TLS connector performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TlsVerification {
    chain: bool,
    hostname: bool,
}

impl TlsVerification {
    /// Mirrors libpq: `prefer` and `require` skip verification unless a root
    /// certificate is configured for `require`.
    fn for_mode(mode: SslMode, has_root_cert: bool) -> Self {
        match mode {
            SslMode::Disable | SslMode::Prefer => Self {
                chain: false,
                hostname: false,
            },
            SslMode::Require => Self {
                chain: has_root_cert,
                hostname: false,
            },
            SslMode::VerifyCa => Self {
                chain: true,
                hostname: false,
            },
            SslMode::VerifyFull => Self {
                chain: true,
                hostname: true,
            },
        }
    }
}

impl PostgresDriver {
    pub fn new(runtime: Arc<Runtime>) -> Self {
        Self { runtime }
    }

    /// Build the typed connection configuration. Values are passed as data,
    /// so quotes and backslashes in passwords need no escaping.
    fn build_config(profile: &ConnectionProfile, password: &str) -> Config {
        let mut config = Config::new();
        config
            .host(&profile.host)
            .port(profile.port)
            .dbname(&profile.database)
            .user(&profile.username)
            .password(password)
            .application_name(APPLICATION_NAME)
            .connect_timeout(CONNECT_TIMEOUT)
            .ssl_mode(Self::pg_ssl_mode(profile.ssl_mode));
        config
    }

    /// `VerifyCa` and `VerifyFull` still need TLS, so they map to `Require`.
    /// Certificate checks happen in the TLS connector instead.
    fn pg_ssl_mode(mode: SslMode) -> PgSslMode {
        match mode {
            SslMode::Disable => PgSslMode::Disable,
            SslMode::Prefer => PgSslMode::Prefer,
            SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull => PgSslMode::Require,
        }
    }

    /// Returns `None` when TLS is disabled. Otherwise builds one connector that
    /// both metadata and user connections share.
    fn build_tls_connector(
        profile: &ConnectionProfile,
    ) -> Result<Option<MakeTlsConnector>, ConnectionError> {
        if profile.ssl_mode == SslMode::Disable {
            return Ok(None);
        }

        let root_cert_path = profile
            .ssl_root_cert
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty());
        let verification = TlsVerification::for_mode(profile.ssl_mode, root_cert_path.is_some());

        let mut builder = TlsConnector::builder();
        if let Some(path) = root_cert_path {
            builder.add_root_certificate(Self::load_root_certificate(path)?);
        }
        if !verification.chain {
            builder.danger_accept_invalid_certs(true);
        }
        if !verification.hostname {
            builder.danger_accept_invalid_hostnames(true);
        }

        let connector = builder.build().map_err(|e| ConnectionError::Ssl {
            reason: format!("failed to build TLS connector: {e}"),
        })?;
        Ok(Some(MakeTlsConnector::new(connector)))
    }

    fn load_root_certificate(path: &str) -> Result<Certificate, ConnectionError> {
        let pem = std::fs::read(path).map_err(|e| ConnectionError::Ssl {
            reason: format!("failed to read root certificate {path}: {e}"),
        })?;
        Certificate::from_pem(&pem).map_err(|e| ConnectionError::Ssl {
            reason: format!("invalid PEM root certificate {path}: {e}"),
        })
    }
}

/// Drive a connection's I/O on the current runtime until it closes.
async fn drive_connection<S, T>(connection: Connection<S, T>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    if let Err(e) = connection.await {
        tracing::error!("postgres connection task error: {e}");
    }
}

/// Connect with the given TLS setup and hand the I/O task to the runtime.
async fn connect_client(
    config: &Config,
    tls: Option<MakeTlsConnector>,
) -> Result<Client, tokio_postgres::Error> {
    match tls {
        Some(connector) => {
            let (client, connection) = config.connect(connector).await?;
            tokio::spawn(drive_connection(connection));
            Ok(client)
        }
        None => {
            let (client, connection) = config.connect(NoTls).await?;
            tokio::spawn(drive_connection(connection));
            Ok(client)
        }
    }
}

impl PostgresDriver {
    /// Open one connection on the tokio runtime.
    async fn open_connection(
        runtime: &Arc<Runtime>,
        config: Config,
        tls: Option<MakeTlsConnector>,
        profile: &ConnectionProfile,
    ) -> Result<Client, ConnectionError> {
        runtime
            .spawn(async move { connect_client(&config, tls).await })
            .await
            .map_err(|e| ConnectionError::Other {
                message: format!("runtime error: {e}"),
            })?
            .map_err(|e| map_connection_error(e, profile))
    }
}

#[async_trait]
impl DatabaseDriver for PostgresDriver {
    async fn connect(
        &self,
        profile: &ConnectionProfile,
        password: &str,
    ) -> Result<Box<dyn pgblade_core::driver::DatabaseSession>, ConnectionError> {
        let config = Self::build_config(profile, password);
        let tls = Self::build_tls_connector(profile)?;
        let read_only = profile.read_only_default;
        let runtime = self.runtime.clone();

        let (metadata, user) = futures::try_join!(
            Self::open_connection(&runtime, config.clone(), tls.clone(), profile),
            Self::open_connection(&runtime, config, tls, profile),
        )?;

        let server_version = metadata
            .query_one("SELECT version()", &[])
            .await
            .map(|row| row.get::<_, String>(0))
            .unwrap_or_else(|_| "unknown".to_string());

        if read_only {
            for client in [&metadata, &user] {
                client
                    .batch_execute("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY")
                    .await
                    .map_err(|e| ConnectionError::Other {
                        message: format!("failed to set read-only mode: {e}"),
                    })?;
            }
        }

        let session = PostgresSession::new(metadata, user, runtime, server_version);

        Ok(Box::new(session))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_with_quotes_and_backslashes_is_kept_verbatim() {
        let profile = test_profile(SslMode::Disable);
        let password = r"it's a \ test";

        let config = PostgresDriver::build_config(&profile, password);

        assert_eq!(config.get_password(), Some(password.as_bytes()));
        assert_eq!(config.get_user(), Some("pgblade_test"));
        assert_eq!(config.get_application_name(), Some(APPLICATION_NAME));
        assert_eq!(config.get_connect_timeout(), Some(&CONNECT_TIMEOUT));
    }

    #[test]
    fn verification_matches_libpq_semantics() {
        assert_eq!(
            TlsVerification::for_mode(SslMode::Prefer, false),
            TlsVerification {
                chain: false,
                hostname: false
            }
        );
        assert_eq!(
            TlsVerification::for_mode(SslMode::Require, false),
            TlsVerification {
                chain: false,
                hostname: false
            }
        );
        assert_eq!(
            TlsVerification::for_mode(SslMode::Require, true),
            TlsVerification {
                chain: true,
                hostname: false
            }
        );
        assert_eq!(
            TlsVerification::for_mode(SslMode::VerifyCa, false),
            TlsVerification {
                chain: true,
                hostname: false
            }
        );
        assert_eq!(
            TlsVerification::for_mode(SslMode::VerifyFull, false),
            TlsVerification {
                chain: true,
                hostname: true
            }
        );
    }

    #[test]
    fn disable_builds_no_tls_connector() {
        let profile = test_profile(SslMode::Disable);
        let connector = PostgresDriver::build_tls_connector(&profile).unwrap();
        assert!(connector.is_none());
    }

    fn test_profile(ssl_mode: SslMode) -> ConnectionProfile {
        ConnectionProfile {
            id: pgblade_core::connection::ConnectionId::new(),
            name: "test".to_string(),
            host: "127.0.0.1".to_string(),
            port: 15432,
            database: "pgblade_test".to_string(),
            username: "pgblade_test".to_string(),
            environment: pgblade_core::connection::Environment::Local,
            ssl_mode,
            ssl_root_cert: None,
            read_only_default: false,
            ssh: pgblade_core::connection::SshConfig::default(),
        }
    }
}
