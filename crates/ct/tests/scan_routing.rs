//! Scans over the agent connection versus separate Tier 0 scan sessions, with a real
//! local agent and with scripted fake agents.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clustertop::config::NodeTier;
use clustertop::runtime_names::RUNTIME_NAMES_SCRIPT;
use clustertop::scan_route::ScanHub;
use clustertop::session::{
    run_cgroup_scan_manager_routed, run_proc_scan_manager_routed, ManagedNodeSpec, NodeEvent,
    ScanTarget, SessionManager,
};
use clustertop::transport::{
    spawn_agent_command, spawn_command_with_script, LocalShTransport, SpawnedAgent, SpawnedProbe,
    Transport,
};
use ct_collect::{CGROUP_PROBE_SCRIPT, PROC_PROBE_SCRIPT};
use ct_proto::{
    encode_frame, AgentCaps, CgroupId, CgroupKind, CgroupNet, CgroupSample, FrameDecoder, Msg,
    NodeId, NodeSample, NodeState, ProcessSample, Scans, Welcome,
};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

const BIN: &str = env!("CARGO_BIN_EXE_clustertop");
const WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
struct Spawns {
    agent: AtomicUsize,
    proc_probe: AtomicUsize,
    cgroup_probe: AtomicUsize,
}

impl Spawns {
    fn agents(&self) -> usize {
        self.agent.load(Ordering::SeqCst)
    }

    /// `(process, cgroup)` Tier 0 scan sessions started so far.
    fn probes(&self) -> (usize, usize) {
        (
            self.proc_probe.load(Ordering::SeqCst),
            self.cgroup_probe.load(Ordering::SeqCst),
        )
    }
}

#[derive(Debug, Clone)]
enum Agent {
    /// The real binary behind the real prelude; `ct-absent-binary` for none.
    Prelude(String),
    /// A shell script instead of the prelude.
    Fake(String),
}

/// Records what gets spawned. Tier 0 scan probes are replaced by an idle child.
#[derive(Debug, Clone)]
struct CountingTransport {
    agent: Agent,
    spawns: Arc<Spawns>,
}

impl CountingTransport {
    fn new(agent: Agent) -> Self {
        Self {
            agent,
            spawns: Arc::default(),
        }
    }
}

impl Transport for CountingTransport {
    fn spawn_script(
        &self,
        node: &NodeId,
        script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
        let idle = |body: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", body]);
            spawn_command_with_script(cmd, "", interval_secs)
        };
        if script == PROC_PROBE_SCRIPT {
            self.spawns.proc_probe.fetch_add(1, Ordering::SeqCst);
            idle("exec sleep 30")
        } else if script == CGROUP_PROBE_SCRIPT {
            self.spawns.cgroup_probe.fetch_add(1, Ordering::SeqCst);
            idle("exec sleep 30")
        } else if script == RUNTIME_NAMES_SCRIPT {
            idle("printf 'a1b2c3d4e5f6\\tweb-01\\n'")
        } else {
            LocalShTransport.spawn_script(node, script, interval_secs)
        }
    }

    fn spawn_agent(&self, node: &NodeId, prelude: &str) -> io::Result<SpawnedAgent> {
        self.spawns.agent.fetch_add(1, Ordering::SeqCst);
        match &self.agent {
            Agent::Prelude(bin) => {
                LocalShTransport.spawn_agent(node, &prelude.replace("clustertop", bin))
            }
            Agent::Fake(script) => {
                let mut cmd = Command::new("sh");
                cmd.args(["-c", script]);
                spawn_agent_command(cmd)
            }
        }
    }
}

/// Session manager plus both routed scan managers, wired as in the TUI.
struct Harness {
    manager: SessionManager,
    transport: CountingTransport,
    processes: watch::Sender<bool>,
    cgroups: watch::Sender<bool>,
    _targets: watch::Sender<Vec<ScanTarget>>,
    tx: mpsc::Sender<NodeEvent>,
    rx: mpsc::Receiver<NodeEvent>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    interval_secs: f64,
}

