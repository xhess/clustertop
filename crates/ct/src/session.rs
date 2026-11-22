//! Per-node probe session task, framing state machine, and reconnect backoff.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ct_collect::{delta, parse_header, parse_tick};
pub use ct_proto::NodeEvent;
use ct_proto::{DownReason, NodeId, NodeState, RawTick, Tier};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::transport::{ProbeExit, SpawnedProbe, Transport};

/// Maximum size of a single accumulated probe tick buffer (512 KiB, above 6 x 64 KiB `head` output).
const MAX_TICK_BYTES: usize = 512 * 1024;

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Configuration for a node session task.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionConfig {
    /// Sampling interval in seconds passed as `CT_INTERVAL`.
    pub interval_secs: f64,
    /// Multiplier of `interval_secs` after which a silent node becomes [`NodeState::Stale`].
    pub stale_multiplier: f64,
    /// Maximum reconnect backoff in seconds.
    pub max_backoff_secs: u64,
}

impl SessionConfig {
    /// Creates a [`SessionConfig`] with default staleness (`3x`) and max backoff (`60s`).
    #[must_use]
    pub const fn new(interval_secs: f64) -> Self {
        Self {
            interval_secs,
            stale_multiplier: 3.0,
            max_backoff_secs: 60,
        }
    }

    fn stale_window(self) -> Duration {
        let secs = self.interval_secs * self.stale_multiplier;
        Duration::try_from_secs_f64(secs.max(0.1)).unwrap_or(Duration::from_secs(86_400))
    }
}

/// Runs the reconnect and framing loop for a single node until `tx` is closed.
pub async fn run_node_session<T: Transport>(
    node: NodeId,
    transport: T,
    config: SessionConfig,
    tx: mpsc::Sender<NodeEvent>,
) {
    let mut attempt: u32 = 0;

    while !tx.is_closed() {
        if !send_state(&tx, &node, NodeState::Connecting).await {
            break;
        }

        let reason = match transport.spawn(&node, config.interval_secs) {
            Ok(probe) => run_connected_probe(&node, probe, config, &tx, &mut attempt).await,
            Err(err) => Some(DownReason::Other(err.to_string())),
        };

        let Some(reason) = reason else {
            // Receiver was closed; exit cleanly without reconnecting.
            break;
        };

        let delay = backoff_duration(attempt, &node, config.max_backoff_secs);
        let retry_at_ms = epoch_millis_after(delay);
        if !send_state(
            &tx,
            &node,
            NodeState::Down {
                reason,
                retry_at_ms,
            },
        )
        .await
        {
            break;
        }

        attempt = attempt.saturating_add(1);
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = tx.closed() => break,
        }
    }
}

/// Runs a single connected probe stream.
///
/// Returns `None` if `tx` was closed (caller should exit), or `Some(DownReason)`
/// if the stream ended or failed.
async fn run_connected_probe(
    node: &NodeId,
    mut probe: SpawnedProbe,
    config: SessionConfig,
    tx: &mpsc::Sender<NodeEvent>,
    attempt: &mut u32,
) -> Option<DownReason> {
    match read_probe_header(&mut probe, tx).await {
        Ok(()) => {}
        Err(HeaderError::Closed) => return None,
        Err(HeaderError::Eof) => return Some(classify_probe_exit(probe.finish().await)),
        Err(HeaderError::Reason(reason)) => return Some(finish_with_reason(probe, reason).await),
    }

    if !send_state(tx, node, NodeState::Up { tier: Tier::Tier0 }).await {
        return None;
    }

    let stale_window = config.stale_window();
    let mut last_tick_at = Instant::now();
    let mut is_stale = false;
    let mut in_tick = false;
    let mut tick_buf = String::new();
    let mut prev_tick: Option<RawTick> = None;

    loop {
        let stale_deadline = last_tick_at + stale_window;
        let next = tokio::select! {
            res = probe.next_line() => res,
            () = tx.closed() => return None,
            () = tokio::time::sleep_until(stale_deadline), if !is_stale => {
                is_stale = true;
                if !send_state(tx, node, NodeState::Stale).await {
                    return None;
                }
                continue;
            }
        };

        let line = match next {
            Ok(Some(line)) => line,
            Ok(None) => return Some(classify_probe_exit(probe.finish().await)),
            Err(err) => return Some(DownReason::Other(err.to_string())),
        };

        let clean = line.trim_end_matches('\r');
        if clean == "@T" || clean.starts_with("@T ") {
            in_tick = true;
            tick_buf.clear();
            tick_buf.push_str(clean);
            tick_buf.push('\n');
            continue;
        }

        if !in_tick {
            continue;
        }

        if tick_buf.len().saturating_add(clean.len()).saturating_add(1) > MAX_TICK_BYTES {
            return Some(
                finish_with_reason(
                    probe,
                    DownReason::ProbeError(format!(
                        "tick exceeded {MAX_TICK_BYTES} byte limit without @E"
                    )),
                )
                .await,
            );
        }

        tick_buf.push_str(clean);
        tick_buf.push('\n');

        if clean.trim() != "@E" {
            continue;
        }

        in_tick = false;
        let tick = match parse_tick(&tick_buf) {
            Ok(tick) => tick,
            Err(err) => {
                return Some(
                    finish_with_reason(probe, DownReason::ProbeError(err.to_string())).await,
                );
            }
        };

        *attempt = 0;
        last_tick_at = Instant::now();
        if is_stale {
            is_stale = false;
            if !send_state(tx, node, NodeState::Up { tier: Tier::Tier0 }).await {
                return None;
            }
        }

        if let Some(prev) = prev_tick.as_ref() {
            let mut sample = delta(prev, &tick);
            sample.timestamp_ms = now_unix_ms();
            if tx
                .send(NodeEvent::Sample {
                    node: node.clone(),
                    sample,
                })
                .await
                .is_err()
            {
                return None;
            }
        }
        prev_tick = Some(tick);
    }
}

