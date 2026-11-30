//! Headless `--once` collection runner for `clustertop`.

use std::fmt::Write as _;
use std::time::Duration;

use ct_proto::{
    is_terminal_unsafe, AgentRelease, DownReason, NodeId, NodeSample, NodeState, Tier,
    PROTOCOL_VERSION,
};
use serde::Serialize;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::config::NodeTier;
use crate::session::{run_node_session, NodeEvent, SessionConfig};
use crate::transport::Transport;

/// Release of this client, which agents are compared with.
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Agent of a node in `clustertop --once` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OnceAgent {
    /// Release and negotiated protocol.
    #[serde(flatten)]
    pub release: AgentRelease,
    /// Whether [`AgentRelease::differs_from`] this client.
    pub differs_from_client: bool,
}

impl From<AgentRelease> for OnceAgent {
    fn from(release: AgentRelease) -> Self {
        let differs_from_client = release.differs_from(CLIENT_VERSION);
        Self {
            release,
            differs_from_client,
        }
    }
}

/// Per-node result emitted by `clustertop --once --json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OnceNodeResult {
    /// Target node identifier.
    pub node: NodeId,
    /// Final observed node state.
    pub state: NodeState,
    /// First computed [`NodeSample`] (requires two probe ticks), if available.
    pub sample: Option<NodeSample>,
    /// Agent that served the node; `None` on Tier 0 and for a node that is down.
    pub agent: Option<OnceAgent>,
}

/// Target node and sampling interval for [`collect_once_with_intervals`].
#[derive(Debug, Clone, PartialEq)]
pub struct OnceTarget {
    /// Target node identifier.
    pub node: NodeId,
    /// Sampling interval in seconds for this node.
    pub interval_secs: f64,
    /// Preferred backend tier.
    pub tier: NodeTier,
}

/// Collects a single [`NodeSample`] (or terminal [`NodeState::Down`]) for each node
/// concurrently, bounded by `timeout`.
pub async fn collect_once<F, T>(
    nodes: &[NodeId],
    interval_secs: f64,
    timeout: Duration,
    transport_for: F,
) -> Vec<OnceNodeResult>
where
    F: Fn(&NodeId) -> T,
    T: Transport + 'static,
{
    let targets: Vec<OnceTarget> = nodes
        .iter()
        .map(|node| OnceTarget {
            node: node.clone(),
            interval_secs,
            tier: NodeTier::Tier0,
        })
        .collect();
    collect_once_with_intervals(&targets, timeout, transport_for).await
}

/// Collects a single [`NodeSample`] (or terminal [`NodeState::Down`]) for each target
/// concurrently using per-node sampling intervals, bounded by `timeout`.
pub async fn collect_once_with_intervals<F, T>(
    targets: &[OnceTarget],
    timeout: Duration,
    transport_for: F,
) -> Vec<OnceNodeResult>
where
    F: Fn(&NodeId) -> T,
    T: Transport + 'static,
{
    let mut results: Vec<OnceNodeResult> = targets
        .iter()
        .map(|target| OnceNodeResult {
            node: target.node.clone(),
            state: NodeState::Connecting,
            sample: None,
            agent: None,
        })
        .collect();

    if results.is_empty() {
        return results;
    }

    let mut done = vec![false; targets.len()];
    let mut remaining = targets.len();

    let (agg_tx, mut agg_rx) = mpsc::channel(targets.len().saturating_mul(8).max(16));

    let mut handles = Vec::with_capacity(targets.len());
    for (idx, target) in targets.iter().enumerate() {
        let transport = transport_for(&target.node);
        let node_id = target.node.clone();
        let config = SessionConfig::new(target.interval_secs).with_tier(target.tier);
        let (node_tx, mut node_rx) = mpsc::channel(8);
        let agg_tx = agg_tx.clone();

        let session_handle = tokio::spawn(async move {
            run_node_session(node_id, transport, config, node_tx).await;
        });
        let fwd_handle = tokio::spawn(async move {
            while let Some(ev) = node_rx.recv().await {
                if agg_tx.send((idx, ev)).await.is_err() {
                    break;
                }
            }
        });
        handles.push((session_handle, fwd_handle));
    }
    drop(agg_tx);

    let deadline = Instant::now() + timeout;
    while remaining > 0 {
        let item = tokio::select! {
            ev = agg_rx.recv() => ev,
            () = tokio::time::sleep_until(deadline) => None,
        };

        let Some((idx, event)) = item else {
            break;
        };

        if done[idx] {
            continue;
        }

        match event {
            NodeEvent::StateChanged { state, .. } => {
                let is_down = matches!(state, NodeState::Down { .. });
                if matches!(
                    state,
                    NodeState::Connecting
                        | NodeState::Down { .. }
                        | NodeState::Up { tier: Tier::Tier0 }
                ) {
                    results[idx].agent = None;
                }
                results[idx].state = state;
                if is_down {
                    done[idx] = true;
                    remaining -= 1;
                    handles[idx].0.abort();
                    handles[idx].1.abort();
                }
            }
            NodeEvent::Sample { sample, .. } => {
                results[idx].sample = Some(sample);
                done[idx] = true;
                remaining -= 1;
                handles[idx].0.abort();
                handles[idx].1.abort();
            }
            NodeEvent::AgentConnected { agent, .. } => {
                results[idx].agent = Some(agent.into());
            }
            NodeEvent::Processes { .. }
            | NodeEvent::Cgroups { .. }
            | NodeEvent::TierFallback { .. } => {}
        }
    }

    drop(agg_rx);
    for (session_handle, fwd_handle) in handles {
        session_handle.abort();
        fwd_handle.abort();
    }

    for (idx, is_done) in done.iter().enumerate() {
        if !is_done {
            results[idx].agent = None;
            results[idx].state = NodeState::Down {
                reason: DownReason::Other("timed out waiting for sample".to_owned()),
                retry_at_ms: 0,
            };
        }
    }

    results
}