impl Harness {
    fn new(agent: Agent, tier: NodeTier, visible: (bool, bool), interval_secs: f64) -> Self {
        let transport = CountingTransport::new(agent);
        let (processes, processes_rx) = watch::channel(visible.0);
        let (cgroups, cgroups_rx) = watch::channel(visible.1);
        let hub = ScanHub::new(processes_rx, cgroups_rx);
        let (tx, rx) = mpsc::channel(256);
        let (targets, targets_rx) = watch::channel(vec![ScanTarget {
            id: node(),
            host: "localhost".to_owned(),
            interval_secs,
        }]);
        let manager = SessionManager::with_scan_hub(hub.clone());
        let (t1, t2) = (transport.clone(), transport.clone());
        let tasks = vec![
            tokio::spawn(run_proc_scan_manager_routed(
                hub.clone(),
                targets_rx.clone(),
                move |_: &ScanTarget| t1.clone(),
                tx.clone(),
            )),
            tokio::spawn(run_cgroup_scan_manager_routed(
                hub,
                targets_rx,
                move |_: &ScanTarget| t2.clone(),
                tx.clone(),
            )),
        ];
        let mut harness = Self {
            manager,
            transport,
            processes,
            cgroups,
            _targets: targets,
            tx,
            rx,
            tasks,
            interval_secs,
        };
        harness.set_tier(Some(tier));
        harness
    }

    /// Reconciles to one node with `tier`, or to no node at all.
    fn set_tier(&mut self, tier: Option<NodeTier>) {
        let specs: Vec<ManagedNodeSpec> = tier
            .map(|tier| ManagedNodeSpec {
                id: node(),
                host: "localhost".to_owned(),
                interval_secs: self.interval_secs,
                tier,
            })
            .into_iter()
            .collect();
        let transport = self.transport.clone();
        self.manager
            .reconcile(&specs, move |_| transport.clone(), &self.tx);
    }

