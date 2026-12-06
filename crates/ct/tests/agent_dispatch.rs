//! Tier dispatch (`CTAGENT` / `CTNEEDPROBE`), handshake/fallback matrix and a local
//! `agent --auto` integration run through `LocalShTransport`.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use clustertop::config::NodeTier;
use clustertop::headless::{
    collect_once_with_intervals, text_line, to_terminal_json, OnceNodeResult, OnceTarget,
};
use clustertop::session::{
    connect_node, connect_node_with_timeout, run_node_session, Connection, NodeEvent, SessionConfig,
};
use clustertop::transport::{
    agent_prelude, spawn_agent_command, LocalShTransport, SpawnedAgent, SpawnedProbe, Transport,
};
use ct_proto::{
    encode_frame, AgentCaps, AgentRelease, DownReason, FallbackReason, Msg, NodeId, NodeState,
    Reject, RejectReason, Tier, Welcome, PROTOCOL_VERSION,
};
use tokio::process::Command;
use tokio::sync::mpsc;

const BIN: &str = env!("CARGO_BIN_EXE_clustertop");

/// Runs the real prelude locally with `clustertop` replaced by `bin`.
#[derive(Clone)]
struct PreludeTransport {
    bin: String,
}

impl Transport for PreludeTransport {
    fn spawn_script(
        &self,
        node: &NodeId,
        script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
        LocalShTransport.spawn_script(node, script, interval_secs)
    }

    fn spawn_agent(&self, node: &NodeId, prelude: &str) -> io::Result<SpawnedAgent> {
        LocalShTransport.spawn_agent(node, &prelude.replace("clustertop", &self.bin))
    }
}

/// Runs an arbitrary shell script instead of the prelude (a scripted fake agent).
#[derive(Clone)]
struct FakeAgentTransport {
    script: String,
}

impl Transport for FakeAgentTransport {
    fn spawn_script(
        &self,
        node: &NodeId,
        script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
        LocalShTransport.spawn_script(node, script, interval_secs)
    }

    fn spawn_agent(&self, _node: &NodeId, _prelude: &str) -> io::Result<SpawnedAgent> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &self.script]);
        spawn_agent_command(cmd)
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("agent_dispatch");
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir.join(name)
}

fn frames_file(name: &str, msgs: &[Msg]) -> PathBuf {
    let mut bytes = Vec::new();
    for m in msgs {
        bytes.extend_from_slice(&encode_frame(m).expect("encode"));
    }
    let path = scratch(name);
    std::fs::write(&path, bytes).expect("write frames");
    path
}

fn cfg(tier: NodeTier) -> SessionConfig {
    SessionConfig::new(0.2).with_tier(tier)
}

fn node() -> NodeId {
    NodeId::new("node-a")
}

/// Connects and returns `(probe_fallback, was_agent)`.
async fn connect_kind<T: Transport>(t: &T, tier: NodeTier) -> Result<Kind, DownReason> {
    match connect_node(t, &node(), cfg(tier)).await? {
        Connection::Probe {
            mut probe,
            fallback,
        } => {
            let first = tokio::time::timeout(Duration::from_secs(5), probe.next_line())
                .await
                .expect("probe header in time")
                .expect("read")
                .unwrap_or_default();
            assert_eq!(first, "CTPROBE 1", "probe must start with its own header");
            Ok(Kind::Probe(fallback))
        }
        Connection::Agent { tier, caps, .. } => Ok(Kind::Agent(tier, caps)),
    }
}

#[derive(Debug)]
enum Kind {
    Probe(Option<FallbackReason>),
    Agent(Tier, AgentCaps),
}

fn fake(script: &str) -> FakeAgentTransport {
    FakeAgentTransport {
        script: script.to_owned(),
    }
}

#[tokio::test]
async fn prelude_has_no_single_quotes_and_forces_tiers() {
    assert!(!agent_prelude(None).contains('\''));
    assert!(agent_prelude(None).contains(".cargo/bin"));
    assert!(agent_prelude(Some(2)).contains("agent --auto --tier 2"));
    assert!(!agent_prelude(None).contains("--tier"));
}

