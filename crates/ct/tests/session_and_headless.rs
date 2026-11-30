//! Integration tests for `LocalShTransport`, session framing/state machine, and `collect_once`.

use std::io;
use std::time::Duration;

use clustertop::headless::{all_succeeded, collect_once};
use clustertop::session::{run_node_session, NodeEvent, SessionConfig};
use clustertop::transport::{spawn_command, LocalShTransport, SpawnedProbe, Transport};
use ct_proto::{DownReason, NodeId, NodeState, Tier};
use tokio::process::Command;
use tokio::sync::mpsc;

#[derive(Clone)]
struct InlineShTransport {
    script: &'static str,
}

impl Transport for InlineShTransport {
    fn spawn_script(
        &self,
        _node: &NodeId,
        _script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", self.script]);
        spawn_command(cmd, interval_secs)
    }
}

#[tokio::test]
async fn local_sh_transport_collects_real_proc_sample() {
    let nodes = vec![NodeId::new("node-a")];
    let results = collect_once(&nodes, 0.05, Duration::from_secs(5), |_| LocalShTransport).await;

    assert_eq!(results.len(), 1);
    assert!(all_succeeded(&results), "unexpected result: {results:?}");
    assert_eq!(results[0].state, NodeState::Up { tier: Tier::Tier0 });

    let sample = results[0].sample.as_ref().expect("sample");
    assert!(sample.uptime_secs > 0.0);
    assert!(sample.cpu.is_some());
    assert!(sample.mem.is_some());
}

#[tokio::test]
async fn session_detects_reboot_and_resets_baseline() {
    let script = r"
printf 'CTPROBE 1\n'
printf '@T 100.0 10.0\n==> /proc/uptime <==\n100.0 10.0\n==> /proc/loadavg <==\n0.10 0.10 0.10 1/100 1\n@E\n'
printf '@T 102.0 11.0\n==> /proc/uptime <==\n102.0 11.0\n==> /proc/loadavg <==\n0.20 0.10 0.10 1/100 2\n@E\n'
printf '@T 5.0 1.0\n==> /proc/uptime <==\n5.0 1.0\n==> /proc/loadavg <==\n0.30 0.10 0.10 1/100 3\n@E\n'
sleep 2
";

    let (tx, mut rx) = mpsc::channel(16);
    let node = NodeId::new("node-a");
    let handle = tokio::spawn(run_node_session(
        node,
        InlineShTransport { script },
        SessionConfig::new(0.5),
        tx,
    ));

    let mut samples = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while samples.len() < 2 {
        let ev = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        if let NodeEvent::Sample { sample, .. } = ev {
            samples.push(sample);
        }
    }

    handle.abort();

    assert!(!samples[0].rebooted);
    assert!((samples[0].interval_secs - 2.0).abs() < 1e-6);
    assert!(samples[1].rebooted);
    assert!(samples[1].interval_secs.abs() < 1e-6);
}

#[tokio::test]
async fn session_transitions_connecting_up_stale_up() {
    let script = r"
printf 'CTPROBE 1\n'
printf '@T 10.0 1.0\n==> /proc/uptime <==\n10.0 1.0\n@E\n'
sleep 0.35
printf '@T 10.4 1.1\n==> /proc/uptime <==\n10.4 1.1\n@E\n'
sleep 2
";

    let (tx, mut rx) = mpsc::channel(16);
    let node = NodeId::new("node-b");
    let mut cfg = SessionConfig::new(0.05);
    cfg.stale_multiplier = 3.0; // 150ms stale window

    let handle = tokio::spawn(run_node_session(
        node,
        InlineShTransport { script },
        cfg,
        tx,
    ));

    let mut states = Vec::new();
    let mut got_sample = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !got_sample {
        let ev = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match ev {
            NodeEvent::StateChanged { state, .. } => states.push(state),
            NodeEvent::Sample { .. } => got_sample = true,
            NodeEvent::Processes { .. }
            | NodeEvent::Cgroups { .. }
            | NodeEvent::TierFallback { .. }
            | NodeEvent::AgentConnected { .. } => {}
        }
    }

    handle.abort();

    assert_eq!(
        states,
        vec![
            NodeState::Connecting,
            NodeState::Up { tier: Tier::Tier0 },
            NodeState::Stale,
            NodeState::Up { tier: Tier::Tier0 },
        ]
    );
}

