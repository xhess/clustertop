//! One agent connection: handshake, subscription and the sample stream.
//!
//! Transport-independent: the same loop serves stdin/stdout (Tier 1) and a
//! unix-socket client (Tier 2). The agent only ever answers [`Msg::Hello`] and
//! [`Msg::Subscribe`]; every other incoming message ends the session with a
//! [`RejectReason::UnexpectedMessage`].

use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::task::Poll;
use std::thread;
use std::time::{Duration, Instant};

use ct_proto::{
    answer_hello, encode_frame, AgentCaps, FrameDecoder, Msg, Reject, RejectReason, Subscribe,
    WireError, PROTOCOL_MIN_VERSION, PROTOCOL_VERSION,
};

use crate::collector::{now_unix_ms, LocalCollector};
use crate::scan::{CgroupScanner, ProcessScanner, Roots, ScanSource, Scanner};

/// How long a client may take to send `Hello` and `Subscribe` before the agent exits.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum size of a client-to-agent frame (`Hello` and `Subscribe` are tiny).
pub const MAX_CLIENT_FRAME_BYTES: usize = 4096;

/// Upper bound on the minimum guard before a wall-clock grid boundary.
const MAX_MIN_GUARD_MS: u64 = 50;

/// Computes how long to sleep from `now_ms` (Unix epoch milliseconds) to reach
/// the next wall-clock grid boundary for `interval_ms`.
///
/// If the remaining time to the next boundary is below a small guard floor,
/// advances by one extra `interval_ms` so ticks never spin or produce near-zero
/// delta windows, while staying aligned to the wall-clock grid.
fn grid_sleep_duration(now_ms: u64, interval_ms: u64) -> Duration {
    if interval_ms == 0 {
        return Duration::ZERO;
    }
    // Equivalent to `((now_ms / interval_ms) + 1) * interval_ms - now_ms` without overflow.
    let mut remaining_ms = interval_ms - (now_ms % interval_ms);
    let min_guard_ms = (interval_ms / 4).clamp(1, MAX_MIN_GUARD_MS);
    if remaining_ms < min_guard_ms {
        remaining_ms = remaining_ms.saturating_add(interval_ms);
    }
    Duration::from_millis(remaining_ms)
}

/// Delay of the second process scan when the interval is at least twice as long.
const EARLY_SCAN_GAP: Duration = Duration::from_secs(1);

/// Delay before asking again while another client's scan is running.
const BUSY_RETRY: Duration = Duration::from_millis(50);

/// Time until the next scan: the next grid boundary that leaves at least half an
/// interval, so no delta window gets tiny and a slow scan cannot run back to back.
fn scan_sleep_duration(now_ms: u64, interval_ms: u64) -> Duration {
    let sleep = grid_sleep_duration(now_ms, interval_ms);
    if sleep < Duration::from_millis(interval_ms / 2) {
        sleep + Duration::from_millis(interval_ms)
    } else {
        sleep
    }
}

/// A subscribed scan: its state and when it runs next.
struct Scheduled<S> {
    scanner: S,
    due: Instant,
    first: bool,
}

impl<S: Scanner> Scheduled<S> {
    fn new(scanner: S) -> Self {
        Self {
            scanner,
            due: Instant::now(),
            first: true,
        }
    }

    fn run_if_due<W: Write>(&mut self, out: &mut W, every_ms: u64) -> io::Result<()> {
        if Instant::now() < self.due {
            return Ok(());
        }
        let Poll::Ready(result) = self.scanner.frame(Duration::from_millis(every_ms)) else {
            self.due = Instant::now() + BUSY_RETRY;
            return Ok(());
        };
        if let Some(frame) = result {
            out.write_all(&frame)?;
            out.flush()?;
        }
        let early = S::EARLY_SECOND_RUN
            && self.first
            && Duration::from_millis(every_ms) >= 2 * EARLY_SCAN_GAP;
        self.first = false;
        self.due = Instant::now()
            + if early {
                EARLY_SCAN_GAP
            } else {
                scan_sleep_duration(now_unix_ms(), every_ms)
            };
        Ok(())
    }
}