#[tokio::test]
async fn missing_binary_dispatches_to_the_tier0_probe_on_the_same_connection() {
    let t = PreludeTransport {
        bin: "ct-absent-binary".to_owned(),
    };
    let kind = connect_kind(&t, NodeTier::Auto).await.expect("connect");
    assert!(matches!(kind, Kind::Probe(None)), "{kind:?}");
}

#[tokio::test]
async fn installed_binary_is_a_tier1_agent() {
    let t = PreludeTransport {
        bin: BIN.to_owned(),
    };
    let kind = connect_kind(&t, NodeTier::Auto).await.expect("connect");
    assert!(
        matches!(kind, Kind::Agent(Tier::Tier1, caps) if !caps.privileged),
        "{kind:?}"
    );
    let kind = connect_kind(&t, NodeTier::Tier1).await.expect("connect");
    assert!(matches!(kind, Kind::Agent(Tier::Tier1, _)), "{kind:?}");
}

#[tokio::test]
async fn tier0_preference_never_touches_the_agent() {
    // The fake agent would fail the connection if it were started.
    let kind = connect_kind(&fake("exit 9"), NodeTier::Tier0)
        .await
        .expect("connect");
    assert!(matches!(kind, Kind::Probe(None)), "{kind:?}");
}

#[tokio::test]
async fn transport_without_agent_support_uses_tier0() {
    struct NoAgent;
    impl Transport for NoAgent {
        fn spawn_script(
            &self,
            node: &NodeId,
            script: &str,
            interval_secs: f64,
        ) -> io::Result<SpawnedProbe> {
            LocalShTransport.spawn_script(node, script, interval_secs)
        }
    }
    let kind = connect_kind(&NoAgent, NodeTier::Auto)
        .await
        .expect("connect");
    assert!(matches!(kind, Kind::Probe(None)), "{kind:?}");
}

#[tokio::test]
async fn banner_lines_before_the_marker_are_skipped() {
    let kind = connect_kind(
        &fake("echo welcome; echo to node-a; echo CTNEEDPROBE; exec sh -s"),
        NodeTier::Auto,
    )
    .await
    .expect("connect");
    assert!(matches!(kind, Kind::Probe(None)), "{kind:?}");
}

#[tokio::test]
async fn endless_noise_is_an_error() {
    let res = connect_kind(&fake("while :; do echo noise; done"), NodeTier::Auto).await;
    assert!(matches!(res, Err(DownReason::Other(_))), "{res:?}");
}

#[tokio::test]
async fn ssh_failure_before_dispatch_is_classified() {
    let res = connect_kind(
        &fake("echo 'node-a: Permission denied (publickey).' >&2; exit 255"),
        NodeTier::Auto,
    )
    .await;
    assert!(matches!(res, Err(DownReason::AuthFailed)), "{res:?}");
}

fn welcome(proto: u32) -> Msg {
    Msg::Welcome(Welcome {
        proto,
        agent_version: "fake".to_owned(),
        caps: AgentCaps {
            processes: false,
            cgroups: false,
            privileged: true,
        },
    })
}

fn no_common(agent_min: u32, agent_max: u32) -> Msg {
    Msg::Reject(Reject {
        reason: RejectReason::NoCommonVersion {
            agent_min,
            agent_max,
        },
    })
}

