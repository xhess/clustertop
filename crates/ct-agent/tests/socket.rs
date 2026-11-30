//! Tier 2 socket daemon: permissions, multi-client, limits, idle exit.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use ct_agent::{
    bind_socket, listener_from_activation, serve, serve_connection_with_timeout, AgentInfo,
    ServeConfig, SocketInput, MAX_CLIENT_FRAME_BYTES, SOCKET_MODE,
};
use ct_proto::{
    encode_frame, FrameDecoder, Hello, Msg, RejectReason, Scans, Subscribe, PROTOCOL_VERSION,
};
use tempfile::TempDir;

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

struct Client {
    stream: UnixStream,
    dec: FrameDecoder,
}

impl Client {
    fn connect(path: &PathBuf) -> Self {
        let stream = UnixStream::connect(path).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .expect("timeout");
        Self {
            stream,
            dec: FrameDecoder::new(),
        }
    }

    fn send(&mut self, msg: &Msg) {
        self.stream
            .write_all(&encode_frame(msg).expect("encode"))
            .expect("send");
    }

    fn hello(&mut self) {
        self.send(&Msg::Hello(Hello {
            proto_min: 1,
            proto_max: PROTOCOL_VERSION,
            client_version: "test".to_owned(),
        }));
    }

    fn subscribe(&mut self, interval_ms: u32) {
        self.send(&Msg::Subscribe(Subscribe {
            interval_ms,
            scans: Scans::default(),
        }));
    }

    /// Next message within `wait`, or `None`.
    fn recv(&mut self, wait: Duration) -> Option<Msg> {
        let end = Instant::now() + wait;
        let mut buf = [0u8; 4096];
        loop {
            if let Some(m) = self.dec.next_msg().expect("decode") {
                return Some(m);
            }
            if Instant::now() >= end {
                return None;
            }
            match self.stream.read(&mut buf) {
                Ok(0) => return None,
                Ok(n) => self.dec.push(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => panic!("read: {e}"),
            }
        }
    }

    fn expect_sample(&mut self) {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Some(Msg::Sample(s)) = self.recv(Duration::from_millis(500)) {
                assert!(s.mem.is_some());
                return;
            }
        }
        panic!("no sample within 5s");
    }
}

fn spawn_server(
    listener: UnixListener,
    cfg: ServeConfig,
) -> thread::JoinHandle<std::io::Result<()>> {
    thread::spawn(move || serve(&listener, cfg))
}

#[test]
fn bound_socket_is_0660_and_leaves_no_temp_file() {
    let (_dir, path) = sock_path("mode.sock");
    let _l = bind_socket(&path).expect("bind");
    let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
    assert_eq!(mode & 0o7777, SOCKET_MODE, "mode {mode:o}");
    let leftovers: Vec<_> = std::fs::read_dir(path.parent().expect("dir"))
        .expect("ls")
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with(".mode.sock.") && name.ends_with(".tmp")
        })
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn bind_replaces_a_stale_socket_but_never_a_regular_file() {
    let (_dir, path) = sock_path("stale.sock");
    drop(bind_socket(&path).expect("first bind"));
    // The previous listener is gone; the socket file is stale.
    let _l = bind_socket(&path).expect("rebind over stale socket");

    let (_file_dir, file) = sock_path("regular.file");
    std::fs::write(&file, b"precious").expect("write");
    let err = bind_socket(&file).expect_err("must refuse");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&file).expect("read"), b"precious");
}

#[test]
fn no_activation_environment_means_no_listener() {
    assert!(listener_from_activation().expect("env").is_none());
}

#[test]
fn clients_get_independent_streams() {
    let (_dir, path) = sock_path("multi.sock");
    let server = spawn_server(
        bind_socket(&path).expect("bind"),
        ServeConfig {
            max_clients: 4,
            idle_exit: Duration::from_millis(400),
        },
    );

    let mut a = Client::connect(&path);
    let mut b = Client::connect(&path);
    a.hello();
    b.hello();
    a.subscribe(100);
    b.subscribe(150);
    assert!(matches!(a.recv(Duration::from_secs(2)), Some(Msg::Welcome(w)) if w.caps.privileged));
    assert!(matches!(
        b.recv(Duration::from_secs(2)),
        Some(Msg::Welcome(_))
    ));
    a.expect_sample();
    b.expect_sample();

    drop(a);
    b.expect_sample();
    drop(b);
    server
        .join()
        .expect("join")
        .expect("serve ends cleanly after idle");
}

