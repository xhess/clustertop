//! Pure Tier 0 cgroup v2 probe parser and delta computation.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

use ct_proto::{CgroupId, CgroupNet, CgroupSample, NetIfaceRaw, CGROUP_PROBE_SCRIPT_VERSION};

use crate::cgroup_classify::{canonical_cgroup_id, classify_cgroup};
use crate::delta::{compute_net_sample, rate};
use crate::parser::{parse_net_dev, parse_uptime_str, ParseError};
use crate::tick_buffer::{cgroup_owner, Pool};

const CGROUP_FS_PREFIX: &str = "/sys/fs/cgroup";

/// Estimated bytes a [`CgroupBaseline`] may hold.
const MAX_BASELINE_BYTES: usize = 256 * 1024;
/// Charged per cgroup and per interface on top of their sizes, for allocator overhead.
const ALLOC_COST: usize = 16;

/// Raw per-cgroup counters parsed from a single `CTCGPROBE` tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawCgroupEntry {
    /// Canonical cgroup path relative to `/sys/fs/cgroup` (e.g. `"/lxc.payload.app-01"`).
    pub id: CgroupId,
    /// Cumulative CPU usage in microseconds from `cpu.stat` (`usage_usec`).
    pub cpu_usage_usec: u64,
    /// Current memory usage in bytes from `memory.current`.
    pub mem_bytes: u64,
    /// Anonymous memory in bytes from `memory.stat` (`anon`).
    pub mem_anon_bytes: u64,
    /// Page cache / file memory in bytes from `memory.stat` (`file`).
    pub mem_file_bytes: u64,
    /// Cumulative bytes read across all block devices from `io.stat` (`rbytes`).
    pub io_rbytes: u64,
    /// Cumulative bytes written across all block devices from `io.stat` (`wbytes`).
    pub io_wbytes: u64,
    /// Current PID count from `pids.current`.
    pub pids: u64,
    /// First PID listed in `cgroup.procs`, if any.
    pub init_pid: Option<u32>,
}

impl RawCgroupEntry {
    fn new(id: CgroupId) -> Self {
        Self {
            id,
            cpu_usage_usec: 0,
            mem_bytes: 0,
            mem_anon_bytes: 0,
            mem_file_bytes: 0,
            io_rbytes: 0,
            io_wbytes: 0,
            pids: 0,
            init_pid: None,
        }
    }
}