/// Keeps `slot` in step with the subscription: a newly wanted scan starts now, an
/// unwanted one is dropped with its state, a running one follows a new interval.
fn update_scan<S: Scanner>(
    slot: &mut Option<Scheduled<S>>,
    wanted: bool,
    new_interval_ms: Option<u64>,
    make: impl FnOnce() -> S,
) {
    match slot {
        _ if !wanted => *slot = None,
        None => *slot = Some(Scheduled::new(make())),
        Some(running) => {
            if let Some(every_ms) = new_interval_ms {
                running.due = Instant::now() + scan_sleep_duration(now_unix_ms(), every_ms);
            }
        }
    }
}

/// Everything one client is subscribed to.
struct Stream {
    #[allow(dead_code)] // Used by protocol 2 scanners.
    proto: u32,
    interval_ms: Option<u64>,
    collector: LocalCollector,
    next_sample: Option<Instant>,
    processes: Option<Scheduled<ProcessScanner>>,
    cgroups: Option<Scheduled<CgroupScanner>>,
}

impl Stream {
    fn new(proto: u32) -> Self {
        Self {
            proto,
            interval_ms: None,
            collector: LocalCollector::default(),
            next_sample: None,
            processes: None,
            cgroups: None,
        }
    }

    /// Applies a (re-)subscription. The sample baseline is only discarded when the
    /// interval changes, so switching scans does not interrupt the samples. Scans the
    /// agent did not announce are ignored.
    fn subscribe(&mut self, sub: Subscribe, caps: AgentCaps) {
        let every_ms = u64::from(sub.interval_ms);
        let changed = self.interval_ms != Some(every_ms);
        if changed {
            self.interval_ms = Some(every_ms);
            self.collector.reset();
            self.next_sample = Some(Instant::now());
        }
        let new_interval = changed.then_some(every_ms);
        update_scan(
            &mut self.processes,
            sub.scans.processes && caps.processes,
            new_interval,
            || ProcessScanner::new(ScanSource::local()),
        );
        update_scan(
            &mut self.cgroups,
            sub.scans.cgroups && caps.cgroups,
            new_interval,
            || CgroupScanner::new(ScanSource::local()),
        );
    }

    /// When the next sample or scan is due; `None` before the first subscription.
    fn next_due(&self) -> Option<Instant> {
        [
            self.next_sample,
            self.processes.as_ref().map(|s| s.due),
            self.cgroups.as_ref().map(|s| s.due),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Sends whatever is due.
    fn run_due<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        let Some(every_ms) = self.interval_ms else {
            return Ok(());
        };
        if self.next_sample.is_some_and(|due| Instant::now() >= due) {
            if let Some(sample) = self.collector.tick() {
                send(out, &Msg::Sample(sample))?;
            }
            self.next_sample = Some(Instant::now() + grid_sleep_duration(now_unix_ms(), every_ms));
        }
        if let Some(scan) = &mut self.processes {
            scan.run_if_due(out, every_ms)?;
        }
        if let Some(scan) = &mut self.cgroups {
            scan.run_if_due(out, every_ms)?;
        }
        Ok(())
    }
}

/// Result of waiting for the next client message.
#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "transient return value, one per received frame"
)]
pub enum Recv {
    /// A complete message.
    Msg(Msg),
    /// Nothing arrived within the timeout.
    Timeout,
    /// The peer closed the stream.
    Eof,
}

/// Source of client messages with a timeout, so one thread can also drive sampling.
pub trait Input {
    /// Waits up to `timeout` for the next message.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` for transport failures and undecodable frames.
    fn recv(&mut self, timeout: Duration) -> io::Result<Recv>;
}

fn wire_err(e: &WireError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

/// [`Input`] fed by a reader thread (for stdin, which has no read timeout).
pub struct ChannelInput {
    rx: mpsc::Receiver<io::Result<Msg>>,
}

impl ChannelInput {
    /// Spawns a thread that decodes frames from `reader` until EOF or error.
    pub fn spawn<R: Read + Send + 'static>(mut reader: R) -> Self {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut dec = FrameDecoder::with_max_frame(MAX_CLIENT_FRAME_BYTES);
            let mut buf = [0u8; 4096];
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                dec.push(&buf[..n]);
                loop {
                    match dec.next_msg() {
                        Ok(Some(m)) => {
                            if tx.send(Ok(m)).is_err() {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = tx.send(Err(wire_err(&e)));
                            return;
                        }
                    }
                }
            }
        });
        Self { rx }
    }
}