/// Handshake/fallback matrix against scripted agents.
#[tokio::test]
async fn fallback_matrix() {
    let welcome_ok = frames_file("welcome_ok.bin", &[welcome(1)]);
    let welcome_future = frames_file("welcome_future.bin", &[welcome(9)]);
    let reject_new = frames_file("reject_new.bin", &[no_common(5, 6)]);
    let reject_too_new_3 = frames_file("reject_too_new_3.bin", &[no_common(3, 3)]);
    let reject_old = frames_file("reject_old.bin", &[no_common(0, 0)]);
    let reject_full = frames_file(
        "reject_full.bin",
        &[Msg::Reject(Reject {
            reason: RejectReason::TooManyClients,
        })],
    );
    let garbage = scratch("garbage.bin");
    std::fs::write(&garbage, [0xff_u8; 64]).expect("garbage");

    let serve = |line: &str, file: &PathBuf| {
        format!(
            "printf '{line}\\n'; cat '{}'; exec sleep 30",
            file.display()
        )
    };

    // (name, script, expected)
    let cases: Vec<(&str, String, Option<FallbackReason>)> = vec![
        // Agent is fine: handled separately below (asserts Kind::Agent).
        (
            "agent max below client min",
            "printf 'CTAGENT 1 0\\n'; exec sleep 30".to_owned(),
            Some(FallbackReason::AgentTooOld),
        ),
        (
            "welcome above client max",
            serve("CTAGENT 1 9", &welcome_future),
            Some(FallbackReason::AgentTooNew),
        ),
        (
            "agent min above client max",
            serve("CTAGENT 2 6", &reject_new),
            Some(FallbackReason::AgentTooNew),
        ),
        (
            "agent too new",
            serve("CTAGENT 1 3", &reject_too_new_3),
            Some(FallbackReason::AgentTooNew),
        ),
        (
            "agent max below client min after handshake",
            serve("CTAGENT 1 1", &reject_old),
            Some(FallbackReason::AgentTooOld),
        ),
        (
            "other reject",
            serve("CTAGENT 2 1", &reject_full),
            Some(FallbackReason::Rejected("TooManyClients".to_owned())),
        ),
        (
            "garbage frames",
            serve("CTAGENT 1 1", &garbage),
            Some(FallbackReason::Garbled(String::new())),
        ),
        (
            "agent exits during handshake",
            "printf 'CTAGENT 1 1\\n'".to_owned(),
            Some(FallbackReason::Garbled(String::new())),
        ),
    ];
    for (name, script, want) in cases {
        let kind = connect_kind(&fake(&script), NodeTier::Auto)
            .await
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let Kind::Probe(Some(got)) = kind else {
            panic!("{name}: expected probe fallback, got {kind:?}");
        };
        let same = match (&got, &want.expect("fallback case")) {
            (FallbackReason::Rejected(a), FallbackReason::Rejected(b)) => a == b,
            (FallbackReason::Garbled(_), FallbackReason::Garbled(_)) => true,
            (a, b) => a == b,
        };
        assert!(same, "{name}: got {got:?}");
    }

    // A good scripted agent is accepted and carries its tier and caps.
    let kind = connect_kind(&fake(&serve("CTAGENT 2 1", &welcome_ok)), NodeTier::Auto)
        .await
        .expect("connect");
    assert!(
        matches!(kind, Kind::Agent(Tier::Tier2, caps) if caps.privileged),
        "{kind:?}"
    );
}

#[tokio::test]
async fn probe_text_is_never_sent_to_an_agent() {
    let reply = frames_file("reject_for_stdin.bin", &[no_common(5, 6)]);
    let captured = scratch("agent_stdin.bin");
    let _ = std::fs::remove_file(&captured);
    let script = format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}'; exec cat > '{}'",
        reply.display(),
        captured.display()
    );
    let kind = connect_kind(&fake(&script), NodeTier::Auto)
        .await
        .expect("connect");
    assert!(matches!(
        kind,
        Kind::Probe(Some(FallbackReason::AgentTooNew))
    ));
    let bytes = std::fs::read(&captured).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("CT_INTERVAL"), "probe preamble leaked");
    assert!(!text.contains("CTPROBE"), "probe script leaked");
    assert!(!text.contains("/proc"), "probe script leaked");
}