#[test]
fn clients_beyond_the_limit_are_refused() {
    let (_dir, path) = sock_path("limit.sock");
    let server = spawn_server(
        bind_socket(&path).expect("bind"),
        ServeConfig {
            max_clients: 1,
            idle_exit: Duration::from_millis(400),
        },
    );
    let mut first = Client::connect(&path);
    first.hello();
    first.subscribe(100);
    assert!(matches!(
        first.recv(Duration::from_secs(2)),
        Some(Msg::Welcome(_))
    ));

    let mut second = Client::connect(&path);
    match second.recv(Duration::from_secs(2)) {
        Some(Msg::Reject(r)) => assert_eq!(r.reason, RejectReason::TooManyClients),
        other => panic!("expected TooManyClients, got {other:?}"),
    }
    // The first client is unaffected.
    first.expect_sample();

    drop(first);
    // A slot frees up after the first client left.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let mut again = Client::connect(&path);
        again.hello();
        if matches!(
            again.recv(Duration::from_millis(500)),
            Some(Msg::Welcome(_))
        ) {
            break;
        }
        assert!(Instant::now() < deadline, "slot never freed");
    }
    server.join().expect("join").expect("serve");
}

#[test]
fn daemon_exits_after_idle_with_no_clients() {
    let (_dir, path) = sock_path("idle.sock");
    let started = Instant::now();
    let server = spawn_server(
        bind_socket(&path).expect("bind"),
        ServeConfig {
            max_clients: 2,
            idle_exit: Duration::from_millis(300),
        },
    );
    server.join().expect("join").expect("serve");
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(300), "{took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
}

#[test]
fn a_protocol_violation_only_drops_that_client() {
    let (_dir, path) = sock_path("bad.sock");
    let server = spawn_server(
        bind_socket(&path).expect("bind"),
        ServeConfig {
            max_clients: 4,
            idle_exit: Duration::from_millis(400),
        },
    );
    let mut bad = Client::connect(&path);
    bad.stream
        .write_all(&0x4000_0000_u32.to_le_bytes())
        .expect("write");
    assert!(bad.recv(Duration::from_secs(1)).is_none());

    let mut good = Client::connect(&path);
    good.hello();
    good.subscribe(100);
    assert!(matches!(
        good.recv(Duration::from_secs(2)),
        Some(Msg::Welcome(_))
    ));
    good.expect_sample();
    drop(good);
    server.join().expect("join").expect("serve");
}

#[test]
fn bind_socket_refuses_live_daemon_socket() {
    let (_dir, path) = sock_path("live.sock");
    let _listener = bind_socket(&path).expect("first bind");
    let err = bind_socket(&path).expect_err("must refuse live socket");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
}

#[test]
fn oversized_client_frame_is_rejected() {
    let (server_stream, mut client_stream) = std::os::unix::net::UnixStream::pair().expect("pair");
    let too_big = u32::try_from(MAX_CLIENT_FRAME_BYTES + 1).expect("fits");
    client_stream
        .write_all(&too_big.to_le_bytes())
        .expect("write header");
    let mut input = SocketInput::new(server_stream);
    let mut out = Vec::new();
    let err = serve_connection_with_timeout(
        &mut input,
        &mut out,
        &AgentInfo::current(true),
        Duration::from_secs(2),
    )
    .expect_err("oversized client frame must fail");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn slowloris_handshake_hits_fixed_deadline() {
    let (server_stream, mut client_stream) = std::os::unix::net::UnixStream::pair().expect("pair");
    let writer = thread::spawn(move || {
        // Announce a 100-byte frame, then trickle 1 byte every 25ms so each individual
        // read finishes before 120ms, verifying the handshake deadline does not reset.
        if client_stream.write_all(&100_u32.to_le_bytes()).is_err() {
            return;
        }
        for _ in 0..20 {
            if client_stream.write_all(&[0u8]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
    });
    let mut input = SocketInput::new(server_stream);
    let mut out = Vec::new();
    let started = Instant::now();
    let err = serve_connection_with_timeout(
        &mut input,
        &mut out,
        &AgentInfo::current(true),
        Duration::from_millis(120),
    )
    .expect_err("slowloris must hit fixed deadline");
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "deadline took {:?}",
        started.elapsed()
    );
    let _ = writer.join();
}
