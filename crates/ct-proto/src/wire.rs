//! Versioned wire protocol between `clustertop` and `clustertop agent` (Tier 1 and 2).
//!
//! Frames are `u32` little-endian payload length followed by a `postcard`-encoded
//! [`Msg`]. The message set is closed: there is no request that writes, signals,
//! executes or reads arbitrary files, so the read-only property holds by construction
//! (AGENTS.md rule 2, ADR 0003, ADR 0007).
//!
//! This module is pure (no I/O): [`encode_frame`] builds bytes and [`FrameDecoder`]
//! consumes them incrementally, so it works with blocking and async readers alike.

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::{CgroupSample, NodeSample, ProcessSample, Tier};

/// Highest wire protocol version this build speaks (ADR 0009).
pub const PROTOCOL_VERSION: u32 = 2;

/// Lowest wire protocol version this build still decodes (ADR 0009).
pub const PROTOCOL_MIN_VERSION: u32 = 1;

/// Upper bound for one frame payload; larger frames are a protocol error.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Smallest accepted sampling interval in milliseconds.
pub const MIN_INTERVAL_MS: u32 = 100;

/// Largest accepted sampling interval in milliseconds (one hour).
pub const MAX_INTERVAL_MS: u32 = 3_600_000;

/// Optional collections the client wants besides the always-on node sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Scans {
    /// Stream [`Msg::Processes`] snapshots.
    pub processes: bool,
    /// Stream [`Msg::Cgroups`] snapshots.
    pub cgroups: bool,
}

/// What an agent can deliver; announced in [`Welcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentCaps {
    /// The agent can stream process snapshots.
    pub processes: bool,
    /// The agent can stream cgroup snapshots.
    pub cgroups: bool,
    /// The agent runs with elevated read capabilities (Tier 2 daemon).
    pub privileged: bool,
}

/// Client greeting: the protocol range it can speak.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Lowest protocol version the client supports.
    pub proto_min: u32,
    /// Highest protocol version the client supports.
    pub proto_max: u32,
    /// Client release (informational).
    pub client_version: String,
}

/// Agent answer to an acceptable [`Hello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    /// Negotiated protocol version (highest common).
    pub proto: u32,
    /// Agent release (informational).
    pub agent_version: String,
    /// Agent capabilities.
    pub caps: AgentCaps,
}

/// Why an agent refused to continue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    /// The client and agent protocol ranges do not overlap.
    NoCommonVersion {
        /// Lowest version the agent supports.
        agent_min: u32,
        /// Highest version the agent supports.
        agent_max: u32,
    },
    /// A message arrived that is not valid in the current state.
    UnexpectedMessage,
    /// [`Subscribe`] parameters are out of range.
    InvalidSubscribe,
    /// The agent cannot take more clients.
    TooManyClients,
}

/// Agent refusal; the client falls back to a lower tier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reject {
    /// Machine-readable reason.
    pub reason: RejectReason,
}

/// Starts (or changes) the sample stream; may be re-sent at any time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscribe {
    /// Sampling interval in milliseconds, within [`MIN_INTERVAL_MS`]..=[`MAX_INTERVAL_MS`].
    pub interval_ms: u32,
    /// Optional scans.
    pub scans: Scans,
}

impl Subscribe {
    /// Returns `true` if the interval is within the accepted range.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.interval_ms >= MIN_INTERVAL_MS && self.interval_ms <= MAX_INTERVAL_MS
    }
}