/// Parsed snapshot of all cgroups and network namespaces from one `CTCGPROBE` tick.
#[derive(Debug, Clone, PartialEq)]
pub struct RawCgroupTick {
    /// Node uptime in seconds from `/proc/uptime`.
    pub uptime_secs: f64,
    /// Host `/proc/net/dev` counters.
    pub host_net: Vec<NetIfaceRaw>,
    /// Host network namespace identifier from `readlink /proc/1/ns/net`, if readable.
    pub host_netns: Option<String>,
    /// Per-PID network namespace identifiers from `N <pid> <netns>`.
    pub pid_netns: HashMap<u32, String>,
    /// Per-PID `/proc/<pid>/net/dev` counters (only present when readable).
    pub pid_net: HashMap<u32, Vec<NetIfaceRaw>>,
    /// Discovered cgroup entries.
    pub cgroups: Vec<RawCgroupEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CgroupFileKind {
    CpuStat,
    MemoryCurrent,
    MemoryStat,
    IoStat,
    PidsCurrent,
    CgroupProcs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileTarget {
    Ignore,
    HostNet,
    PidNet(u32),
    CgroupFile(usize, CgroupFileKind),
}

/// Parses and validates the `CTCGPROBE <version>` stream header line.
///
/// # Errors
///
/// Returns [`ParseError::InvalidHeader`] if the line does not match `CTCGPROBE <u32>`,
/// or [`ParseError::UnsupportedVersion`] if the version is not [`CGROUP_PROBE_SCRIPT_VERSION`].
pub fn parse_cgroup_header(line: &str) -> Result<u32, ParseError> {
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("CTCGPROBE ")
        .ok_or_else(|| ParseError::InvalidHeader(trimmed.to_owned()))?;
    let version: u32 = rest
        .trim()
        .parse()
        .map_err(|_| ParseError::InvalidHeader(trimmed.to_owned()))?;
    if version != CGROUP_PROBE_SCRIPT_VERSION {
        return Err(ParseError::UnsupportedVersion(version));
    }
    Ok(version)
}

/// Parses a single `CTCGPROBE` tick (optionally preceded by `CTCGPROBE <version>`)
/// into a [`RawCgroupTick`].
///
/// Missing or permission-denied cgroup or `/proc/<pid>/net/dev` files are tolerated.
///
/// # Errors
///
/// Returns [`ParseError`] if an invalid/unsupported `CTCGPROBE` header is present,
/// or if `@T` / `@E` framing or uptime is missing or malformed.
pub fn parse_cgroup_tick(input: &str) -> Result<RawCgroupTick, ParseError> {
    let mut uptime_secs: Option<f64> = None;
    let mut saw_start = false;
    let mut saw_end = false;
    let mut in_files = false;
    let mut target = FileTarget::Ignore;

    let mut host_netns: Option<String> = None;
    let mut pid_netns: HashMap<u32, String> = HashMap::new();
    let mut host_net_lines: Vec<&str> = Vec::new();
    let mut pid_net_lines: HashMap<u32, Vec<&str>> = HashMap::new();

    let mut cgroups: Vec<RawCgroupEntry> = Vec::new();
    let mut cgroup_idx: HashMap<CgroupId, usize> = HashMap::new();

    for raw_line in input.lines() {
        let line = raw_line.trim_end_matches('\r');

        if !saw_start {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("CTCGPROBE") {
                parse_cgroup_header(trimmed)?;
                continue;
            }
            if let Some(rest) = line
                .strip_prefix("@T ")
                .or_else(|| (line == "@T").then_some(""))
            {
                saw_start = true;
                uptime_secs = parse_uptime_str(rest);
                if uptime_secs.is_none() && !rest.trim().is_empty() {
                    return Err(ParseError::InvalidUptime(rest.trim().to_owned()));
                }
                continue;
            }
            continue;
        }

        if line.trim() == "@E" {
            saw_end = true;
            break;
        }

        if !in_files {
            if line.trim() == "@F" {
                in_files = true;
                target = FileTarget::Ignore;
                continue;
            }
            if let Some(rest) = line.strip_prefix("N ") {
                parse_netns_line(rest, &mut host_netns, &mut pid_netns);
            }
            continue;
        }

        if let Some(path) = line
            .strip_prefix("==> ")
            .and_then(|s| s.strip_suffix(" <=="))
        {
            let path = unquote_header_path(path.trim());
            target = resolve_file_target(&path, &mut cgroups, &mut cgroup_idx);
            continue;
        }

        match target {
            FileTarget::Ignore => {}
            FileTarget::HostNet => host_net_lines.push(line),
            FileTarget::PidNet(pid) => pid_net_lines.entry(pid).or_default().push(line),
            FileTarget::CgroupFile(idx, kind) => {
                parse_cgroup_file_line(&mut cgroups[idx], kind, line);
            }
        }
    }

    if !saw_start {
        return Err(ParseError::MissingTickStart);
    }
    if !saw_end {
        return Err(ParseError::MissingTickEnd);
    }

    let uptime_secs = uptime_secs.ok_or_else(|| ParseError::InvalidUptime(String::new()))?;
    let host_net = parse_net_dev(&host_net_lines);
    let pid_net = pid_net_lines
        .into_iter()
        .filter_map(|(pid, lines)| {
            let parsed = parse_net_dev(&lines);
            (!parsed.is_empty()).then_some((pid, parsed))
        })
        .collect();

    Ok(RawCgroupTick {
        uptime_secs,
        host_net,
        host_netns,
        pid_netns,
        pid_net,
        cgroups,
    })
}

fn parse_netns_line(
    rest: &str,
    host_netns: &mut Option<String>,
    pid_netns: &mut HashMap<u32, String>,
) {
    let mut parts = rest.split_whitespace();
    let (Some(pid_s), Some(ns)) = (parts.next(), parts.next()) else {
        return;
    };
    let Ok(pid) = pid_s.parse::<u32>() else {
        return;
    };
    insert_netns(pid, ns, host_netns, pid_netns);
}

/// PID 1 stands for the host namespace.
fn insert_netns(
    pid: u32,
    ns: &str,
    host_netns: &mut Option<String>,
    pid_netns: &mut HashMap<u32, String>,
) {
    if pid == 1 {
        *host_netns = Some(ns.to_owned());
    } else {
        pid_netns.insert(pid, ns.to_owned());
    }
}

/// Undoes the shell quoting GNU `head` applies to unusual header paths.
///
/// Unquoted paths (busybox `head`, the agent) are absolute, so a leading quote is unambiguous.
/// A malformed quoted word is returned unchanged.
pub(crate) fn unquote_header_path(path: &str) -> Cow<'_, str> {
    if !path.starts_with(['\'', '"']) {
        return Cow::Borrowed(path);
    }
    unquote_shell_word(path.as_bytes()).map_or(Cow::Borrowed(path), |bytes| {
        Cow::Owned(String::from_utf8_lossy(&bytes).into_owned())
    })
}

/// Decodes a word made of `'...'`, `"..."`, `$'...'` and `\x` parts; `None` if unterminated.
fn unquote_shell_word(word: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(word.len());
    let mut bytes = word.iter().copied().peekable();
    while let Some(b) = bytes.next() {
        match b {
            b'\'' => loop {
                match bytes.next()? {
                    b'\'' => break,
                    c => out.push(c),
                }
            },
            b'"' => loop {
                match bytes.next()? {
                    b'"' => break,
                    b'\\' => {
                        let c = bytes.next()?;
                        if !matches!(c, b'$' | b'`' | b'"' | b'\\') {
                            out.push(b'\\');
                        }
                        out.push(c);
                    }
                    c => out.push(c),
                }
            },
            b'$' if bytes.next_if_eq(&b'\'').is_some() => loop {
                match bytes.next()? {
                    b'\'' => break,
                    b'\\' => out.push(match bytes.next()? {
                        b'a' => 0x07,
                        b'b' => 0x08,
                        b'f' => 0x0c,
                        b'n' => b'\n',
                        b'r' => b'\r',
                        b't' => b'\t',
                        b'v' => 0x0b,
                        first @ b'0'..=b'7' => {
                            let mut value = first - b'0';
                            for _ in 0..2 {
                                let Some(d) = bytes.next_if(|d| (b'0'..=b'7').contains(d)) else {
                                    break;
                                };
                                value = value.wrapping_mul(8).wrapping_add(d - b'0');
                            }
                            value
                        }
                        c => c,
                    }),
                    c => out.push(c),
                }
            },
            b'\\' => out.push(bytes.next()?),
            c => out.push(c),
        }
    }
    Some(out)
}

fn resolve_file_target(
    path: &str,
    cgroups: &mut Vec<RawCgroupEntry>,
    cgroup_idx: &mut HashMap<CgroupId, usize>,
) -> FileTarget {
    if path == "/proc/net/dev" {
        return FileTarget::HostNet;
    }
    if let Some(pid) = path
        .strip_prefix("/proc/")
        .and_then(|s| s.strip_suffix("/net/dev"))
        .and_then(|s| s.parse::<u32>().ok())
    {
        return FileTarget::PidNet(pid);
    }
    if let Some(rel) = path.strip_prefix(CGROUP_FS_PREFIX) {
        if let Some((dir_part, file_name)) = rel.rsplit_once('/') {
            if let Some(kind) = file_kind(file_name) {
                let idx = cgroup_entry(dir_part, cgroups, cgroup_idx);
                return FileTarget::CgroupFile(idx, kind);
            }
        }
    }
    FileTarget::Ignore
}

fn file_kind(file_name: &str) -> Option<CgroupFileKind> {
    match file_name {
        "cpu.stat" => Some(CgroupFileKind::CpuStat),
        "memory.current" => Some(CgroupFileKind::MemoryCurrent),
        "memory.stat" => Some(CgroupFileKind::MemoryStat),
        "io.stat" => Some(CgroupFileKind::IoStat),
        "pids.current" => Some(CgroupFileKind::PidsCurrent),
        "cgroup.procs" => Some(CgroupFileKind::CgroupProcs),
        _ => None,
    }
}

/// Index of the entry for the cgroup directory `dir`, added if new.
fn cgroup_entry(
    dir: &str,
    cgroups: &mut Vec<RawCgroupEntry>,
    cgroup_idx: &mut HashMap<CgroupId, usize>,
) -> usize {
    let id = canonical_cgroup_id(dir);
    *cgroup_idx.entry(id.clone()).or_insert_with(|| {
        cgroups.push(RawCgroupEntry::new(id));
        cgroups.len() - 1
    })
}

/// Builds a [`RawCgroupTick`] from already separated file contents.
///
/// For collectors that read the files themselves (the agent). It applies the same field
/// rules as [`parse_cgroup_tick`] without a text framing step, so no name or file
/// content can be mistaken for a header or section marker.
#[derive(Debug)]
pub struct CgroupTickBuilder {
    tick: RawCgroupTick,
    cgroup_idx: HashMap<CgroupId, usize>,
}

impl CgroupTickBuilder {
    /// Starts a tick from the contents of `/proc/uptime`; `None` if it is not a valid
    /// uptime.
    #[must_use]
    pub fn new(uptime: &str) -> Option<Self> {
        Some(Self {
            tick: RawCgroupTick {
                uptime_secs: parse_uptime_str(uptime)?,
                host_net: Vec::new(),
                host_netns: None,
                pid_netns: HashMap::new(),
                pid_net: HashMap::new(),
                cgroups: Vec::new(),
            },
            cgroup_idx: HashMap::new(),
        })
    }

