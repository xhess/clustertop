//! Per-node probe session task, framing state machine, and reconnect backoff.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ct_collect::{
    delta, diff_cgroups, diff_processes, parse_cgroup_header, parse_cgroup_tick, parse_header,
    parse_proc_header, parse_proc_tick, parse_tick, CgroupTickBuffer, ProcTickBuffer,
    RawCgroupTick, RawProcTick, CGROUP_PROBE_SCRIPT, PROBE_SCRIPT, PROC_PROBE_SCRIPT,
};
pub use ct_proto::NodeEvent;
use ct_proto::{
    check_handshake_reply, decide_dispatch, parse_dispatch_line, AgentCaps, AgentRelease,
    CgroupSample, Dispatch, DownReason, FallbackReason, Hello, Msg, NodeId, NodeSample, NodeState,
    ProcessSample, RawTick, Scans, Subscribe, Tier, Welcome, MAX_INTERVAL_MS, MIN_INTERVAL_MS,
    PROTOCOL_MIN_VERSION, PROTOCOL_VERSION,
};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::config::NodeTier;
use crate::runtime_names::RuntimeNameCache;
use crate::scan_route::{needs_probe, Routes, ScanHub, ScanLink};
use crate::transport::{agent_prelude, ProbeExit, SpawnedAgent, SpawnedProbe, Transport};

/// Maximum size of a single accumulated probe tick buffer (512 KiB, above 6 x 64 KiB `head` output).
const MAX_TICK_BYTES: usize = 512 * 1024;

/// Minimum silence before an agent with subscribed scans is dropped: it scans and
/// samples in one thread, so a slow scan delays everything behind it. After the scans
/// are unsubscribed one may still be running, so this holds until the next sample.
const SCAN_STALL_GRACE: Duration = Duration::from_secs(10);

/// Stale windows a Tier 0 scan may keep sending without completing a tick before it is
/// reconnected, though never less than [`SCAN_STALL_GRACE`]. A silent scan is dropped
/// after one window.
const SCAN_TICK_WINDOWS: u32 = 5;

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
    /// Preferred backend tier ([`NodeTier::Tier0`] never tries the agent).
    pub tier: NodeTier,
}

impl SessionConfig {
    /// Creates a [`SessionConfig`] with default staleness (`3x`), max backoff (`60s`)
    /// and the Tier 0 probe only; use [`SessionConfig::with_tier`] to enable the agent.
    #[must_use]
    pub const fn new(interval_secs: f64) -> Self {
        Self {
            interval_secs,
            stale_multiplier: 3.0,
            max_backoff_secs: 60,
            tier: NodeTier::Tier0,
        }
    }

    /// Returns the config with the given tier preference.
    #[must_use]
    pub const fn with_tier(mut self, tier: NodeTier) -> Self {
        self.tier = tier;
        self
    }

    fn stale_window(self) -> Duration {
        let secs = self.interval_secs * self.stale_multiplier;
        Duration::try_from_secs_f64(secs.max(0.1)).unwrap_or(Duration::from_secs(86_400))
    }

    fn scan_tick_timeout(self) -> Duration {
        self.stale_window()
            .saturating_mul(SCAN_TICK_WINDOWS)
            .max(SCAN_STALL_GRACE)
    }
}

/// Runs the reconnect and framing loop for a single node until `tx` is closed.
///
/// Delivers samples only; scans need a [`SessionManager`] with a [`ScanHub`].
pub async fn run_node_session<T: Transport>(
    node: NodeId,
    transport: T,
    config: SessionConfig,
    tx: mpsc::Sender<NodeEvent>,
) {
    run_linked_session(node, transport, config, tx, None).await;
}

