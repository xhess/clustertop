//! Shared protocol types and data model for `clustertop`.
//!
//! This crate intentionally has no I/O, async runtime, or UI dependencies.

use std::fmt;

mod wire;
pub use wire::*;

use serde::{Deserialize, Serialize};

/// Whether `c` must not reach a terminal unescaped: control characters (C0, DEL, C1),
/// line/paragraph separators and bidirectional formatting characters.
///
/// Remote strings may contain any of these. They are neutralised where they leave the
/// program (TUI buffer, JSON output), not in the data model, so identifiers stay intact.
#[must_use]
pub fn is_terminal_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{61c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

/// What a screen or text line shows for `c`: a tab becomes a space, any other
/// [`is_terminal_unsafe`] character U+FFFD.
#[must_use]
pub fn terminal_replacement(c: char) -> char {
    match c {
        '\t' => ' ',
        c if is_terminal_unsafe(c) => '\u{fffd}',
        c => c,
    }
}

/// Version of the Tier 0 POSIX `sh` probe script output format.
pub const PROBE_SCRIPT_VERSION: u32 = 1;

/// Version of the Tier 0 on-demand POSIX `sh` process probe script output format.
pub const PROC_PROBE_SCRIPT_VERSION: u32 = 2;

/// Version of the Tier 0 on-demand POSIX `sh` cgroup probe script output format.
pub const CGROUP_PROBE_SCRIPT_VERSION: u32 = 1;

/// Opaque identifier for a monitored cluster node (typically its SSH host alias).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(String);

impl NodeId {
    /// Creates a new `NodeId` from a string-like value.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the node identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for NodeId {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl From<String> for NodeId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl AsRef<str> for NodeId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Collection backend tier active for a node (see ADR 0003).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tier {
    /// Embedded POSIX `sh` probe over `ssh -T` (nothing installed remotely).
    Tier0,
    /// `ct agent --stdio` over SSH.
    Tier1,
    /// `ct agent --connect` to the local Unix socket daemon over SSH.
    Tier2,
}

/// Reason a node session transitioned to [`NodeState::Down`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownReason {
    /// SSH authentication failed (`BatchMode=yes`).
    AuthFailed,
    /// Host unreachable, DNS failure, or connection timed out.
    HostUnreachable,
    /// Remote probe or protocol error (includes truncated stderr/reason).
    ProbeError(String),
    /// Remote process exited unexpectedly with an optional exit code.
    Exited(Option<i32>),
    /// Any other connection or transport failure.
    Other(String),
}

/// Connection and health state of a monitored node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeState {
    /// Initial SSH/probe connection in progress.
    Connecting,
    /// Receiving ticks normally on the given backend tier.
    Up {
        /// Active collection tier.
        tier: Tier,
    },
    /// No tick received within the expected staleness window.
    Stale,
    /// Disconnected and waiting to reconnect.
    Down {
        /// Failure cause.
        reason: DownReason,
        /// Monotonic or epoch timestamp in milliseconds when the next retry is scheduled.
        retry_at_ms: u64,
    },
}

/// Cumulative CPU time counters in `USER_HZ` jiffies from `/proc/stat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CpuJiffies {
    /// Normal processes executing in user mode.
    pub user: u64,
    /// Niced processes executing in user mode.
    pub nice: u64,
    /// Processes executing in kernel mode.
    pub system: u64,
    /// Idle time.
    pub idle: u64,
    /// Waiting for I/O to complete.
    pub iowait: u64,
    /// Servicing hardware interrupts.
    pub irq: u64,
    /// Servicing softirqs.
    pub softirq: u64,
    /// Time spent in other operating systems (virtualized environments).
    pub steal: u64,
}

impl CpuJiffies {
    /// Sum of all CPU jiffy fields.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.user
            .saturating_add(self.nice)
            .saturating_add(self.system)
            .saturating_add(self.idle)
            .saturating_add(self.iowait)
            .saturating_add(self.irq)
            .saturating_add(self.softirq)
            .saturating_add(self.steal)
    }

    /// Non-idle CPU jiffies (`total - idle - iowait`).
    #[must_use]
    pub const fn active(&self) -> u64 {
        self.total()
            .saturating_sub(self.idle)
            .saturating_sub(self.iowait)
    }
}

