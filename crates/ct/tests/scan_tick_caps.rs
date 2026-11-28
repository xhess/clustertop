//! An over-cap scan tick is truncated instead of ending the scan session (#0020).

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use clustertop::session::{
    run_cgroup_scan_manager, run_proc_scan_manager, NodeEvent, SessionConfig,
};
use clustertop::transport::{spawn_command, SpawnedProbe, Transport};
use ct_proto::{NodeId, ProcessSample};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

/// Prints a prepared probe stream and then stays connected.
#[derive(Clone)]
struct FileTransport(PathBuf);

impl Transport for FileTransport {
    fn spawn_script(
        &self,
        _node: &NodeId,
        _script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "cat \"$1\"; exec sleep 30", "sh"])
            .arg(&self.0);
        spawn_command(cmd, interval_secs)
    }
}

/// A tick of `count` processes of user 1000 with command lines of 256 invalid UTF-8
/// bytes, then one of root, in the section order of the real probe (all `P` lines before
/// all `C` lines).
fn hostile_tick(count: u32) -> Vec<u8> {
    let stat = |uid: u32, pid: u32| {
        format!("P {uid}\t{pid} (app) S 1 1 1 0 -1 0 0 0 0 0 5 5 0 0 20 0 1 0 100 1000 10 0\n")
    };
    let mut out = b"CTPROCPROBE 2\n@T 10.0 100 4096\n".to_vec();
    for pid in 1..=count {
        out.extend_from_slice(stat(1000, pid).as_bytes());
    }
    out.extend_from_slice(stat(0, count + 1).as_bytes());
    for pid in 1..=count {
        out.extend_from_slice(format!("C {pid}\t").as_bytes());
        out.extend_from_slice(&[0xff; 256]);
        out.push(b'\n');
    }
    out.extend_from_slice(format!("C {}\t/usr/sbin/daemon\n@E\n", count + 1).as_bytes());
    out
}

/// The first event the scan managers deliver for `stream`.
async fn first_event(name: &str, stream: &[u8], cgroups: bool) -> NodeEvent {
    let path = std::env::temp_dir().join(format!("ct-cap-{}-{name}", std::process::id()));
    fs::write(&path, stream).expect("write stream");
    let (tx, mut rx) = mpsc::channel(16);
    let (_visible_tx, visible_rx) = watch::channel(true);
    let file = path.clone();
    let nodes = vec![NodeId::new("node-a")];
    let make = move |_: &NodeId| FileTransport(file.clone());
    let config = SessionConfig::new(30.0);
    let manager = if cgroups {
        tokio::spawn(run_cgroup_scan_manager(nodes, make, config, tx, visible_rx))
    } else {
        tokio::spawn(run_proc_scan_manager(nodes, make, config, tx, visible_rx))
    };
    let event = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await;
    manager.abort();
    let _ = fs::remove_file(path);
    event.expect("no scan result arrived").expect("closed")
}

async fn process_list(name: &str, count: u32) -> (Vec<ProcessSample>, usize) {
    match first_event(name, &hostile_tick(count), false).await {
        NodeEvent::Processes {
            processes, omitted, ..
        } => (processes, omitted),
        other => panic!("unexpected event: {other:?}"),
    }
}

/// 3000 such command lines are over the former 2 MiB cap, which ended the session.
#[tokio::test]
async fn long_command_lines_do_not_lose_processes() {
    let (processes, omitted) = process_list("long", 3000).await;
    assert_eq!((processes.len(), omitted), (3001, 0));
    assert_eq!(processes[3000].command, "/usr/sbin/daemon");
}

#[tokio::test]
async fn over_cap_process_list_is_truncated_and_counted() {
    let (processes, omitted) = process_list("flood", 40_000).await;
    assert!(omitted > 0);
    assert_eq!(processes.len() + omitted, 40_001);
    let last = processes.last().expect("processes");
    assert_eq!((last.uid, last.command.as_str()), (0, "/usr/sbin/daemon"));
}

#[tokio::test]
async fn over_cap_cgroup_list_is_truncated_and_counted() {
    let count = 40_000;
    let mut stream = String::from("CTCGPROBE 1\n@T 10.0 1.0\n@F\n");
    for i in 0..count {
        let _ = writeln!(
            stream,
            "==> /sys/fs/cgroup/system.slice/s{i:05}.service/cpu.stat <==\nusage_usec 7\n"
        );
    }
    stream.push_str("@E\n");
    let (cgroups, omitted) = match first_event("cgroups", stream.as_bytes(), true).await {
        NodeEvent::Cgroups {
            cgroups, omitted, ..
        } => (cgroups, omitted),
        other => panic!("unexpected event: {other:?}"),
    };
    assert!(omitted > 0 && !cgroups.is_empty());
    assert_eq!(cgroups.len() + omitted, count);
}
