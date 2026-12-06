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

fn subscribe_scans(interval_ms: u32, processes: bool, cgroups: bool) -> Msg {
    Msg::Subscribe(Subscribe {
        interval_ms,
        scans: Scans { processes, cgroups },
    })
}

fn count(msgs: &[Msg]) -> (usize, usize, usize) {
    msgs.iter().fold((0, 0, 0), |(s, p, c), m| match m {
        Msg::Sample(_) => (s + 1, p, c),
        Msg::Processes(_) => (s, p + 1, c),
        Msg::Cgroups(_) => (s, p, c + 1),
        _ => (s, p, c),
    })
}

/// Like [`ScriptInput`] but releases each message at its own time offset.
struct TimedInput {
    queue: VecDeque<(Duration, Msg)>,
    start: Instant,
    run_for: Duration,
}

impl Input for TimedInput {
    fn recv(&mut self, timeout: Duration) -> io::Result<Recv> {
        let now = self.start.elapsed();
        if self.queue.front().is_some_and(|(at, _)| *at <= now) {
            return Ok(Recv::Msg(self.queue.pop_front().expect("front").1));
        }
        let next = self.queue.front().map_or(self.run_for, |(at, _)| *at);
        if self.queue.is_empty() && now >= self.run_for {
            return Ok(Recv::Eof);
        }
        thread::sleep(timeout.min(next.saturating_sub(now)));
        Ok(Recv::Timeout)
    }
}

fn decode(bytes: &[u8]) -> Vec<Msg> {
    let mut dec = FrameDecoder::new();
    dec.push(bytes);
    std::iter::from_fn(|| dec.next_msg().expect("decode")).collect()
}

#[test]
fn announced_caps_match_this_node() {
    let caps = AgentInfo::current(false).caps;
    assert!(caps.processes);
    assert_eq!(
        caps.cgroups,
        std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").exists()
    );
}

#[test]
fn subscribed_processes_arrive_with_this_process() {
    let out = run(
        vec![hello(1, 1), subscribe_scans(200, true, false)],
        Duration::from_millis(900),
    );
    let (samples, processes, cgroups) = count(&out);
    assert!(samples >= 1 && processes >= 2, "{samples} {processes}");
    assert_eq!(cgroups, 0);
    let me = std::process::id();
    let last = out
        .iter()
        .rev()
        .find_map(|m| match m {
            Msg::Processes(p) => Some(p),
            _ => None,
        })
        .expect("processes");
    assert!(last.iter().any(|p| p.pid == me));
}

#[test]
fn subscribed_cgroups_arrive_where_cgroup_v2_exists() {
    let out = run(
        vec![hello(1, 1), subscribe_scans(200, false, true)],
        Duration::from_millis(900),
    );
    let (_, processes, cgroups) = count(&out);
    assert_eq!(processes, 0);
    if AgentInfo::current(false).caps.cgroups {
        assert!(cgroups >= 2, "{cgroups}");
    } else {
        assert_eq!(cgroups, 0);
    }
}

#[test]
fn unannounced_scans_are_ignored() {
    let mut info = AgentInfo::current(false);
    info.caps.processes = false;
    info.caps.cgroups = false;
    let mut input = ScriptInput::new(
        vec![hello(1, 1), subscribe_scans(100, true, true)],
        Duration::from_millis(500),
    );
    let mut out = Vec::new();
    serve_connection(&mut input, &mut out, &info).expect("serve");
    let (samples, processes, cgroups) = count(&decode(&out));
    assert!(samples >= 1);
    assert_eq!((processes, cgroups), (0, 0));
}

#[test]
fn resubscribe_switches_scans_without_interrupting_samples() {
    let ms = Duration::from_millis;
    let mut input = TimedInput {
        queue: [
            (ms(0), hello(1, 1)),
            (ms(0), subscribe_scans(200, false, false)),
            (ms(700), subscribe_scans(200, true, false)),
            (ms(1400), subscribe_scans(200, false, false)),
        ]
        .into(),
        start: Instant::now(),
        run_for: ms(2100),
    };
    let mut out = Vec::new();
    serve_connection(&mut input, &mut out, &AgentInfo::current(false)).expect("serve");
    let msgs = decode(&out);
    let is_scan = |m: &Msg| matches!(m, Msg::Processes(_));
    let first = msgs.iter().position(is_scan).expect("scan switched on");
    let last = msgs.iter().rposition(is_scan).expect("scan");
    assert!(count(&msgs[..first]).0 >= 1, "no scan before subscribing");
    assert!(count(&msgs[last..]).0 >= 2, "scan switched off again");
    // Samples keep their baseline: one per interval, none lost to the switches.
    assert!(count(&msgs).0 >= 8, "{:?}", count(&msgs));
}

#[test]
fn eof_before_hello_is_a_clean_exit() {
    let out = run(vec![], Duration::from_millis(0));
    assert_eq!(out.len(), 0);
}

#[test]
fn v2_message_on_v1_session_is_rejected() {
    let out = run(
        vec![
            hello(1, 1),
            Msg::ProcessList {
                processes: vec![],
                omitted: 0,
            },
        ],
        Duration::from_millis(100),
    );
    assert!(matches!(&out[0], Msg::Welcome(w) if w.proto == 1));
    assert!(matches!(
        &out[1],
        Msg::Reject(r) if r.reason == RejectReason::UnexpectedMessage
    ));
    assert_eq!(out.len(), 2);
}

#[test]
fn hello_3_3_gets_no_common_version_1_to_2() {
    let out = run(vec![hello(3, 3)], Duration::from_millis(100));
    assert_eq!(out.len(), 1);
    assert!(matches!(
        &out[0],
        Msg::Reject(r)
            if r.reason == RejectReason::NoCommonVersion {
                agent_min: 1,
                agent_max: 2,
            }
    ));
}

#[test]
fn protocol_2_streams_v2_scan_lists() {
    let mut input = ScriptInput::new(
        vec![hello(1, 2), subscribe_scans(200, true, true)],
        Duration::from_millis(900),
    );
    let mut raw = Vec::new();
    serve_connection(&mut input, &mut raw, &AgentInfo::current(false)).expect("serve");
    let mut dec = FrameDecoder::new();
    dec.push(&raw);
    let Some(Msg::Welcome(w)) = dec.next_msg().expect("welcome") else {
        panic!("expected Welcome");
    };
    assert_eq!(w.proto, 2);
    dec.set_protocol(2);
    let mut procs = 0;
    let mut cgroups = 0;
    while let Some(msg) = dec.next_msg().expect("decode v2") {
        match msg {
            Msg::ProcessList { .. } => procs += 1,
            Msg::CgroupList { .. } => cgroups += 1,
            _ => {}
        }
    }
    assert!(procs >= 1, "expected ProcessList");
    if AgentInfo::current(false).caps.cgroups {
        assert!(cgroups >= 1, "expected CgroupList");
    }
}
