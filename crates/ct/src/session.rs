//! Per-node probe session task, framing state machine, and reconnect backoff.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ct_collect::{
    delta, diff_cgroups, diff_processes, parse_cgroup_header, parse_cgroup_tick, parse_header,
    parse_proc_header, parse_proc_tick, parse_tick, RawCgroupTick, RawProcTick,
    CGROUP_PROBE_SCRIPT, PROC_PROBE_SCRIPT,
};
pub use ct_proto::NodeEvent;
use ct_proto::{DownReason, NodeId, NodeState, RawTick, Tier};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::config::NodeTier;
use crate::runtime_names::RuntimeNameCache;
use crate::transport::{ProbeExit, SpawnedProbe, Transport};

/// Maximum size of a single accumulated probe tick buffer (512 KiB, above 6 x 64 KiB `head` output).
const MAX_TICK_BYTES: usize = 512 * 1024;

/// Maximum size of a single accumulated on-demand process/cgroup tick buffer (2 MiB).
const MAX_PROC_TICK_BYTES: usize = 2 * 1024 * 1024;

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

/// Target node specification for on-demand `proc` and `cgroup` scan managers.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanTarget {
    /// Display identifier for emitted events.
    pub id: NodeId,
    /// SSH destination or `localhost`.
    pub host: String,
    /// Sampling interval in seconds.
    pub interval_secs: f64,
}

/// Desired specification for a live [`run_node_session`] task.
#[derive(Debug, Clone, PartialEq)]
pub struct ManagedNodeSpec {
    /// Display identifier used for events and UI tabs.
    pub id: NodeId,
    /// SSH destination or `localhost`.
    pub host: String,
    /// Sampling interval in seconds.
    pub interval_secs: f64,
    /// Preferred probe tier.
    pub tier: NodeTier,
}

struct ActiveNodeSession {
    spec: ManagedNodeSpec,
    handle: JoinHandle<()>,
}

/// Reconciles live per-node [`run_node_session`] tasks against configuration changes.
///
/// Aborts removed, disabled, or modified (`host`, `interval_secs`, `tier`) sessions,
/// spawns newly added/enabled/modified sessions, and leaves unchanged sessions running.
#[derive(Default)]
pub struct SessionManager {
    active: HashMap<NodeId, ActiveNodeSession>,
}

impl SessionManager {
    /// Creates an empty [`SessionManager`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reconciles running node sessions against `specs`.
    pub fn reconcile<T, F>(
        &mut self,
        specs: &[ManagedNodeSpec],
        transport_factory: F,
        tx: &mpsc::Sender<NodeEvent>,
    ) where
        T: Transport + 'static,
        F: Fn(&ManagedNodeSpec) -> T,
    {
        let mut seen = HashSet::with_capacity(specs.len());
        let mut desired: Vec<ManagedNodeSpec> = Vec::with_capacity(specs.len());
        for spec in specs {
            if seen.insert(spec.id.clone()) {
                desired.push(spec.clone());
            }
        }
        let desired_map: HashMap<&NodeId, &ManagedNodeSpec> =
            desired.iter().map(|s| (&s.id, s)).collect();

        // Abort sessions that were removed, disabled, or had host/interval/tier changed.
        let to_remove: Vec<NodeId> = self
            .active
            .iter()
            .filter_map(|(id, current)| match desired_map.get(id) {
                Some(next) if *next == &current.spec => None,
                _ => Some(id.clone()),
            })
            .collect();
        for id in to_remove {
            if let Some(removed) = self.active.remove(&id) {
                removed.handle.abort();
            }
        }

        // Spawn newly added/enabled/changed sessions.
        for spec in desired {
            if self.active.contains_key(&spec.id) {
                continue;
            }
            let node_id = spec.id.clone();
            let transport = transport_factory(&spec);
            let session_config = SessionConfig::new(spec.interval_secs);
            let tx_clone = tx.clone();
            let handle = tokio::spawn(async move {
                run_node_session(node_id, transport, session_config, tx_clone).await;
            });
            self.active
                .insert(spec.id.clone(), ActiveNodeSession { spec, handle });
        }
    }

    /// Returns the number of currently active node session tasks.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Returns `true` if a session task is currently active for `id`.
    #[must_use]
    pub fn contains(&self, id: &NodeId) -> bool {
        self.active.contains_key(id)
    }