/// Every message that can cross the wire, in either direction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[expect(
    clippy::large_enum_variant,
    reason = "one sample per node and interval; boxing would complicate every consumer"
)]
pub enum Msg {
    /// Client -> agent: protocol range.
    Hello(Hello),
    /// Agent -> client: negotiated version and capabilities.
    Welcome(Welcome),
    /// Agent -> client: handshake or subscription refused.
    Reject(Reject),
    /// Client -> agent: start or change the stream.
    Subscribe(Subscribe),
    /// Agent -> client: node metrics with deltas already computed.
    Sample(NodeSample),
    /// Agent -> client: process snapshot (protocol 1).
    Processes(Vec<ProcessSample>),
    /// Agent -> client: cgroup snapshot (protocol 1).
    Cgroups(Vec<CgroupSample>),
    /// Agent -> client: process snapshot with omitted count (protocol 2+).
    ProcessList {
        /// Kept process samples.
        processes: Vec<ProcessSample>,
        /// Processes left out by scan or frame limits.
        omitted: u32,
    },
    /// Agent -> client: cgroup snapshot with omitted count and no-rate flags (protocol 2+).
    CgroupList {
        /// Kept cgroup samples.
        cgroups: Vec<CgroupSample>,
        /// Cgroups left out by scan or frame limits.
        omitted: u32,
        /// Ascending indices into `cgroups` whose rates are unknown (no previous values).
        no_rates: Vec<u32>,
    },
}

impl Msg {
    /// Returns `true` for messages only a client may send.
    #[must_use]
    pub const fn is_client_msg(&self) -> bool {
        matches!(self, Self::Hello(_) | Self::Subscribe(_))
    }

    /// Protocol versions in which this message variant is valid.
    #[must_use]
    pub const fn versions(&self) -> RangeInclusive<u32> {
        match self {
            Self::Hello(_)
            | Self::Welcome(_)
            | Self::Reject(_)
            | Self::Subscribe(_)
            | Self::Sample(_) => 1..=u32::MAX,
            Self::Processes(_) | Self::Cgroups(_) => 1..=1,
            Self::ProcessList { .. } | Self::CgroupList { .. } => 2..=u32::MAX,
        }
    }
}

/// Wire encoding or decoding failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    /// A frame announced or carried more than [`MAX_FRAME_BYTES`].
    FrameTooLarge(usize),
    /// The payload is not a valid [`Msg`].
    Decode(String),
    /// A message could not be encoded.
    Encode(String),
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FrameTooLarge(n) => write!(f, "frame of {n} bytes exceeds {MAX_FRAME_BYTES}"),
            Self::Decode(e) => write!(f, "cannot decode message: {e}"),
            Self::Encode(e) => write!(f, "cannot encode message: {e}"),
        }
    }
}

impl std::error::Error for WireError {}

/// Encoded size in bytes of `value` in the wire format.
///
/// # Errors
///
/// Returns [`WireError::Encode`] if `value` cannot be serialized.
pub fn encoded_size<T: Serialize + ?Sized>(value: &T) -> Result<usize, WireError> {
    postcard::experimental::serialized_size(value).map_err(|e| WireError::Encode(e.to_string()))
}

/// Encodes `msg` as one frame (`u32` LE length + postcard payload).
///
/// # Errors
///
/// Returns [`WireError`] if serialization fails or the payload exceeds [`MAX_FRAME_BYTES`].
pub fn encode_frame(msg: &Msg) -> Result<Vec<u8>, WireError> {
    let payload = postcard::to_stdvec(msg).map_err(|e| WireError::Encode(e.to_string()))?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(WireError::FrameTooLarge(payload.len()));
    }
    let len = u32::try_from(payload.len()).map_err(|_| WireError::FrameTooLarge(payload.len()))?;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Incremental frame decoder: feed arbitrary byte chunks, pop whole messages.