enum HeaderError {
    Closed,
    Eof,
    Reason(DownReason),
}

async fn read_probe_header(
    probe: &mut SpawnedProbe,
    tx: &mpsc::Sender<NodeEvent>,
) -> Result<(), HeaderError> {
    loop {
        let next = tokio::select! {
            res = probe.next_line() => res,
            () = tx.closed() => return Err(HeaderError::Closed),
        };
        match next {
            Ok(Some(line)) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                return parse_header(trimmed)
                    .map(|_| ())
                    .map_err(|err| HeaderError::Reason(DownReason::ProbeError(err.to_string())));
            }
            Ok(None) => return Err(HeaderError::Eof),
            Err(err) => return Err(HeaderError::Reason(DownReason::Other(err.to_string()))),
        }
    }
}

async fn finish_with_reason(probe: SpawnedProbe, reason: DownReason) -> DownReason {
    match reason {
        DownReason::ProbeError(msg) => {
            if let Ok(exit) = probe.kill_and_finish().await {
                if !exit.stderr_tail.is_empty() {
                    return DownReason::ProbeError(format!("{msg}: {}", exit.stderr_tail));
                }
            }
            DownReason::ProbeError(msg)
        }
        other => other,
    }
}

fn classify_probe_exit(exit: std::io::Result<ProbeExit>) -> DownReason {
    match exit {
        Ok(exit) => classify_exit_parts(exit.code, &exit.stderr_tail),
        Err(err) => DownReason::Other(err.to_string()),
    }
}

/// Classifies a completed probe's exit code and stderr tail into a [`DownReason`].
#[must_use]
pub fn classify_exit_parts(code: Option<i32>, stderr_tail: &str) -> DownReason {
    let lower = stderr_tail.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("too many authentication failures")
        || lower.contains("host key verification failed")
        || lower.contains("publickey")
        || lower.contains("passphrase")
    {
        return DownReason::AuthFailed;
    }

    if lower.contains("could not resolve hostname")
        || lower.contains("name or service not known")
        || lower.contains("connection timed out")
        || lower.contains("operation timed out")
        || lower.contains("connection refused")
        || lower.contains("no route to host")
        || lower.contains("network is unreachable")
        || lower.contains("temporary failure in name resolution")
    {
        return DownReason::HostUnreachable;
    }

    if !stderr_tail.is_empty() {
        return DownReason::ProbeError(stderr_tail.to_owned());
    }

    DownReason::Exited(code)
}

/// Computes exponential backoff (`1, 2, 4, ..., max_backoff_secs`) with deterministic jitter.
#[must_use]
pub fn backoff_duration(attempt: u32, node: &NodeId, max_backoff_secs: u64) -> Duration {
    let base_secs = 1_u64
        .checked_shl(attempt.min(6))
        .unwrap_or(max_backoff_secs)
        .min(max_backoff_secs.max(1));
    let base_ms = base_secs.saturating_mul(1000);

    // Deterministic FNV-1a mix over node name + attempt for <=25% positive jitter.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in node.as_str().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= u64::from(attempt);
    hash = hash.wrapping_mul(0x0100_0000_01b3);

    let max_jitter_ms = (base_ms / 4).max(1);
    let jitter_ms = hash % max_jitter_ms;
    let total_ms = base_ms
        .saturating_add(jitter_ms)
        .min(max_backoff_secs.max(1).saturating_mul(1000));
    Duration::from_millis(total_ms)
}

fn epoch_millis_after(delay: Duration) -> u64 {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let total = now_ms.saturating_add(delay.as_millis());
    u64::try_from(total).unwrap_or(u64::MAX)
}

async fn send_state(tx: &mpsc::Sender<NodeEvent>, node: &NodeId, state: NodeState) -> bool {
    tx.send(NodeEvent::StateChanged {
        node: node.clone(),
        state,
    })
    .await
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_exponentially_and_caps() {
        let node = NodeId::new("node-a");
        let d0 = backoff_duration(0, &node, 60);
        let d1 = backoff_duration(1, &node, 60);
        let d2 = backoff_duration(2, &node, 60);
        let d10 = backoff_duration(10, &node, 60);

        assert!(d0 >= Duration::from_secs(1) && d0 <= Duration::from_millis(1250));
        assert!(d1 >= Duration::from_secs(2) && d1 <= Duration::from_millis(2500));
        assert!(d2 >= Duration::from_secs(4) && d2 <= Duration::from_millis(5000));
        assert_eq!(d10, Duration::from_secs(60));
    }

    #[test]
    fn classify_exit_maps_ssh_errors() {
        assert_eq!(
            classify_exit_parts(Some(255), "Permission denied (publickey)."),
            DownReason::AuthFailed
        );
        assert_eq!(
            classify_exit_parts(
                Some(255),
                "ssh: Could not resolve hostname node-a: Name or service not known"
            ),
            DownReason::HostUnreachable
        );
        assert_eq!(
            classify_exit_parts(Some(127), "sh: line 1: foo: command not found"),
            DownReason::ProbeError("sh: line 1: foo: command not found".to_owned())
        );
        assert_eq!(
            classify_exit_parts(Some(1), ""),
            DownReason::Exited(Some(1))
        );
    }
}