#[tokio::test]
async fn collect_once_reports_auth_failed_and_probe_error() {
    let nodes = vec![NodeId::new("node-a"), NodeId::new("node-b")];
    let results = collect_once(&nodes, 0.1, Duration::from_secs(3), |node| {
        if node.as_str() == "node-a" {
            InlineShTransport {
                script: "echo 'Permission denied (publickey).' >&2; exit 255",
            }
        } else {
            InlineShTransport {
                script: "printf 'CTPROBE 999\n'",
            }
        }
    })
    .await;

    assert!(!all_succeeded(&results));
    assert!(matches!(
        results[0].state,
        NodeState::Down {
            reason: DownReason::AuthFailed,
            ..
        }
    ));
    assert!(matches!(
        results[1].state,
        NodeState::Down {
            reason: DownReason::ProbeError(_),
            ..
        }
    ));
}

#[tokio::test]
async fn probe_error_kills_streaming_child_without_hanging() {
    let nodes = vec![NodeId::new("node-a")];
    let results = collect_once(&nodes, 0.1, Duration::from_secs(2), |_| InlineShTransport {
        script: "printf 'CTPROBE 999\n'; sleep 30",
    })
    .await;

    assert!(!all_succeeded(&results));
    assert!(matches!(
        results[0].state,
        NodeState::Down {
            reason: DownReason::ProbeError(_),
            ..
        }
    ));
}

#[tokio::test]
async fn collect_once_handles_duplicate_nodes_and_empty_input() {
    assert!(!all_succeeded(&[]));

    let nodes = vec![NodeId::new("node-a"), NodeId::new("node-a")];
    let results = collect_once(&nodes, 0.05, Duration::from_secs(5), |_| LocalShTransport).await;

    assert_eq!(results.len(), 2);
    assert!(all_succeeded(&results), "unexpected results: {results:?}");
    assert!(results[0].sample.is_some());
    assert!(results[1].sample.is_some());
}

