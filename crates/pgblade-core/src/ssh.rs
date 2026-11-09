use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::connection::{SshAuth, SshConfig};

/// An active SSH tunnel forwarding a local port to a remote host:port.
///
/// The tunnel process is killed when this struct is dropped.
pub struct SshTunnel {
    child: Option<Child>,
    local_port: u16,
}

impl SshTunnel {
    /// Establishes an SSH tunnel that forwards `localhost:<free_port>` to
    /// `db_host:db_port` via the SSH server described in `config`.
    ///
    /// Returns the tunnel handle. Use `local_port()` to get the forwarded port.
    ///
    /// Uses `std::process::Command` intentionally: SSH tunnels are long-lived
    /// background processes that must outlive any single async task. The blocking
    /// spawn is acceptable because it returns immediately once the OS starts the process.
    #[allow(clippy::disallowed_methods)]
    pub fn start(config: &SshConfig, db_host: &str, db_port: u16) -> Result<Self, SshTunnelError> {
        let local_port = find_free_port()?;
        let arguments = tunnel_arguments(config, db_host, db_port, local_port)?;

        let mut cmd = Command::new("ssh");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .args(&arguments);

        let child = cmd.spawn().map_err(|e| SshTunnelError::SpawnFailed {
            message: e.to_string(),
        })?;

        // Wait for the tunnel to establish by polling the local port.
        wait_for_port(local_port, Duration::from_secs(10))?;

        Ok(Self {
            child: Some(child),
            local_port,
        })
    }

    /// Returns the local port that forwards to the remote database.
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    #[cfg(test)]
    fn from_child(child: Child, local_port: u16) -> Self {
        Self {
            child: Some(child),
            local_port,
        }
    }
}

/// Dropping runs on the UI thread when a connection is replaced or disconnected. It does not
/// wait for the process: the killed child is reaped on a detached thread, and the drop waits
/// only when that thread cannot start.
impl Drop for SshTunnel {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Err(error) = child.kill() {
            tracing::warn!("failed to stop SSH tunnel process: {error}");
        }
        reap_in_background(child);
    }
}

/// Waits for an already-killed child on a detached thread. The child is handed over only
/// after the thread exists, so if the thread cannot start, this thread still owns the child
/// and waits for it directly. SIGKILL has been sent, so that wait is prompt.
fn reap_in_background(child: Child) {
    let (sender, receiver) = mpsc::channel::<Child>();
    let spawned = std::thread::Builder::new()
        .name("ssh-tunnel-reaper".to_string())
        .spawn(move || {
            let Ok(child) = receiver.recv() else {
                return;
            };
            wait_for_child(child);
        });

    let child = match spawned {
        Ok(_) => match sender.send(child) {
            Ok(()) => return,
            Err(mpsc::SendError(child)) => child,
        },
        Err(error) => {
            tracing::warn!("failed to start SSH tunnel reaper thread: {error}");
            child
        }
    };
    wait_for_child(child);
}

fn wait_for_child(mut child: Child) {
    if let Err(error) = child.wait() {
        tracing::warn!("failed to reap SSH tunnel process: {error}");
    }
}

/// Errors that can occur when establishing an SSH tunnel.
#[derive(Debug, thiserror::Error)]
pub enum SshTunnelError {
    #[error("failed to find a free local port: {message}")]
    NoFreePort { message: String },

    #[error("failed to spawn ssh process: {message}")]
    SpawnFailed { message: String },

    #[error("SSH tunnel failed to establish within timeout")]
    Timeout,

    #[error(
        "SSH {field} must not start with '-' or contain control characters (host and username must not contain spaces)"
    )]
    InvalidSetting { field: &'static str },
}

/// The `--` terminator is required: without it, a destination starting with `-` would be
/// parsed as an ssh option, so `validate_setting` also rejects leading dashes in user input.
fn tunnel_arguments(
    config: &SshConfig,
    db_host: &str,
    db_port: u16,
    local_port: u16,
) -> Result<Vec<String>, SshTunnelError> {
    validate_setting("host", &config.host)?;
    validate_setting("username", &config.username)?;
    let key_path = match &config.auth {
        SshAuth::KeyFile { path } => {
            validate_key_path(path)?;
            Some(path.as_str())
        }
        SshAuth::Agent => None,
    };

    let mut arguments = vec![
        "-N".to_string(),
        "-L".to_string(),
        format!("{local_port}:{db_host}:{db_port}"),
        "-p".to_string(),
        config.port.to_string(),
    ];
    if let Some(path) = key_path {
        arguments.push("-i".to_string());
        arguments.push(path.to_string());
    }
    arguments.extend(
        [
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "ServerAliveInterval=60",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ConnectTimeout=10",
            "--",
        ]
        .map(str::to_string),
    );
    arguments.push(format!("{}@{}", config.username, config.host));
    Ok(arguments)
}

fn validate_setting(field: &'static str, value: &str) -> Result<(), SshTunnelError> {
    let has_forbidden_character = value
        .chars()
        .any(|character| character.is_whitespace() || character.is_control());
    if value.starts_with('-') || has_forbidden_character {
        return Err(SshTunnelError::InvalidSetting { field });
    }
    Ok(())
}