    async fn wait_for(&mut self, what: &str, pred: impl Fn(&NodeEvent) -> bool) -> NodeEvent {
        tokio::time::timeout(WAIT, async {
            loop {
                let event = self.rx.recv().await.expect("event channel");
                if pred(&event) {
                    return event;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
    }

    /// All events arriving within `window`.
    async fn collect(&mut self, window: Duration) -> Vec<NodeEvent> {
        let mut events = Vec::new();
        let deadline = tokio::time::Instant::now() + window;
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, self.rx.recv()).await {
            events.push(event);
        }
        events
    }

    async fn wait_probes(&self, want: (usize, usize)) {
        tokio::time::timeout(WAIT, async {
            while self.transport.spawns.probes() != want {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "probe sessions {:?}, expected {want:?}",
                self.transport.spawns.probes()
            )
        });
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn node() -> NodeId {
    NodeId::new("node-a")
}

fn is_processes(event: &NodeEvent) -> bool {
    matches!(event, NodeEvent::Processes { .. })
}

fn is_cgroups(event: &NodeEvent) -> bool {
    matches!(event, NodeEvent::Cgroups { .. })
}

fn is_scan(event: &NodeEvent) -> bool {
    is_processes(event) || is_cgroups(event)
}

fn is_up(event: &NodeEvent) -> bool {
    matches!(
        event,
        NodeEvent::StateChanged {
            state: NodeState::Up { .. },
            ..
        }
    )
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("scan_routing");
    std::fs::create_dir_all(&dir).expect("scratch dir");
    // Unique per process: several test runs may share the target directory.
    let path = dir.join(format!("{}_{name}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

fn frames_file(name: &str, msgs: &[Msg]) -> PathBuf {
    let path = scratch(name);
    let bytes: Vec<u8> = msgs
        .iter()
        .flat_map(|m| encode_frame(m).expect("encode"))
        .collect();
    std::fs::write(&path, bytes).expect("write frames");
    path
}

fn welcome(processes: bool, cgroups: bool) -> Msg {
    Msg::Welcome(Welcome {
        proto: 1,
        agent_version: "fake".to_owned(),
        caps: AgentCaps {
            processes,
            cgroups,
            privileged: false,
        },
    })
}

fn processes_msg() -> Msg {
    Msg::Processes(vec![ProcessSample {
        pid: 1,
        ppid: 0,
        uid: 0,
        user: "root".to_owned(),
        cpu_pct: 0.0,
        mem_bytes: 1,
        state: 'S',
        command: "init".to_owned(),
        cgroup: None,
    }])
}

fn cgroups_msg() -> Msg {
    Msg::Cgroups(vec![CgroupSample {
        id: CgroupId::new("/docker/a1b2c3d4e5f6"),
        kind: CgroupKind::Docker,
        name: "a1b2c3d4e5f6".to_owned(),
        runtime_id: Some("a1b2c3d4e5f6".to_owned()),
        parent: None,
        cpu_pct: 0.0,
        mem_bytes: 1,
        mem_anon_bytes: 0,
        mem_file_bytes: 0,
        io_read_bytes_per_sec: 0.0,
        io_write_bytes_per_sec: 0.0,
        pids: 1,
        net: CgroupNet::Host,
    }])
}

fn sample_msg() -> Msg {
    Msg::Sample(NodeSample {
        timestamp_ms: 0,
        uptime_secs: 1.0,
        interval_secs: 1.0,
        rebooted: false,
        cpu: None,
        mem: None,
        loadavg: None,
        net: Vec::new(),
        disks: Vec::new(),
        kernel: None,
    })
}

/// The scan flags of every `Subscribe` the client wrote to `capture`.
fn subscribed_scans(capture: &Path) -> Vec<Scans> {
    let mut decoder = FrameDecoder::new();
    decoder.push(&std::fs::read(capture).unwrap_or_default());
    let mut scans = Vec::new();
    while let Ok(Some(msg)) = decoder.next_msg() {
        if let Msg::Subscribe(sub) = msg {
            scans.push(sub.scans);
        }
    }
    scans
}

fn scans(processes: bool, cgroups: bool) -> Scans {
    Scans { processes, cgroups }
}

/// A fake agent that sends `welcome` and `data`, then records what the client writes.
/// The trailing `:` keeps the shell, and with it stdout, open while `cat` records.
fn recording_agent(welcome_file: &Path, data: &Path, capture: &Path) -> Agent {
    Agent::Fake(format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}' '{}'; cat >> '{}'; :",
        welcome_file.display(),
        data.display(),
        capture.display()
    ))
}

#[tokio::test]
async fn real_agent_serves_scans_on_one_connection_and_follows_toggles() {
    let mut h = Harness::new(
        Agent::Prelude(BIN.to_owned()),
        NodeTier::Auto,
        (false, false),
        0.2,
    );
    h.wait_for("a sample", |e| matches!(e, NodeEvent::Sample { .. }))
        .await;
    let hidden = h.collect(Duration::from_millis(600)).await;
    assert!(!hidden.iter().any(is_scan), "scanned while hidden");

    for round in 0..2 {
        h.processes.send(true).expect("show");
        let event = h.wait_for("processes", is_processes).await;
        let NodeEvent::Processes { processes, .. } = event else {
            unreachable!()
        };
        assert!(!processes.is_empty(), "round {round}");

        h.processes.send(false).expect("hide");
        // Let an event that was already queued pass.
        h.collect(Duration::from_millis(100)).await;
        let after = h.collect(Duration::from_millis(600)).await;
        assert!(!after.iter().any(is_processes), "round {round}");
    }

    if Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
        h.cgroups.send(true).expect("show");
        h.wait_for("cgroups", is_cgroups).await;
        assert_eq!(h.transport.spawns.probes(), (0, 0));
    }
    assert_eq!(h.transport.spawns.probes().0, 0);
    assert_eq!(h.transport.spawns.agents(), 1);
}

#[tokio::test]
async fn reconnect_while_visible_resubscribes_on_the_new_connection() {
    let welcome_file = frames_file("reconnect_welcome.bin", &[welcome(true, true)]);
    let data = frames_file("reconnect_data.bin", &[processes_msg()]);
    let capture = scratch("reconnect_stdin.bin");
    // Every connection ends after a second.
    let agent = Agent::Fake(format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}' '{}'; timeout 1 cat >> '{}'; :",
        welcome_file.display(),
        data.display(),
        capture.display()
    ));
    let mut h = Harness::new(agent, NodeTier::Auto, (true, false), 1.0);

    h.wait_for("first processes", is_processes).await;
    h.wait_for("down", |e| {
        matches!(
            e,
            NodeEvent::StateChanged {
                state: NodeState::Down { .. },
                ..
            }
        )
    })
    .await;
    h.wait_for("processes after reconnect", is_processes).await;
    h.wait_for("second down", |e| {
        matches!(
            e,
            NodeEvent::StateChanged {
                state: NodeState::Down { .. },
                ..
            }
        )
    })
    .await;

    let with_processes = subscribed_scans(&capture)
        .into_iter()
        .filter(|s| *s == scans(true, false))
        .count();
    assert_eq!(with_processes, 2);
    assert_eq!(h.transport.spawns.probes(), (0, 0));
}

/// Also the old agent: it announces neither capability.
#[tokio::test]
async fn missing_capabilities_fall_back_to_tier0_scans_one_by_one() {
    for (processes, cgroups) in [(false, false), (true, false), (false, true)] {
        let tag = format!("caps_{processes}_{cgroups}");
        let welcome_file = frames_file(&format!("{tag}_w.bin"), &[welcome(processes, cgroups)]);
        let data = frames_file(&format!("{tag}_d.bin"), &[]);
        let capture = scratch(&format!("{tag}_stdin.bin"));
        let h = Harness::new(
            recording_agent(&welcome_file, &data, &capture),
            NodeTier::Auto,
            (true, true),
            5.0,
        );
        let want = (usize::from(!processes), usize::from(!cgroups));
        h.wait_probes(want).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(h.transport.spawns.probes(), want, "{tag}");

        let sent = subscribed_scans(&capture);
        let mut expected = vec![scans(false, false)];
        if processes || cgroups {
            expected.push(scans(processes, cgroups));
        }
        assert_eq!(sent, expected, "{tag}");
    }
}

#[tokio::test]
async fn toggling_views_resubscribes_only_supported_scans() {
    let welcome_file = frames_file("toggle_welcome.bin", &[welcome(true, false)]);
    let data = frames_file("toggle_data.bin", &[]);
    let capture = scratch("toggle_stdin.bin");
    let mut h = Harness::new(
        recording_agent(&welcome_file, &data, &capture),
        NodeTier::Auto,
        (false, false),
        5.0,
    );
    h.wait_for("up", is_up).await;
    for (tx, value) in [
        (&h.processes, true),
        (&h.cgroups, true),
        (&h.processes, false),
    ] {
        tx.send(value).expect("toggle");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(
        subscribed_scans(&capture),
        vec![scans(false, false), scans(true, false), scans(false, false)]
    );
    // Only cgroups need a Tier 0 session.
    assert_eq!(h.transport.spawns.probes(), (0, 1));
}

#[tokio::test]
async fn tier0_nodes_scan_with_probe_sessions_only_while_visible() {
    for (bin, tier) in [("ct-absent-binary", NodeTier::Auto), (BIN, NodeTier::Tier0)] {
        let mut h = Harness::new(Agent::Prelude(bin.to_owned()), tier, (false, false), 0.2);
        h.wait_for("up", is_up).await;
        assert_eq!(h.transport.spawns.probes(), (0, 0), "{tier:?}");
        h.processes.send(true).expect("show");
        h.wait_probes((1, 0)).await;
        h.cgroups.send(true).expect("show");
        h.wait_probes((1, 1)).await;
    }
}

#[tokio::test]
async fn tier_changes_and_removal_move_the_scans() {
    let welcome_file = frames_file("tier_welcome.bin", &[welcome(true, true)]);
    let data = frames_file("tier_data.bin", &[]);
    let capture = scratch("tier_stdin.bin");
    let mut h = Harness::new(
        recording_agent(&welcome_file, &data, &capture),
        NodeTier::Auto,
        (true, true),
        5.0,
    );
    h.wait_for("up", is_up).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(h.transport.spawns.probes(), (0, 0));

    h.set_tier(Some(NodeTier::Tier0));
    h.wait_probes((1, 1)).await;

    h.set_tier(Some(NodeTier::Auto));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(h.transport.spawns.probes(), (1, 1));
    assert_eq!(
        subscribed_scans(&capture).last(),
        Some(&scans(true, true)),
        "the new agent session scans again"
    );

    // Removed, while the target list still names the node.
    h.set_tier(None);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(h.transport.spawns.probes(), (1, 1));
}

#[tokio::test]
async fn frames_in_flight_after_hiding_are_dropped() {
    let welcome_file = frames_file("flight_welcome.bin", &[welcome(true, true)]);
    let data = frames_file("flight_data.bin", &[processes_msg(), cgroups_msg()]);
    let agent = Agent::Fake(format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}'; sleep 0.5; cat '{}'; exec sleep 30",
        welcome_file.display(),
        data.display()
    ));
    let mut h = Harness::new(agent, NodeTier::Auto, (true, true), 5.0);
    h.wait_for("up", is_up).await;
    h.processes.send(false).expect("hide");
    h.cgroups.send(false).expect("hide");
    let events = h.collect(Duration::from_millis(1200)).await;
    assert!(!events.iter().any(is_scan), "{events:?}");
}

#[tokio::test]
async fn agent_cgroups_get_runtime_names_from_the_client() {
    let welcome_file = frames_file("names_welcome.bin", &[welcome(true, true)]);
    let data = frames_file("names_data.bin", &[cgroups_msg()]);
    let capture = scratch("names_stdin.bin");
    let mut h = Harness::new(
        recording_agent(&welcome_file, &data, &capture),
        NodeTier::Auto,
        (false, true),
        5.0,
    );
    let event = h.wait_for("cgroups", is_cgroups).await;
    let NodeEvent::Cgroups { cgroups, .. } = event else {
        unreachable!()
    };
    assert_eq!(cgroups[0].name, "web-01");
}

#[tokio::test]
async fn a_slow_scan_makes_the_node_stale_but_does_not_drop_it() {
    let welcome_file = frames_file("slow_welcome.bin", &[welcome(true, true)]);
    let sample = frames_file("slow_sample.bin", &[sample_msg()]);
    // Silent for far more than the usual kill window of 6 intervals.
    let agent = Agent::Fake(format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}' '{}'; sleep 1; cat '{}'; exec sleep 30",
        welcome_file.display(),
        sample.display(),
        sample.display()
    ));
    let mut h = Harness::new(agent, NodeTier::Auto, (true, false), 0.1);
    let events = h.collect(Duration::from_millis(1250)).await;
    let states: Vec<&NodeState> = events
        .iter()
        .filter_map(|e| match e {
            NodeEvent::StateChanged { state, .. } => Some(state),
            _ => None,
        })
        .collect();
    assert!(states.contains(&&NodeState::Stale), "{states:?}");
    assert!(
        !states.iter().any(|s| matches!(s, NodeState::Down { .. })),
        "{states:?}"
    );
    assert_eq!(h.transport.spawns.agents(), 1);
}

