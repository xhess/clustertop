//! One agent connection: handshake, subscription and the sample stream.
//!
//! Transport-independent: the same loop serves stdin/stdout (Tier 1) and a
//! unix-socket client (Tier 2). The agent only ever answers [`Msg::Hello`] and
//! [`Msg::Subscribe`]; every other incoming message ends the session with a
//! [`RejectReason::UnexpectedMessage`].

use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ct_proto::{
    answer_hello, encode_frame, AgentCaps, FrameDecoder, Msg, Reject, RejectReason, WireError,
    PROTOCOL_MIN_VERSION, PROTOCOL_VERSION,
};

use crate::collector::LocalCollector;

/// How long a client may take to send `Hello` and `Subscribe` before the agent exits.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum size of a client-to-agent frame (`Hello` and `Subscribe` are tiny).
pub const MAX_CLIENT_FRAME_BYTES: usize = 4096;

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
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            caps: AgentCaps {
                processes: false,
                cgroups: false,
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
    let accepted = matches!(answer, Msg::Welcome(_));
    send(out, &answer)?;
    if !accepted {
        return Ok(());
    }

    let mut collector = LocalCollector::new();
    let mut interval: Option<Duration> = None;
    let mut next_due = Instant::now();

    loop {
        let wait = match interval {
            Some(_) => next_due.saturating_duration_since(Instant::now()),
            None => handshake_deadline.saturating_duration_since(Instant::now()),
        };
        match input.recv(wait)? {
            Recv::Msg(Msg::Subscribe(sub)) => {
                if !sub.is_valid() {
                    return reject(out, RejectReason::InvalidSubscribe);
                }
                interval = Some(Duration::from_millis(u64::from(sub.interval_ms)));
                collector.reset();
                next_due = Instant::now();
            }
            Recv::Msg(_) => return reject(out, RejectReason::UnexpectedMessage),
            Recv::Eof => return Ok(()),
            Recv::Timeout => {
                if interval.is_none() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "no Subscribe within the handshake timeout",
                    ));
                }
            }
        }
        if let Some(every) = interval {
            let now = Instant::now();
            if now >= next_due {
                if let Some(sample) = collector.tick() {
                    send(out, &Msg::Sample(sample))?;
                }
                next_due = now + every;
            }
        }
    }
}