/// [`run_node_session`] that also serves the visible scans over an agent connection.
async fn run_linked_session<T: Transport>(
    node: NodeId,
    transport: T,
    config: SessionConfig,
    tx: mpsc::Sender<NodeEvent>,
    mut link: Option<ScanLink>,
) {
    let mut attempt: u32 = 0;
    let mut name_cache = RuntimeNameCache::new();

    while !tx.is_closed() {
        if !send_state(&tx, &node, NodeState::Connecting).await {
            break;
        }

        let reason = match connect_node(&transport, &node, config).await {
            Ok(Connection::Probe { probe, fallback }) => {
                if tx
                    .send(NodeEvent::TierFallback {
                        node: node.clone(),
                        reason: fallback,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                run_connected_probe(&node, probe, config, &tx, &mut attempt, link.as_ref()).await
            }
            Ok(Connection::Agent {
                agent,
                tier,
                caps,
                release,
            }) => {
                let connected = NodeEvent::AgentConnected {
                    node: node.clone(),
                    agent: release,
                };
                if tx
                    .send(NodeEvent::TierFallback {
                        node: node.clone(),
                        reason: None,
                    })
                    .await
                    .is_err()
                    || tx.send(connected).await.is_err()
                {
                    break;
                }
                let session = AgentSession {
                    node: &node,
                    tier,
                    caps,
                    config,
                    tx: &tx,
                };
                run_connected_agent(
                    session,
                    &transport,
                    agent,
                    &mut attempt,
                    link.as_mut(),
                    &mut name_cache,
                )
                .await
            }
            Err(reason) => Some(reason),
        };
        if let Some(link) = &link {
            link.disconnected();
        }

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

/// How long to wait for the dispatch line (covers ssh connect and login).
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the agent may take to answer `Hello`.
const HANDSHAKE_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Non-marker lines tolerated before the dispatch line (e.g. banners).
const MAX_DISPATCH_NOISE_LINES: usize = 8;

/// An established backend connection, before any sample.
pub enum Connection {
    /// Tier 0 probe; `fallback` says why an available agent was not used.
    Probe {
        /// The running probe.
        probe: SpawnedProbe,
        /// Set when the agent path was tried and abandoned.
        fallback: Option<FallbackReason>,
    },
    /// Handshaken agent, already subscribed.
    Agent {
        /// The running agent connection.
        agent: SpawnedAgent,
        /// Tier announced by the agent (1 or 2).
        tier: Tier,
        /// Capabilities from `Welcome`.
        caps: AgentCaps,
        /// Agent release and negotiated protocol from `Welcome`.
        release: AgentRelease,
    },
}

fn spawn_tier0<T: Transport>(
    transport: &T,
    node: &NodeId,
    interval_secs: f64,
    fallback: Option<FallbackReason>,
) -> Result<Connection, DownReason> {
    transport
        .spawn(node, interval_secs)
        .map(|probe| Connection::Probe { probe, fallback })
        .map_err(|err| DownReason::Other(err.to_string()))
}

/// Connects `node` using the configured tier, with automatic fallback (plan 0006).
///
/// `Auto`/`Tier1`/`Tier2` start the dispatch prelude: `CTAGENT <tier> <proto>` leads to the
/// binary handshake, `CTNEEDPROBE` makes the same connection a Tier 0 probe. A refused or
/// incompatible agent is dropped and the Tier 0 probe is started on a fresh connection.
/// Probe text is never sent to an agent.
///
/// # Errors
///
/// Returns the [`DownReason`] when no connection could be established.
pub async fn connect_node<T: Transport>(
    transport: &T,
    node: &NodeId,
    config: SessionConfig,
) -> Result<Connection, DownReason> {
    connect_node_with_timeout(transport, node, config, DISPATCH_TIMEOUT).await
}

/// Like [`connect_node`] with a configurable dispatch-marker timeout (for tests).
///
/// # Errors
///
/// Returns the [`DownReason`] when no connection could be established.
pub async fn connect_node_with_timeout<T: Transport>(
    transport: &T,
    node: &NodeId,
    config: SessionConfig,
    dispatch_timeout: Duration,
) -> Result<Connection, DownReason> {
    let force = match config.tier {
        NodeTier::Tier0 => return spawn_tier0(transport, node, config.interval_secs, None),
        NodeTier::Auto => None,
        NodeTier::Tier1 => Some(1),
        NodeTier::Tier2 => Some(2),
    };
    let mut agent = match transport.spawn_agent(node, &agent_prelude(force)) {
        Ok(agent) => agent,
        Err(err) if err.kind() == std::io::ErrorKind::Unsupported => {
            return spawn_tier0(transport, node, config.interval_secs, None);
        }
        Err(err) => return Err(DownReason::Other(err.to_string())),
    };

    let line = match tokio::time::timeout(dispatch_timeout, read_dispatch_line(&mut agent)).await {
        Err(_) => {
            if config.tier == NodeTier::Auto {
                drop(agent);
                return spawn_tier0(
                    transport,
                    node,
                    config.interval_secs,
                    Some(FallbackReason::Garbled(
                        "timed out waiting for the agent dispatch line".to_owned(),
                    )),
                );
            }
            return Err(DownReason::Other(
                "timed out waiting for the agent dispatch line".to_owned(),
            ));
        }
        Ok(Err(err)) => return Err(DownReason::Other(err.to_string())),
        Ok(Ok(None)) => {
            let reason = classify_agent_exit(agent.finish().await);
            if config.tier == NodeTier::Auto
                && !matches!(reason, DownReason::AuthFailed | DownReason::HostUnreachable)
            {
                return spawn_tier0(
                    transport,
                    node,
                    config.interval_secs,
                    Some(FallbackReason::AgentTooOld),
                );
            }
            return Err(reason);
        }
        Ok(Ok(Some(line))) => line,
    };

    let fallback = match decide_dispatch(&line, PROTOCOL_MIN_VERSION) {
        Dispatch::SendProbe => {
            return Ok(Connection::Probe {
                probe: agent.into_probe(PROBE_SCRIPT, config.interval_secs),
                fallback: None,
            });
        }
        Dispatch::Handshake { tier } => match handshake(&mut agent, config.interval_secs).await {
            Ok(welcome) => {
                return Ok(Connection::Agent {
                    agent,
                    tier,
                    caps: welcome.caps,
                    release: AgentRelease {
                        version: welcome.agent_version,
                        proto: welcome.proto,
                    },
                });
            }
            Err(reason) => reason,
        },
        Dispatch::FallBack(reason) => reason,
    };
    // Dropping the agent kills it (kill_on_drop); the probe gets a fresh connection.
    drop(agent);
    spawn_tier0(transport, node, config.interval_secs, Some(fallback))
}

/// Reads lines until a dispatch marker; `None` on EOF.
async fn read_dispatch_line(agent: &mut SpawnedAgent) -> std::io::Result<Option<String>> {
    let mut last = String::new();
    for _ in 0..=MAX_DISPATCH_NOISE_LINES {
        match agent.read_line().await? {
            None => return Ok(None),
            Some(line) if parse_dispatch_line(&line).is_some() => return Ok(Some(line)),
            Some(line) => last = line,
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("unexpected output before dispatch line: {last}"),
    ))
}

fn interval_ms(interval_secs: f64) -> u32 {
    let ms = (interval_secs * 1000.0)
        .round()
        .clamp(f64::from(MIN_INTERVAL_MS), f64::from(MAX_INTERVAL_MS));
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to the u32 interval range above"
    )]
    let ms = ms as u32;
    ms
}

async fn handshake(
    agent: &mut SpawnedAgent,
    interval_secs: f64,
) -> Result<Welcome, FallbackReason> {
    let garbled = |what: String| FallbackReason::Garbled(what);
    agent
        .write_msg(&Msg::Hello(Hello {
            proto_min: PROTOCOL_MIN_VERSION,
            proto_max: PROTOCOL_VERSION,
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        }))
        .await
        .map_err(|e| garbled(e.to_string()))?;
    let reply = match tokio::time::timeout(HANDSHAKE_REPLY_TIMEOUT, agent.read_msg()).await {
        Err(_) => return Err(garbled("no handshake reply".to_owned())),
        Ok(Err(e)) => return Err(garbled(e.to_string())),
        Ok(Ok(None)) => return Err(garbled("agent closed during handshake".to_owned())),
        Ok(Ok(Some(msg))) => msg,
    };
    let welcome = check_handshake_reply(&reply, PROTOCOL_MIN_VERSION, PROTOCOL_VERSION)?;
    agent.set_protocol(welcome.proto);
    agent
        .write_msg(&Msg::Subscribe(Subscribe {
            interval_ms: interval_ms(interval_secs),
            scans: Scans::default(),
        }))
        .await
        .map_err(|e| garbled(e.to_string()))?;
    Ok(welcome)
}

fn classify_agent_exit(exit: std::io::Result<ProbeExit>) -> DownReason {
    classify_probe_exit(exit)
}

/// What stays fixed while one agent connection is served.
#[derive(Clone, Copy)]
struct AgentSession<'a> {
    node: &'a NodeId,
    tier: Tier,
    caps: AgentCaps,
    config: SessionConfig,
    tx: &'a mpsc::Sender<NodeEvent>,
}

#[derive(Clone, Default)]
struct AgentCgroups {
    cgroups: Vec<CgroupSample>,
    omitted: usize,
    no_rates: Vec<u32>,
}

/// Serves a handshaken agent until the connection ends.
///
/// Container names are resolved beside the read loop, so a slow `docker ps` never
/// holds up samples.
///
/// Returns `None` if `tx` was closed, otherwise the [`DownReason`].
async fn run_connected_agent<T: Transport>(
    session: AgentSession<'_>,
    transport: &T,
    agent: SpawnedAgent,
    attempt: &mut u32,
    link: Option<&mut ScanLink>,
    name_cache: &mut RuntimeNameCache,
) -> Option<DownReason> {
    let (cgroups_tx, cgroups_rx) = watch::channel(AgentCgroups::default());
    let visible_rx = link.as_ref().map(|l| l.cgroups_visible());
    tokio::select! {
        reason = stream_agent(session, agent, attempt, link, &cgroups_tx) => reason,
        () = forward_agent_cgroups(session, transport, cgroups_rx, visible_rx, name_cache) => None,
    }
}

/// Enriches the latest agent cgroup list with runtime names and emits it, unless the
/// view was hidden meanwhile. Never returns.
async fn forward_agent_cgroups<T: Transport>(
    session: AgentSession<'_>,
    transport: &T,
    mut cgroups_rx: watch::Receiver<AgentCgroups>,
    visible_rx: Option<watch::Receiver<bool>>,
    name_cache: &mut RuntimeNameCache,
) {
    while cgroups_rx.changed().await.is_ok() {
        let AgentCgroups {
            mut cgroups,
            omitted,
            mut no_rates,
        } = cgroups_rx.borrow_and_update().clone();
        no_rates.retain(|&idx| (idx as usize) < cgroups.len());
        name_cache
            .maybe_refresh_and_enrich(session.node, transport, &mut cgroups)
            .await;
        if !visible_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
            continue;
        }
        let event = NodeEvent::Cgroups {
            node: session.node.clone(),
            cgroups,
            omitted,
            no_rates,
        };
        if session.tx.send(event).await.is_err() {
            break;
        }
    }
    std::future::pending::<()>().await;
}

