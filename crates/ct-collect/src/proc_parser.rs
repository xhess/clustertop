//! Pure Tier 0 process probe parser and delta computation.

use std::collections::HashMap;

use ct_proto::{CgroupId, ProcessSample, PROC_PROBE_SCRIPT_VERSION};

use crate::cgroup_classify::canonical_cgroup_id;
use crate::parser::ParseError;

const DEFAULT_CLK_TCK: u64 = 100;
const DEFAULT_PAGE_SIZE: u64 = 4096;

/// Parsed process entry from a single `CTPROCPROBE` tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawProcEntry {
    /// Process ID.
    pub pid: u32,
    /// Parent process ID.
    pub ppid: u32,
    /// Real user ID.
    pub uid: u32,
    /// Resolved username from `/etc/passwd`, or numeric UID string.
    pub user: String,
    /// Single-character process state from `/proc/[pid]/stat`.
    pub state: char,
    /// Cumulative `utime + stime` in `CLK_TCK` jiffies.
    pub cpu_ticks: u64,
    /// Process start time in `CLK_TCK` jiffies since boot (for PID-reuse detection).
    pub start_ticks: u64,
    /// Resident set size in bytes.
    pub mem_bytes: u64,
    /// Command line, or `[comm]` fallback when `/proc/[pid]/cmdline` is empty.
    pub command: String,
    /// Canonical cgroup v2 path from `/proc/[pid]/cgroup`, if available.
    pub cgroup: Option<CgroupId>,
}

/// Parsed snapshot of all processes from one `CTPROCPROBE` tick.
#[derive(Debug, Clone, PartialEq)]
pub struct RawProcTick {
    /// Node uptime in seconds from `/proc/uptime`.
    pub uptime_secs: f64,
    /// Clock ticks per second (`CLK_TCK`).
    pub clk_tck: u64,
    /// Memory page size in bytes (`PAGESIZE`).
    pub page_size: u64,
    /// Parsed process entries.
    pub processes: Vec<RawProcEntry>,
}

/// Parses and validates the `CTPROCPROBE <version>` stream header line.
///
/// # Errors
///
/// Returns [`ParseError::InvalidHeader`] if the line does not match `CTPROCPROBE <u32>`,
/// or [`ParseError::UnsupportedVersion`] if the version is not [`PROC_PROBE_SCRIPT_VERSION`].
pub fn parse_proc_header(line: &str) -> Result<u32, ParseError> {
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("CTPROCPROBE ")
        .ok_or_else(|| ParseError::InvalidHeader(trimmed.to_owned()))?;
    let version: u32 = rest
        .trim()
        .parse()
        .map_err(|_| ParseError::InvalidHeader(trimmed.to_owned()))?;
    if version != PROC_PROBE_SCRIPT_VERSION {
        return Err(ParseError::UnsupportedVersion(version));
    }
    Ok(version)
}