async fn first_sample(tier: NodeTier, t: impl Transport + 'static) -> (Vec<NodeState>, bool) {
    let (tx, mut rx) = mpsc::channel(32);
    let handle = tokio::spawn(run_node_session(node(), t, cfg(tier), tx));
    let mut states = Vec::new();
    let got = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(ev) = rx.recv().await {
            match ev {
                NodeEvent::StateChanged { state, .. } => states.push(state),
                NodeEvent::Sample { sample, .. } => return sample.mem.is_some(),
                _ => {}
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    handle.abort();
    (states, got)
}

#[tokio::test]
async fn session_streams_tier1_samples_from_the_local_agent() {
    let (states, got) = first_sample(
        NodeTier::Auto,
        PreludeTransport {
            bin: BIN.to_owned(),
        },
    )
    .await;
    assert!(got, "no sample; states: {states:?}");
    assert!(
        states.contains(&NodeState::Up { tier: Tier::Tier1 }),
        "{states:?}"
    );
    assert!(
        !states.contains(&NodeState::Up { tier: Tier::Tier0 }),
        "{states:?}"
    );
}

#[tokio::test]
async fn session_falls_back_to_tier0_without_the_binary() {
    let (states, got) = first_sample(
        NodeTier::Auto,
        PreludeTransport {
            bin: "ct-absent-binary".to_owned(),
        },
    )
    .await;
    assert!(got, "no sample; states: {states:?}");
    assert!(
        states.contains(&NodeState::Up { tier: Tier::Tier0 }),
        "{states:?}"
    );
}

#[tokio::test]
async fn forced_tier2_without_a_socket_is_down_not_silently_tier0() {
    // `agent --auto --tier 2` exits non-zero before printing the marker.
    let t = PreludeTransport {
        bin: BIN.to_owned(),
    };
    let res = connect_kind(&t, NodeTier::Tier2).await;
    assert!(res.is_err(), "{res:?}");
}

#[tokio::test]
async fn old_binary_without_auto_falls_back_to_tier0_in_auto_mode() {
    let t = fake("echo 'error: unexpected argument --auto' >&2; exit 2");
    let kind = connect_kind(&t, NodeTier::Auto)
        .await
        .expect("should fall back to Tier 0");
    assert!(
        matches!(kind, Kind::Probe(Some(FallbackReason::AgentTooOld))),
        "{kind:?}"
    );
}

#[tokio::test]
async fn missing_dispatch_marker_timeout_falls_back_to_tier0_in_auto_mode() {
    let t = fake("exec sleep 30");
    let conn =
        connect_node_with_timeout(&t, &node(), cfg(NodeTier::Auto), Duration::from_millis(80))
            .await
            .expect("should fall back to Tier 0 on dispatch timeout");
    assert!(
        matches!(
            conn,
            Connection::Probe {
                fallback: Some(FallbackReason::Garbled(_)),
                ..
            }
        ),
        "expected Tier 0 probe fallback"
    );
}

#[tokio::test]
async fn stalled_agent_triggers_reconnect() {
    let welcome_ok = frames_file("stalled_welcome.bin", &[welcome(1)]);
    let script = format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}'; exec sleep 30",
        welcome_ok.display()
    );
    let (tx, mut rx) = mpsc::channel(32);
    let mut conf = SessionConfig::new(0.05).with_tier(NodeTier::Auto);
    conf.stale_multiplier = 1.0;
    conf.max_backoff_secs = 1;
    let handle = tokio::spawn(run_node_session(node(), fake(&script), conf, tx));
    let mut states = Vec::new();
    let reconnected = tokio::time::timeout(Duration::from_secs(5), async {
        let mut saw_down = false;
        while let Some(ev) = rx.recv().await {
            if let NodeEvent::StateChanged { state, .. } = ev {
                if matches!(state, NodeState::Down { .. }) {
                    saw_down = true;
                } else if saw_down && matches!(state, NodeState::Up { .. }) {
                    states.push(state);
                    return true;
                }
                states.push(state);
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    handle.abort();
    assert!(
        reconnected,
        "expected stalled agent to go Down and reconnect; states: {states:?}"
    );
    assert!(states.contains(&NodeState::Stale), "{states:?}");
}

async fn once(tier: NodeTier, t: impl Transport + Clone + 'static) -> OnceNodeResult {
    let targets = [OnceTarget {
        node: node(),
        interval_secs: 0.2,
        tier,
    }];
    collect_once_with_intervals(&targets, Duration::from_secs(15), |_| t.clone())
        .await
        .remove(0)
}

#[tokio::test]
async fn once_reports_the_agent_release_and_protocol() {
    let t = PreludeTransport {
        bin: BIN.to_owned(),
    };
    let result = once(NodeTier::Auto, t).await;
    let agent = result.agent.clone().expect("agent");
    assert_eq!(agent.release.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(agent.release.proto, PROTOCOL_VERSION);
    assert!(!agent.differs_from_client);
    assert!(text_line(&result).contains(&format!("agent={}", env!("CARGO_PKG_VERSION"))));
}

#[tokio::test]
async fn once_reports_no_agent_on_tier0() {
    let t = PreludeTransport {
        bin: "ct-absent-binary".to_owned(),
    };
    let result = once(NodeTier::Auto, t).await;
    assert!(result.sample.is_some(), "{result:?}");
    assert_eq!(result.agent, None);
    let json = to_terminal_json(&[result]).expect("json");
    assert!(json.contains("\"agent\": null"), "{json}");
}

#[tokio::test]
async fn once_forgets_the_agent_of_a_node_that_went_down() {
    let welcome_ok = frames_file("once_down_welcome.bin", &[welcome(1)]);
    let t = fake(&format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}'; sleep 1",
        welcome_ok.display()
    ));
    let result = once(NodeTier::Auto, t).await;
    assert!(matches!(result.state, NodeState::Down { .. }), "{result:?}");
    assert_eq!(result.agent, None);
}

#[tokio::test]
async fn session_announces_the_agent_before_up_and_only_for_agent_connections() {
    let welcome_ok = frames_file("announce_welcome.bin", &[welcome(1)]);
    let agent = format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}'; exec sleep 30",
        welcome_ok.display()
    );
    // (script, expected announcement)
    let cases = [
        (
            agent,
            Some(AgentRelease {
                version: "fake".to_owned(),
                proto: 1,
            }),
        ),
        // A refused agent falls back to the probe and announces nothing.
        ("printf 'CTAGENT 1 0\\n'; exec sleep 30".to_owned(), None),
    ];
    for (script, want) in cases {
        let (tx, mut rx) = mpsc::channel(32);
        let handle = tokio::spawn(run_node_session(
            node(),
            fake(&script),
            cfg(NodeTier::Auto),
            tx,
        ));
        let mut announced = None;
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(ev) = rx.recv().await {
                match ev {
                    NodeEvent::AgentConnected { agent, .. } => announced = Some(agent),
                    NodeEvent::StateChanged {
                        state: NodeState::Up { .. },
                        ..
                    } => break,
                    _ => {}
                }
            }
        })
        .await
        .expect("up in time");
        handle.abort();
        assert_eq!(announced, want, "{script}");
    }
}