async fn visibility_changed(link: Option<&mut ScanLink>) {
    match link {
        Some(link) => link.visibility_changed().await,
        None => std::future::pending().await,
    }
}

/// Sends a new `Subscribe` (same interval) if the wanted scans differ from the
/// subscribed ones.
async fn resubscribe(
    agent: &mut SpawnedAgent,
    config: SessionConfig,
    subscribed: &mut Scans,
    wanted: Scans,
) -> std::io::Result<()> {
    if wanted == *subscribed {
        return Ok(());
    }
    let subscribe = Msg::Subscribe(Subscribe {
        interval_ms: interval_ms(config.interval_secs),
        scans: wanted,
    });
    agent.write_msg(&subscribe).await?;
    *subscribed = wanted;
    Ok(())
}

/// Stamps an agent sample with the local clock and emits it.
async fn send_sample(tx: &mpsc::Sender<NodeEvent>, node: &NodeId, mut sample: NodeSample) -> bool {
    sample.timestamp_ms = now_unix_ms();
    tx.send(NodeEvent::Sample {
        node: node.clone(),
        sample,
    })
    .await
    .is_ok()
}

async fn send_processes(
    tx: &mpsc::Sender<NodeEvent>,
    node: &NodeId,
    processes: Vec<ProcessSample>,
    omitted: usize,
) -> bool {
    tx.send(NodeEvent::Processes {
        node: node.clone(),
        processes,
        omitted,
    })
    .await
    .is_ok()
}