/// The `--once` text line of one node, safe to print on a terminal.
#[must_use]
pub fn text_line(result: &OnceNodeResult) -> String {
    let node = &result.node;
    let (NodeState::Up { .. }, Some(sample)) = (&result.state, &result.sample) else {
        // `Debug` escapes the remote strings.
        return format!("{node}: {:?}", result.state);
    };
    let cpu = sample
        .cpu
        .as_ref()
        .map_or_else(|| "n/a".to_owned(), |c| format!("{:.1}%", c.total_pct));
    let mut line = format!("{node}: up (uptime={:.1}s, cpu={cpu}", sample.uptime_secs);
    if let Some(agent) = &result.agent {
        let _ = write!(
            line,
            ", agent={}, proto={}",
            agent.release.printable_version(),
            agent.release.proto
        );
        if agent.differs_from_client {
            let _ = write!(
                line,
                ", differs from client {CLIENT_VERSION} proto {PROTOCOL_VERSION}"
            );
        }
    }
    line.push(')');
    line
}

/// Pretty JSON for `--once --json` that is safe to print on a terminal.
///
/// `serde_json` escapes only C0 controls. DEL, C1 and bidi characters are written as
/// `\uXXXX` too, so decoded values are unchanged.
///
/// # Errors
///
/// Returns the `serde_json` serialisation error.
pub fn to_terminal_json(results: &[OnceNodeResult]) -> serde_json::Result<String> {
    let json = serde_json::to_string_pretty(results)?;
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        // Raw characters below DEL are JSON layout: string contents are already escaped.
        if c >= '\u{7f}' && is_terminal_unsafe(c) {
            // All of them are in the BMP: one UTF-16 unit.
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

/// Returns `true` if `results` is non-empty and every node produced a sample
/// and ended in [`NodeState::Up`].
#[must_use]
pub fn all_succeeded(results: &[OnceNodeResult]) -> bool {
    !results.is_empty()
        && results
            .iter()
            .all(|r| r.sample.is_some() && matches!(r.state, NodeState::Up { .. }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_and_text_output_carry_no_terminal_unsafe_characters() {
        let evil = "a\u{1b}b\u{7f}c\u{9b}d\u{202e}e\u{2066}f\nü";
        let results = vec![OnceNodeResult {
            node: NodeId::new("node-a"),
            state: NodeState::Down {
                reason: DownReason::ProbeError(evil.to_owned()),
                retry_at_ms: 0,
            },
            sample: None,
            agent: Some(
                AgentRelease {
                    version: evil.to_owned(),
                    proto: PROTOCOL_VERSION,
                }
                .into(),
            ),
        }];

        let json = to_terminal_json(&results).expect("json");
        assert!(!json.chars().any(|c| c != '\n' && is_terminal_unsafe(c)));
        let value: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(value[0]["state"]["Down"]["reason"]["ProbeError"], evil);

        assert_eq!(value[0]["agent"]["version"], evil);
        assert_eq!(value[0]["agent"]["proto"], PROTOCOL_VERSION);
        assert_eq!(value[0]["agent"]["differs_from_client"], true);

        let text = text_line(&results[0]);
        assert!(!text.chars().any(is_terminal_unsafe), "{text}");

        let up = OnceNodeResult {
            state: NodeState::Up { tier: Tier::Tier1 },
            sample: Some(sample()),
            ..results[0].clone()
        };
        let text = text_line(&up);
        assert!(!text.chars().any(is_terminal_unsafe), "{text}");
        assert!(text.contains("differs from client"), "{text}");
    }

    fn sample() -> NodeSample {
        NodeSample {
            timestamp_ms: 0,
            uptime_secs: 12.0,
            interval_secs: 1.0,
            rebooted: false,
            cpu: None,
            mem: None,
            loadavg: None,
            net: Vec::new(),
            disks: Vec::new(),
            kernel: None,
        }
    }

    #[test]
    fn text_line_shows_the_agent_only_when_there_is_one() {
        let mut result = OnceNodeResult {
            node: NodeId::new("node-a"),
            state: NodeState::Up { tier: Tier::Tier0 },
            sample: Some(sample()),
            agent: None,
        };
        assert_eq!(text_line(&result), "node-a: up (uptime=12.0s, cpu=n/a)");

        result.agent = Some(
            AgentRelease {
                version: CLIENT_VERSION.to_owned(),
                proto: PROTOCOL_VERSION,
            }
            .into(),
        );
        assert_eq!(
            text_line(&result),
            format!(
                "node-a: up (uptime=12.0s, cpu=n/a, agent={CLIENT_VERSION}, proto={PROTOCOL_VERSION})"
            )
        );
    }
}