/// Parses a single `CTPROCPROBE` tick (optionally preceded by `CTPROCPROBE <version>`)
/// into a [`RawProcTick`].
///
/// Tolerates missing `/proc/[pid]/*` entries or malformed individual process lines,
/// while requiring valid `@T` / `@E` framing and uptime.
///
/// # Errors
///
/// Returns [`ParseError`] if an invalid/unsupported `CTPROCPROBE` header is present,
/// or if `@T` / `@E` framing or uptime is missing or malformed.
pub fn parse_proc_tick(input: &str) -> Result<RawProcTick, ParseError> {
    let mut uptime_secs: Option<f64> = None;
    let mut clk_tck = DEFAULT_CLK_TCK;
    let mut page_size = DEFAULT_PAGE_SIZE;
    let mut saw_start = false;
    let mut saw_end = false;
    let mut uid_map: HashMap<u32, String> = HashMap::new();
    let mut cmdline_map: HashMap<u32, String> = HashMap::new();
    let mut cgroup_map: HashMap<u32, CgroupId> = HashMap::new();
    let mut raw_procs: Vec<(u32, &str)> = Vec::new();
    let mut in_cmdline = false;
    let mut cur_cmd_pid: Option<u32> = None;

    for raw_line in input.lines() {
        let line = raw_line.trim_end_matches('\r');
        if !saw_start {
            if line.trim().is_empty() {
                continue;
            }
            if line.trim_start().starts_with("CTPROCPROBE") {
                parse_proc_header(line)?;
                continue;
            }
        }

        if let Some(rest) = line.strip_prefix("@T ") {
            let (up, hz, pg) = parse_t_marker(rest, clk_tck, page_size)?;
            uptime_secs = Some(up);
            clk_tck = hz;
            page_size = pg;
            saw_start = true;
            in_cmdline = false;
            cur_cmd_pid = None;
            continue;
        }

        if line == "@E" {
            saw_end = true;
            break;
        }

        if !saw_start {
            continue;
        }

        if line == "@C" {
            in_cmdline = true;
            cur_cmd_pid = None;
            continue;
        }

        if in_cmdline {
            parse_cmdline_line(line, &mut cur_cmd_pid, &mut cmdline_map);
            continue;
        }

        if let Some(rest) = line.strip_prefix("U ") {
            parse_uid_line(rest, &mut uid_map);
            continue;
        }

        if let Some(rest) = line.strip_prefix("P ") {
            let mut parts = rest.splitn(2, '\t');
            if let (Some(uid_s), Some(stat_line)) = (parts.next(), parts.next()) {
                if let Ok(uid) = uid_s.trim().parse::<u32>() {
                    raw_procs.push((uid, stat_line));
                }
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("G ") {
            parse_cgroup_line(rest, &mut cgroup_map);
        }
    }

    if !saw_start {
        return Err(ParseError::MissingTickStart);
    }
    if !saw_end {
        return Err(ParseError::MissingTickEnd);
    }
    let uptime_secs = uptime_secs.ok_or(ParseError::MissingTickStart)?;

    let mut processes = Vec::with_capacity(raw_procs.len());
    for (uid, stat_line) in raw_procs {
        if let Some(entry) = parse_stat_line(
            uid,
            stat_line,
            page_size,
            &uid_map,
            &mut cmdline_map,
            &mut cgroup_map,
        ) {
            processes.push(entry);
        }
    }

    Ok(RawProcTick {
        uptime_secs,
        clk_tck,
        page_size,
        processes,
    })
}

fn parse_uid_line(rest: &str, uid_map: &mut HashMap<u32, String>) {
    let mut parts = rest.splitn(2, ' ');
    if let (Some(uid_s), Some(name)) = (parts.next(), parts.next()) {
        if let Ok(uid) = uid_s.parse::<u32>() {
            let name = name.trim();
            if !name.is_empty() {
                uid_map.entry(uid).or_insert_with(|| name.to_owned());
            }
        }
    }
}

fn parse_cgroup_line(rest: &str, cgroup_map: &mut HashMap<u32, CgroupId>) {
    let mut parts = rest.splitn(2, '\t');
    if let (Some(pid_s), Some(cg_path)) = (parts.next(), parts.next()) {
        if let Ok(pid) = pid_s.trim().parse::<u32>() {
            let trimmed = cg_path.trim();
            if !trimmed.is_empty() {
                cgroup_map.insert(pid, canonical_cgroup_id(trimmed));
            }
        }
    }
}

fn parse_t_marker(
    rest: &str,
    mut clk_tck: u64,
    mut page_size: u64,
) -> Result<(f64, u64, u64), ParseError> {
    let mut parts = rest.split_whitespace();
    let up_str = parts
        .next()
        .ok_or_else(|| ParseError::InvalidUptime(rest.to_owned()))?;
    let up: f64 = up_str
        .parse()
        .map_err(|_| ParseError::InvalidUptime(up_str.to_owned()))?;
    if !up.is_finite() || up < 0.0 {
        return Err(ParseError::InvalidUptime(up_str.to_owned()));
    }
    if let Some(hz) = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&v| v > 0)
    {
        clk_tck = hz;
    }
    if let Some(pg) = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&v| v > 0)
    {
        page_size = pg;
    }
    Ok((up, clk_tck, page_size))
}

fn parse_cmdline_line(
    line: &str,
    cur_cmd_pid: &mut Option<u32>,
    cmdline_map: &mut HashMap<u32, String>,
) {
    if let Some(path) = line
        .strip_prefix("==> ")
        .and_then(|s| s.strip_suffix(" <=="))
    {
        *cur_cmd_pid = parse_cmdline_header_pid(path.trim());
    } else if let Some(pid) = *cur_cmd_pid {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            let entry = cmdline_map.entry(pid).or_default();
            if !entry.is_empty() {
                entry.push(' ');
            }
            entry.push_str(trimmed);
        }
    }
}