#[tokio::test]
async fn proc_scan_manager_spawns_only_while_visible() {
    use clustertop::session::run_proc_scan_manager;
    use tokio::sync::watch;

    let (tx, mut rx) = mpsc::channel(16);
    let (vis_tx, vis_rx) = watch::channel(false);
    let mgr = tokio::spawn(run_proc_scan_manager(
        vec![NodeId::new("node-a"), NodeId::new("node-a")],
        |_| LocalShTransport,
        SessionConfig::new(0.5),
        tx,
        vis_rx,
    ));

    // When hidden, no process events should arrive.
    assert!(
        tokio::time::timeout(Duration::from_millis(120), rx.recv())
            .await
            .is_err(),
        "expected no process events while hidden"
    );

    // Show processes: should receive NodeEvent::Processes for node-a.
    vis_tx.send(true).unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for process event")
        .expect("channel closed unexpectedly");
    match ev {
        NodeEvent::Processes {
            node, processes, ..
        } => {
            assert_eq!(node, NodeId::new("node-a"));
            assert!(!processes.is_empty(), "expected at least one local process");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Hide processes and drop sender: manager should exit cleanly without hanging.
    vis_tx.send(false).unwrap();
    drop(vis_tx);
    tokio::time::timeout(Duration::from_secs(2), mgr)
        .await
        .expect("proc scan manager did not exit cleanly")
        .expect("proc scan manager task panicked");
}

#[tokio::test]
async fn cgroup_scan_manager_spawns_only_while_visible() {
    use clustertop::session::run_cgroup_scan_manager;
    use tokio::sync::watch;

    let (tx, mut rx) = mpsc::channel(16);
    let (vis_tx, vis_rx) = watch::channel(false);
    let mgr = tokio::spawn(run_cgroup_scan_manager(
        vec![NodeId::new("node-a"), NodeId::new("node-a")],
        |_| LocalShTransport,
        SessionConfig::new(0.5),
        tx,
        vis_rx,
    ));

    // When hidden, no cgroup events should arrive.
    assert!(
        tokio::time::timeout(Duration::from_millis(120), rx.recv())
            .await
            .is_err(),
        "expected no cgroup events while hidden"
    );

    // Show cgroups: should receive NodeEvent::Cgroups for node-a.
    vis_tx.send(true).unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for cgroup event")
        .expect("channel closed unexpectedly");
    match ev {
        NodeEvent::Cgroups { node, .. } => {
            assert_eq!(node, NodeId::new("node-a"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Hide cgroups and drop sender: manager should exit cleanly without hanging.
    vis_tx.send(false).unwrap();
    drop(vis_tx);
    tokio::time::timeout(Duration::from_secs(2), mgr)
        .await
        .expect("cgroup scan manager did not exit cleanly")
        .expect("cgroup scan manager task panicked");
}

#[tokio::test]
async fn session_manager_reconciles_add_remove_and_modified_specs() {
    use clustertop::config::NodeTier;
    use clustertop::session::{ManagedNodeSpec, SessionManager};

    let (tx, _rx) = mpsc::channel(32);
    let mut manager = SessionManager::new();

    let spec_a = ManagedNodeSpec {
        id: NodeId::new("node-a"),
        host: "node-a".to_owned(),
        interval_secs: 2.0,
        tier: NodeTier::Auto,
    };
    let spec_b = ManagedNodeSpec {
        id: NodeId::new("node-b"),
        host: "node-b".to_owned(),
        interval_secs: 2.0,
        tier: NodeTier::Auto,
    };

    manager.reconcile(&[spec_a.clone(), spec_b.clone()], |_| LocalShTransport, &tx);
    assert_eq!(manager.active_count(), 2);
    assert!(manager.contains(&NodeId::new("node-a")));
    assert!(manager.contains(&NodeId::new("node-b")));

    // Update node-a interval and tier, remove node-b, add node-c.
    let spec_a_updated = ManagedNodeSpec {
        id: NodeId::new("node-a"),
        host: "node-a".to_owned(),
        interval_secs: 5.0,
        tier: NodeTier::Tier0,
    };
    let spec_c = ManagedNodeSpec {
        id: NodeId::new("node-c"),
        host: "node-c".to_owned(),
        interval_secs: 2.0,
        tier: NodeTier::Auto,
    };
    manager.reconcile(&[spec_a_updated.clone(), spec_c], |_| LocalShTransport, &tx);
    assert_eq!(manager.active_count(), 2);
    assert!(!manager.contains(&NodeId::new("node-b")));
    assert!(manager.contains(&NodeId::new("node-c")));
    assert_eq!(
        manager.spec_for(&NodeId::new("node-a")),
        Some(&spec_a_updated)
    );

    manager.abort_all();
    assert_eq!(manager.active_count(), 0);
}

#[tokio::test]
async fn dynamic_proc_and_cgroup_scan_managers_track_node_list_updates() {
    use clustertop::session::{
        run_cgroup_scan_manager_dynamic, run_proc_scan_manager_dynamic, ScanTarget,
    };
    use tokio::sync::watch;

    let (tx, mut rx) = mpsc::channel(32);
    let (vis_tx, vis_rx) = watch::channel(true);
    let (targets_tx, targets_rx) = watch::channel(vec![ScanTarget {
        id: NodeId::new("node-a"),
        host: "localhost".to_owned(),
        interval_secs: 0.5,
    }]);

    let proc_mgr = tokio::spawn(run_proc_scan_manager_dynamic(
        targets_rx.clone(),
        |_| LocalShTransport,
        tx.clone(),
        vis_rx.clone(),
    ));
    let cgroup_mgr = tokio::spawn(run_cgroup_scan_manager_dynamic(
        targets_rx,
        |_| LocalShTransport,
        tx,
        vis_rx,
    ));

    // Wait for initial node-a event.
    let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for initial node-a scan event")
        .expect("channel closed");
    match &ev {
        NodeEvent::Processes { node, .. } | NodeEvent::Cgroups { node, .. } => {
            assert_eq!(node, &NodeId::new("node-a"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Dynamically switch target list to node-b.
    targets_tx
        .send(vec![ScanTarget {
            id: NodeId::new("node-b"),
            host: "localhost".to_owned(),
            interval_secs: 0.5,
        }])
        .unwrap();

    // Expect an event from node-b within 5s.
    let mut saw_node_b = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
            match ev {
                NodeEvent::Processes { node, .. } | NodeEvent::Cgroups { node, .. }
                    if node == NodeId::new("node-b") =>
                {
                    saw_node_b = true;
                    break;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_node_b,
        "expected scan manager to emit events for newly added node-b"
    );

    drop(vis_tx);
    drop(targets_tx);
    tokio::time::timeout(Duration::from_secs(2), proc_mgr)
        .await
        .expect("proc scan manager did not exit cleanly")
        .expect("proc scan manager panicked");
    tokio::time::timeout(Duration::from_secs(2), cgroup_mgr)
        .await
        .expect("cgroup scan manager did not exit cleanly")
        .expect("cgroup scan manager panicked");
}