/// Per-core cumulative jiffies entry from `/proc/stat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreJiffies {
    /// Logical CPU core ID (`cpu0` -> `0`).
    pub id: u32,
    /// Cumulative jiffies for this core.
    pub jiffies: CpuJiffies,
}

/// Raw CPU counters parsed from `/proc/stat`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CpuRaw {
    /// Aggregate `cpu` line.
    pub total: CpuJiffies,
    /// Per-core `cpu<N>` lines.
    pub cores: Vec<CoreJiffies>,
}

/// Raw memory and swap counters in bytes parsed from `/proc/meminfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemRaw {
    /// Total usable physical RAM (`MemTotal`).
    pub total_bytes: u64,
    /// Unused physical RAM (`MemFree`).
    pub free_bytes: u64,
    /// Estimated available RAM (`MemAvailable`), if reported by the kernel.
    pub available_bytes: Option<u64>,
    /// Temporary storage for raw disk blocks (`Buffers`).
    pub buffers_bytes: u64,
    /// In-memory page cache (`Cached`).
    pub cached_bytes: u64,
    /// Total swap space (`SwapTotal`).
    pub swap_total_bytes: u64,
    /// Free swap space (`SwapFree`).
    pub swap_free_bytes: u64,
}

/// System load averages from `/proc/loadavg`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct LoadAvg {
    /// 1-minute load average.
    pub one: f64,
    /// 5-minute load average.
    pub five: f64,
    /// 15-minute load average.
    pub fifteen: f64,
}

/// Raw cumulative network interface counters from `/proc/net/dev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetIfaceRaw {
    /// Interface name (e.g. `eth0`, `lo`).
    pub name: String,
    /// Total bytes received.
    pub rx_bytes: u64,
    /// Total packets received.
    pub rx_packets: u64,
    /// Receive errors.
    pub rx_errs: u64,
    /// Received packets dropped.
    pub rx_drop: u64,
    /// Total bytes transmitted.
    pub tx_bytes: u64,
    /// Total packets transmitted.
    pub tx_packets: u64,
    /// Transmit errors.
    pub tx_errs: u64,
    /// Transmitted packets dropped.
    pub tx_drop: u64,
}

/// Raw cumulative block device counters from `/proc/diskstats`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskRaw {
    /// Device name (e.g. `sda`, `nvme0n1`).
    pub name: String,
    /// Reads completed successfully.
    pub reads_completed: u64,
    /// 512-byte sectors read.
    pub sectors_read: u64,
    /// Writes completed successfully.
    pub writes_completed: u64,
    /// 512-byte sectors written.
    pub sectors_written: u64,
    /// Milliseconds spent doing I/Os (field 13 of `/proc/diskstats`).
    pub time_io_ms: u64,
}

/// Un-differenced counters from a single probe tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawTick {
    /// Node uptime in seconds from `/proc/uptime`.
    pub uptime_secs: f64,
    /// Raw CPU counters from `/proc/stat`, if readable.
    pub cpu: Option<CpuRaw>,
    /// Raw memory counters from `/proc/meminfo`, if readable.
    pub mem: Option<MemRaw>,
    /// Load average from `/proc/loadavg`, if readable.
    pub loadavg: Option<LoadAvg>,
    /// Network interface counters from `/proc/net/dev`.
    pub net: Vec<NetIfaceRaw>,
    /// Block device counters from `/proc/diskstats`.
    pub disks: Vec<DiskRaw>,
    /// Kernel release string from `/proc/sys/kernel/osrelease`, if readable.
    #[serde(default)]
    pub kernel: Option<String>,
}

/// Computed per-core CPU utilization percentage.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CoreSample {
    /// Logical CPU core ID.
    pub id: u32,
    /// Active utilization percentage (`0.0..=100.0`).
    pub total_pct: f64,
}

/// Per-mode CPU time shares of one sampling interval, each in `0.0..=100.0` of total CPU time.
///
/// Derived from the `/proc/stat` jiffy deltas; idle time is the remainder up to `100.0`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CpuModes {
    /// Normal processes in user mode.
    pub user: f64,
    /// Niced processes in user mode.
    pub nice: f64,
    /// Kernel mode (excluding interrupts).
    pub system: f64,
    /// Waiting for I/O to complete.
    pub iowait: f64,
    /// Hardware and software interrupts (`irq + softirq`).
    pub irq: f64,
    /// Time stolen by the hypervisor.
    pub steal: f64,
}