    /// Adds the target of `/proc/<pid>/ns/net`; PID 1 is the host.
    pub fn netns(&mut self, pid: u32, ns: &str) {
        let tick = &mut self.tick;
        insert_netns(pid, ns, &mut tick.host_netns, &mut tick.pid_netns);
    }

    /// Sets the contents of the host `/proc/net/dev`.
    pub fn host_net(&mut self, net_dev: &str) {
        self.tick.host_net = parse_net_dev(&net_dev.lines().collect::<Vec<_>>());
    }

    /// Adds the contents of `/proc/<pid>/net/dev`.
    pub fn pid_net(&mut self, pid: u32, net_dev: &str) {
        let parsed = parse_net_dev(&net_dev.lines().collect::<Vec<_>>());
        if !parsed.is_empty() {
            self.tick.pid_net.insert(pid, parsed);
        }
    }

    /// Adds the contents of `file` in the cgroup directory `dir` (relative to
    /// `/sys/fs/cgroup`, without a leading slash). Unknown files are ignored.
    pub fn cgroup_file(&mut self, dir: &str, file: &str, content: &str) {
        let Some(kind) = file_kind(file) else {
            return;
        };
        let cgroups = &mut self.tick.cgroups;
        let idx = cgroup_entry(&format!("/{dir}"), cgroups, &mut self.cgroup_idx);
        for line in content.lines() {
            parse_cgroup_file_line(&mut cgroups[idx], kind, line);
        }
    }