fn welcome_with_scans(proto: u32) -> Msg {
    Msg::Welcome(Welcome {
        proto,
        agent_version: "fake".to_owned(),
        caps: AgentCaps {
            processes: true,
            cgroups: true,
            privileged: false,
        },
    })
}

#[tokio::test]
async fn protocol_1_and_2_scan_events() {
    use clustertop::scan_route::ScanHub;
    use clustertop::session::{ManagedNodeSpec, SessionManager};
    use ct_proto::{CgroupId, CgroupKind, CgroupNet, CgroupSample, ProcessSample};
    use tokio::sync::watch;

    let sample_proc = || ProcessSample {
        pid: 42,
        ppid: 1,
        uid: 1000,
        user: "u".to_owned(),
        cpu_pct: 1.0,
        mem_bytes: 1024,
        state: 'S',
        command: "app".to_owned(),
        cgroup: None,
    };
    let sample_cg = || CgroupSample {
        id: CgroupId::new("/system.slice/app.service"),
        kind: CgroupKind::SystemdUnit,
        name: "app.service".to_owned(),
        runtime_id: None,
        parent: None,
        cpu_pct: 0.0,
        mem_bytes: 1024,
        mem_anon_bytes: 512,
        mem_file_bytes: 512,
        io_read_bytes_per_sec: 0.0,
        io_write_bytes_per_sec: 0.0,
        pids: 1,
        net: CgroupNet::Host,
    };

    let run_scans = |script: String| async move {
        let (tx, mut rx) = mpsc::channel(32);
        let (_ptx, prx) = watch::channel(true);
        let (_ctx, crx) = watch::channel(true);
        let mut manager = SessionManager::with_scan_hub(ScanHub::new(prx, crx));
        let transport = fake(&script);
        let spec = ManagedNodeSpec {
            id: node(),
            host: "localhost".to_owned(),
            interval_secs: 0.2,
            tier: NodeTier::Tier1,
        };
        manager.reconcile(&[spec], move |_| transport.clone(), &tx);
        let (mut got_p, mut got_c) = (None, None);
        tokio::time::timeout(Duration::from_secs(10), async {
            while got_p.is_none() || got_c.is_none() {
                match rx.recv().await {
                    Some(NodeEvent::Processes { omitted, .. }) => got_p = Some(omitted),
                    Some(NodeEvent::Cgroups {
                        omitted, no_rates, ..
                    }) => got_c = Some((omitted, no_rates)),
                    Some(_) => {}
                    None => break,
                }
            }
        })
        .await
        .expect("scan events");
        manager.reconcile(&[], |_| fake(""), &tx);
        (got_p, got_c)
    };

    // 1) New client + old (v1) agent: v1 lists arrive with omitted=0 and empty no_rates.
    let v1_file = frames_file(
        "proto_v1_scans.bin",
        &[
            welcome_with_scans(1),
            Msg::Processes(vec![sample_proc()]),
            Msg::Cgroups(vec![sample_cg()]),
        ],
    );
    let v1_script = format!(
        "printf 'CTAGENT 1 1\\n'; cat '{}'; exec sleep 30",
        v1_file.display()
    );
    assert_eq!(run_scans(v1_script).await, (Some(0), Some((0, vec![]))));

    // 2) New client + new (v2) agent: omitted and filtered no_rates arrive in NodeEvent.
    let v2_file = frames_file(
        "proto_v2_scans.bin",
        &[
            welcome_with_scans(2),
            Msg::ProcessList {
                processes: vec![sample_proc()],
                omitted: 7,
            },
            Msg::CgroupList {
                cgroups: vec![sample_cg()],
                omitted: 9,
                no_rates: vec![0, 99],
            },
        ],
    );
    let v2_script = format!(
        "printf 'CTAGENT 1 2\\n'; cat '{}'; exec sleep 30",
        v2_file.display()
    );
    assert_eq!(run_scans(v2_script).await, (Some(7), Some((9, vec![0]))));
}