impl CpuModes {
    /// Number of modes.
    pub const COUNT: usize = 6;
    /// Short mode labels in stacking order (bottom to top), matching [`CpuModes::values`].
    pub const LABELS: [&'static str; Self::COUNT] =
        ["user", "nice", "sys", "iowait", "irq", "steal"];

    /// The mode percentages in stacking order (see [`CpuModes::LABELS`]).
    #[must_use]
    pub const fn values(&self) -> [f64; Self::COUNT] {
        [
            self.user,
            self.nice,
            self.system,
            self.iowait,
            self.irq,
            self.steal,
        ]
    }
}

impl CpuModes {
    /// `true` when every mode is zero (what an older agent that does not send modes decodes to).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values().iter().all(|v| v.is_nan() || *v <= 0.0)
    }
}

/// Computed CPU utilization percentages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpuSample {
    /// Aggregate active CPU utilization percentage (`0.0..=100.0`).
    pub total_pct: f64,
    /// User-space percentage (`user + nice`).
    pub user_pct: f64,
    /// Kernel-space percentage (`system + irq + softirq`).
    pub system_pct: f64,
    /// I/O wait percentage.
    pub iowait_pct: f64,
    /// Per-mode breakdown of the aggregate CPU time (absent in samples from older agents).
    #[serde(default)]
    pub modes: CpuModes,
    /// Per-core utilization percentages.
    pub cores: Vec<CoreSample>,
}

impl CpuSample {
    /// The per-mode breakdown and whether it was derived.
    ///
    /// Samples from older agents carry no [`CpuSample::modes`] (all zero) although the CPU is
    /// busy. Then `user`, `system` and `iowait` are taken from the coarse fields (`nice`, `irq`
    /// and `steal` are folded into them and unknown, so they stay zero) and the flag is `true`.
    #[must_use]
    pub fn resolved_modes(&self) -> (CpuModes, bool) {
        if self.modes.is_empty() && (self.total_pct > 0.0 || self.iowait_pct > 0.0) {
            let modes = CpuModes {
                user: self.user_pct,
                system: self.system_pct,
                iowait: self.iowait_pct,
                ..CpuModes::default()
            };
            if !modes.is_empty() {
                return (modes, true);
            }
        }
        (self.modes, false)
    }
}

/// Computed memory and swap usage in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemSample {
    /// Total physical RAM in bytes.
    pub total_bytes: u64,
    /// Used RAM in bytes (`total - available`).
    pub used_bytes: u64,
    /// Available RAM in bytes.
    pub available_bytes: u64,
    /// Total swap space in bytes.
    pub swap_total_bytes: u64,
    /// Used swap space in bytes.
    pub swap_used_bytes: u64,
}

/// Computed network interface throughput rates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetIfaceSample {
    /// Interface name.
    pub name: String,
    /// Receive throughput in bytes/sec.
    pub rx_bytes_per_sec: f64,
    /// Transmit throughput in bytes/sec.
    pub tx_bytes_per_sec: f64,
    /// Receive packet rate in packets/sec.
    pub rx_packets_per_sec: f64,
    /// Transmit packet rate in packets/sec.
    pub tx_packets_per_sec: f64,
    /// Receive error rate in errors/sec.
    pub rx_errs_per_sec: f64,
    /// Transmit error rate in errors/sec.
    pub tx_errs_per_sec: f64,
}

/// Computed block device throughput and utilization rates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskSample {
    /// Device name.
    pub name: String,
    /// Read throughput in bytes/sec.
    pub read_bytes_per_sec: f64,
    /// Write throughput in bytes/sec.
    pub write_bytes_per_sec: f64,
    /// Completed read operations per second.
    pub reads_per_sec: f64,
    /// Completed write operations per second.
    pub writes_per_sec: f64,
    /// Device busy percentage (`0.0..=100.0`).
    pub util_pct: f64,
}

/// Computed node metrics derived from two consecutive [`RawTick`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeSample {
    /// Wall-clock Unix timestamp in milliseconds when the sample was recorded (`0` if unset).
    #[serde(default)]
    pub timestamp_ms: u64,
    /// Current node uptime in seconds.
    pub uptime_secs: f64,
    /// Elapsed node uptime between the two ticks in seconds (`0.0` on reboot).
    pub interval_secs: f64,
    /// True if node uptime decreased between ticks (node rebooted).
    pub rebooted: bool,
    /// Computed CPU percentages, if `/proc/stat` was available.
    pub cpu: Option<CpuSample>,
    /// Computed memory usage, if `/proc/meminfo` was available.
    pub mem: Option<MemSample>,
    /// Load averages, if `/proc/loadavg` was available.
    pub loadavg: Option<LoadAvg>,
    /// Computed per-interface network rates.
    pub net: Vec<NetIfaceSample>,
    /// Computed per-device disk rates.
    pub disks: Vec<DiskSample>,
    /// Kernel release string from `/proc/sys/kernel/osrelease`, if available.
    #[serde(default)]
    pub kernel: Option<String>,
}

