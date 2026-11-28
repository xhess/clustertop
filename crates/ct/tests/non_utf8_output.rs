//! Remote output that is not valid UTF-8 is replaced lossily and never ends a session (#0013).

use std::io;
use std::time::Duration;

use clustertop::session::{
    run_cgroup_scan_manager, run_node_session, run_proc_scan_manager, NodeEvent, SessionConfig,
};
use clustertop::transport::{spawn_command, SpawnedProbe, Transport};
use ct_proto::{NodeId, NodeState};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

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

/// First event `pick` accepts; panics if the session goes down or nothing arrives.
async fn first<T>(
    rx: &mut mpsc::Receiver<NodeEvent>,
    mut pick: impl FnMut(NodeEvent) -> Option<T>,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let ev = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        assert!(
            !matches!(
                ev,
                NodeEvent::StateChanged {
                    state: NodeState::Down { .. },
                    ..
                }
            ),
            "session went down: {ev:?}"
        );
        if let Some(found) = pick(ev) {
            return found;
        }
    }
}

#[tokio::test]
async fn metrics_session_replaces_non_utf8_interface_name() {
    let script = r"
printf 'CTPROBE 1\n'
for t in 10 12; do
    printf '@T %s.0 1.0\n==> /proc/uptime <==\n%s.0 1.0\n' $t $t
    printf '==> /proc/net/dev <==\n  veth\377: 1 1 0 0 0 0 0 0 1 1 0 0 0 0 0 0\n@E\n'
done
sleep 5
";
    let (tx, mut rx) = mpsc::channel(16);
    let handle = tokio::spawn(run_node_session(
        NodeId::new("node-a"),
        InlineShTransport { script },
        SessionConfig::new(2.0),
        tx,
    ));
    let sample = first(&mut rx, |ev| match ev {
        NodeEvent::Sample { sample, .. } => Some(sample),
        _ => None,
    })
    .await;
    handle.abort();
    assert_eq!(sample.net[0].name, "veth\u{fffd}");
}

#[tokio::test]
async fn process_scan_survives_command_line_cut_mid_character() {
    // `\303` is the first byte of a two-byte character, as `head -c 256` leaves it.
    let script = r"
printf 'CTPROCPROBE 1\n'
printf '@T 10.0 100 4096\n'
printf 'P 0\t42 (app) S 1 42 42 0 -1 0 0 0 0 0 5 5 0 0 20 0 1 0 100 1000 10 0\n'
printf '@C\n'
printf '==> /proc/42/cmdline <==\n/usr/bin/app caf\303\n@E\n'
sleep 5
";
    let (tx, mut rx) = mpsc::channel(16);
    let (_visible_tx, visible_rx) = watch::channel(true);
    let manager = tokio::spawn(run_proc_scan_manager(
        vec![NodeId::new("node-a")],
        move |_| InlineShTransport { script },
        SessionConfig::new(2.0),
        tx,
        visible_rx,
    ));
    let processes = first(&mut rx, |ev| match ev {
        NodeEvent::Processes { processes, .. } => Some(processes),
        _ => None,
    })
    .await;
    manager.abort();
    assert_eq!(processes[0].command, "/usr/bin/app caf\u{fffd}");
}

#[tokio::test]
async fn cgroup_scan_replaces_non_utf8_name() {
    // Unquoted header, as busybox `head` prints it.
    let script = r"
printf 'CTCGPROBE 1\n'
printf '@T 10.0 1.0\n@F\n'
printf '==> /sys/fs/cgroup/system.slice/a\377.service/cpu.stat <==\nusage_usec 7\n@E\n'
sleep 5
";
    let (tx, mut rx) = mpsc::channel(16);
    let (_visible_tx, visible_rx) = watch::channel(true);
    let manager = tokio::spawn(run_cgroup_scan_manager(
        vec![NodeId::new("node-a")],
        move |_| InlineShTransport { script },
        SessionConfig::new(2.0),
        tx,
        visible_rx,
    ));
    let cgroups = first(&mut rx, |ev| match ev {
        NodeEvent::Cgroups { cgroups, .. } => Some(cgroups),
        _ => None,
    })
    .await;
    manager.abort();
    assert_eq!(cgroups[0].id.as_str(), "/system.slice/a\u{fffd}.service");
}

#[tokio::test]
async fn overlong_line_is_rejected() {
    let transport = InlineShTransport {
        script: "head -c 2000000 /dev/zero; sleep 5",
    };
    let mut probe = transport
        .spawn_script(&NodeId::new("node-a"), "", 1.0)
        .expect("spawn");
    let result = tokio::time::timeout(Duration::from_secs(5), probe.next_line())
        .await
        .expect("an unterminated line must not be buffered without bound");
    assert_eq!(
        result.expect_err("error").kind(),
        io::ErrorKind::InvalidData
    );
}