#[tokio::test]
async fn protocol_version_mismatch_on_wire_ends_session() {
    let v2_on_v1 = frames_file(
        "mismatch_v2_on_v1.bin",
        &[
            welcome_with_scans(1),
            Msg::ProcessList {
                processes: vec![],
                omitted: 0,
            },
        ],
    );
    let v1_on_v2 = frames_file(
        "mismatch_v1_on_v2.bin",
        &[welcome_with_scans(2), Msg::Processes(vec![])],
    );
    for (label, line, file) in [
        ("v2 on v1", "CTAGENT 1 1", &v2_on_v1),
        ("v1 on v2", "CTAGENT 1 2", &v1_on_v2),
    ] {
        let script = format!(
            "printf '{line}\\n'; cat '{}'; exec sleep 30",
            file.display()
        );
        let (tx, mut rx) = mpsc::channel(32);
        let handle = tokio::spawn(run_node_session(
            node(),
            fake(&script),
            cfg(NodeTier::Tier1),
            tx,
        ));
        let down = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(ev) = rx.recv().await {
                if let NodeEvent::StateChanged {
                    state: NodeState::Down { reason, .. },
                    ..
                } = ev
                {
                    return Some(reason);
                }
            }
            None
        })
        .await
        .expect(label);
        handle.abort();
        assert!(
            matches!(down, Some(DownReason::Other(ref s)) if s.contains("not valid in protocol version")),
            "{label}: expected protocol decode error, got {down:?}"
        );
    }
}