impl Input for ChannelInput {
    fn recv(&mut self, timeout: Duration) -> io::Result<Recv> {
        match self.rx.recv_timeout(timeout) {
            Ok(Ok(m)) => Ok(Recv::Msg(m)),
            Ok(Err(e)) => Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(Recv::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => Ok(Recv::Eof),
        }
    }
}

/// Static facts the agent announces in [`Msg::Welcome`].
#[derive(Debug, Clone)]
pub struct AgentInfo {
    /// Release string.
    pub version: String,
    /// Announced capabilities.
    pub caps: AgentCaps,
}

impl AgentInfo {
    /// Info for this build with the given `privileged` flag.
    #[must_use]
    pub fn current(privileged: bool) -> Self {
        let roots = Roots::default();
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            caps: AgentCaps {
                processes: roots.has_processes(),
                cgroups: roots.has_cgroups(),
                privileged,
            },
        }
    }
}

fn send<W: Write>(out: &mut W, msg: &Msg) -> io::Result<()> {
    out.write_all(&encode_frame(msg).map_err(|e| wire_err(&e))?)?;
    out.flush()
}

fn reject<W: Write>(out: &mut W, reason: RejectReason) -> io::Result<()> {
    send(out, &Msg::Reject(Reject { reason }))
}

/// Serves one client until it disconnects or violates the protocol.
///
/// # Errors
///
/// Returns an `io::Error` for transport failures, undecodable input and
/// handshake timeouts. A clean disconnect is `Ok(())`.
pub fn serve_connection<I: Input, W: Write>(
    input: &mut I,
    out: &mut W,
    info: &AgentInfo,
) -> io::Result<()> {
    serve_connection_with_timeout(input, out, info, HANDSHAKE_TIMEOUT)
}

