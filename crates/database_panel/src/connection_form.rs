use std::fmt;

use pgblade_core::connection::{ConnectionId, SslMode};

pub const DEFAULT_POSTGRES_PORT: u16 = 5432;
const PORT_RANGE_MESSAGE: &str = "Port must be a number between 1 and 65535";
const CREDENTIAL_ENCODING_MESSAGE: &str =
    "Characters like '/', '@' or '?' in the user name or password must be percent-encoded";

/// Connection components parsed from a postgres:// or postgresql:// URL.
#[derive(Clone, PartialEq, Eq)]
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

/// How a saved form relates to the profiles that already exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveIdentity {
    /// Editing a profile keeps its id.
    Edit(ConnectionId),
    /// A duplicate is an explicit copy, so it may share a target with its original.
    Duplicate,
    /// A brand-new profile.
    New,
}

/// Parses a connection URL. Errors name the field that failed and never echo the input,
/// so a password inside the URL cannot leak through an error message or log line.
///
/// The authority ends at the first `/`, `?` or `#`. An `@` after that point is rejected
/// rather than guessed at, so an unencoded separator in a password cannot send it to the
/// wrong host. A missing `sslmode` defaults to prefer, as in libpq.
pub fn parse_connection_url(input: &str) -> Result<ConnectionUrl, String> {
    let trimmed = input.trim();
    let rest = trimmed
        .strip_prefix("postgres://")
        .or_else(|| trimmed.strip_prefix("postgresql://"))
        .ok_or("URL must start with postgres:// or postgresql://")?;

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, remainder) = rest.split_at(authority_end);
    let remainder = remainder
        .split_once('#')
        .map_or(remainder, |(before_fragment, _)| before_fragment);
    let (path_text, query) = remainder.split_once('?').unwrap_or((remainder, ""));
    if path_text.contains('@') {
        return Err(CREDENTIAL_ENCODING_MESSAGE.to_string());
    }
    let database = path_text.strip_prefix('/').unwrap_or(path_text);

    let (userinfo, host_port) = authority.rsplit_once('@').unwrap_or(("", authority));
    let (username, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
    let (host, port) = split_host_and_port(host_port)?;

    let mut ssl_mode = SslMode::Prefer;
    let mut ssl_root_cert = String::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key.contains('@') {
            return Err(CREDENTIAL_ENCODING_MESSAGE.to_string());
        }
        match key {
            "sslmode" => ssl_mode = parse_ssl_mode(&percent_decode(value, "sslmode")?)?,
            "sslrootcert" => ssl_root_cert = percent_decode(value, "sslrootcert")?,
            _ => {}
        }
    }

    Ok(ConnectionUrl {
        host: percent_decode(host, "host")?,
        port,
        database: percent_decode(database, "database")?,
        username: percent_decode(username, "username")?,
        password: percent_decode(password, "password")?,
        ssl_mode,
        ssl_root_cert,
    })
}

impl fmt::Debug for ConnectionUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConnectionUrl")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("ssl_mode", &self.ssl_mode)
            .field("ssl_root_cert", &self.ssl_root_cert)
            .finish()
    }
}

/// Parses a port field. Empty means `default`; anything else must be a number from 1 to 65535.
pub fn parse_port(text: &str, default: u16) -> Result<u16, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(default);
    }
    match trimmed.parse::<u16>() {
        Ok(port) if port != 0 => Ok(port),
        _ => Err(PORT_RANGE_MESSAGE.to_string()),
    }
}

/// Checks the target fields of the connection form and returns the parsed port.
pub fn validate_target(fields: &TargetFields<'_>) -> Result<u16, String> {
    let host = fields.host.trim();
    if host.is_empty() {
        return Err("Host is required".to_string());
    }
    if host.contains(',') {
        return Err("Multiple hosts are not supported".to_string());
    }
    if fields.database.trim().is_empty() {
        return Err("Database is required".to_string());
    }
    if fields.username.trim().is_empty() {
        return Err("Username is required".to_string());
    }
    let port = parse_port(fields.port, DEFAULT_POSTGRES_PORT)?;
    if fields.ssl_mode == SslMode::VerifyCa && fields.ssl_root_cert.trim().is_empty() {
        return Err("Verify CA requires a root certificate".to_string());
    }
    Ok(port)
}

