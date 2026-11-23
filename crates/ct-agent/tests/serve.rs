//! Agent session tests against the local `/proc` with a scripted client.

use std::collections::VecDeque;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

use ct_agent::{serve_connection, AgentInfo, Input, Recv};
use ct_proto::{FrameDecoder, Hello, Msg, RejectReason, Scans, Subscribe, PROTOCOL_VERSION};

/// Delivers queued messages immediately, then idles until `eof_at`, then reports EOF.
struct ScriptInput {
    queue: VecDeque<Msg>,
    eof_at: Instant,
}

impl ScriptInput {
    fn new(msgs: Vec<Msg>, run_for: Duration) -> Self {
        Self {
            queue: msgs.into(),
            eof_at: Instant::now() + run_for,
        }
    }
}

impl Input for ScriptInput {
    fn recv(&mut self, timeout: Duration) -> io::Result<Recv> {
        if let Some(m) = self.queue.pop_front() {
            return Ok(Recv::Msg(m));
        }
        let left = self.eof_at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Recv::Eof);
        }
        thread::sleep(timeout.min(left));
        Ok(Recv::Timeout)
    }
}

fn hello(min: u32, max: u32) -> Msg {
    Msg::Hello(Hello {
        proto_min: min,
        proto_max: max,
        client_version: "test".to_owned(),
    })
}

fn subscribe(interval_ms: u32) -> Msg {
    Msg::Subscribe(Subscribe {
        interval_ms,
        scans: Scans::default(),
    })
}

fn run(msgs: Vec<Msg>, run_for: Duration) -> Vec<Msg> {
    let mut input = ScriptInput::new(msgs, run_for);
    let mut out = Vec::new();
    serve_connection(&mut input, &mut out, &AgentInfo::current(false)).expect("serve");
    let mut dec = FrameDecoder::new();
    dec.push(&out);
    let mut msgs = Vec::new();
    while let Some(m) = dec.next_msg().expect("decode") {
        msgs.push(m);
    }
    msgs
}

#[test]
fn welcome_then_samples_from_local_proc() {
    let out = run(
        vec![hello(1, PROTOCOL_VERSION), subscribe(100)],
        Duration::from_millis(700),
    );
    let Msg::Welcome(w) = &out[0] else {
        panic!("expected Welcome, got {:?}", out[0]);
    };
    assert_eq!(w.proto, PROTOCOL_VERSION);
    assert!(!w.caps.privileged);
    let samples: Vec<_> = out
        .iter()
        .filter_map(|m| match m {
            Msg::Sample(s) => Some(s),
            _ => None,
        })
        .collect();
    assert!(samples.len() >= 2, "got {} samples", samples.len());
    assert!(samples[0].uptime_secs > 0.0);
    assert!(samples[0].cpu.is_some());
    assert!(samples[0].mem.is_some());
    assert!(out.len() == samples.len() + 1, "only Welcome and Samples");
}

#[test]
fn newer_client_gets_the_highest_common_version() {
    let out = run(
        vec![hello(1, PROTOCOL_VERSION + 5)],
        Duration::from_millis(0),
    );
    assert!(matches!(&out[0], Msg::Welcome(w) if w.proto == PROTOCOL_VERSION));
}

#[test]
fn no_common_version_is_rejected_and_ends_the_session() {
    let out = run(
        vec![
            hello(PROTOCOL_VERSION + 1, PROTOCOL_VERSION + 2),
            subscribe(100),
        ],
        Duration::from_millis(300),
    );
    assert_eq!(out.len(), 1);
    assert!(matches!(
        &out[0],
        Msg::Reject(r) if matches!(r.reason, RejectReason::NoCommonVersion { .. })
    ));
}

#[test]
fn first_message_must_be_hello() {
    let out = run(vec![subscribe(100)], Duration::from_millis(100));
    assert!(matches!(
        &out[..],
        [Msg::Reject(r)] if r.reason == RejectReason::UnexpectedMessage
    ));
}

#[test]
fn agent_only_messages_from_a_client_are_rejected() {
    let out = run(
        vec![hello(1, 1), Msg::Processes(vec![])],
        Duration::from_millis(100),
    );
    assert!(matches!(&out[0], Msg::Welcome(_)));
    assert!(matches!(
        &out[1],
        Msg::Reject(r) if r.reason == RejectReason::UnexpectedMessage
    ));
    assert_eq!(out.len(), 2);
}

#[test]
fn out_of_range_interval_is_rejected() {
    let out = run(vec![hello(1, 1), subscribe(1)], Duration::from_millis(100));
    assert!(matches!(
        &out[1],
        Msg::Reject(r) if r.reason == RejectReason::InvalidSubscribe
    ));
}

#[test]
fn resubscribe_changes_the_interval() {
    let out = run(
        vec![hello(1, 1), subscribe(3_600_000)],
        Duration::from_millis(0),
    );
    assert_eq!(out.len(), 1, "no sample at an hour interval");
    let mut input = ScriptInput::new(
        vec![hello(1, 1), subscribe(3_600_000), subscribe(100)],
        Duration::from_millis(600),
    );
    let mut out = Vec::new();
    serve_connection(&mut input, &mut out, &AgentInfo::current(false)).expect("serve");
    let mut dec = FrameDecoder::new();
    dec.push(&out);
    let mut samples = 0;
    while let Some(m) = dec.next_msg().expect("decode") {
        samples += usize::from(matches!(m, Msg::Sample(_)));
    }
    assert!(samples >= 1, "re-subscribe should start sampling");
}

#[test]
fn eof_before_hello_is_a_clean_exit() {
    let out = run(vec![], Duration::from_millis(0));
    assert_eq!(out.len(), 0);
}
