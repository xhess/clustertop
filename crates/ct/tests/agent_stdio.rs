//! `clustertop agent --stdio` end to end over real pipes.

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use ct_proto::{encode_frame, FrameDecoder, Hello, Msg, Scans, Subscribe, PROTOCOL_VERSION};

const BIN: &str = env!("CARGO_BIN_EXE_clustertop");

fn frame(msg: &Msg) -> Vec<u8> {
    encode_frame(msg).expect("encode")
}

fn hello() -> Msg {
    Msg::Hello(Hello {
        proto_min: 1,
        proto_max: PROTOCOL_VERSION,
        client_version: "test".to_owned(),
    })
}

#[test]
fn stdio_agent_streams_samples_and_exits_on_eof() {
    let mut child = Command::new(BIN)
        .args(["agent", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn agent");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = child.stdout.take().expect("stdout");

    stdin.write_all(&frame(&hello())).expect("hello");
    stdin
        .write_all(&frame(&Msg::Subscribe(Subscribe {
            interval_ms: 100,
            scans: Scans::default(),
        })))
        .expect("subscribe");
    stdin.flush().expect("flush");

    let mut dec = FrameDecoder::new();
    let mut msgs = Vec::new();
    let mut buf = [0u8; 8192];
    while !msgs.iter().any(|m| matches!(m, Msg::Sample(_))) {
        let n = stdout.read(&mut buf).expect("read");
        assert!(n > 0, "agent closed stdout early: {msgs:?}");
        dec.push(&buf[..n]);
        while let Some(m) = dec.next_msg().expect("decode") {
            msgs.push(m);
        }
    }
    assert!(matches!(&msgs[0], Msg::Welcome(w) if w.proto == PROTOCOL_VERSION));

    drop(stdin);
    let status = child.wait().expect("wait");
    assert!(status.success(), "agent should exit 0 on EOF");
}

#[test]
fn stdio_agent_rejects_a_non_protocol_peer() {
    let mut child = Command::new(BIN)
        .args(["agent", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn agent");
    let mut stdin = child.stdin.take().expect("stdin");
    // A frame announcing 1 GiB must be refused, not buffered.
    stdin
        .write_all(&0x4000_0000_u32.to_le_bytes())
        .expect("write");
    drop(stdin);
    let out = child.wait_with_output().expect("wait");
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "stdout carries only frames");
}

#[test]
fn agent_requires_a_mode() {
    let out = Command::new(BIN).arg("agent").output().expect("run");
    assert!(!out.status.success());
}

#[test]
fn old_v1_client_with_new_stdio_agent_gets_v1_scan_lists() {
    let mut child = Command::new(BIN)
        .args(["agent", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn agent");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = child.stdout.take().expect("stdout");

    stdin
        .write_all(&frame(&Msg::Hello(Hello {
            proto_min: 1,
            proto_max: 1,
            client_version: "old-v1".to_owned(),
        })))
        .expect("hello");
    stdin
        .write_all(&frame(&Msg::Subscribe(Subscribe {
            interval_ms: 100,
            scans: Scans {
                processes: true,
                cgroups: true,
            },
        })))
        .expect("subscribe");
    stdin.flush().expect("flush");

    let mut dec = FrameDecoder::new();
    let mut buf = [0u8; 8192];
    let mut saw_welcome = None;
    let mut saw_procs = false;
    let mut saw_cgroups = false;
    while !saw_procs || (saw_welcome.is_some_and(|cg| cg) && !saw_cgroups) {
        let n = stdout.read(&mut buf).expect("read");
        assert!(n > 0, "agent closed stdout early");
        dec.push(&buf[..n]);
        while let Some(m) = dec.next_msg().expect("decode v1") {
            match m {
                Msg::Welcome(w) => {
                    assert_eq!(w.proto, 1);
                    dec.set_protocol(1);
                    saw_welcome = Some(w.caps.cgroups);
                }
                Msg::Processes(_) => saw_procs = true,
                Msg::Cgroups(_) => saw_cgroups = true,
                _ => {}
            }
        }
    }

    drop(stdin);
    let status = child.wait().expect("wait");
    assert!(status.success(), "agent should exit 0 on EOF");
}