/// The password a test connection uses. An empty field on an edit means the keychain copy.
/// A missing entry is an error: connecting with an empty password would only fail later and less clearly.
pub fn password_for_test(
    typed: String,
    editing: bool,
    stored: Option<Vec<u8>>,
) -> Result<String, String> {
    if !editing || !typed.is_empty() {
        return Ok(typed);
    }
    match stored {
        Some(bytes) => {
            String::from_utf8(bytes).map_err(|_| "Stored password is not valid UTF-8".to_string())
        }
        None => Err("No stored password — enter it to test".to_string()),
    }
}

/// libpq's own default: encrypt when the server offers TLS, without failing against servers that do not.
pub const DEFAULT_SSL_MODE: SslMode = SslMode::Prefer;

/// Plaintext to a remote host sends credentials and data unencrypted, so the form warns about it.
/// Empty hosts and Unix socket paths are local by definition.
pub fn plaintext_remote_host_warning(ssl_mode: SslMode, host: &str) -> Option<&'static str> {
    if ssl_mode != SslMode::Disable || is_local_host(host) {
        return None;
    }
    Some(
        "Traffic to this host is not encrypted. Use Prefer or Require unless the server is on a trusted local network.",
    )
}

fn is_local_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return true;
    }
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let address = trimmed
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(trimmed);
    address
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Whether a root certificate path is read for this mode. The form shows its field only for these modes.
pub fn ssl_mode_uses_root_cert(ssl_mode: SslMode) -> bool {
    matches!(
        ssl_mode,
        SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull
    )
}

/// The root certificate path to store. A path is kept only for modes that read it, so a
/// profile never carries a path that has no effect.
pub fn stored_root_cert(ssl_mode: SslMode, text: &str) -> Option<String> {
    let trimmed = text.trim();
    (ssl_mode_uses_root_cert(ssl_mode) && !trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Decides what a save means for the profile list. Edits keep their own id. Duplicates and
/// new connections never overwrite another profile; a new connection that targets an existing
/// server and database is rejected instead.
pub fn resolve_save_identity(
    editing: Option<ConnectionId>,
    is_duplicate: bool,
    same_target_name: Option<&str>,
) -> Result<SaveIdentity, String> {
    if let Some(id) = editing {
        return Ok(SaveIdentity::Edit(id));
    }
    if is_duplicate {
        return Ok(SaveIdentity::Duplicate);
    }
    match same_target_name {
        Some(name) => Err(format!(
            "A connection to this server and database already exists: '{name}' — edit it or use Duplicate"
        )),
        None => Ok(SaveIdentity::New),
    }
}

fn split_host_and_port(host_port: &str) -> Result<(&str, u16), String> {
    if host_port.contains(',') {
        return Err("Multiple hosts are not supported".to_string());
    }
    let (host, port_text) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (address, after_bracket) = bracketed
            .split_once(']')
            .ok_or("URL IPv6 host is missing ']'")?;
        let port_text = match after_bracket {
            "" => "",
            _ => after_bracket
                .strip_prefix(':')
                .ok_or("URL host has unexpected text after ']'")?,
        };
        (address, port_text)
    } else {
        host_port.split_once(':').unwrap_or((host_port, ""))
    };
    Ok((host, parse_port(port_text, DEFAULT_POSTGRES_PORT)?))
}

fn parse_ssl_mode(value: &str) -> Result<SslMode, String> {
    match value {
        "disable" => Ok(SslMode::Disable),
        "prefer" => Ok(SslMode::Prefer),
        "require" => Ok(SslMode::Require),
        "verify-ca" => Ok(SslMode::VerifyCa),
        "verify-full" => Ok(SslMode::VerifyFull),
        _ => Err(
            "URL sslmode is not supported; use disable, prefer, require, verify-ca or verify-full"
                .to_string(),
        ),
    }
}

fn percent_decode(input: &str, field: &str) -> Result<String, String> {
    let invalid = || format!("URL {field} contains invalid percent-encoding");
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let digits = bytes.get(index + 1..index + 3).ok_or_else(invalid)?;
            let text = std::str::from_utf8(digits).map_err(|_| invalid())?;
            if !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(invalid());
            }
            let byte = u8::from_str_radix(text, 16).map_err(|_| invalid())?;
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| format!("URL {field} is not valid UTF-8"))
}