#[derive(Debug)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    max_frame_bytes: usize,
    protocol: Option<u32>,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    /// Creates an empty decoder with the default [`MAX_FRAME_BYTES`] limit.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_max_frame(MAX_FRAME_BYTES)
    }

    /// Creates an empty decoder rejecting frames larger than `max_frame_bytes`.
    #[must_use]
    pub const fn with_max_frame(max_frame_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_frame_bytes,
            protocol: None,
        }
    }

    /// Restricts decoding to messages valid in protocol version `proto`.
    ///
    /// Before this is called every message is accepted (for the handshake). Afterwards,
    /// [`next_msg`](Self::next_msg) returns [`WireError::Decode`] for any message whose
    /// [`Msg::versions`] does not contain `proto`, including frames already buffered.
    pub const fn set_protocol(&mut self, proto: u32) {
        self.protocol = Some(proto);
    }

    /// Appends received bytes.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Number of buffered, not yet decoded bytes.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// Decodes the next complete message, or `Ok(None)` if more bytes are needed.
    ///
    /// # Errors
    ///
    /// Returns [`WireError`] for oversized or undecodable frames; the stream is
    /// then desynchronised and must be closed.
    pub fn next_msg(&mut self) -> Result<Option<Msg>, WireError> {
        let Some(head) = self.buf.first_chunk::<4>() else {
            return Ok(None);
        };
        let len = u32::from_le_bytes(*head) as usize;
        if len > self.max_frame_bytes {
            return Err(WireError::FrameTooLarge(len));
        }
        if self.buf.len() < 4 + len {
            return Ok(None);
        }
        let msg = postcard::from_bytes::<Msg>(&self.buf[4..4 + len])
            .map_err(|e| WireError::Decode(e.to_string()))?;
        self.buf.drain(..4 + len);
        if let Some(proto) = self.protocol {
            if !msg.versions().contains(&proto) {
                return Err(WireError::Decode(format!(
                    "message not valid in protocol version {proto}"
                )));
            }
        }
        Ok(Some(msg))
    }
}

// ---------------------------------------------------------------------------
// Handshake and tier fallback
// ---------------------------------------------------------------------------

/// Highest common version of two inclusive ranges, if any.
#[must_use]
pub const fn negotiate_version(a_min: u32, a_max: u32, b_min: u32, b_max: u32) -> Option<u32> {
    let hi = if a_max < b_max { a_max } else { b_max };
    let lo = if a_min > b_min { a_min } else { b_min };
    if lo <= hi && a_min <= a_max && b_min <= b_max {
        Some(hi)
    } else {
        None
    }
}

/// Agent side: answers a [`Hello`] with [`Msg::Welcome`] or [`Msg::Reject`].
#[must_use]
pub fn answer_hello(
    hello: &Hello,
    agent_version: &str,
    caps: AgentCaps,
    agent_min: u32,
    agent_max: u32,
) -> Msg {
    match negotiate_version(hello.proto_min, hello.proto_max, agent_min, agent_max) {
        Some(proto) => Msg::Welcome(Welcome {
            proto,
            agent_version: agent_version.to_owned(),
            caps,
        }),
        None => Msg::Reject(Reject {
            reason: RejectReason::NoCommonVersion {
                agent_min,
                agent_max,
            },
        }),
    }
}

/// Why a client leaves the agent path and uses the Tier 0 probe instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FallbackReason {
    /// The agent only speaks versions below the client's range.
    AgentTooOld,
    /// The agent only speaks versions above the client's range.
    AgentTooNew,
    /// The agent refused for another reason.
    Rejected(String),
    /// The first line or the first message was not understood.
    Garbled(String),
}

impl FallbackReason {
    /// Short badge text for the UI.
    #[must_use]
    pub const fn badge(&self) -> &'static str {
        match self {
            Self::AgentTooOld => "agent too old",
            Self::AgentTooNew => "agent too new",
            Self::Rejected(_) | Self::Garbled(_) => "agent unusable",
        }
    }
}

/// First line the remote prelude prints when the binary is missing (plan 0006).
pub const NEED_PROBE_MARKER: &str = "CTNEEDPROBE";

/// Prefix of the first line printed by `clustertop agent --auto`.
pub const AGENT_MARKER: &str = "CTAGENT";

/// Formats the dispatch line `CTAGENT <tier> <proto>` for `tier` (1 or 2).
///
/// `Tier::Tier0` is not an agent tier and is rendered as tier 1.
#[must_use]
pub fn format_agent_line(tier: Tier, proto_max: u32) -> String {
    let n = if tier == Tier::Tier2 { 2 } else { 1 };
    format!("{AGENT_MARKER} {n} {proto_max}")
}

/// Parsed dispatch line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchLine {
    /// The remote has no binary: send the Tier 0 probe.
    NeedProbe,
    /// An agent follows, binary frames start right after this line.
    Agent {
        /// Tier the agent runs as ([`Tier::Tier1`] or [`Tier::Tier2`]).
        tier: Tier,
        /// Highest protocol version the agent speaks.
        proto_max: u32,
    },
}