#[expect(
    clippy::large_enum_variant,
    reason = "transient unpacked wire message, one per received frame"
)]
enum AgentMsg {
    Sample(NodeSample),
    Processes(Vec<ProcessSample>, usize),
    Cgroups(AgentCgroups),
    Reject(ct_proto::Reject),
    Ignore,
}

impl From<Msg> for AgentMsg {
    fn from(msg: Msg) -> Self {
        match msg {
            Msg::Sample(s) => Self::Sample(s),
            Msg::Processes(p) => Self::Processes(p, 0),
            Msg::ProcessList { processes, omitted } => Self::Processes(processes, omitted as usize),
            Msg::Cgroups(cgroups) => Self::Cgroups(AgentCgroups {
                cgroups,
                omitted: 0,
                no_rates: Vec::new(),
            }),
            Msg::CgroupList {
                cgroups,
                omitted,
                no_rates,
            } => Self::Cgroups(AgentCgroups {
                cgroups,
                omitted: omitted as usize,
                no_rates,
            }),
            Msg::Reject(r) => Self::Reject(r),
            Msg::Hello(_) | Msg::Welcome(_) | Msg::Subscribe(_) => Self::Ignore,
        }
    }
}

/// The read loop of [`run_connected_agent`]; re-subscribes when views are toggled.
async fn stream_agent(
    session: AgentSession<'_>,
    mut agent: SpawnedAgent,
    attempt: &mut u32,
    mut link: Option<&mut ScanLink>,
    cgroups_tx: &watch::Sender<AgentCgroups>,
) -> Option<DownReason> {
    let AgentSession {
        node,
        tier,
        caps,
        config,
        tx,
    } = session;
    if !send_state(tx, node, NodeState::Up { tier }).await {
        return None;
    }
    if let Some(link) = link.as_deref() {
        link.connected(caps);
    }
    let stale_window = config.stale_window();
    // Staleness follows the samples; any data proves that the agent is still alive.
    let mut last_sample_at = Instant::now();
    let mut last_data_at = last_sample_at;
    let mut is_stale = false;
    // The handshake subscribes without scans.
    let mut subscribed = Scans::default();
    // The agent may be busy scanning.
    let mut scan_grace = false;

    loop {
        let wanted = link
            .as_deref_mut()
            .map_or_else(Scans::default, |l| l.wanted(caps));
        if let Err(err) = resubscribe(&mut agent, config, &mut subscribed, wanted).await {
            return Some(DownReason::Other(err.to_string()));
        }
        scan_grace |= subscribed != Scans::default();
        let mut dead_after = stale_window * 2;
        if scan_grace {
            dead_after = dead_after.max(SCAN_STALL_GRACE);
        }
        let next = tokio::select! {
            res = agent.read_msg() => res,
            () = tx.closed() => return None,
            () = visibility_changed(link.as_deref_mut()) => continue,
            () = tokio::time::sleep_until(last_sample_at + stale_window), if !is_stale => {
                is_stale = true;
                if !send_state(tx, node, NodeState::Stale).await {
                    return None;
                }
                continue;
            }
            () = tokio::time::sleep_until(last_data_at + dead_after), if is_stale => {
                let _ = agent.kill_and_finish().await;
                return Some(DownReason::Other(
                    "agent stalled (timed out waiting for sample)".to_owned(),
                ));
            }
        };
        let msg = match next {
            Ok(Some(msg)) => msg,
            Ok(None) => return Some(classify_agent_exit(agent.finish().await)),
            Err(err) => return Some(DownReason::Other(err.to_string())),
        };
        match AgentMsg::from(msg) {
            // A scan frame can still be in flight after its view was hidden.
            AgentMsg::Processes(processes, omitted) => {
                last_data_at = Instant::now();
                let visible = link.as_deref().is_some_and(ScanLink::processes_visible);
                if caps.processes && visible && !send_processes(tx, node, processes, omitted).await
                {
                    return None;
                }
            }
            AgentMsg::Cgroups(batch) => {
                last_data_at = Instant::now();
                if caps.cgroups && subscribed.cgroups {
                    cgroups_tx.send_replace(batch);
                }
            }
            AgentMsg::Sample(sample) => {
                // Set again above while scans stay subscribed.
                scan_grace = false;
                *attempt = 0;
                last_sample_at = Instant::now();
                last_data_at = last_sample_at;
                if is_stale {
                    is_stale = false;
                    if !send_state(tx, node, NodeState::Up { tier }).await {
                        return None;
                    }
                }
                if !send_sample(tx, node, sample).await {
                    return None;
                }
            }
            AgentMsg::Reject(reject) => {
                let _ = agent.kill_and_finish().await;
                return Some(DownReason::ProbeError(format!(
                    "agent ended the session: {:?}",
                    reject.reason
                )));
            }
            // Handshake messages are not valid mid-stream: ignore them.
            AgentMsg::Ignore => {}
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
    link: Option<&ScanLink>,
) -> Option<DownReason> {
    let mut line_buf = String::new();
    match read_probe_header(&mut probe, tx, &mut line_buf).await {
        Ok(()) => {}
        Err(HeaderError::Closed) => return None,
        Err(HeaderError::Eof) => return Some(classify_probe_exit(probe.finish().await)),
        Err(HeaderError::Reason(reason)) => return Some(finish_with_reason(probe, reason).await),
    }

    if !send_state(tx, node, NodeState::Up { tier: Tier::Tier0 }).await {
        return None;
    }
    if let Some(link) = link {
        link.connected(AgentCaps::default());
    }

    let stale_window = config.stale_window();
    let stale_sleep = tokio::time::sleep(stale_window);
    tokio::pin!(stale_sleep);
    let mut is_stale = false;
    let mut in_tick = false;
    let mut tick_buf = String::new();
    let mut prev_tick: Option<RawTick> = None;

    loop {
        let next = tokio::select! {
            res = probe.read_line_into(&mut line_buf) => res,
            () = tx.closed() => return None,
            () = &mut stale_sleep, if !is_stale => {
                is_stale = true;
                if !send_state(tx, node, NodeState::Stale).await {
                    return None;
                }
                continue;
            }
        };

        match next {
            Ok(Some(_)) => {}
            Ok(None) => return Some(classify_probe_exit(probe.finish().await)),
            Err(err) => return Some(DownReason::Other(err.to_string())),
        }

        let clean = line_buf.trim_end_matches('\r');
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
        stale_sleep.as_mut().reset(Instant::now() + stale_window);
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
    line_buf: &mut String,
) -> Result<(), HeaderError> {
    loop {
        let next = tokio::select! {
            res = probe.read_line_into(line_buf) => res,
            () = tx.closed() => return Err(HeaderError::Closed),
        };
        match next {
            Ok(Some(_)) => {
                let trimmed = line_buf.trim();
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
    scans: Option<ScanHub>,
}

impl SessionManager {
    /// Creates an empty [`SessionManager`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a manager whose agent sessions also deliver the scans visible in `hub`.
    /// Pair it with the `*_scan_manager_routed` functions on the same hub.
    #[must_use]
    pub fn with_scan_hub(hub: ScanHub) -> Self {
        Self {
            active: HashMap::new(),
            scans: Some(hub),
        }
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
                if let Some(hub) = &self.scans {
                    hub.retire(&id);
                }
            }
        }

        // Spawn newly added/enabled/changed sessions.
        for spec in desired {
            if self.active.contains_key(&spec.id) {
                continue;
            }
            let node_id = spec.id.clone();
            let transport = transport_factory(&spec);
            let session_config = SessionConfig::new(spec.interval_secs).with_tier(spec.tier);
            let tx_clone = tx.clone();
            let link = self
                .scans
                .as_ref()
                .map(|hub| hub.register(&spec.id, spec.tier));
            let handle = tokio::spawn(async move {
                run_linked_session(node_id, transport, session_config, tx_clone, link).await;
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
        for (id, session) in self.active.drain() {
            session.handle.abort();
            if let Some(hub) = &self.scans {
                hub.retire(&id);
            }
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
    mut routes: Option<RouteFilter>,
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
        let mut targets = dedup_scan_targets(targets_rx.borrow_and_update().clone());
        if let Some((routes_rx, agent_has)) = &mut routes {
            let routes = routes_rx.borrow_and_update();
            targets.retain(|t| needs_probe(&routes, &t.id, *agent_has));
        }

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
            () = routes_changed(routes.as_mut()) => {}
        }
    }
}

/// The routes of a [`ScanHub`] and the capability that replaces this manager's scan.
type RouteFilter = (watch::Receiver<Routes>, fn(AgentCaps) -> bool);

async fn routes_changed(routes: Option<&mut RouteFilter>) {
    if let Some((routes_rx, _)) = routes {
        if routes_rx.changed().await.is_ok() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

/// Like [`run_proc_scan_manager_dynamic`], but only for nodes whose connection cannot
/// deliver processes itself, with visibility taken from `hub`.
pub async fn run_proc_scan_manager_routed<T, F>(
    hub: ScanHub,
    targets_rx: watch::Receiver<Vec<ScanTarget>>,
    transport_factory: F,
    tx: mpsc::Sender<NodeEvent>,
) where
    T: Transport + 'static,
    F: Fn(&ScanTarget) -> T + Send + Sync,
{
    run_visibility_manager_dynamic(
        targets_rx,
        transport_factory,
        tx,
        hub.processes_visible(),
        Some((hub.routes(), |caps| caps.processes)),
        run_node_proc_session,
    )
    .await;
}

/// Like [`run_cgroup_scan_manager_dynamic`], but only for nodes whose connection cannot
/// deliver cgroups itself, with visibility taken from `hub`.
pub async fn run_cgroup_scan_manager_routed<T, F>(
    hub: ScanHub,
    targets_rx: watch::Receiver<Vec<ScanTarget>>,
    transport_factory: F,
    tx: mpsc::Sender<NodeEvent>,
) where
    T: Transport + 'static,
    F: Fn(&ScanTarget) -> T + Send + Sync,
{
    run_visibility_manager_dynamic(
        targets_rx,
        transport_factory,
        tx,
        hub.cgroups_visible(),
        Some((hub.routes(), |caps| caps.cgroups)),
        run_node_cgroup_session,
    )
    .await;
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
        None,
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
        None,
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
    let mut line_buf = String::new();
    loop {
        tokio::select! {
            res = probe.read_line_into(&mut line_buf) => match res {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return true,
            },
            () = tx.closed() => return false,
        }
        if line_buf.trim().is_empty() {
            continue;
        }
        if parse_proc_header(&line_buf).is_err() {
            let _ = probe.kill_and_finish().await;
            return true;
        }
        break;
    }

    let stale_window = config.stale_window();
    let stale_sleep = tokio::time::sleep(stale_window);
    tokio::pin!(stale_sleep);
    let tick_timeout = config.scan_tick_timeout();
    let tick_sleep = tokio::time::sleep(tick_timeout);
    tokio::pin!(tick_sleep);
    let mut prev_tick: Option<RawProcTick> = None;
    let mut buf = ProcTickBuffer::default();
    let mut in_tick = false;
    let mut saw_activity = false;

    loop {
        let next = tokio::select! {
            res = probe.read_line_into(&mut line_buf) => Some(res),
            () = &mut stale_sleep => None,
            () = &mut tick_sleep => {
                let _ = probe.kill_and_finish().await;
                return true;
            }
            () = tx.closed() => return false,
        };

        let Some(read_res) = next else {
            if saw_activity {
                saw_activity = false;
                stale_sleep.as_mut().reset(Instant::now() + stale_window);
                continue;
            }
            let _ = probe.kill_and_finish().await;
            return true;
        };

        let Ok(Some(_)) = read_res else {
            return true;
        };
        let line = line_buf.trim_end_matches('\r');

        if line.starts_with("@T ") {
            saw_activity = false;
            stale_sleep.as_mut().reset(Instant::now() + stale_window);
            buf.start(line);
            in_tick = true;
            continue;
        }

        saw_activity = true;
        if !in_tick {
            continue;
        }

        if line != "@E" {
            buf.push(line);
            continue;
        }
        in_tick = false;
        let (text, omitted) = buf.finish();
        if let Ok(cur) = parse_proc_tick(&text) {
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
                    omitted,
                })
                .await
                .is_err()
            {
                return false;
            }
        }
        saw_activity = false;
        stale_sleep.as_mut().reset(Instant::now() + stale_window);
        tick_sleep.as_mut().reset(Instant::now() + tick_timeout);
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
    let mut line_buf = String::new();
    loop {
        tokio::select! {
            res = probe.read_line_into(&mut line_buf) => match res {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return true,
            },
            () = tx.closed() => return false,
        }
        if line_buf.trim().is_empty() {
            continue;
        }
        if parse_cgroup_header(&line_buf).is_err() {
            let _ = probe.kill_and_finish().await;
            return true;
        }
        break;
    }

    let stale_window = config.stale_window();
    let stale_sleep = tokio::time::sleep(stale_window);
    tokio::pin!(stale_sleep);
    let tick_timeout = config.scan_tick_timeout();
    let tick_sleep = tokio::time::sleep(tick_timeout);
    tokio::pin!(tick_sleep);
    let mut prev_tick: Option<RawCgroupTick> = None;
    let mut buf = CgroupTickBuffer::default();
    let mut in_tick = false;
    let mut saw_activity = false;

    loop {
        let next = tokio::select! {
            res = probe.read_line_into(&mut line_buf) => Some(res),
            () = &mut stale_sleep => None,
            () = &mut tick_sleep => {
                let _ = probe.kill_and_finish().await;
                return true;
            }
            () = tx.closed() => return false,
        };

        let Some(read_res) = next else {
            if saw_activity {
                saw_activity = false;
                stale_sleep.as_mut().reset(Instant::now() + stale_window);
                continue;
            }
            let _ = probe.kill_and_finish().await;
            return true;
        };

        let Ok(Some(_)) = read_res else {
            return true;
        };
        let line = line_buf.trim_end_matches('\r');

        if line.starts_with("@T ") {
            saw_activity = false;
            stale_sleep.as_mut().reset(Instant::now() + stale_window);
            buf.start(line);
            in_tick = true;
            continue;
        }

        saw_activity = true;
        if !in_tick {
            continue;
        }

        if line != "@E" {
            buf.push(line);
            continue;
        }
        in_tick = false;
        let (text, omitted) = buf.finish();
        if let Ok(cur) = parse_cgroup_tick(&text) {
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
                    omitted,
                    no_rates: Vec::new(),
                })
                .await
                .is_err()
            {
                return false;
            }
        }
        saw_activity = false;
        stale_sleep.as_mut().reset(Instant::now() + stale_window);
        tick_sleep.as_mut().reset(Instant::now() + tick_timeout);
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