/// Like [`serve_connection`] with a configurable handshake deadline.
///
/// # Errors
///
/// Returns an `io::Error` for transport failures, undecodable input and
/// handshake timeouts. A clean disconnect is `Ok(())`.
pub fn serve_connection_with_timeout<I: Input, W: Write>(
    input: &mut I,
    out: &mut W,
    info: &AgentInfo,
    handshake_timeout: Duration,
) -> io::Result<()> {
    // Fixed deadline for the entire handshake (Hello + Subscribe), never reset on partial reads.
    let handshake_deadline = Instant::now() + handshake_timeout;

    // Handshake: the first message must be Hello.
    let hello_wait = handshake_deadline.saturating_duration_since(Instant::now());
    let hello = match input.recv(hello_wait)? {
        Recv::Msg(Msg::Hello(h)) => h,
        Recv::Msg(_) => return reject(out, RejectReason::UnexpectedMessage),
        Recv::Timeout => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "no Hello within the handshake timeout",
            ))
        }
        Recv::Eof => return Ok(()),
    };
    let answer = answer_hello(
        &hello,
        &info.version,
        info.caps,
        PROTOCOL_MIN_VERSION,
        PROTOCOL_VERSION,
    );
    let proto = match &answer {
        Msg::Welcome(w) => Some(w.proto),
        _ => None,
    };
    send(out, &answer)?;
    let Some(proto) = proto else {
        return Ok(());
    };

    let mut stream = Stream::new(proto);

    loop {
        // Never zero: `Input::recv` must get a chance to read even when work is overdue.
        let wait = stream
            .next_due()
            .unwrap_or(handshake_deadline)
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        match input.recv(wait)? {
            Recv::Msg(msg) if !msg.versions().contains(&proto) => {
                return reject(out, RejectReason::UnexpectedMessage);
            }
            Recv::Msg(Msg::Subscribe(sub)) => {
                if !sub.is_valid() {
                    return reject(out, RejectReason::InvalidSubscribe);
                }
                stream.subscribe(sub, info.caps);
            }
            Recv::Msg(_) => return reject(out, RejectReason::UnexpectedMessage),
            Recv::Eof => return Ok(()),
            Recv::Timeout => {
                if stream.interval_ms.is_none() && Instant::now() >= handshake_deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "no Subscribe within the handshake timeout",
                    ));
                }
            }
        }
        stream.run_due(out)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_sleep_leaves_at_least_half_an_interval() {
        assert_eq!(scan_sleep_duration(5000, 2000), Duration::from_millis(1000));
        assert_eq!(scan_sleep_duration(6000, 2000), Duration::from_millis(2000));
        assert_eq!(scan_sleep_duration(5500, 2000), Duration::from_millis(2500));
    }

    /// Busy on the first call, then delivers.
    struct BusyOnce(bool);

    impl Scanner for BusyOnce {
        const EARLY_SECOND_RUN: bool = true;

        fn frame(&mut self, _interval: Duration) -> Poll<Option<Vec<u8>>> {
            if std::mem::replace(&mut self.0, false) {
                Poll::Pending
            } else {
                Poll::Ready(Some(vec![1]))
            }
        }
    }

    #[test]
    fn a_busy_scan_is_retried_soon_and_still_counts_as_the_first_run() {
        let mut scan = Scheduled::new(BusyOnce(true));
        let mut out = Vec::new();
        scan.run_if_due(&mut out, 60_000).expect("busy");
        assert!(out.is_empty() && scan.first);
        assert!(scan.due <= Instant::now() + BUSY_RETRY);

        scan.due = Instant::now();
        scan.run_if_due(&mut out, 60_000).expect("ready");
        assert_eq!(out, [1]);
        assert!(!scan.first);
        assert!(scan.due <= Instant::now() + EARLY_SCAN_GAP);
    }

    #[test]
    fn grid_sleep_aligns_to_wall_clock_boundaries() {
        assert_eq!(grid_sleep_duration(0, 1000), Duration::from_millis(1000));
        assert_eq!(grid_sleep_duration(5000, 1000), Duration::from_millis(1000));
        assert_eq!(grid_sleep_duration(5250, 1000), Duration::from_millis(750));
        assert_eq!(grid_sleep_duration(5950, 1000), Duration::from_millis(50));

        assert_eq!(grid_sleep_duration(6000, 2000), Duration::from_millis(2000));
        assert_eq!(grid_sleep_duration(6750, 2000), Duration::from_millis(1250));
    }

    #[test]
    fn grid_sleep_skips_boundary_when_below_min_guard() {
        // For 1000ms interval, min_guard is 50ms: 49ms remaining skips to next boundary (1049ms).
        assert_eq!(grid_sleep_duration(5951, 1000), Duration::from_millis(1049));
        assert_eq!(grid_sleep_duration(5999, 1000), Duration::from_millis(1001));
        assert_eq!(grid_sleep_duration(5950, 1000), Duration::from_millis(50));
    }

    #[test]
    fn grid_sleep_handles_sub_second_and_edge_intervals() {
        // 100ms interval -> min_guard = 25ms.
        assert_eq!(grid_sleep_duration(1000, 100), Duration::from_millis(100));
        assert_eq!(grid_sleep_duration(1030, 100), Duration::from_millis(70));
        assert_eq!(grid_sleep_duration(1075, 100), Duration::from_millis(25));
        assert_eq!(grid_sleep_duration(1076, 100), Duration::from_millis(124));
        assert_eq!(grid_sleep_duration(1099, 100), Duration::from_millis(101));

        // 50ms interval -> min_guard = 12ms.
        assert_eq!(grid_sleep_duration(1000, 50), Duration::from_millis(50));
        assert_eq!(grid_sleep_duration(1038, 50), Duration::from_millis(12));
        assert_eq!(grid_sleep_duration(1039, 50), Duration::from_millis(61));

        // Zero-interval defensive guard and u64::MAX safety.
        assert_eq!(grid_sleep_duration(1234, 0), Duration::ZERO);
        let max_sleep = grid_sleep_duration(u64::MAX, 1000);
        assert!(max_sleep >= Duration::from_millis(50));
    }
}