/// Connection form values derived from a URL found in a project file. It holds the password,
/// so it has no Debug impl.
#[derive(Clone, PartialEq, Eq)]
pub struct FormPrefill {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    pub password: String,
    pub ssl_mode: SslMode,
    pub ssl_root_cert: String,
    pub is_production: bool,
}

/// Maps a URL from a project file onto the form. Nothing is validated or connected here;
/// the user reviews the form and runs Test or Save, which validate it.
pub fn form_prefill_from_url(url: &ConnectionUrl, source: &str) -> FormPrefill {
    FormPrefill {
        name: format!("{}@{} ({source})", url.database, url.host),
        host: url.host.clone(),
        port: url.port,
        database: url.database.clone(),
        username: url.username.clone(),
        password: url.password.clone(),
        ssl_mode: url.ssl_mode,
        ssl_root_cert: stored_root_cert(url.ssl_mode, &url.ssl_root_cert).unwrap_or_default(),
        is_production: source.contains("production"),
    }
}

/// The note shown after a .env URL is loaded into the form. It names the file and key and
/// never includes the URL itself.
pub fn env_prefill_note(file: &str, key: &str, url_count: usize) -> String {
    let mut note = format!(
        "Loaded {key} from {file} into the connection form. Nothing has been connected. Review and Test or Save."
    );
    if url_count > 1 {
        note.push_str(&format!(
            " {} more database URL(s) were found in .env files; only the first is loaded.",
            url_count - 1
        ));
    }
    note
}