    /// Returns the active [`ManagedNodeSpec`] for `id`, if any.
    #[must_use]
    pub fn spec_for(&self, id: &NodeId) -> Option<&ManagedNodeSpec> {
        self.active.get(id).map(|s| &s.spec)
    }

    /// Aborts all active node session tasks.
    pub fn abort_all(&mut self) {
        for (_, session) in self.active.drain() {
            session.handle.abort();
        }
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        self.abort_all();
    }
}

struct ActiveScanTasks(HashMap<NodeId, (ScanTarget, JoinHandle<()>)>);

impl ActiveScanTasks {
    fn new() -> Self {
        Self(HashMap::new())
    }

    fn abort_all(&mut self) {
        for (_, (_, task)) in self.0.drain() {
            task.abort();
        }
    }
}

impl Drop for ActiveScanTasks {
    fn drop(&mut self) {
        self.abort_all();
    }
}

fn dedup_scan_targets(targets: Vec<ScanTarget>) -> Vec<ScanTarget> {
    let mut seen = HashSet::with_capacity(targets.len());
    let mut dedup = Vec::with_capacity(targets.len());
    for t in targets {
        if seen.insert(t.id.clone()) {
            dedup.push(t);
        }
    }
    dedup
}

async fn run_visibility_manager_dynamic<T, F, S, Fut>(
    mut targets_rx: watch::Receiver<Vec<ScanTarget>>,
    transport_factory: F,
    tx: mpsc::Sender<NodeEvent>,
    mut visible_rx: watch::Receiver<bool>,
    spawn_session: S,
) where
    T: Transport + 'static,
    F: Fn(&ScanTarget) -> T + Send + Sync,
    S: Fn(NodeId, T, SessionConfig, mpsc::Sender<NodeEvent>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let mut active_tasks = ActiveScanTasks::new();

    loop {
        let visible = *visible_rx.borrow_and_update();
        let targets = dedup_scan_targets(targets_rx.borrow_and_update().clone());

        if !visible || tx.is_closed() {
            if !active_tasks.0.is_empty() {
                active_tasks.abort_all();
            }
        } else {
            let desired_map: HashMap<&NodeId, &ScanTarget> =
                targets.iter().map(|t| (&t.id, t)).collect();
            let to_remove: Vec<NodeId> = active_tasks
                .0
                .iter()
                .filter_map(|(id, (cur_target, _))| match desired_map.get(id) {
                    Some(next) if *next == cur_target => None,
                    _ => Some(id.clone()),
                })
                .collect();
            for id in to_remove {
                if let Some((_, handle)) = active_tasks.0.remove(&id) {
                    handle.abort();
                }
            }
            for target in targets {
                if active_tasks.0.contains_key(&target.id) {
                    continue;
                }
                let node_clone = target.id.clone();
                let transport = transport_factory(&target);
                let config = SessionConfig::new(target.interval_secs);
                let tx_clone = tx.clone();
                let handle = tokio::spawn(spawn_session(node_clone, transport, config, tx_clone));
                active_tasks.0.insert(target.id.clone(), (target, handle));
            }
        }

        tokio::select! {
            res = visible_rx.changed() => {
                if res.is_err() {
                    active_tasks.abort_all();
                    break;
                }
            }
            res = targets_rx.changed() => {
                if res.is_err() {
                    active_tasks.abort_all();
                    break;
                }
            }
            () = tx.closed() => {
                active_tasks.abort_all();
                break;
            }
        }
    }
}

/// Manages on-demand `PROC_PROBE_SCRIPT` sessions across a dynamically updated target list.
pub async fn run_proc_scan_manager_dynamic<T, F>(
    targets_rx: watch::Receiver<Vec<ScanTarget>>,
    transport_factory: F,
    tx: mpsc::Sender<NodeEvent>,
    visible_rx: watch::Receiver<bool>,
) where
    T: Transport + 'static,
    F: Fn(&ScanTarget) -> T + Send + Sync,
{
    run_visibility_manager_dynamic(
        targets_rx,
        transport_factory,
        tx,
        visible_rx,
        run_node_proc_session,
    )
    .await;
}