    /// Returns the finished tick.
    #[must_use]
    pub fn finish(self) -> RawCgroupTick {
        self.tick
    }
}

fn parse_cgroup_file_line(entry: &mut RawCgroupEntry, kind: CgroupFileKind, line: &str) {
    match kind {
        CgroupFileKind::CpuStat => {
            if let Some(v) = line
                .strip_prefix("usage_usec ")
                .and_then(|s| s.trim().parse::<u64>().ok())
            {
                entry.cpu_usage_usec = v;
            }
        }
        CgroupFileKind::MemoryCurrent => {
            if let Ok(v) = line.trim().parse::<u64>() {
                entry.mem_bytes = v;
            }
        }
        CgroupFileKind::MemoryStat => {
            if let Some(v) = line
                .strip_prefix("anon ")
                .and_then(|s| s.trim().parse::<u64>().ok())
            {
                entry.mem_anon_bytes = v;
            } else if let Some(v) = line
                .strip_prefix("file ")
                .and_then(|s| s.trim().parse::<u64>().ok())
            {
                entry.mem_file_bytes = v;
            }
        }
        CgroupFileKind::IoStat => {
            for tok in line.split_whitespace() {
                if let Some(v) = tok
                    .strip_prefix("rbytes=")
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    entry.io_rbytes = entry.io_rbytes.saturating_add(v);
                } else if let Some(v) = tok
                    .strip_prefix("wbytes=")
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    entry.io_wbytes = entry.io_wbytes.saturating_add(v);
                }
            }
        }
        CgroupFileKind::PidsCurrent => {
            if let Ok(v) = line.trim().parse::<u64>() {
                entry.pids = v;
            }
        }
        CgroupFileKind::CgroupProcs => {
            if entry.init_pid.is_none() {
                if let Ok(pid) = line.trim().parse::<u32>() {
                    entry.init_pid = Some(pid);
                }
            }
        }
    }
}