#[tokio::test]
async fn hiding_a_view_during_a_slow_scan_keeps_the_grace_until_the_next_sample() {
    let welcome_file = frames_file("hide_welcome.bin", &[welcome(true, true)]);
    let sample = frames_file("hide_sample.bin", &[sample_msg()]);
    // Silent for a slow scan, then one sample and silence for good.
    let agent = Agent::Fake(format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}' '{}'; sleep 1.5; cat '{}'; exec sleep 30",
        welcome_file.display(),
        sample.display(),
        sample.display()
    ));
    let mut h = Harness::new(agent, NodeTier::Auto, (true, false), 0.1);
    h.wait_for("sample", |e| matches!(e, NodeEvent::Sample { .. }))
        .await;
    h.processes.send(false).expect("hide");
    let down = |e: &NodeEvent| {
        matches!(
            e,
            NodeEvent::StateChanged {
                state: NodeState::Down { .. },
                ..
            }
        )
    };
    let events = h.collect(Duration::from_millis(1100)).await;
    assert!(!events.iter().any(down), "{events:?}");
    // Without a scan in flight the usual window applies again.
    h.wait_for("sample after the scan", |e| {
        matches!(e, NodeEvent::Sample { .. })
    })
    .await;
    let events = h.collect(Duration::from_millis(1500)).await;
    assert!(events.iter().any(down), "{events:?}");
}
