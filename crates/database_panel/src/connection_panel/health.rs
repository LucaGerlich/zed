use super::ConnectionPanel;
use gpui::*;
use pgblade_core::connection::ConnectionId;
use pgblade_core::error::QueryError;
use std::sync::Arc;

/// How long one health check ping may take before it counts as a timeout. A half-open TCP
/// connection never answers, so without a bound the check would stall forever.
pub(super) const HEALTH_PING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Consecutive ping timeouts after which the connection is treated as lost.
pub(super) const MAX_CONSECUTIVE_PING_TIMEOUTS: u32 = 2;

/// Result of one health check ping on the metadata connection.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum HealthOutcome {
    Healthy,
    /// The server rejected the ping or the statement was cancelled, the connection still works.
    ServerError(String),
    /// The ping did not answer in time. The connection is kept until the timeout repeats.
    TimedOut,
    /// The connection is closed or the ping failed at the transport level.
    Lost,
}

/// Decides what one health check ping means.
///
/// `ping` is `None` when the ping timed out. `consecutive_timeouts` counts timeouts up to
/// and including this attempt.
pub(super) fn classify_ping(
    ping: Option<Result<(), QueryError>>,
    is_closed: bool,
    consecutive_timeouts: u32,
) -> HealthOutcome {
    if is_closed {
        return HealthOutcome::Lost;
    }
    match ping {
        None if consecutive_timeouts >= MAX_CONSECUTIVE_PING_TIMEOUTS => HealthOutcome::Lost,
        None => HealthOutcome::TimedOut,
        Some(Ok(())) => HealthOutcome::Healthy,
        Some(Err(error @ (QueryError::Postgres(_) | QueryError::Cancelled))) => {
            HealthOutcome::ServerError(error.to_string())
        }
        Some(Err(_)) => HealthOutcome::Lost,
    }
}

impl ConnectionPanel {
    /// Start a background health check that pings one connection every 30 seconds.
    /// If that connection is lost, it is closed.
    pub(super) fn start_health_check(
        &mut self,
        connection_id: ConnectionId,
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();

        let task = cx.spawn(async move |this, cx| {
            let mut consecutive_timeouts: u32 = 0;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;

                // Read the session each iteration so a replaced connection is followed
                let session = this
                    .update(cx, |panel, _cx| {
                        panel
                            .connections
                            .get(connection_id)
                            .map(|connection| connection.session.clone())
                    })
                    .ok()
                    .flatten();

                let Some(session) = session else {
                    // Connection was closed or the panel was dropped
                    break;
                };

                let probed_session = session.clone();
                let rt = runtime.clone();
                let probe = rt
                    .spawn(async move {
                        let is_closed = session.is_closed();
                        let ping = tokio::time::timeout(HEALTH_PING_TIMEOUT, session.ping())
                            .await
                            .ok();
                        (ping, is_closed)
                    })
                    .await;

                let outcome = match probe {
                    Ok((ping, is_closed)) => {
                        consecutive_timeouts = if ping.is_none() {
                            consecutive_timeouts.saturating_add(1)
                        } else {
                            0
                        };
                        classify_ping(ping, is_closed, consecutive_timeouts)
                    }
                    Err(_) => HealthOutcome::Lost,
                };

                match outcome {
                    HealthOutcome::Healthy => {}
                    HealthOutcome::ServerError(message) => {
                        tracing::warn!("health check returned a server error: {message}");
                    }
                    HealthOutcome::TimedOut => {
                        tracing::warn!(
                            "health check ping timed out ({consecutive_timeouts} in a row)"
                        );
                    }
                    HealthOutcome::Lost => {
                        tracing::warn!("health check failed, marking connection as lost");
                        let transaction_lost = probed_session.in_transaction();
                        this.update(cx, |panel, cx| {
                            let still_current =
                                panel
                                    .connections
                                    .get(connection_id)
                                    .is_some_and(|connection| {
                                        Arc::ptr_eq(&connection.session, &probed_session)
                                    });
                            if still_current {
                                let message = if transaction_lost {
                                    "Connection lost. An open transaction was lost with the connection."
                                } else {
                                    "Connection lost. Click a saved connection to reconnect."
                                };
                                panel.report_error(message.to_string(), cx);
                                panel.disconnect(connection_id, cx);
                            }
                        })
                        .ok();
                        break;
                    }
                }
            }
        });

        if let Some(entry) = self.connections.get_mut(connection_id) {
            entry.health_check_task = Some(task);
        }
    }
}
