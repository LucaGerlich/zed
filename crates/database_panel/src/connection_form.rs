use pgblade_core::connection::SslMode;

const DEFAULT_POSTGRES_PORT: u16 = 5432;
const INVALID_PERCENT_ENCODING: &str = "URL contains invalid percent-encoding";

/// Connection components parsed from a postgres:// or postgresql:// URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionUrl {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    pub password: String,
    pub ssl_mode: SslMode,
    pub ssl_root_cert: String,
}

/// The target fields of the connection form, borrowed from the form editors.
pub struct TargetFields<'a> {
    pub host: &'a str,
    pub port: &'a str,
    pub database: &'a str,
    pub username: &'a str,
    pub ssl_mode: SslMode,
    pub ssl_root_cert: &'a str,
}

/// Parses a connection URL. A missing `sslmode` defaults to prefer, matching libpq.
/// The `@` split uses the last occurrence so an unencoded `@` in the password still
/// resolves to the host separator.
pub fn parse_connection_url(input: &str) -> Result<ConnectionUrl, String> {
    let trimmed = input.trim();
    let rest = trimmed
        .strip_prefix("postgres://")
        .or_else(|| trimmed.strip_prefix("postgresql://"))
        .ok_or("URL must start with postgres:// or postgresql://")?;

    let (main, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (userinfo, host_and_path) = main.rsplit_once('@').unwrap_or(("", main));
    let (username, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
    let (host_port, database) = host_and_path.split_once('/').unwrap_or((host_and_path, ""));
    let (host, port) = split_host_and_port(host_port)?;

    let mut ssl_mode = SslMode::Prefer;
    let mut ssl_root_cert = String::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "sslmode" => ssl_mode = parse_ssl_mode(&percent_decode(value)?)?,
            "sslrootcert" => ssl_root_cert = percent_decode(value)?,
            _ => {}
        }
    }

    Ok(ConnectionUrl {
        host: percent_decode(host)?,
        port,
        database: percent_decode(database)?,
        username: percent_decode(username)?,
        password: percent_decode(password)?,
        ssl_mode,
        ssl_root_cert,
    })
}

/// Checks the target fields of the connection form and returns the parsed port.
pub fn validate_target(fields: &TargetFields<'_>) -> Result<u16, String> {
    if fields.host.trim().is_empty() {
        return Err("Host is required".to_string());
    }
    if fields.database.trim().is_empty() {
        return Err("Database is required".to_string());
    }
    if fields.username.trim().is_empty() {
        return Err("Username is required".to_string());
    }
    let port = parse_port(fields.port)?;
    if fields.ssl_mode == SslMode::VerifyCa && fields.ssl_root_cert.trim().is_empty() {
        return Err("Verify CA requires a root certificate".to_string());
    }
    Ok(port)
}

/// Whether a root certificate path is read for this mode. The form shows its field only for these modes.
pub fn ssl_mode_uses_root_cert(ssl_mode: SslMode) -> bool {
    matches!(
        ssl_mode,
        SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull
    )
}

fn parse_port(text: &str) -> Result<u16, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_POSTGRES_PORT);
    }
    match trimmed.parse::<u16>() {
        Ok(port) if port != 0 => Ok(port),
        _ => Err("Port must be a number between 1 and 65535".to_string()),
    }
}

fn split_host_and_port(host_port: &str) -> Result<(&str, u16), String> {
    let (host, port_text) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (address, after_bracket) = bracketed
            .split_once(']')
            .ok_or("IPv6 host in URL is missing ']'")?;
        let port_text = match after_bracket {
            "" => "",
            _ => after_bracket
                .strip_prefix(':')
                .ok_or("unexpected text after IPv6 host in URL")?,
        };
        (address, port_text)
    } else {
        host_port.split_once(':').unwrap_or((host_port, ""))
    };

    let port = if port_text.is_empty() {
        DEFAULT_POSTGRES_PORT
    } else {
        port_text
            .parse::<u16>()
            .map_err(|_| format!("'{port_text}' is not a valid port number in URL"))?
    };
    Ok((host, port))
}

