//! Tier 2: `agent --serve`, `--connect` bridge and `--auto` socket detection, end to end.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use clustertop::config::NodeTier;
use clustertop::session::{connect_node, run_node_session, Connection, NodeEvent, SessionConfig};
use clustertop::transport::{LocalShTransport, SpawnedAgent, SpawnedProbe, Transport};
use ct_proto::{NodeId, NodeState, Tier};
use tempfile::TempDir;
use tokio::sync::mpsc;

const BIN: &str = env!("CARGO_BIN_EXE_clustertop");

/// A socket path in a fresh temporary directory, removed when the guard drops. Not below
/// `CARGO_TARGET_TMPDIR`: long build directories exceed the unix socket path limit.
fn sock_path(name: &str) -> (TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix("ct-")
        .tempdir()
        .expect("temp dir");
    let p = dir.path().join(name);
    (dir, p)
}

struct Daemon(Child);

impl Daemon {
    fn start(path: &PathBuf) -> Self {
        let child = Command::new(BIN)
            .args(["agent", "--serve", "--socket"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn daemon");
        let daemon = Self(child);
        let end = Instant::now() + Duration::from_secs(5);
        while !path.exists() {
            assert!(Instant::now() < end, "socket never appeared");
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Real prelude, `clustertop` replaced by the test binary pointed at `socket`.
#[derive(Clone)]
struct SocketPreludeTransport {
    socket: PathBuf,
}

impl Transport for SocketPreludeTransport {
    fn spawn_script(
        &self,
        node: &NodeId,
        script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
        LocalShTransport.spawn_script(node, script, interval_secs)
    }

    fn spawn_agent(&self, node: &NodeId, prelude: &str) -> io::Result<SpawnedAgent> {
        // Substitute the binary first: the socket path may itself contain "clustertop".
        let with_bin = prelude.replace("clustertop", BIN);
        let with_socket = with_bin.replace(
            "agent --auto",
            &format!("agent --auto --socket {}", self.socket.display()),
        );
        LocalShTransport.spawn_agent(node, &with_socket)
    }
}

fn node() -> NodeId {
    NodeId::new("node-a")
}

async fn tier_of(socket: &Path, tier: NodeTier) -> Result<Tier, String> {
    let t = SocketPreludeTransport {
        socket: socket.to_path_buf(),
    };
    match connect_node(&t, &node(), SessionConfig::new(0.2).with_tier(tier)).await {
        Ok(Connection::Agent { tier, .. }) => Ok(tier),
        Ok(Connection::Probe { .. }) => Err("probe".to_owned()),
        Err(e) => Err(format!("{e:?}")),
    }
}

#[test]
fn serve_requires_a_socket_or_activation() {
    let out = Command::new(BIN)
        .args(["agent", "--serve"])
        .env_remove("LISTEN_FDS")
        .env_remove("LISTEN_PID")
        .output()
        .expect("run");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("LISTEN_FDS"));
}

#[test]
fn daemon_socket_has_mode_0660() {
    let (_dir, path) = sock_path("mode.sock");
    let _d = Daemon::start(&path);
    let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
    assert_eq!(mode & 0o7777, 0o660, "{mode:o}");
}

#[tokio::test]
async fn auto_prefers_the_daemon_socket() {
    let (_dir, path) = sock_path("auto.sock");
    let _d = Daemon::start(&path);
    assert_eq!(tier_of(&path, NodeTier::Auto).await, Ok(Tier::Tier2));
    assert_eq!(tier_of(&path, NodeTier::Tier2).await, Ok(Tier::Tier2));
    // Forcing tier 1 ignores the daemon.
    assert_eq!(tier_of(&path, NodeTier::Tier1).await, Ok(Tier::Tier1));
}

#[tokio::test]
async fn auto_without_a_daemon_serves_tier1_and_forced_tier2_fails() {
    let (_dir, path) = sock_path("absent.sock");
    assert_eq!(tier_of(&path, NodeTier::Auto).await, Ok(Tier::Tier1));
    assert!(tier_of(&path, NodeTier::Tier2).await.is_err());
}

#[tokio::test]
async fn session_streams_tier2_samples_through_the_bridge() {
    let (_dir, path) = sock_path("session.sock");
    let _d = Daemon::start(&path);
    let (tx, mut rx) = mpsc::channel(32);
    let handle = tokio::spawn(run_node_session(
        node(),
        SocketPreludeTransport { socket: path },
        SessionConfig::new(0.2).with_tier(NodeTier::Auto),
        tx,
    ));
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
    assert!(got, "no sample; {states:?}");
    assert!(
        states.contains(&NodeState::Up { tier: Tier::Tier2 }),
        "{states:?}"
    );
}

#[test]
fn connect_bridge_fails_cleanly_without_a_daemon() {
    let (_dir, path) = sock_path("none.sock");
    let out = Command::new(BIN)
        .args(["agent", "--connect", "--socket"])
        .arg(&path)
        .stdin(Stdio::null())
        .output()
        .expect("run");
    assert!(!out.status.success());
    assert_eq!(out.stdout.len(), 0);
}