/// What the client does after the dispatch line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dispatch {
    /// Send the Tier 0 probe on this connection.
    SendProbe,
    /// Start the binary handshake with an agent of `tier`.
    Handshake {
        /// Announced tier.
        tier: Tier,
    },
    /// Drop this connection and use the Tier 0 probe on a fresh one.
    FallBack(FallbackReason),
}

/// Parses one dispatch line; `None` if it is neither marker.
#[must_use]
pub fn parse_dispatch_line(line: &str) -> Option<DispatchLine> {
    let line = line.trim();
    if line == NEED_PROBE_MARKER {
        return Some(DispatchLine::NeedProbe);
    }
    let rest = line.strip_prefix(AGENT_MARKER)?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let mut it = rest.split_whitespace();
    let tier = match it.next()? {
        "1" => Tier::Tier1,
        "2" => Tier::Tier2,
        _ => return None,
    };
    let proto_max: u32 = it.next()?.parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some(DispatchLine::Agent { tier, proto_max })
}

/// Client side: decides what to do after the first line, for a client speaking
/// `[client_min, client_max]`. Never sends probe text to an agent.
#[must_use]
pub fn decide_dispatch(line: &str, client_min: u32) -> Dispatch {
    match parse_dispatch_line(line) {
        Some(DispatchLine::NeedProbe) => Dispatch::SendProbe,
        Some(DispatchLine::Agent { proto_max, .. }) if proto_max < client_min => {
            Dispatch::FallBack(FallbackReason::AgentTooOld)
        }
        Some(DispatchLine::Agent { tier, .. }) => Dispatch::Handshake { tier },
        None => Dispatch::FallBack(FallbackReason::Garbled(line.trim().to_owned())),
    }
}

