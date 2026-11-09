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

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const APPLICATION_NAME: &str = "PgBlade";

/// PostgreSQL driver implementation.
///
/// Holds a reference to the tokio runtime where the background
/// connection tasks run. Each session opens a metadata and a user connection.
#[derive(Clone)]
pub struct PostgresDriver {
    runtime: Arc<Runtime>,
}

const VERIFY_CA_REQUIRES_ROOT_CERT: &str = "verify-ca requires a root certificate (ssl_root_cert)";

/// Certificate checks for one SSL mode, following libpq semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TlsPolicy {
    verify_chain: bool,
    verify_hostname: bool,
    /// The configured root certificate becomes the only trust anchor.
    pin_root_cert: bool,
}

impl TlsPolicy {
    /// `Err` means the profile is invalid for the mode and must fail before connecting.
    fn for_mode(mode: SslMode, has_root_cert: bool) -> Result<Self, &'static str> {
        match mode {
            SslMode::Disable => Ok(Self {
                verify_chain: false,
                verify_hostname: false,
                pin_root_cert: false,
            }),
            // A configured root certificate is trusted here too, so an unreadable one fails
            // the connect instead of silently connecting without verification.
            SslMode::Prefer | SslMode::Require => Ok(Self {
                verify_chain: has_root_cert,
                verify_hostname: false,
                pin_root_cert: has_root_cert,
            }),
            SslMode::VerifyCa if !has_root_cert => Err(VERIFY_CA_REQUIRES_ROOT_CERT),
            SslMode::VerifyCa => Ok(Self {
                verify_chain: true,
                verify_hostname: false,
                pin_root_cert: true,
            }),
            SslMode::VerifyFull => Ok(Self {
                verify_chain: true,
                verify_hostname: true,
                pin_root_cert: has_root_cert,
            }),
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
        let policy =
            TlsPolicy::for_mode(profile.ssl_mode, root_cert_path.is_some()).map_err(|reason| {
                ConnectionError::Ssl {
                    reason: reason.to_string(),
                }
            })?;

        let mut builder = TlsConnector::builder();
        if policy.pin_root_cert {
            let path = root_cert_path.unwrap_or_default();
            builder.add_root_certificate(Self::load_root_certificate(path)?);
            builder.disable_built_in_roots(true);
        }
        if !policy.verify_chain {
            builder.danger_accept_invalid_certs(true);
        }
        if !policy.verify_hostname {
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

const READ_ONLY_SESSION_SQL: &str = "SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY";

/// Holds the config and TLS connector for the session's lifetime, because a lost user connection
/// is reopened later with the same settings. Opening must run on the runtime: connecting spawns
/// the connection's I/O task.
#[derive(Clone)]
pub(crate) struct UserConnector {
    config: Config,
    tls: Option<MakeTlsConnector>,
    read_only: bool,
}

impl UserConnector {
    pub(crate) fn new(config: Config, tls: Option<MakeTlsConnector>, read_only: bool) -> Self {
        Self {
            config,
            tls,
            read_only,
        }
    }

    /// The same TLS setup the user connection was opened with, so a cancel request is encrypted
    /// exactly like the session it targets.
    pub(crate) fn tls_connector(&self) -> Option<MakeTlsConnector> {
        self.tls.clone()
    }

    pub(crate) async fn open(&self) -> Result<Client, tokio_postgres::Error> {
        let client = connect_client(&self.config, self.tls.clone()).await?;
        if self.read_only {
            client.batch_execute(READ_ONLY_SESSION_SQL).await?;
        }
        Ok(client)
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

/// PostgreSQL 12 added `pg_attribute.attgenerated`, which the schema loader reads.
const MINIMUM_SERVER_VERSION_NUM: u32 = 120_000;

fn check_minimum_server_version(version_num: &str, release: &str) -> Result<(), ConnectionError> {
    let number: u32 = version_num
        .trim()
        .parse()
        .map_err(|_| ConnectionError::Other {
            message: format!("could not read the PostgreSQL server version '{version_num}'"),
        })?;
    if number < MINIMUM_SERVER_VERSION_NUM {
        return Err(ConnectionError::Other {
            message: format!("PgBlade requires PostgreSQL 12 or newer (server is {release})"),
        });
    }
    Ok(())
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

        let connector = UserConnector::new(config.clone(), tls.clone(), read_only);
        let (metadata, user) = futures::try_join!(
            Self::open_connection(&runtime, config.clone(), tls.clone(), profile),
            Self::open_connection(&runtime, config, tls, profile),
        )?;

        let version_row = metadata
            .query_one(
                "SELECT version(), current_setting('server_version_num'), current_setting('server_version')",
                &[],
            )
            .await
            .map_err(|e| ConnectionError::Other {
                message: format!("failed to read the server version: {e}"),
            })?;
        let server_version: String = version_row.get(0);
        let server_version_num: String = version_row.get(1);
        let server_release: String = version_row.get(2);
        check_minimum_server_version(&server_version_num, &server_release)?;

        if read_only {
            for client in [&metadata, &user] {
                client
                    .batch_execute(READ_ONLY_SESSION_SQL)
                    .await
                    .map_err(|e| ConnectionError::Other {
                        message: format!("failed to set read-only mode: {e}"),
                    })?;
            }
        }

        let session = PostgresSession::new(metadata, user, runtime, server_version, connector);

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
    fn tls_policy_matches_libpq_semantics() {
        let policy = |mode, has_root| TlsPolicy::for_mode(mode, has_root);
        let open = TlsPolicy {
            verify_chain: false,
            verify_hostname: false,
            pin_root_cert: false,
        };
        let chain_only_pinned = TlsPolicy {
            verify_chain: true,
            verify_hostname: false,
            pin_root_cert: true,
        };
        let full_system = TlsPolicy {
            verify_chain: true,
            verify_hostname: true,
            pin_root_cert: false,
        };
        let full_pinned = TlsPolicy {
            verify_chain: true,
            verify_hostname: true,
            pin_root_cert: true,
        };

        assert_eq!(policy(SslMode::Prefer, false), Ok(open));
        assert_eq!(policy(SslMode::Prefer, true), Ok(chain_only_pinned));
        assert_eq!(policy(SslMode::Require, false), Ok(open));
        assert_eq!(policy(SslMode::Require, true), Ok(chain_only_pinned));
        assert_eq!(policy(SslMode::VerifyCa, true), Ok(chain_only_pinned));
        assert_eq!(policy(SslMode::VerifyFull, false), Ok(full_system));
        assert_eq!(policy(SslMode::VerifyFull, true), Ok(full_pinned));
    }

    #[test]
    fn verify_ca_without_root_cert_fails_closed() {
        assert_eq!(
            TlsPolicy::for_mode(SslMode::VerifyCa, false),
            Err(VERIFY_CA_REQUIRES_ROOT_CERT)
        );
    }

    #[test]
    fn verify_ca_without_root_cert_fails_before_connector_is_built() {
        let mut profile = test_profile(SslMode::VerifyCa);
        profile.ssl_root_cert = None;

        let error = PostgresDriver::build_tls_connector(&profile)
            .err()
            .expect("verify-ca without a root certificate must fail");
        assert!(
            matches!(&error, ConnectionError::Ssl { reason } if reason == VERIFY_CA_REQUIRES_ROOT_CERT),
            "expected Ssl error with the fail-closed reason, got: {error:?}"
        );
    }

    #[test]
    fn prefer_refuses_an_unreadable_root_cert_path() {
        let mut profile = test_profile(SslMode::Prefer);
        profile.ssl_root_cert = Some("/nonexistent/pgblade-ca.pem".to_string());

        let error = PostgresDriver::build_tls_connector(&profile)
            .err()
            .expect("a configured root certificate must be readable in prefer mode");
        match error {
            ConnectionError::Ssl { reason } => {
                assert!(
                    reason.contains("failed to read root certificate"),
                    "{reason}"
                );
            }
            other => panic!("expected Ssl error, got: {other:?}"),
        }
    }

    #[test]
    fn disable_builds_no_tls_connector() {
        let profile = test_profile(SslMode::Disable);
        let connector = PostgresDriver::build_tls_connector(&profile).unwrap();
        assert!(connector.is_none());
    }

    #[test]
    fn server_twelve_and_newer_is_accepted() {
        assert!(check_minimum_server_version("120000", "12.0").is_ok());
        assert!(check_minimum_server_version("160004", "16.4").is_ok());
    }

    #[test]
    fn server_older_than_twelve_is_refused_with_its_release() {
        let error = check_minimum_server_version("119999", "11.23").unwrap_err();
        assert_eq!(
            error.to_string(),
            "PgBlade requires PostgreSQL 12 or newer (server is 11.23)"
        );
    }

    #[test]
    fn unreadable_server_version_is_refused() {
        let error = check_minimum_server_version("", "").unwrap_err();
        assert!(
            error.to_string().contains("could not read"),
            "message was: {error}"
        );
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