/// What a delta reads from the previous values of one cgroup.
#[derive(Debug, Clone, Copy)]
struct Previous<'a> {
    cpu_usage_usec: u64,
    io_rbytes: u64,
    io_wbytes: u64,
    /// `net/dev` of the first process; empty if unknown.
    net: &'a [NetIfaceRaw],
}

impl<'a> Previous<'a> {
    fn of(tick: &'a RawCgroupTick, entry: &RawCgroupEntry) -> Self {
        Self {
            cpu_usage_usec: entry.cpu_usage_usec,
            io_rbytes: entry.io_rbytes,
            io_wbytes: entry.io_wbytes,
            net: entry
                .init_pid
                .and_then(|pid| tick.pid_net.get(&pid))
                .map_or(&[], Vec::as_slice),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BaselineEntry {
    id: CgroupId,
    cpu_usage_usec: u64,
    io_rbytes: u64,
    io_wbytes: u64,
    /// Empty in the host network namespace.
    net: Box<[NetIfaceRaw]>,
}

/// The part of a [`RawCgroupTick`] that the next delta reads, bounded in size.
///
/// For collectors that keep many baselines (the agent daemon, one per client). Only
/// classified cgroups are kept, and no `net/dev` of processes in the host network
/// namespace. About 256 KiB (estimated, not measured per allocation) are shared max-min fairly between owners as
/// in [`crate::CgroupTickBuffer`]; cgroups left out have no rates in the next delta,
/// which reports them as zero.
#[derive(Debug, Clone, PartialEq)]
pub struct CgroupBaseline {
    uptime_secs: f64,
    entries: Box<[BaselineEntry]>,
}

impl CgroupBaseline {
    /// The baseline of `tick`.
    #[must_use]
    pub fn new(tick: &RawCgroupTick) -> Self {
        Self::with_limit(tick, MAX_BASELINE_BYTES)
    }

    fn with_limit(tick: &RawCgroupTick, limit: usize) -> Self {
        let host_names = iface_names(&tick.host_net);
        let net_of = |entry: &RawCgroupEntry| -> &[NetIfaceRaw] {
            match entry.init_pid {
                Some(pid) => match tick.pid_net.get(&pid) {
                    Some(net) if !in_host_netns(tick, &host_names, pid, net) => net,
                    _ => &[],
                },
                None => &[],
            }
        };

        let mut pool = Pool::new(limit);
        let mut keep = vec![false; tick.cgroups.len()];
        for (idx, (entry, seq)) in tick.cgroups.iter().zip(0_u32..).enumerate() {
            let id = entry.id.as_str();
            if classify_cgroup(id).is_none() {
                continue;
            }
            let cost = net_of(entry).iter().fold(
                size_of::<BaselineEntry>() + id.len() + ALLOC_COST,
                |sum, iface| sum + size_of::<NetIfaceRaw>() + iface.name.len() + ALLOC_COST,
            );
            keep[idx] = true;
            let owner = cgroup_owner(id);
            for dropped in pool.add(owner, seq, cost) {
                keep[dropped as usize] = false;
            }
        }

        Self {
            uptime_secs: tick.uptime_secs,
            entries: tick
                .cgroups
                .iter()
                .zip(keep)
                .filter(|&(_, keep)| keep)
                .map(|(entry, _)| BaselineEntry {
                    id: entry.id.clone(),
                    cpu_usage_usec: entry.cpu_usage_usec,
                    io_rbytes: entry.io_rbytes,
                    io_wbytes: entry.io_wbytes,
                    net: net_of(entry).into(),
                })
                .collect(),
        }
    }

    /// Like [`diff_cgroups`], with this baseline as the previous tick. Also returns the
    /// IDs of classified cgroups that had no previous values (including newly created
    /// cgroups), whose rates are unknown and reported as zero.
    #[must_use]
    pub fn diff(&self, cur: &RawCgroupTick) -> (Vec<CgroupSample>, HashSet<CgroupId>) {
        let prev = self.entries.iter().map(|e| {
            let previous = Previous {
                cpu_usage_usec: e.cpu_usage_usec,
                io_rbytes: e.io_rbytes,
                io_wbytes: e.io_wbytes,
                net: &e.net,
            };
            (e.id.as_str(), previous)
        });
        let mut no_rates = HashSet::new();
        let samples = diff_against(self.uptime_secs, prev, cur, Some(&mut no_rates));
        (samples, no_rates)
    }
}

/// Computes classified [`CgroupSample`]s from two consecutive [`RawCgroupTick`]s.
///
/// Unclassified cgroups (root slices, internal `init.scope` / `container` sub-cgroups,
/// `libpod-conmon-*`, `lxc.monitor.*`) are omitted. Handles node reboots, counter wraps,
/// and unreadable or host-shared network namespaces.
#[must_use]
pub fn diff_cgroups(prev: &RawCgroupTick, cur: &RawCgroupTick) -> Vec<CgroupSample> {
    let entries = prev
        .cgroups
        .iter()
        .map(|e| (e.id.as_str(), Previous::of(prev, e)));
    diff_against(prev.uptime_secs, entries, cur, None)
}

fn diff_against<'a>(
    prev_uptime_secs: f64,
    prev: impl Iterator<Item = (&'a str, Previous<'a>)>,
    cur: &RawCgroupTick,
    mut no_rates: Option<&mut HashSet<CgroupId>>,
) -> Vec<CgroupSample> {
    let dt = cur.uptime_secs - prev_uptime_secs;
    let valid_dt = cur.uptime_secs >= prev_uptime_secs && dt.is_finite() && dt > 0.0;

    let prev_by_id: HashMap<&str, Previous<'a>> = if valid_dt {
        prev.collect()
    } else {
        HashMap::new()
    };

    let host_iface_names = iface_names(&cur.host_net);

    cur.cgroups
        .iter()
        .filter_map(|cur_entry| {
            let class = classify_cgroup(cur_entry.id.as_str())?;
            let prev_entry = prev_by_id.get(cur_entry.id.as_str()).copied();

            let (cpu_pct, io_read_bytes_per_sec, io_write_bytes_per_sec) = match prev_entry {
                Some(prev_e) if valid_dt => {
                    let d_usec = cur_entry
                        .cpu_usage_usec
                        .saturating_sub(prev_e.cpu_usage_usec);
                    #[allow(clippy::cast_precision_loss)]
                    let pct = (d_usec as f64 / (dt * 1_000_000.0)) * 100.0;
                    let cpu_pct = if pct.is_finite() && pct >= 0.0 {
                        pct
                    } else {
                        0.0
                    };
                    (
                        cpu_pct,
                        rate(prev_e.io_rbytes, cur_entry.io_rbytes, dt),
                        rate(prev_e.io_wbytes, cur_entry.io_wbytes, dt),
                    )
                }
                _ => {
                    if let Some(missing) = no_rates.as_deref_mut() {
                        missing.insert(cur_entry.id.clone());
                    }
                    (0.0, 0.0, 0.0)
                }
            };

            let net =
                compute_cgroup_net(cur_entry, prev_entry, cur, &host_iface_names, valid_dt, dt);

            Some(CgroupSample {
                id: cur_entry.id.clone(),
                kind: class.kind,
                name: class.name,
                runtime_id: class.runtime_id,
                parent: class.parent,
                cpu_pct,
                mem_bytes: cur_entry.mem_bytes,
                mem_anon_bytes: cur_entry.mem_anon_bytes,
                mem_file_bytes: cur_entry.mem_file_bytes,
                io_read_bytes_per_sec,
                io_write_bytes_per_sec,
                pids: cur_entry.pids,
                net,
            })
        })
        .collect()
}

fn iface_names(ifaces: &[NetIfaceRaw]) -> BTreeSet<&str> {
    ifaces.iter().map(|i| i.name.as_str()).collect()
}

/// Whether `pid` of `tick` shares the host network namespace: by namespace identifier,
/// or, where one of the two is unknown, by having the same interfaces.
fn in_host_netns(
    tick: &RawCgroupTick,
    host_iface_names: &BTreeSet<&str>,
    pid: u32,
    ifaces: &[NetIfaceRaw],
) -> bool {
    if let (Some(host_ns), Some(pid_ns)) = (&tick.host_netns, tick.pid_netns.get(&pid)) {
        host_ns == pid_ns
    } else {
        !host_iface_names.is_empty() && iface_names(ifaces) == *host_iface_names
    }
}

fn compute_cgroup_net(
    cur_entry: &RawCgroupEntry,
    prev: Option<Previous<'_>>,
    cur: &RawCgroupTick,
    host_iface_names: &BTreeSet<&str>,
    valid_dt: bool,
    dt: f64,
) -> CgroupNet {
    let Some(pid) = cur_entry.init_pid else {
        return CgroupNet::Unreadable;
    };
    let Some(cur_ifaces) = cur.pid_net.get(&pid) else {
        return CgroupNet::Unreadable;
    };

    if in_host_netns(cur, host_iface_names, pid, cur_ifaces) {
        return CgroupNet::Host;
    }

    // Empty unless there are previous values for this cgroup.
    let prev_ifaces = prev.map_or(&[][..], |p| p.net);

    let ifaces: Vec<_> = cur_ifaces
        .iter()
        .map(|cur_iface| {
            let prev_iface = prev_ifaces.iter().find(|p| p.name == cur_iface.name);
            compute_net_sample(prev_iface, cur_iface, if valid_dt { dt } else { 0.0 })
        })
        .collect();

    let rx_bytes_per_sec = ifaces
        .iter()
        .filter(|i| i.name != "lo")
        .map(|i| i.rx_bytes_per_sec)
        .sum();
    let tx_bytes_per_sec = ifaces
        .iter()
        .filter(|i| i.name != "lo")
        .map(|i| i.tx_bytes_per_sec)
        .sum();

    CgroupNet::Isolated {
        rx_bytes_per_sec,
        tx_bytes_per_sec,
        ifaces,
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    const HOST: &str = "net:[1]";

    /// Adds a cgroup with one process in the namespace `ns` (`None`: unknown) with `ifaces`.
    fn add(
        t: &mut CgroupTickBuilder,
        dir: &str,
        pid: u32,
        ns: Option<&str>,
        ifaces: &[&str],
        n: u64,
    ) {
        if let Some(ns) = ns {
            t.netns(pid, ns);
        }
        t.pid_net(pid, &net_dev(ifaces, n));
        t.cgroup_file(dir, "cpu.stat", &format!("usage_usec {}\n", n * 1000));
        t.cgroup_file(
            dir,
            "io.stat",
            &format!("8:0 rbytes={n} wbytes={}\n", n * 2),
        );
        t.cgroup_file(dir, "cgroup.procs", &format!("{pid}\n"));
    }

    fn net_dev(ifaces: &[&str], n: u64) -> String {
        let mut text = String::new();
        for i in ifaces {
            let _ = writeln!(text, "{i}: {n} 1 0 0 0 0 0 0 {n} 1 0 0 0 0 0 0");
        }
        text
    }

    fn builder(uptime: u32) -> CgroupTickBuilder {
        let mut t = CgroupTickBuilder::new(&format!("{uptime}.0 0.0")).expect("uptime");
        t.netns(1, HOST);
        t.host_net(&net_dev(&["lo", "eth0"], 1));
        t
    }

    /// Host namespace, isolated, unknown but like the host, unknown and different.
    fn mixed(uptime: u32, n: u64) -> RawCgroupTick {
        let mut t = builder(uptime);
        add(
            &mut t,
            "system.slice/a.service",
            10,
            Some(HOST),
            &["lo", "eth0"],
            n,
        );
        add(
            &mut t,
            "lxc.payload.b",
            20,
            Some("net:[2]"),
            &["lo", "eth0"],
            n,
        );
        add(
            &mut t,
            "system.slice/c.service",
            30,
            None,
            &["lo", "eth0"],
            n,
        );
        add(&mut t, "lxc.payload.d", 40, None, &["lo", "veth0"], n);
        t.cgroup_file("system.slice", "cpu.stat", "usage_usec 1\n");
        t.finish()
    }

    #[test]
    fn a_baseline_gives_the_rates_of_the_full_tick() {
        let (prev, cur) = (mixed(100, 1000), mixed(102, 5000));
        let baseline = CgroupBaseline::new(&prev);
        let (samples, no_rates) = baseline.diff(&cur);
        assert_eq!(samples, diff_cgroups(&prev, &cur));
        assert!(no_rates.is_empty());
        assert!(samples.iter().all(|s| s.cpu_pct > 0.0));
        // A reboot resets the rates in both.
        assert_eq!(
            CgroupBaseline::new(&cur).diff(&prev).0,
            diff_cgroups(&cur, &prev)
        );
    }

    /// Its host counters are not kept, so the first delta cannot compare against them.
    #[test]
    fn a_process_leaving_the_host_namespace_has_no_network_rate_once() {
        let tick = |uptime, ns, n| {
            let mut t = builder(uptime);
            add(
                &mut t,
                "system.slice/a.service",
                10,
                Some(ns),
                &["lo", "eth0"],
                n,
            );
            t.finish()
        };
        let (host, own) = (tick(100, HOST, 1000), tick(102, "net:[2]", 5000));
        let rx = |samples: &[CgroupSample]| match samples[0].net {
            CgroupNet::Isolated {
                rx_bytes_per_sec, ..
            } => rx_bytes_per_sec,
            ref net => panic!("{net:?}"),
        };
        let (first, no_rates) = CgroupBaseline::new(&host).diff(&own);
        assert!(no_rates.is_empty());
        assert!(rx(&first).abs() < f64::EPSILON, "{first:?}");
        assert!(first[0].cpu_pct > 0.0, "{first:?}");

        let (next, _) = CgroupBaseline::new(&own).diff(&tick(104, "net:[2]", 9000));
        assert!(rx(&next) > 0.0, "{next:?}");
    }

    #[test]
    fn a_baseline_keeps_only_what_the_next_delta_reads() {
        let baseline = CgroupBaseline::new(&mixed(100, 1000));
        let kept: Vec<(&str, usize)> = baseline
            .entries
            .iter()
            .map(|e| (e.id.as_str(), e.net.len()))
            .collect();
        // No slice, and no `net/dev` of processes in the host namespace.
        assert_eq!(
            kept,
            [
                ("/system.slice/a.service", 0),
                ("/lxc.payload.b", 2),
                ("/system.slice/c.service", 0),
                ("/lxc.payload.d", 2),
            ]
        );
    }

    #[test]
    fn an_oversized_baseline_is_bounded_and_shared_between_owners() {
        let tick = |uptime, n| {
            let mut t = builder(uptime);
            for i in 0..4000_u32 {
                let dir = format!("lxc.payload.big/system.slice/u{i:04}.service");
                add(&mut t, &dir, 100 + i, Some("net:[2]"), &["lo", "eth0"], n);
            }
            add(
                &mut t,
                "system.slice/small.service",
                50,
                Some("net:[3]"),
                &["eth0"],
                n,
            );
            t.finish()
        };
        let (prev, cur) = (tick(100, 1000), tick(102, 5000));
        let baseline = CgroupBaseline::new(&prev);
        let bytes: usize = baseline
            .entries
            .iter()
            .map(|e| {
                size_of::<BaselineEntry>()
                    + e.id.as_str().len()
                    + ALLOC_COST
                    + e.net
                        .iter()
                        .map(|i| size_of::<NetIfaceRaw>() + i.name.len() + ALLOC_COST)
                        .sum::<usize>()
            })
            .sum();
        assert!(bytes <= MAX_BASELINE_BYTES, "{bytes}");
        assert!(bytes > MAX_BASELINE_BYTES / 2, "{bytes}");

        let ((bounded, no_rates), full) = (baseline.diff(&cur), diff_cgroups(&prev, &cur));
        assert_eq!(bounded.len(), full.len());
        let same = bounded.iter().zip(&full).filter(|(b, f)| b == f).count();
        assert_eq!(same, baseline.entries.len());
        assert_eq!(no_rates.len(), full.len() - baseline.entries.len());
        // The other owner is not displaced, although it comes last.
        assert_eq!(bounded.last(), full.last());
        assert!(!no_rates.contains(&bounded.last().expect("last").id));
        // The rest shows zero rates and is flagged in `no_rates`.
        for (b, _) in bounded.iter().zip(&full).filter(|(b, f)| b != f) {
            assert!(no_rates.contains(&b.id), "missing from no_rates: {}", b.id);
            assert!(b.cpu_pct == 0.0 && b.io_read_bytes_per_sec == 0.0, "{b:?}");
            let CgroupNet::Isolated {
                rx_bytes_per_sec, ..
            } = b.net
            else {
                panic!("{b:?}");
            };
            assert!(rx_bytes_per_sec.abs() < f64::EPSILON, "{b:?}");
        }
    }

    #[test]
    fn one_cgroup_beyond_the_limit_is_left_out() {
        let baseline = CgroupBaseline::with_limit(&mixed(100, 1000), 0);
        assert!(baseline.entries.is_empty());
    }
}