// The key path is its own argv entry (no shell), so spaces are harmless and common in macOS
// paths; only a leading dash or control characters could change how ssh reads it.
fn validate_key_path(path: &str) -> Result<(), SshTunnelError> {
    if path.starts_with('-') || path.chars().any(char::is_control) {
        return Err(SshTunnelError::InvalidSetting { field: "key path" });
    }
    Ok(())
}

/// Finds an available local TCP port by binding to port 0.
fn find_free_port() -> Result<u16, SshTunnelError> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| SshTunnelError::NoFreePort {
        message: e.to_string(),
    })?;
    let port = listener
        .local_addr()
        .map_err(|e| SshTunnelError::NoFreePort {
            message: e.to_string(),
        })?
        .port();
    Ok(port)
}

/// Polls until the given local port accepts a TCP connection or the timeout expires.
fn wait_for_port(port: u16, timeout: Duration) -> Result<(), SshTunnelError> {
    let start = std::time::Instant::now();
    let interval = Duration::from_millis(100);

    loop {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Ok(());
        }
        if start.elapsed() >= timeout {
            return Err(SshTunnelError::Timeout);
        }
        std::thread::sleep(interval);
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{SshTunnel, SshTunnelError, tunnel_arguments};
    use crate::connection::{SshAuth, SshConfig};

    fn config_with(host: &str, username: &str, auth: SshAuth) -> SshConfig {
        SshConfig {
            enabled: true,
            host: host.to_string(),
            port: 22,
            username: username.to_string(),
            auth,
        }
    }

    fn arguments_for(config: &SshConfig) -> Result<Vec<String>, SshTunnelError> {
        tunnel_arguments(config, "db.internal", 5432, 15432)
    }

    #[test]
    fn destination_follows_option_terminator() {
        let config = config_with("bastion.example.com", "deploy", SshAuth::Agent);
        let arguments = arguments_for(&config).expect("valid settings build arguments");

        assert_eq!(
            arguments.last().map(String::as_str),
            Some("deploy@bastion.example.com")
        );
        assert_eq!(
            arguments.get(arguments.len() - 2).map(String::as_str),
            Some("--")
        );
    }

    #[test]
    fn host_starting_with_dash_is_rejected() {
        let config = config_with("-oProxyCommand=touch /tmp/pwned", "deploy", SshAuth::Agent);
        assert!(matches!(
            arguments_for(&config),
            Err(SshTunnelError::InvalidSetting { field: "host" })
        ));
    }

    #[test]
    fn username_starting_with_dash_is_rejected() {
        let config = config_with("bastion.example.com", "-oProxyCommand=id", SshAuth::Agent);
        assert!(matches!(
            arguments_for(&config),
            Err(SshTunnelError::InvalidSetting { field: "username" })
        ));
    }

    #[test]
    fn key_path_starting_with_dash_is_rejected() {
        let config = config_with(
            "bastion.example.com",
            "deploy",
            SshAuth::KeyFile {
                path: "-oProxyCommand=id".to_string(),
            },
        );
        assert!(matches!(
            arguments_for(&config),
            Err(SshTunnelError::InvalidSetting { field: "key path" })
        ));
    }

    #[test]
    fn whitespace_and_control_characters_are_rejected() {
        for host in [
            "bastion example.com",
            "bastion\nexample.com",
            "bastion\texample.com",
        ] {
            let config = config_with(host, "deploy", SshAuth::Agent);
            assert!(
                matches!(
                    arguments_for(&config),
                    Err(SshTunnelError::InvalidSetting { field: "host" })
                ),
                "host {host:?} should be rejected"
            );
        }
        let config = config_with("bastion.example.com", "de\u{0}ploy", SshAuth::Agent);
        assert!(matches!(
            arguments_for(&config),
            Err(SshTunnelError::InvalidSetting { field: "username" })
        ));
    }

    #[test]
    fn key_paths_with_spaces_are_passed_as_one_argument() {
        let path = "/Users/me/My Keys/id_ed25519".to_string();
        let config = config_with(
            "bastion.example.com",
            "deploy",
            SshAuth::KeyFile { path: path.clone() },
        );
        let arguments = arguments_for(&config).expect("a key path with spaces is valid");
        let key_index = arguments
            .iter()
            .position(|argument| argument == "-i")
            .expect("key flag present");
        assert_eq!(arguments.get(key_index + 1), Some(&path));

        let config = config_with(
            "bastion.example.com",
            "deploy",
            SshAuth::KeyFile {
                path: "/keys/id\u{7}".to_string(),
            },
        );
        assert!(matches!(
            arguments_for(&config),
            Err(SshTunnelError::InvalidSetting { field: "key path" })
        ));
    }

    /// `kill -0` succeeds for zombies too, so this returns false only once the child is reaped.
    #[allow(clippy::disallowed_methods)]
    fn process_exists(pid: u32) -> bool {
        Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn dropping_tunnel_kills_and_reaps_its_process_without_blocking() {
        let child = Command::new("sleep").arg("5").spawn().unwrap();
        let pid = child.id();
        let tunnel = SshTunnel::from_child(child, 0);

        let started = Instant::now();
        drop(tunnel);
        assert!(started.elapsed() < Duration::from_secs(1));

        let deadline = Instant::now() + Duration::from_secs(2);
        while process_exists(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!process_exists(pid));
    }
}