/// Computed resource usage and metadata for a single OS process on a node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessSample {
    /// Process ID.
    pub pid: u32,
    /// Parent process ID.
    pub ppid: u32,
    /// Real user ID from `/proc/[pid]/status`.
    pub uid: u32,
    /// Resolved username from `/etc/passwd`, or numeric UID string if unmapped.
    pub user: String,
    /// CPU utilization percentage over the sampling interval (`0.0..=100.0 * cores`).
    pub cpu_pct: f64,
    /// Resident set size (RSS) in bytes.
    pub mem_bytes: u64,
    /// Process state character from `/proc/[pid]/stat` (e.g. `'R'`, `'S'`, `'D'`, `'Z'`).
    pub state: char,
    /// Command line from `/proc/[pid]/cmdline`, or `[comm]` fallback.
    pub command: String,
    /// Canonical cgroup v2 path for this process from `/proc/[pid]/cgroup`, if available.
    #[serde(default)]
    pub cgroup: Option<CgroupId>,
}

/// Canonical cgroup v2 path identifier relative to `/sys/fs/cgroup` (e.g. `"/lxc.payload.app-01"`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CgroupId(String);

impl CgroupId {
    /// Creates a new `CgroupId` from a string-like value.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the cgroup path identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CgroupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for CgroupId {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl From<String> for CgroupId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl AsRef<str> for CgroupId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Container runtime or systemd unit classification derived from a cgroup v2 path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CgroupKind {
    /// Incus / LXC system container (`lxc.payload.<name>`).
    IncusLxc,
    /// Docker container (`docker-<id>.scope` or `/docker/<id>`).
    Docker,
    /// Podman container (`libpod-<id>.scope`).
    Podman,
    /// `systemd-nspawn` container or VM (`machine-<name>.scope`).
    Nspawn,
    /// Kubernetes pod container (`kubepods*/pod<uid>/<cid>`).
    Kubernetes,
    /// Systemd service unit (`<unit>.service`).
    SystemdUnit,
    /// Systemd per-user slice/manager (`user@<uid>.service`).
    SystemdUser,
}

/// Network namespace visibility and throughput for a cgroup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CgroupNet {
    /// Shares the host network namespace (no separate container network stats).
    Host,
    /// Network namespace or `/proc/<pid>/net/dev` was unreadable, or no PID exists.
    Unreadable,
    /// Separate network namespace with per-interface and aggregate rates (excluding `lo`).
    Isolated {
        /// Aggregate receive throughput in bytes/sec across non-loopback interfaces.
        rx_bytes_per_sec: f64,
        /// Aggregate transmit throughput in bytes/sec across non-loopback interfaces.
        tx_bytes_per_sec: f64,
        /// Per-interface throughput rates.
        ifaces: Vec<NetIfaceSample>,
    },
}

/// Computed resource usage and metadata for a single classified cgroup on a node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CgroupSample {
    /// Canonical cgroup v2 path relative to `/sys/fs/cgroup`.
    pub id: CgroupId,
    /// Detected runtime or unit kind.
    pub kind: CgroupKind,
    /// Display name (container name, 12-char short ID, unit name, or UID).
    pub name: String,
    /// Full container runtime ID when applicable (Docker, Podman, Kubernetes).
    pub runtime_id: Option<String>,
    /// Nearest enclosing classified ancestor cgroup (e.g. Incus host for nested Docker, or `user@<uid>.service` for rootless Podman).
    pub parent: Option<CgroupId>,
    /// CPU utilization percentage over the sampling interval (`0.0..=100.0 * cores`).
    pub cpu_pct: f64,
    /// Current memory usage in bytes (`memory.current`).
    pub mem_bytes: u64,
    /// Anonymous memory in bytes (`memory.stat` `anon`).
    pub mem_anon_bytes: u64,
    /// Page cache / file memory in bytes (`memory.stat` `file`).
    pub mem_file_bytes: u64,
    /// Aggregate block read throughput in bytes/sec (`io.stat` `rbytes`).
    pub io_read_bytes_per_sec: f64,
    /// Aggregate block write throughput in bytes/sec (`io.stat` `wbytes`).
    pub io_write_bytes_per_sec: f64,
    /// Current number of PIDs in the cgroup (`pids.current`).
    pub pids: u64,
    /// Network namespace status and throughput.
    pub net: CgroupNet,
}