fn parse_cmdline_header_pid(path: &str) -> Option<u32> {
    path.strip_prefix("/proc/")?
        .strip_suffix("/cmdline")?
        .parse::<u32>()
        .ok()
}

fn parse_stat_line(
    uid: u32,
    stat_line: &str,
    page_size: u64,
    uid_map: &HashMap<u32, String>,
    cmdline_map: &mut HashMap<u32, String>,
    cgroup_map: &mut HashMap<u32, CgroupId>,
) -> Option<RawProcEntry> {
    let open_paren = stat_line.find('(')?;
    let close_paren = stat_line.rfind(')')?;
    if close_paren <= open_paren {
        return None;
    }

    let pid: u32 = stat_line[..open_paren].trim().parse().ok()?;
    let comm = &stat_line[open_paren + 1..close_paren];
    let after = stat_line[close_paren + 1..].trim_start();
    let mut fields = after.split_whitespace();
    // Field 3 (`state`) is index 0; field 24 (`rss`) is index 21.
    let state = fields.next()?.chars().next().unwrap_or('?');
    let parent_pid: u32 = fields.next()?.parse().ok()?;
    let utime: u64 = fields.nth(9)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    let start_ticks: u64 = fields.nth(6)?.parse().ok()?;
    let rss_pages = u64::try_from(fields.nth(1)?.parse::<i64>().ok()?.max(0)).unwrap_or(0);

    let user = uid_map
        .get(&uid)
        .cloned()
        .unwrap_or_else(|| uid.to_string());
    let command = match cmdline_map.remove(&pid) {
        Some(cmd) if !cmd.trim().is_empty() => {
            if cmd.trim().len() == cmd.len() {
                cmd
            } else {
                cmd.trim().to_owned()
            }
        }
        _ => format!("[{comm}]"),
    };

    Some(RawProcEntry {
        pid,
        ppid: parent_pid,
        uid,
        user,
        state,
        cpu_ticks: utime.saturating_add(stime),
        start_ticks,
        mem_bytes: rss_pages.saturating_mul(page_size),
        command,
        cgroup: cgroup_map.remove(&pid),
    })
}

/// Computes per-process CPU percentages and metadata from two consecutive [`RawProcTick`]s.
///
/// Handles process exits (absent in `cur`), new processes, PID reuse (via `start_ticks`
/// comparison), node reboots (`cur.uptime_secs < prev.uptime_secs`), and non-positive `dt`.
#[must_use]
pub fn diff_processes(prev: &RawProcTick, cur: &RawProcTick) -> Vec<ProcessSample> {
    let dt = cur.uptime_secs - prev.uptime_secs;
    let valid_dt = cur.uptime_secs >= prev.uptime_secs && dt.is_finite() && dt > 0.0;

    #[allow(clippy::cast_precision_loss)]
    let denom = if valid_dt {
        dt * (cur.clk_tck.max(1) as f64)
    } else {
        0.0
    };

    let prev_by_pid: HashMap<u32, &RawProcEntry> = if valid_dt {
        prev.processes.iter().map(|p| (p.pid, p)).collect()
    } else {
        HashMap::new()
    };

    cur.processes
        .iter()
        .map(|p| {
            let cpu_pct = if valid_dt && denom > 0.0 {
                match prev_by_pid.get(&p.pid) {
                    Some(prev_p) if prev_p.start_ticks == p.start_ticks => {
                        let d_ticks = p.cpu_ticks.saturating_sub(prev_p.cpu_ticks);
                        #[allow(clippy::cast_precision_loss)]
                        let pct = (d_ticks as f64 / denom) * 100.0;
                        if pct.is_finite() && pct >= 0.0 {
                            pct
                        } else {
                            0.0
                        }
                    }
                    _ => 0.0,
                }
            } else {
                0.0
            };

            ProcessSample {
                pid: p.pid,
                ppid: p.ppid,
                uid: p.uid,
                user: p.user.clone(),
                cpu_pct,
                mem_bytes: p.mem_bytes,
                state: p.state,
                command: p.command.clone(),
                cgroup: p.cgroup.clone(),
            }
        })
        .collect()
}
