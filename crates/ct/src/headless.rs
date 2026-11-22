//! Headless `--once` collection runner for `clustertop`.

use std::time::Duration;

use ct_proto::{DownReason, NodeId, NodeSample, NodeState};
use serde::Serialize;
use tokio::sync::mpsc;
use tokio::time::Instant;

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
    let mut results: Vec<OnceNodeResult> = nodes
        .iter()
        .map(|node| OnceNodeResult {
            node: node.clone(),
            state: NodeState::Connecting,
            sample: None,
        })
        .collect();

    if results.is_empty() {
        return results;
    }

    let mut done = vec![false; nodes.len()];
    let mut remaining = nodes.len();

    let (agg_tx, mut agg_rx) = mpsc::channel(nodes.len().saturating_mul(8).max(16));
    let config = SessionConfig::new(interval_secs);

    let mut handles = Vec::with_capacity(nodes.len());
    for (idx, node) in nodes.iter().enumerate() {
        let transport = transport_for(node);
        let node_id = node.clone();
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
            NodeEvent::Processes { .. } => {}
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