/// Manages on-demand `CGROUP_PROBE_SCRIPT` sessions across a dynamically updated target list.
pub async fn run_cgroup_scan_manager_dynamic<T, F>(
    targets_rx: watch::Receiver<Vec<ScanTarget>>,
    transport_factory: F,
    tx: mpsc::Sender<NodeEvent>,
    visible_rx: watch::Receiver<bool>,
) where
    T: Transport + 'static,
    F: Fn(&ScanTarget) -> T + Send + Sync,
{
    run_visibility_manager_dynamic(
        targets_rx,
        transport_factory,
        tx,
        visible_rx,
        run_node_cgroup_session,
    )
    .await;
}

/// Manages on-demand `PROC_PROBE_SCRIPT` sessions across deduplicated `nodes`.
///
/// Spawns one process-scan session per node only while `*visible_rx.borrow()` is `true`,
/// and aborts/drops all active sessions immediately when it becomes `false` (or when
/// `tx` closes / `visible_rx` is dropped).
pub async fn run_proc_scan_manager<T, F>(
    nodes: Vec<NodeId>,
    transport_factory: F,
    config: SessionConfig,
    tx: mpsc::Sender<NodeEvent>,
    visible_rx: watch::Receiver<bool>,
) where
    T: Transport + 'static,
    F: Fn(&NodeId) -> T + Send + Sync,
{
    let targets: Vec<ScanTarget> = nodes
        .into_iter()
        .map(|id| ScanTarget {
            host: id.as_str().to_owned(),
            id,
            interval_secs: config.interval_secs,
        })
        .collect();
    let (_targets_tx, targets_rx) = watch::channel(targets);
    run_proc_scan_manager_dynamic(
        targets_rx,
        move |target| transport_factory(&target.id),
        tx,
        visible_rx,
    )
    .await;
}

/// Manages on-demand `CGROUP_PROBE_SCRIPT` sessions across deduplicated `nodes`.
///
/// Spawns one cgroup-scan session per node only while `*visible_rx.borrow()` is `true`,
/// and aborts/drops all active sessions immediately when it becomes `false` (or when
/// `tx` closes / `visible_rx` is dropped).
pub async fn run_cgroup_scan_manager<T, F>(
    nodes: Vec<NodeId>,
    transport_factory: F,
    config: SessionConfig,
    tx: mpsc::Sender<NodeEvent>,
    visible_rx: watch::Receiver<bool>,
) where
    T: Transport + 'static,
    F: Fn(&NodeId) -> T + Send + Sync,
{
    let targets: Vec<ScanTarget> = nodes
        .into_iter()
        .map(|id| ScanTarget {
            host: id.as_str().to_owned(),
            id,
            interval_secs: config.interval_secs,
        })
        .collect();
    let (_targets_tx, targets_rx) = watch::channel(targets);
    run_cgroup_scan_manager_dynamic(
        targets_rx,
        move |target| transport_factory(&target.id),
        tx,
        visible_rx,
    )
    .await;
}

async fn run_node_proc_session<T: Transport>(
    node: NodeId,
    transport: T,
    config: SessionConfig,
    tx: mpsc::Sender<NodeEvent>,
) {
    let mut attempt: u32 = 0;

    while !tx.is_closed() {
        let ok = match transport.spawn_script(&node, PROC_PROBE_SCRIPT, config.interval_secs) {
            Ok(probe) => run_connected_proc_probe(&node, probe, config, &tx, &mut attempt).await,
            Err(_) => true,
        };

        if !ok || tx.is_closed() {
            break;
        }

        let delay = backoff_duration(attempt, &node, config.max_backoff_secs);
        attempt = attempt.saturating_add(1);
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = tx.closed() => break,
        }
    }
}

