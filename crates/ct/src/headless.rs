//! Headless `--once` collection runner for `clustertop`.

use std::time::Duration;

use ct_proto::{DownReason, NodeId, NodeSample, NodeState};
use serde::Serialize;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::config::NodeTier;
use crate::session::{run_node_session, NodeEvent, SessionConfig};
use crate::transport::Transport;

/// Per-node result emitted by `clustertop --once --json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OnceNodeResult {
    /// Target node identifier.
    pub node: NodeId,
    /// Final observed node state.
    pub state: NodeState,
    /// First computed [`NodeSample`] (requires two probe ticks), if available.
    pub sample: Option<NodeSample>,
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
            results[idx].state = NodeState::Down {
                reason: DownReason::Other("timed out waiting for sample".to_owned()),
                retry_at_ms: 0,
            };
        }
    }

    results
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