/// Longest agent version, in characters, that [`AgentRelease::printable_version`] keeps.
const MAX_PRINTED_VERSION_CHARS: usize = 64;

/// Release and protocol of the agent serving a connection, as announced in [`Welcome`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRelease {
    /// Agent release exactly as the node sent it (untrusted text).
    pub version: String,
    /// Negotiated protocol version.
    pub proto: u32,
}

impl AgentRelease {
    /// Whether the agent is not what a client of release `client_version` would install:
    /// another release, or a protocol other than the client's [`PROTOCOL_VERSION`].
    #[must_use]
    pub fn differs_from(&self, client_version: &str) -> bool {
        self.version != client_version || self.proto != PROTOCOL_VERSION
    }

    /// The version for terminal output: characters are mapped by [`terminal_replacement`],
    /// overlong text is cut with `…` and an empty one reads `?`.
    #[must_use]
    pub fn printable_version(&self) -> String {
        if self.version.is_empty() {
            return "?".to_owned();
        }
        let mut chars = self.version.chars();
        let mut out: String = chars
            .by_ref()
            .take(MAX_PRINTED_VERSION_CHARS)
            .map(terminal_replacement)
            .collect();
        if chars.next().is_some() {
            out.push('…');
        }
        out
    }
}

/// Events emitted by a per-node collection session task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[expect(
    clippy::large_enum_variant,
    reason = "one sample per node and interval goes through a channel; boxing it would touch \
              every consumer for no measurable gain"
)]
pub enum NodeEvent {
    /// The node's connection or health state changed.
    StateChanged {
        /// Target node identifier.
        node: NodeId,
        /// New node state.
        state: NodeState,
    },
    /// A new metric sample was computed from two consecutive ticks.
    Sample {
        /// Target node identifier.
        node: NodeId,
        /// Computed sample.
        sample: NodeSample,
    },
    /// A new process list snapshot was computed from the on-demand process scan.
    Processes {
        /// Target node identifier.
        node: NodeId,
        /// Active processes on the node.
        processes: Vec<ProcessSample>,
        /// Processes left out because the scan or frame exceeded its limit.
        #[serde(default)]
        omitted: usize,
    },
    /// A new cgroup/container snapshot was computed from the on-demand cgroup scan.
    Cgroups {
        /// Target node identifier.
        node: NodeId,
        /// Classified cgroups on the node.
        cgroups: Vec<CgroupSample>,
        /// Cgroups left out because the scan or frame exceeded its limit.
        #[serde(default)]
        omitted: usize,
        /// Indices into `cgroups` whose rates are unknown (no previous values).
        #[serde(default)]
        no_rates: Vec<u32>,
    },
    /// Agent tier fallback occurred (e.g. protocol version mismatch); cleared on recovery.
    TierFallback {
        /// Target node identifier.
        node: NodeId,
        /// Reason for falling back to Tier 0, or `None` when an agent tier is active.
        reason: Option<FallbackReason>,
    },
    /// An agent connection was established. It holds until the node's state becomes
    /// [`NodeState::Connecting`], [`NodeState::Down`] or Tier 0.
    AgentConnected {
        /// Target node identifier.
        node: NodeId,
        /// What the agent announced.
        agent: AgentRelease,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_release_difference_and_printable_version() {
        let mut agent = AgentRelease {
            version: "2026.1.1".to_owned(),
            proto: PROTOCOL_VERSION,
        };
        assert!(!agent.differs_from("2026.1.1"));
        assert!(agent.differs_from("2026.1.2"));
        agent.proto = PROTOCOL_VERSION + 1;
        assert!(agent.differs_from("2026.1.1"));

        agent.version = "1\u{1b}[2J\n\u{202e}2".to_owned();
        let printed = agent.printable_version();
        assert!(!printed.chars().any(is_terminal_unsafe), "{printed}");
        assert_eq!(printed, "1\u{fffd}[2J\u{fffd}\u{fffd}2");
        agent.version = "1\t2".to_owned();
        assert_eq!(agent.printable_version(), "1 2");
        agent.version = "x".repeat(10_000);
        assert_eq!(
            agent.printable_version().chars().count(),
            MAX_PRINTED_VERSION_CHARS + 1
        );
        agent.version.clear();
        assert_eq!(agent.printable_version(), "?");
    }

    #[test]
    fn only_the_tab_becomes_a_space() {
        assert_eq!(terminal_replacement('\t'), ' ');
        assert_eq!(terminal_replacement('a'), 'a');
        for c in ('\0'..='\u{2100}').filter(|&c| c != '\t' && is_terminal_unsafe(c)) {
            assert_eq!(terminal_replacement(c), '\u{fffd}', "{c:?}");
        }
    }

    #[test]
    fn node_id_serializes_transparently() {
        let id = NodeId::new("node-a");
        let json = serde_json::to_string(&id).expect("serialize NodeId");
        assert_eq!(json, "\"node-a\"");
        let back: NodeId = serde_json::from_str(&json).expect("deserialize NodeId");
        assert_eq!(back, id);
    }

    #[test]
    fn cpu_sample_without_modes_deserializes_with_defaults() {
        let json =
            r#"{"total_pct":10.0,"user_pct":6.0,"system_pct":3.0,"iowait_pct":1.0,"cores":[]}"#;
        let cpu: CpuSample = serde_json::from_str(json).expect("legacy sample");
        assert_eq!(cpu.modes, CpuModes::default());
    }

    #[test]
    fn node_state_and_sample_round_trip_json() {
        let state = NodeState::Up { tier: Tier::Tier0 };
        let state_json = serde_json::to_string(&state).expect("serialize NodeState");
        let state_back: NodeState =
            serde_json::from_str(&state_json).expect("deserialize NodeState");
        assert_eq!(state_back, state);

        let sample = NodeSample {
            timestamp_ms: 0,
            uptime_secs: 1234.5,
            interval_secs: 2.0,
            rebooted: false,
            cpu: Some(CpuSample {
                total_pct: 25.0,
                user_pct: 15.0,
                system_pct: 8.0,
                iowait_pct: 2.0,
                modes: CpuModes::default(),
                cores: vec![CoreSample {
                    id: 0,
                    total_pct: 25.0,
                }],
            }),
            mem: Some(MemSample {
                total_bytes: 16 * 1024 * 1024 * 1024,
                used_bytes: 4 * 1024 * 1024 * 1024,
                available_bytes: 12 * 1024 * 1024 * 1024,
                swap_total_bytes: 0,
                swap_used_bytes: 0,
            }),
            loadavg: Some(LoadAvg {
                one: 0.5,
                five: 0.4,
                fifteen: 0.3,
            }),
            net: vec![NetIfaceSample {
                name: "eth0".to_owned(),
                rx_bytes_per_sec: 1024.0,
                tx_bytes_per_sec: 512.0,
                rx_packets_per_sec: 10.0,
                tx_packets_per_sec: 5.0,
                rx_errs_per_sec: 0.0,
                tx_errs_per_sec: 0.0,
            }],
            disks: vec![DiskSample {
                name: "sda".to_owned(),
                read_bytes_per_sec: 4096.0,
                write_bytes_per_sec: 8192.0,
                reads_per_sec: 2.0,
                writes_per_sec: 4.0,
                util_pct: 1.5,
            }],
            kernel: Some("6.12.0-amd64".to_owned()),
        };
        let json = serde_json::to_string(&sample).expect("serialize NodeSample");
        let back: NodeSample = serde_json::from_str(&json).expect("deserialize NodeSample");
        assert_eq!(back, sample);
    }

    #[test]
    fn cpu_jiffies_total_and_active() {
        let j = CpuJiffies {
            user: 100,
            nice: 10,
            system: 50,
            idle: 800,
            iowait: 20,
            irq: 5,
            softirq: 10,
            steal: 5,
        };
        assert_eq!(j.total(), 1000);
        assert_eq!(j.active(), 180);
    }

    #[test]
    fn process_sample_and_event_round_trip_json() {
        let ev = NodeEvent::Processes {
            node: NodeId::new("node-a"),
            processes: vec![ProcessSample {
                pid: 42,
                ppid: 1,
                uid: 1000,
                user: "alice".to_owned(),
                cpu_pct: 12.5,
                mem_bytes: 64 * 1024 * 1024,
                state: 'R',
                command: "/usr/bin/python3 -m http.server".to_owned(),
                cgroup: None,
            }],
            omitted: 0,
        };
        let json = serde_json::to_string(&ev).expect("serialize NodeEvent::Processes");
        let back: NodeEvent =
            serde_json::from_str(&json).expect("deserialize NodeEvent::Processes");
        assert_eq!(back, ev);
    }

    #[test]
    fn cgroup_id_serializes_transparently() {
        let id = CgroupId::from("/lxc.payload.app-01");
        assert_eq!(id.as_ref(), "/lxc.payload.app-01");
        assert_eq!(id.to_string(), "/lxc.payload.app-01");
        let json = serde_json::to_string(&id).expect("serialize CgroupId");
        assert_eq!(json, "\"/lxc.payload.app-01\"");
        let back: CgroupId = serde_json::from_str(&json).expect("deserialize CgroupId");
        assert_eq!(back, id);
    }

    #[test]
    fn resolved_modes_derive_from_coarse_fields_for_older_agents() {
        let mut cpu = CpuSample {
            total_pct: 40.0,
            user_pct: 25.0,
            system_pct: 15.0,
            iowait_pct: 5.0,
            modes: CpuModes::default(),
            cores: Vec::new(),
        };
        let (m, derived) = cpu.resolved_modes();
        assert!(derived);
        assert_eq!(m.values(), [25.0, 0.0, 15.0, 5.0, 0.0, 0.0]);
        // A real breakdown is used as is; an idle CPU is a real all-zero breakdown.
        cpu.modes.user = 1.0;
        assert_eq!(cpu.resolved_modes(), (cpu.modes, false));
        let idle = CpuSample {
            total_pct: 0.0,
            user_pct: 0.0,
            system_pct: 0.0,
            iowait_pct: 0.0,
            modes: CpuModes::default(),
            cores: Vec::new(),
        };
        assert!(!idle.resolved_modes().1);
    }

    #[test]
    fn cgroup_sample_and_event_round_trip_json() {
        let ev = NodeEvent::Cgroups {
            node: NodeId::new("node-a"),
            cgroups: vec![
                CgroupSample {
                    id: CgroupId::new("/lxc.payload.web-01"),
                    kind: CgroupKind::IncusLxc,
                    name: "web-01".to_owned(),
                    runtime_id: None,
                    parent: None,
                    cpu_pct: 14.2,
                    mem_bytes: 256 * 1024 * 1024,
                    mem_anon_bytes: 128 * 1024 * 1024,
                    mem_file_bytes: 100 * 1024 * 1024,
                    io_read_bytes_per_sec: 1024.0,
                    io_write_bytes_per_sec: 2048.0,
                    pids: 24,
                    net: CgroupNet::Isolated {
                        rx_bytes_per_sec: 5000.0,
                        tx_bytes_per_sec: 2500.0,
                        ifaces: vec![NetIfaceSample {
                            name: "eth0".to_owned(),
                            rx_bytes_per_sec: 5000.0,
                            tx_bytes_per_sec: 2500.0,
                            rx_packets_per_sec: 10.0,
                            tx_packets_per_sec: 5.0,
                            rx_errs_per_sec: 0.0,
                            tx_errs_per_sec: 0.0,
                        }],
                    },
                },
                CgroupSample {
                    id: CgroupId::new("/system.slice/ssh.service"),
                    kind: CgroupKind::SystemdUnit,
                    name: "ssh.service".to_owned(),
                    runtime_id: None,
                    parent: None,
                    cpu_pct: 0.1,
                    mem_bytes: 8 * 1024 * 1024,
                    mem_anon_bytes: 4 * 1024 * 1024,
                    mem_file_bytes: 4 * 1024 * 1024,
                    io_read_bytes_per_sec: 0.0,
                    io_write_bytes_per_sec: 0.0,
                    pids: 2,
                    net: CgroupNet::Host,
                },
            ],
            omitted: 0,
            no_rates: vec![1],
        };
        let json = serde_json::to_string(&ev).expect("serialize NodeEvent::Cgroups");
        let back: NodeEvent = serde_json::from_str(&json).expect("deserialize NodeEvent::Cgroups");
        assert_eq!(back, ev);
    }
}