/// The note after a `.env` URL was looked up. It only says the form was filled when the
/// connection panel actually opened the form.
pub fn env_load_note(file: &str, key: &str, url_count: usize, form_opened: bool) -> String {
    if form_opened {
        env_prefill_note(file, key, url_count)
    } else {
        format!(
            "Found {key} in {file}, but the connection panel is not available. Nothing was loaded."
        )
    }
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
    fn question_mark_in_password_is_rejected_without_connecting() {
        let error = parse_connection_url("postgres://u:ab?cd@host/db").unwrap_err();
        assert!(!error.contains("cd"));
        assert!(!error.contains("ab"));
    }

    #[test]
    fn slash_in_password_is_rejected_instead_of_changing_the_host() {
        let error = parse_connection_url("postgres://u:p@ss/word@host/db").unwrap_err();
        assert_eq!(error, CREDENTIAL_ENCODING_MESSAGE);
    }

    #[test]
    fn question_mark_before_slash_ends_the_authority() {
        let parsed = parse_connection_url("postgres://u@h?sslrootcert=/etc/ca.pem").unwrap();
        assert_eq!(parsed.host, "h");
        assert_eq!(parsed.database, "");
        assert_eq!(parsed.ssl_root_cert, "/etc/ca.pem");
        let fields = target(&parsed.host, "5432", "", "u", SslMode::Prefer, "");
        assert_eq!(
            validate_target(&fields),
            Err("Database is required".to_string())
        );
    }

    #[test]
    fn at_sign_in_query_value_is_allowed() {
        let parsed = parse_connection_url("postgres://u@h/db?application_name=a@b").unwrap();
        assert_eq!(parsed.database, "db");
    }

    #[test]
    fn at_sign_in_query_key_is_rejected() {
        let error = parse_connection_url("postgres://u@h/db?cd@host").unwrap_err();
        assert_eq!(error, CREDENTIAL_ENCODING_MESSAGE);
    }

    #[test]
    fn fragment_is_ignored() {
        let parsed = parse_connection_url("postgres://u@h/db#frag").unwrap();
        assert_eq!(parsed.database, "db");
    }

    #[test]
    fn debug_output_redacts_password() {
        let parsed = parse_connection_url("postgres://u:topsecret@h/db").unwrap();
        let rendered = format!("{parsed:?}");
        assert!(!rendered.contains("topsecret"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn test_uses_typed_password_when_present_or_not_editing() {
        assert_eq!(
            password_for_test("typed".into(), true, None),
            Ok("typed".to_string())
        );
        assert_eq!(
            password_for_test(String::new(), false, None),
            Ok(String::new())
        );
    }

    #[test]
    fn test_reads_stored_password_for_edit_with_empty_field() {
        assert_eq!(
            password_for_test(String::new(), true, Some(b"stored".to_vec())),
            Ok("stored".to_string())
        );
        assert_eq!(
            password_for_test(String::new(), true, Some(Vec::new())),
            Ok(String::new())
        );
    }

    #[test]
    fn test_refuses_empty_password_when_keychain_has_no_entry() {
        assert_eq!(
            password_for_test(String::new(), true, None),
            Err("No stored password — enter it to test".to_string())
        );
    }

    #[test]
    fn test_rejects_stored_password_that_is_not_utf8() {
        assert!(password_for_test(String::new(), true, Some(vec![0xff])).is_err());
    }
    #[test]
    fn errors_name_the_field_and_never_echo_input() {
        let port = parse_connection_url("postgres://u:sekret@host:bad/db").unwrap_err();
        assert_eq!(port, "Port must be a number between 1 and 65535");
        assert!(!port.contains("sekret"));

        let sslmode = parse_connection_url("postgres://u@h/d?sslmode=allow").unwrap_err();
        assert!(sslmode.starts_with("URL sslmode is not supported"));
        assert!(!sslmode.contains("allow"));

        let encoding = parse_connection_url("postgres://u:p%zz@h/d").unwrap_err();
        assert_eq!(encoding, "URL password contains invalid percent-encoding");
        assert!(!encoding.contains("p%zz"));
    }
    #[test]
    fn parses_ipv6_host_in_brackets() {
        let parsed = parse_connection_url("postgres://u@[::1]:5433/db").unwrap();
        assert_eq!(parsed.host, "::1");
        assert_eq!(parsed.port, 5433);
    }

    #[test]
    fn rejects_unclosed_ipv6_bracket() {
        let error = parse_connection_url("postgres://u@[::1/db").unwrap_err();
        assert_eq!(error, "URL IPv6 host is missing ']'");
    }

    #[test]
    fn rejects_text_after_ipv6_bracket() {
        let error = parse_connection_url("postgres://u@[::1]x/db").unwrap_err();
        assert_eq!(error, "URL host has unexpected text after ']'");
    }

    #[test]
    fn rejects_multiple_hosts_in_url() {
        let error = parse_connection_url("postgres://u@h1:5432,h2:5433/db").unwrap_err();
        assert_eq!(error, "Multiple hosts are not supported");
    }

    #[test]
    fn empty_host_in_url_is_rejected_by_validation() {
        let parsed = parse_connection_url("postgres://u@:5432/db").unwrap();
        assert_eq!(parsed.host, "");
        let fields = target(&parsed.host, "5432", "db", "u", SslMode::Prefer, "");
        assert_eq!(
            validate_target(&fields),
            Err("Host is required".to_string())
        );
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
    fn rejects_other_schemes() {
        assert!(parse_connection_url("mysql://u@h/d").is_err());
    }

    #[test]
    fn rejects_invalid_port_in_url() {
        assert!(parse_connection_url("postgres://u@h:notaport/d").is_err());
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
    fn rejects_multiple_hosts_in_form() {
        let fields = target("a,b", "5432", "shop", "postgres", SslMode::Disable, "");
        assert_eq!(
            validate_target(&fields),
            Err("Multiple hosts are not supported".to_string())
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
        assert_eq!(parse_port("1", 22), Ok(1));
        assert_eq!(parse_port("65535", 22), Ok(65535));
        assert_eq!(parse_port("", 22), Ok(22));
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

    #[test]
    fn stored_root_cert_is_dropped_for_modes_that_ignore_it() {
        assert_eq!(stored_root_cert(SslMode::Prefer, "/etc/ca.pem"), None);
        assert_eq!(stored_root_cert(SslMode::Disable, "/etc/ca.pem"), None);
        assert_eq!(
            stored_root_cert(SslMode::Require, " /etc/ca.pem "),
            Some("/etc/ca.pem".to_string())
        );
        assert_eq!(stored_root_cert(SslMode::VerifyCa, "  "), None);
    }

    #[test]
    fn edit_keeps_its_id_even_when_a_target_matches() {
        let id = ConnectionId::new();
        assert_eq!(
            resolve_save_identity(Some(id), false, Some("prod")),
            Ok(SaveIdentity::Edit(id))
        );
    }

    #[test]
    fn new_connection_is_rejected_when_target_exists() {
        let error = resolve_save_identity(None, false, Some("prod")).unwrap_err();
        assert_eq!(
            error,
            "A connection to this server and database already exists: 'prod' — edit it or use Duplicate"
        );
    }

    #[test]
    fn new_connection_without_target_conflict_is_created() {
        assert_eq!(
            resolve_save_identity(None, false, None),
            Ok(SaveIdentity::New)
        );
    }

    #[test]
    fn duplicate_is_allowed_to_share_a_target() {
        assert_eq!(
            resolve_save_identity(None, true, Some("prod")),
            Ok(SaveIdentity::Duplicate)
        );
    }

    #[test]
    fn prefill_maps_url_onto_form_fields() {
        let url = parse_connection_url("postgres://alice:pw@db.internal:6543/shop?sslmode=verify-ca&sslrootcert=%2Fetc%2Fca.pem").unwrap();
        let prefill = form_prefill_from_url(&url, ".env.production");
        assert_eq!(prefill.name, "shop@db.internal (.env.production)");
        assert_eq!(prefill.host, "db.internal");
        assert_eq!(prefill.port, 6543);
        assert_eq!(prefill.database, "shop");
        assert_eq!(prefill.username, "alice");
        assert_eq!(prefill.password, "pw");
        assert_eq!(prefill.ssl_mode, SslMode::VerifyCa);
        assert_eq!(prefill.ssl_root_cert, "/etc/ca.pem");
        assert!(prefill.is_production);
    }

    #[test]
    fn prefill_drops_root_cert_for_modes_that_ignore_it() {
        let url = parse_connection_url("postgres://u@h/d?sslrootcert=%2Fetc%2Fca.pem").unwrap();
        let prefill = form_prefill_from_url(&url, ".env");
        assert_eq!(prefill.ssl_mode, SslMode::Prefer);
        assert_eq!(prefill.ssl_root_cert, "");
        assert!(!prefill.is_production);
    }

    #[test]
    fn prefill_defers_validation_to_test_or_save() {
        let url = parse_connection_url("postgres://u@:5432/db").unwrap();
        let prefill = form_prefill_from_url(&url, ".env");
        assert_eq!(prefill.host, "");
        let fields = target(
            &prefill.host,
            "5432",
            &prefill.database,
            &prefill.username,
            prefill.ssl_mode,
            &prefill.ssl_root_cert,
        );
        assert_eq!(
            validate_target(&fields),
            Err("Host is required".to_string())
        );
    }

    #[test]
    fn env_note_names_file_and_key_and_never_the_url() {
        let note = env_prefill_note(".env", "DATABASE_URL", 3);
        assert!(note.contains("DATABASE_URL from .env"));
        assert!(note.contains("Nothing has been connected"));
        assert!(note.contains("2 more database URL(s)"));
        assert!(!note.contains("postgres://"));
        assert!(!env_prefill_note(".env", "DATABASE_URL", 1).contains("more"));
    }

    #[test]
    fn env_load_note_claims_a_fill_only_when_the_form_opened() {
        let opened = env_load_note(".env", "DATABASE_URL", 1, true);
        assert!(opened.contains("into the connection form"));
        let missing = env_load_note(".env", "DATABASE_URL", 1, false);
        assert!(!missing.contains("into the connection form"));
        assert!(missing.contains("Nothing was loaded"));
        assert!(!missing.contains("postgres://"));
    }

    #[test]
    fn new_connections_default_to_tls_when_available() {
        assert_eq!(DEFAULT_SSL_MODE, SslMode::Prefer);
    }

    #[test]
    fn plaintext_warning_is_shown_only_for_disabled_tls_on_remote_hosts() {
        for remote in ["db.example.com", "10.0.0.5", "2001:db8::1", "[2001:db8::1]"] {
            assert!(
                plaintext_remote_host_warning(SslMode::Disable, remote).is_some(),
                "{remote} should warn"
            );
        }
        for local in [
            "localhost",
            "LOCALHOST",
            "127.0.0.1",
            "127.0.0.2",
            "::1",
            "[::1]",
            "",
            "  localhost  ",
            "/var/run/postgresql",
        ] {
            assert!(
                plaintext_remote_host_warning(SslMode::Disable, local).is_none(),
                "{local} should not warn"
            );
        }
        for mode in [
            SslMode::Prefer,
            SslMode::Require,
            SslMode::VerifyCa,
            SslMode::VerifyFull,
        ] {
            assert!(plaintext_remote_host_warning(mode, "db.example.com").is_none());
        }
    }
}