async fn run_connected_proc_probe(
    node: &NodeId,
    mut probe: SpawnedProbe,
    config: SessionConfig,
    tx: &mpsc::Sender<NodeEvent>,
    attempt: &mut u32,
) -> bool {
    loop {
        let line = tokio::select! {
            res = probe.next_line() => match res {
                Ok(Some(line)) => line,
                Ok(None) | Err(_) => return true,
            },
            () = tx.closed() => return false,
        };
        if line.trim().is_empty() {
            continue;
        }
        if parse_proc_header(&line).is_err() {
            let _ = probe.kill_and_finish().await;
            return true;
        }
        break;
    }

    let stale_window = config.stale_window();
    let mut prev_tick: Option<RawProcTick> = None;
    let mut buf = String::new();
    let mut in_tick = false;

    loop {
        let next = tokio::select! {
            res = probe.next_line() => Some(res),
            () = tokio::time::sleep(stale_window) => None,
            () = tx.closed() => return false,
        };

        let Some(read_res) = next else {
            let _ = probe.kill_and_finish().await;
            return true;
        };

        let Ok(Some(raw_line)) = read_res else {
            return true;
        };
        let line = raw_line.trim_end_matches('\r');

        if line.starts_with("@T ") {
            buf.clear();
            buf.push_str(line);
            buf.push('\n');
            in_tick = true;
            continue;
        }

        if !in_tick {
            continue;
        }

        if buf.len().saturating_add(line.len()).saturating_add(1) > MAX_PROC_TICK_BYTES {
            let _ = probe.kill_and_finish().await;
            return true;
        }

        buf.push_str(line);
        buf.push('\n');

        if line == "@E" {
            in_tick = false;
            if let Ok(cur) = parse_proc_tick(&buf) {
                let processes = match &prev_tick {
                    Some(prev) => diff_processes(prev, &cur),
                    None => diff_processes(&cur, &cur),
                };
                prev_tick = Some(cur);
                *attempt = 0;
                if tx
                    .send(NodeEvent::Processes {
                        node: node.clone(),
                        processes,
                    })
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            buf.clear();
        }
    }
}

async fn run_node_cgroup_session<T: Transport>(
    node: NodeId,
    transport: T,
    config: SessionConfig,
    tx: mpsc::Sender<NodeEvent>,
) {
    let mut attempt: u32 = 0;
    let mut name_cache = RuntimeNameCache::new();

    while !tx.is_closed() {
        let ok = match transport.spawn_script(&node, CGROUP_PROBE_SCRIPT, config.interval_secs) {
            Ok(probe) => {
                run_connected_cgroup_probe(
                    &node,
                    &transport,
                    probe,
                    config,
                    &tx,
                    &mut attempt,
                    &mut name_cache,
                )
                .await
            }
            Err(_) => true,
        };

        if !ok || tx.is_closed() {
            break;
        }

        let delay = backoff_duration(attempt, &node, config.max_backoff_secs);
        attempt = attempt.saturating_add(1);
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = tx.closed() => break,
        }
    }
}

async fn run_connected_cgroup_probe<T: Transport>(
    node: &NodeId,
    transport: &T,
    mut probe: SpawnedProbe,
    config: SessionConfig,
    tx: &mpsc::Sender<NodeEvent>,
    attempt: &mut u32,
    name_cache: &mut RuntimeNameCache,
) -> bool {
    loop {
        let line = tokio::select! {
            res = probe.next_line() => match res {
                Ok(Some(line)) => line,
                Ok(None) | Err(_) => return true,
            },
            () = tx.closed() => return false,
        };
        if line.trim().is_empty() {
            continue;
        }
        if parse_cgroup_header(&line).is_err() {
            let _ = probe.kill_and_finish().await;
            return true;
        }
        break;
    }

    let stale_window = config.stale_window();
    let mut prev_tick: Option<RawCgroupTick> = None;
    let mut buf = String::new();
    let mut in_tick = false;

    loop {
        let next = tokio::select! {
            res = probe.next_line() => Some(res),
            () = tokio::time::sleep(stale_window) => None,
            () = tx.closed() => return false,
        };

        let Some(read_res) = next else {
            let _ = probe.kill_and_finish().await;
            return true;
        };

        let Ok(Some(raw_line)) = read_res else {
            return true;
        };
        let line = raw_line.trim_end_matches('\r');

        if line.starts_with("@T ") {
            buf.clear();
            buf.push_str(line);
            buf.push('\n');
            in_tick = true;
            continue;
        }

        if !in_tick {
            continue;
        }

        if buf.len().saturating_add(line.len()).saturating_add(1) > MAX_PROC_TICK_BYTES {
            let _ = probe.kill_and_finish().await;
            return true;
        }

        buf.push_str(line);
        buf.push('\n');

        if line == "@E" {
            in_tick = false;
            if let Ok(cur) = parse_cgroup_tick(&buf) {
                let mut cgroups = match &prev_tick {
                    Some(prev) => diff_cgroups(prev, &cur),
                    None => diff_cgroups(&cur, &cur),
                };
                prev_tick = Some(cur);
                name_cache
                    .maybe_refresh_and_enrich(node, transport, &mut cgroups)
                    .await;
                *attempt = 0;
                if tx
                    .send(NodeEvent::Cgroups {
                        node: node.clone(),
                        cgroups,
                    })
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            buf.clear();
        }
    }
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
