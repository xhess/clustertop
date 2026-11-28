//! Decides, per node and per scan, whether the agent connection of the node session or a
//! separate Tier 0 scan session delivers processes and cgroups.
//!
//! A node session publishes the capabilities of its current connection through its
//! [`ScanLink`]; the scan managers start a Tier 0 scan session only for what that
//! connection cannot deliver. While a node that may get an agent is not connected,
//! neither side scans, so a capable node never gets a second connection.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use ct_proto::{AgentCaps, NodeId, Scans};
use tokio::sync::watch;

use crate::config::NodeTier;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Route {
    /// Which [`ScanLink`] may still change this entry.
    generation: u64,
    /// Capabilities of the current connection (none on Tier 0); `None` while undecided.
    caps: Option<AgentCaps>,
}

pub(crate) type Routes = HashMap<NodeId, Route>;

/// Whether the scan managers must run their own Tier 0 session for `node`. Nodes
/// without any node session are always scanned that way.
pub(crate) fn needs_probe(
    routes: &Routes,
    node: &NodeId,
    agent_has: fn(AgentCaps) -> bool,
) -> bool {
    routes
        .get(node)
        .is_none_or(|route| route.caps.is_some_and(|caps| !agent_has(caps)))
}

/// State shared between the node sessions and the scan managers: which views want
/// scans, and what each node's connection can deliver.
#[derive(Debug, Clone)]
pub struct ScanHub {
    routes: Arc<watch::Sender<Routes>>,
    generation: Arc<AtomicU64>,
    processes: watch::Receiver<bool>,
    cgroups: watch::Receiver<bool>,
}

impl ScanHub {
    /// Creates a hub for the process and cgroup visibility channels.
    #[must_use]
    pub fn new(processes: watch::Receiver<bool>, cgroups: watch::Receiver<bool>) -> Self {
        Self {
            routes: Arc::new(watch::Sender::new(Routes::new())),
            generation: Arc::default(),
            processes,
            cgroups,
        }
    }

    pub(crate) fn routes(&self) -> watch::Receiver<Routes> {
        self.routes.subscribe()
    }

    pub(crate) fn processes_visible(&self) -> watch::Receiver<bool> {
        self.processes.clone()
    }

    pub(crate) fn cgroups_visible(&self) -> watch::Receiver<bool> {
        self.cgroups.clone()
    }

    fn insert(&self, node: &NodeId, caps: Option<AgentCaps>) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed);
        self.routes.send_modify(|routes| {
            routes.insert(node.clone(), Route { generation, caps });
        });
        generation
    }

    /// Registers a new node session; earlier links of `node` lose their write access.
    pub(crate) fn register(&self, node: &NodeId, tier: NodeTier) -> ScanLink {
        // A node pinned to Tier 0 never gets an agent, so its scans need not wait.
        let idle = (tier == NodeTier::Tier0).then(AgentCaps::default);
        ScanLink {
            node: node.clone(),
            generation: self.insert(node, idle),
            idle,
            routes: Arc::clone(&self.routes),
            processes: self.processes.clone(),
            cgroups: self.cgroups.clone(),
            processes_closed: false,
            cgroups_closed: false,
        }
    }

    /// Marks `node` as having no session. The entry stays undecided, so no scan
    /// starts for a removed node before the target list catches up.
    pub(crate) fn retire(&self, node: &NodeId) {
        self.insert(node, None);
    }
}

/// One node session's end of the [`ScanHub`].
pub(crate) struct ScanLink {
    node: NodeId,
    generation: u64,
    /// Route while disconnected.
    idle: Option<AgentCaps>,
    routes: Arc<watch::Sender<Routes>>,
    processes: watch::Receiver<bool>,
    cgroups: watch::Receiver<bool>,
    processes_closed: bool,
    cgroups_closed: bool,
}

fn visible(rx: &watch::Receiver<bool>) -> bool {
    rx.has_changed().is_ok() && *rx.borrow()
}

impl ScanLink {
    fn publish(&self, caps: Option<AgentCaps>) {
        self.routes.send_if_modified(|routes| {
            let Some(route) = routes.get_mut(&self.node) else {
                return false;
            };
            if route.generation != self.generation || route.caps == caps {
                return false;
            }
            route.caps = caps;
            true
        });
    }

    /// The connection is up and can deliver `caps` (default: nothing, i.e. Tier 0).
    pub(crate) fn connected(&self, caps: AgentCaps) {
        self.publish(Some(caps));
    }

    /// The connection ended; the next one may be of another tier.
    pub(crate) fn disconnected(&self) {
        self.publish(self.idle);
    }

    /// The scans to subscribe on an agent with `caps`: visible and supported.
    pub(crate) fn wanted(&mut self, caps: AgentCaps) -> Scans {
        self.processes.borrow_and_update();
        self.cgroups.borrow_and_update();
        Scans {
            processes: caps.processes && visible(&self.processes),
            cgroups: caps.cgroups && visible(&self.cgroups),
        }
    }

    /// A receiver for the cgroup view's visibility.
    pub(crate) fn cgroups_visible(&self) -> watch::Receiver<bool> {
        self.cgroups.clone()
    }

    /// Whether the process view is visible right now.
    pub(crate) fn processes_visible(&self) -> bool {
        visible(&self.processes)
    }

    /// Resolves when a view's visibility may have changed. Cancel-safe.
    pub(crate) async fn visibility_changed(&mut self) {
        tokio::select! {
            res = self.processes.changed(), if !self.processes_closed => {
                self.processes_closed = res.is_err();
            }
            res = self.cgroups.changed(), if !self.cgroups_closed => {
                self.cgroups_closed = res.is_err();
            }
            else => std::future::pending().await,
        }
    }
}
