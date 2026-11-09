use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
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

        let mut cmd = Command::new("ssh");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        // Don't execute a remote command — just forward the port.
        cmd.arg("-N");

        // Local port forwarding: local_port -> db_host:db_port
        cmd.arg("-L")
            .arg(format!("{local_port}:{db_host}:{db_port}"));

        // SSH server port
        cmd.arg("-p").arg(config.port.to_string());

        // Authentication method
        match &config.auth {
            SshAuth::KeyFile { path } => {
                cmd.arg("-i").arg(path);
            }
            SshAuth::Agent => {
                // Default behavior — uses ssh-agent
            }
        }

        // Connection options
        cmd.arg("-o").arg("StrictHostKeyChecking=accept-new");
        cmd.arg("-o").arg("ServerAliveInterval=60");
        cmd.arg("-o").arg("ExitOnForwardFailure=yes");
        cmd.arg("-o").arg("ConnectTimeout=10");

        // user@host
        cmd.arg(format!("{}@{}", config.username, config.host));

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

/// Dropping runs on the UI thread when a connection is replaced or disconnected, so it
/// never waits for the process. Reaping happens on a detached thread instead.
impl Drop for SshTunnel {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Err(error) = child.kill() {
            tracing::warn!("failed to stop SSH tunnel process: {error}");
        }
        let reaper = std::thread::Builder::new()
            .name("ssh-tunnel-reaper".to_string())
            .spawn(move || {
                if let Err(error) = child.wait() {
                    tracing::warn!("failed to reap SSH tunnel process: {error}");
                }
            });
        if let Err(error) = reaper {
            tracing::warn!("failed to start SSH tunnel reaper thread: {error}");
        }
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
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::SshTunnel;

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn dropping_tunnel_does_not_wait_for_its_process() {
        let child = Command::new("sleep").arg("5").spawn().unwrap();
        let tunnel = SshTunnel::from_child(child, 0);

        let started = Instant::now();
        drop(tunnel);

        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