fn parse_ssl_mode(value: &str) -> Result<SslMode, String> {
    match value {
        "disable" => Ok(SslMode::Disable),
        "prefer" => Ok(SslMode::Prefer),
        "require" => Ok(SslMode::Require),
        "verify-ca" => Ok(SslMode::VerifyCa),
        "verify-full" => Ok(SslMode::VerifyFull),
        other => Err(format!(
            "sslmode '{other}' is not supported; use disable, prefer, require, verify-ca or verify-full"
        )),
    }
}

fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let digits = bytes
                .get(index + 1..index + 3)
                .ok_or(INVALID_PERCENT_ENCODING)?;
            let text = std::str::from_utf8(digits).map_err(|_| INVALID_PERCENT_ENCODING)?;
            if !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(INVALID_PERCENT_ENCODING.to_string());
            }
            let byte = u8::from_str_radix(text, 16).map_err(|_| INVALID_PERCENT_ENCODING)?;
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| "URL contains invalid UTF-8".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target<'a>(
        host: &'a str,
        port: &'a str,
        database: &'a str,
        username: &'a str,
        ssl_mode: SslMode,
        ssl_root_cert: &'a str,
    ) -> TargetFields<'a> {
        TargetFields {
            host,
            port,
            database,
            username,
            ssl_mode,
            ssl_root_cert,
        }
    }

    #[test]
    fn parses_basic_url_with_defaults() {
        let parsed = parse_connection_url("postgres://alice:secret@db.example.com/shop").unwrap();
        assert_eq!(parsed.host, "db.example.com");
        assert_eq!(parsed.port, 5432);
        assert_eq!(parsed.database, "shop");
        assert_eq!(parsed.username, "alice");
        assert_eq!(parsed.password, "secret");
        assert_eq!(parsed.ssl_mode, SslMode::Prefer);
        assert_eq!(parsed.ssl_root_cert, "");
    }

    #[test]
    fn accepts_postgresql_scheme_and_explicit_port() {
        let parsed = parse_connection_url("postgresql://bob@localhost:6543/app").unwrap();
        assert_eq!(parsed.host, "localhost");
        assert_eq!(parsed.port, 6543);
        assert_eq!(parsed.username, "bob");
        assert_eq!(parsed.password, "");
    }

    #[test]
    fn percent_decodes_userinfo_and_database() {
        let parsed = parse_connection_url("postgres://me:p%40ss%2Fw%25rd@host/my%20db").unwrap();
        assert_eq!(parsed.password, "p@ss/w%rd");
        assert_eq!(parsed.database, "my db");
    }

    #[test]
    fn last_at_sign_separates_host_when_password_is_unencoded() {
        let parsed = parse_connection_url("postgres://u:p@ss@host/db").unwrap();
        assert_eq!(parsed.password, "p@ss");
        assert_eq!(parsed.host, "host");
    }

    #[test]
    fn parses_ipv6_host_in_brackets() {
        let parsed = parse_connection_url("postgres://u@[::1]:5433/db").unwrap();
        assert_eq!(parsed.host, "::1");
        assert_eq!(parsed.port, 5433);
    }

    #[test]
    fn parses_every_supported_sslmode() {
        let cases = [
            ("disable", SslMode::Disable),
            ("prefer", SslMode::Prefer),
            ("require", SslMode::Require),
            ("verify-ca", SslMode::VerifyCa),
            ("verify-full", SslMode::VerifyFull),
        ];
        for (text, expected) in cases {
            let url = format!("postgres://u@h/d?sslmode={text}");
            let parsed = parse_connection_url(&url).unwrap();
            assert_eq!(parsed.ssl_mode, expected, "sslmode={text}");
        }
    }

    #[test]
    fn parses_percent_encoded_root_cert_next_to_other_params() {
        let parsed = parse_connection_url(
            "postgres://u@h/d?application_name=x&sslrootcert=%2Fetc%2Fssl%2Fca%20one.pem&sslmode=verify-ca",
        )
        .unwrap();
        assert_eq!(parsed.ssl_root_cert, "/etc/ssl/ca one.pem");
        assert_eq!(parsed.ssl_mode, SslMode::VerifyCa);
    }

    #[test]
    fn rejects_unknown_sslmode() {
        let error = parse_connection_url("postgres://u@h/d?sslmode=allow").unwrap_err();
        assert!(error.contains("'allow' is not supported"));
    }

    #[test]
    fn rejects_other_schemes() {
        assert!(parse_connection_url("mysql://u@h/d").is_err());
    }

    #[test]
    fn rejects_invalid_port_in_url() {
        assert!(parse_connection_url("postgres://u@h:notaport/d").is_err());
    }

    #[test]
    fn rejects_malformed_percent_encoding() {
        assert!(parse_connection_url("postgres://u:p%zz@h/d").is_err());
        assert!(parse_connection_url("postgres://u:p%4@h/d").is_err());
    }

    #[test]
    fn validates_complete_target() {
        let fields = target(
            "localhost",
            "5432",
            "shop",
            "postgres",
            SslMode::Disable,
            "",
        );
        assert_eq!(validate_target(&fields), Ok(5432));
    }

    #[test]
    fn empty_port_uses_default() {
        let fields = target("localhost", "  ", "shop", "postgres", SslMode::Disable, "");
        assert_eq!(validate_target(&fields), Ok(5432));
    }

    #[test]
    fn rejects_missing_host_database_and_username() {
        let host = target("  ", "5432", "shop", "postgres", SslMode::Disable, "");
        assert_eq!(validate_target(&host), Err("Host is required".to_string()));

        let database = target("localhost", "5432", "", "postgres", SslMode::Disable, "");
        assert_eq!(
            validate_target(&database),
            Err("Database is required".to_string())
        );

        let username = target("localhost", "5432", "shop", "", SslMode::Disable, "");
        assert_eq!(
            validate_target(&username),
            Err("Username is required".to_string())
        );
    }

    #[test]
    fn rejects_out_of_range_and_non_numeric_ports() {
        for port in ["0", "65536", "-1", "http"] {
            let fields = target("localhost", port, "shop", "postgres", SslMode::Disable, "");
            assert_eq!(
                validate_target(&fields),
                Err("Port must be a number between 1 and 65535".to_string()),
                "port={port}"
            );
        }
    }

    #[test]
    fn accepts_port_boundaries() {
        let low = target("localhost", "1", "shop", "postgres", SslMode::Disable, "");
        let high = target(
            "localhost",
            "65535",
            "shop",
            "postgres",
            SslMode::Disable,
            "",
        );
        assert_eq!(validate_target(&low), Ok(1));
        assert_eq!(validate_target(&high), Ok(65535));
    }

    #[test]
    fn verify_ca_requires_root_certificate() {
        let missing = target("h", "5432", "d", "u", SslMode::VerifyCa, "  ");
        assert_eq!(
            validate_target(&missing),
            Err("Verify CA requires a root certificate".to_string())
        );

        let present = target("h", "5432", "d", "u", SslMode::VerifyCa, "/etc/ca.pem");
        assert_eq!(validate_target(&present), Ok(5432));
    }

    #[test]
    fn require_and_verify_full_do_not_need_root_certificate() {
        let require = target("h", "5432", "d", "u", SslMode::Require, "");
        let verify_full = target("h", "5432", "d", "u", SslMode::VerifyFull, "");
        assert_eq!(validate_target(&require), Ok(5432));
        assert_eq!(validate_target(&verify_full), Ok(5432));
    }

    #[test]
    fn root_cert_field_is_shown_only_for_verifying_modes() {
        assert!(!ssl_mode_uses_root_cert(SslMode::Disable));
        assert!(!ssl_mode_uses_root_cert(SslMode::Prefer));
        assert!(ssl_mode_uses_root_cert(SslMode::Require));
        assert!(ssl_mode_uses_root_cert(SslMode::VerifyCa));
        assert!(ssl_mode_uses_root_cert(SslMode::VerifyFull));
    }
}