/// Client side: validates the agent's reply to [`Hello`].
///
/// # Errors
///
/// Returns the [`FallbackReason`] when the reply is a refusal, outside the
/// client's range, or not a handshake answer at all.
pub fn check_handshake_reply(
    reply: &Msg,
    client_min: u32,
    client_max: u32,
) -> Result<Welcome, FallbackReason> {
    match reply {
        Msg::Welcome(w) if w.proto >= client_min && w.proto <= client_max => Ok(w.clone()),
        Msg::Welcome(w) if w.proto < client_min => Err(FallbackReason::AgentTooOld),
        Msg::Welcome(_) => Err(FallbackReason::AgentTooNew),
        Msg::Reject(Reject {
            reason:
                RejectReason::NoCommonVersion {
                    agent_min,
                    agent_max,
                },
        }) => {
            if *agent_max < client_min {
                Err(FallbackReason::AgentTooOld)
            } else if *agent_min > client_max {
                Err(FallbackReason::AgentTooNew)
            } else {
                Err(FallbackReason::Rejected("no common version".to_owned()))
            }
        }
        Msg::Reject(r) => Err(FallbackReason::Rejected(format!("{:?}", r.reason))),
        other => Err(FallbackReason::Garbled(format!("{other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CpuModes, LoadAvg, MemSample};

    fn sample() -> NodeSample {
        NodeSample {
            timestamp_ms: 42,
            uptime_secs: 100.5,
            interval_secs: 2.0,
            rebooted: false,
            cpu: Some(crate::CpuSample {
                total_pct: 12.5,
                user_pct: 8.0,
                system_pct: 4.0,
                iowait_pct: 0.5,
                modes: CpuModes::default(),
                cores: vec![crate::CoreSample {
                    id: 0,
                    total_pct: 12.5,
                }],
            }),
            mem: Some(MemSample {
                total_bytes: 8,
                used_bytes: 4,
                available_bytes: 4,
                swap_total_bytes: 0,
                swap_used_bytes: 0,
            }),
            loadavg: Some(LoadAvg {
                one: 0.1,
                five: 0.2,
                fifteen: 0.3,
            }),
            net: vec![],
            disks: vec![],
            kernel: Some("6.1.0".to_owned()),
        }
    }

    fn hello(min: u32, max: u32) -> Hello {
        Hello {
            proto_min: min,
            proto_max: max,
            client_version: "x".to_owned(),
        }
    }

    #[test]
    fn every_message_round_trips() {
        let msgs = vec![
            Msg::Hello(hello(1, 3)),
            Msg::Welcome(Welcome {
                proto: 1,
                agent_version: "2026.11.9".to_owned(),
                caps: AgentCaps {
                    processes: true,
                    cgroups: true,
                    privileged: false,
                },
            }),
            Msg::Reject(Reject {
                reason: RejectReason::NoCommonVersion {
                    agent_min: 4,
                    agent_max: 5,
                },
            }),
            Msg::Reject(Reject {
                reason: RejectReason::TooManyClients,
            }),
            Msg::Subscribe(Subscribe {
                interval_ms: 2000,
                scans: Scans {
                    processes: true,
                    cgroups: false,
                },
            }),
            Msg::Sample(sample()),
            Msg::Processes(vec![]),
            Msg::Cgroups(vec![]),
        ];
        let mut dec = FrameDecoder::new();
        for m in &msgs {
            dec.push(&encode_frame(m).expect("encode"));
        }
        for m in &msgs {
            assert_eq!(dec.next_msg().expect("decode").as_ref(), Some(m));
        }
        assert_eq!(dec.next_msg().expect("empty"), None);
        assert_eq!(dec.buffered(), 0);
    }

    #[test]
    fn scan_snapshots_round_trip() {
        let processes = Msg::Processes(vec![crate::ProcessSample {
            pid: 7,
            ppid: 1,
            uid: 1000,
            user: "user-a".to_owned(),
            cpu_pct: 150.0,
            mem_bytes: 4096,
            state: 'R',
            command: "app --flag".to_owned(),
            cgroup: Some(crate::CgroupId::new("/system.slice/app.service")),
        }]);
        let cgroup = |net| crate::CgroupSample {
            id: crate::CgroupId::new("/lxc.payload.app-01"),
            kind: crate::CgroupKind::IncusLxc,
            name: "app-01".to_owned(),
            runtime_id: None,
            parent: Some(crate::CgroupId::new("/a")),
            cpu_pct: 1.5,
            mem_bytes: 3,
            mem_anon_bytes: 2,
            mem_file_bytes: 1,
            io_read_bytes_per_sec: 4.0,
            io_write_bytes_per_sec: 5.0,
            pids: 6,
            net,
        };
        let cgroups = Msg::Cgroups(vec![
            cgroup(crate::CgroupNet::Host),
            cgroup(crate::CgroupNet::Unreadable),
            cgroup(crate::CgroupNet::Isolated {
                rx_bytes_per_sec: 1.0,
                tx_bytes_per_sec: 2.0,
                ifaces: vec![],
            }),
        ]);
        let mut dec = FrameDecoder::new();
        for m in [processes, cgroups] {
            dec.push(&encode_frame(&m).expect("encode"));
            assert_eq!(dec.next_msg().expect("decode"), Some(m));
        }
    }

    #[test]
    fn decoder_handles_byte_by_byte_delivery() {
        let bytes = encode_frame(&Msg::Sample(sample())).expect("encode");
        let mut dec = FrameDecoder::new();
        for (i, b) in bytes.iter().enumerate() {
            assert_eq!(dec.next_msg().expect("partial"), None, "at {i}");
            dec.push(&[*b]);
        }
        assert_eq!(dec.next_msg().expect("full"), Some(Msg::Sample(sample())));
    }

    #[test]
    fn oversized_frame_header_is_rejected() {
        let mut dec = FrameDecoder::new();
        let len = u32::try_from(MAX_FRAME_BYTES + 1).expect("fits");
        dec.push(&len.to_le_bytes());
        assert!(matches!(
            dec.next_msg(),
            Err(WireError::FrameTooLarge(n)) if n == MAX_FRAME_BYTES + 1
        ));
    }

    #[test]
    fn garbage_payload_is_a_decode_error() {
        let mut dec = FrameDecoder::new();
        dec.push(&3_u32.to_le_bytes());
        dec.push(&[0xff, 0xff, 0xff]);
        assert!(matches!(dec.next_msg(), Err(WireError::Decode(_))));
    }

    #[test]
    fn truncated_frame_waits_for_more() {
        let bytes = encode_frame(&Msg::Hello(hello(1, 1))).expect("encode");
        let mut dec = FrameDecoder::new();
        dec.push(&bytes[..bytes.len() - 1]);
        assert_eq!(dec.next_msg().expect("wait"), None);
    }

    #[test]
    fn negotiation_picks_highest_common() {
        assert_eq!(negotiate_version(1, 1, 1, 1), Some(1));
        assert_eq!(negotiate_version(1, 3, 2, 5), Some(3));
        assert_eq!(negotiate_version(2, 5, 1, 3), Some(3));
        assert_eq!(negotiate_version(1, 2, 3, 4), None);
        assert_eq!(negotiate_version(3, 4, 1, 2), None);
        assert_eq!(negotiate_version(3, 1, 1, 5), None);
    }

    #[test]
    fn agent_answers_hello() {
        let caps = AgentCaps::default();
        assert!(matches!(
            answer_hello(&hello(1, 2), "v", caps, 1, 1),
            Msg::Welcome(Welcome { proto: 1, .. })
        ));
        assert!(matches!(
            answer_hello(&hello(2, 3), "v", caps, 1, 1),
            Msg::Reject(Reject {
                reason: RejectReason::NoCommonVersion {
                    agent_min: 1,
                    agent_max: 1
                }
            })
        ));
    }

    #[test]
    fn dispatch_lines_parse() {
        assert_eq!(
            parse_dispatch_line("CTNEEDPROBE\r"),
            Some(DispatchLine::NeedProbe)
        );
        assert_eq!(
            parse_dispatch_line("CTAGENT 1 1"),
            Some(DispatchLine::Agent {
                tier: Tier::Tier1,
                proto_max: 1
            })
        );
        assert_eq!(
            parse_dispatch_line(&format_agent_line(Tier::Tier2, 7)),
            Some(DispatchLine::Agent {
                tier: Tier::Tier2,
                proto_max: 7
            })
        );
        for bad in [
            "",
            "CTPROBE 1",
            "CTAGENT",
            "CTAGENT 0 1",
            "CTAGENT 3 1",
            "CTAGENT 1",
            "CTAGENT 1 x",
            "CTAGENT 1 1 extra",
            "CTAGENTX 1 1",
            "CTAGENT2 1 1",
        ] {
            assert_eq!(parse_dispatch_line(bad), None, "{bad:?}");
        }
    }

    /// Handshake/fallback matrix: first line x protocol ranges.
    #[test]
    fn dispatch_matrix() {
        // (line, client_min, expected)
        let cases: Vec<(&str, u32, Dispatch)> = vec![
            ("CTNEEDPROBE", 1, Dispatch::SendProbe),
            ("CTAGENT 1 1", 1, Dispatch::Handshake { tier: Tier::Tier1 }),
            ("CTAGENT 2 3", 2, Dispatch::Handshake { tier: Tier::Tier2 }),
            (
                "CTAGENT 1 1",
                2,
                Dispatch::FallBack(FallbackReason::AgentTooOld),
            ),
            (
                "hello",
                1,
                Dispatch::FallBack(FallbackReason::Garbled("hello".to_owned())),
            ),
            // The Tier 0 probe header is not a dispatch marker.
            (
                "CTPROBE 1",
                1,
                Dispatch::FallBack(FallbackReason::Garbled("CTPROBE 1".to_owned())),
            ),
        ];
        for (line, min, want) in cases {
            assert_eq!(decide_dispatch(line, min), want, "{line:?} min={min}");
        }
    }

    #[test]
    fn handshake_reply_matrix() {
        let welcome = |proto| {
            Msg::Welcome(Welcome {
                proto,
                agent_version: "v".to_owned(),
                caps: AgentCaps::default(),
            })
        };
        let no_common = |agent_min, agent_max| {
            Msg::Reject(Reject {
                reason: RejectReason::NoCommonVersion {
                    agent_min,
                    agent_max,
                },
            })
        };
        assert_eq!(
            check_handshake_reply(&welcome(2), 1, 3).map(|w| w.proto),
            Ok(2)
        );
        assert_eq!(
            check_handshake_reply(&welcome(1), 2, 3),
            Err(FallbackReason::AgentTooOld)
        );
        assert_eq!(
            check_handshake_reply(&welcome(5), 2, 3),
            Err(FallbackReason::AgentTooNew)
        );
        assert_eq!(
            check_handshake_reply(&no_common(1, 1), 2, 3),
            Err(FallbackReason::AgentTooOld)
        );
        assert_eq!(
            check_handshake_reply(&no_common(4, 6), 2, 3),
            Err(FallbackReason::AgentTooNew)
        );
        assert!(matches!(
            check_handshake_reply(
                &Msg::Reject(Reject {
                    reason: RejectReason::TooManyClients
                }),
                1,
                1
            ),
            Err(FallbackReason::Rejected(_))
        ));
        assert!(matches!(
            check_handshake_reply(&Msg::Processes(vec![]), 1, 1),
            Err(FallbackReason::Garbled(_))
        ));
    }

    #[test]
    fn subscribe_interval_bounds() {
        let ok = |ms| Subscribe {
            interval_ms: ms,
            scans: Scans::default(),
        };
        assert!(!ok(MIN_INTERVAL_MS - 1).is_valid());
        assert!(ok(MIN_INTERVAL_MS).is_valid());
        assert!(ok(MAX_INTERVAL_MS).is_valid());
        assert!(!ok(MAX_INTERVAL_MS + 1).is_valid());
    }

    #[test]
    fn client_and_agent_messages_are_distinguished() {
        assert!(Msg::Hello(hello(1, 1)).is_client_msg());
        assert!(!Msg::Sample(sample()).is_client_msg());
    }

    #[test]
    fn encoded_size_matches_encoded_frame_payload() {
        for msg in [
            Msg::Hello(hello(1, 1)),
            Msg::Sample(sample()),
            Msg::Processes(vec![]),
            Msg::Cgroups(vec![]),
        ] {
            let frame = encode_frame(&msg).expect("encode");
            assert_eq!(encoded_size(&msg).expect("size"), frame.len() - 4);
        }
    }

    #[test]
    fn msg_versions_and_decoder_protocol_check() {
        assert!(Msg::Hello(hello(1, 1)).versions().contains(&1));
        assert!(Msg::Hello(hello(1, 1)).versions().contains(&2));
        assert!(Msg::Sample(sample()).versions().contains(&2));
        assert!(Msg::Processes(vec![]).versions().contains(&1));
        assert!(!Msg::Processes(vec![]).versions().contains(&2));
        assert!(Msg::Cgroups(vec![]).versions().contains(&1));
        assert!(!Msg::Cgroups(vec![]).versions().contains(&2));

        // Before set_protocol: handshake and buffered frames are accepted.
        let mut dec = FrameDecoder::new();
        dec.push(
            &encode_frame(&Msg::Welcome(Welcome {
                proto: 2,
                agent_version: "a".to_owned(),
                caps: AgentCaps::default(),
            }))
            .expect("welcome"),
        );
        // Push a v1-only frame into the same buffer before set_protocol(2).
        dec.push(&encode_frame(&Msg::Processes(vec![])).expect("procs"));

        assert!(matches!(dec.next_msg(), Ok(Some(Msg::Welcome(_)))));
        dec.set_protocol(2);
        // The already-buffered v1-only frame is rejected under protocol 2.
        assert!(matches!(dec.next_msg(), Err(WireError::Decode(_))));

        // Under protocol 1, v1 messages are accepted.
        let mut dec1 = FrameDecoder::new();
        dec1.set_protocol(1);
        dec1.push(&encode_frame(&Msg::Processes(vec![])).expect("procs"));
        dec1.push(&encode_frame(&Msg::Cgroups(vec![])).expect("cgroups"));
        assert_eq!(dec1.next_msg(), Ok(Some(Msg::Processes(vec![]))));
        assert_eq!(dec1.next_msg(), Ok(Some(Msg::Cgroups(vec![]))));
    }
}
