//! Pure Tier 0 process probe parser and delta computation.

use std::collections::HashMap;

use ct_proto::{CgroupId, ProcessSample, PROC_PROBE_SCRIPT_VERSION};

use crate::cgroup_classify::canonical_cgroup_id;
use crate::parser::{parse_uptime_str, ParseError};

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
        if let Some(mut entry) = parse_stat_line(uid, stat_line, page_size, &uid_map) {
            if let Some(cmd) = cmdline_map.remove(&entry.pid) {
                apply_cmdline(&mut entry, cmd);
            }
            entry.cgroup = cgroup_map.remove(&entry.pid);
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
            if let Some(id) = process_cgroup_id(cg_path) {
                cgroup_map.insert(pid, id);
            }
        }
    }
}

fn process_cgroup_id(path: &str) -> Option<CgroupId> {
    let trimmed = path.trim();
    (!trimmed.is_empty()).then(|| canonical_cgroup_id(trimmed))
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
        if !line.trim().is_empty() {
            append_cmdline(cmdline_map.entry(pid).or_default(), line);
        }
    }
}

/// Appends one line of a command line: trimmed, blank lines skipped, joined by spaces.
fn append_cmdline(command: &mut String, line: &str) {
    let trimmed = line.trim();
    if !trimmed.is_empty() {
        if !command.is_empty() {
            command.push(' ');
        }
        command.push_str(trimmed);
    }
}

/// Replaces the `[comm]` fallback with `cmd` unless `cmd` is blank.
fn apply_cmdline(entry: &mut RawProcEntry, cmd: String) {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return;
    }
    entry.command = if trimmed.len() == cmd.len() {
        cmd
    } else {
        trimmed.to_owned()
    };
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

    Some(RawProcEntry {
        pid,
        ppid: parent_pid,
        uid,
        user,
        state,
        cpu_ticks: utime.saturating_add(stime),
        start_ticks,
        mem_bytes: rss_pages.saturating_mul(page_size),
        command: format!("[{comm}]"),
        cgroup: None,
    })
}

/// Builds a [`RawProcTick`] from already separated per-process `/proc` contents.
///
/// For collectors that read `/proc` themselves (the agent). It applies the same field
/// rules as [`parse_proc_tick`] without a text framing step, so no file content can be
/// mistaken for a section marker.
#[derive(Debug)]
pub struct ProcTickBuilder {
    tick: RawProcTick,
    uid_map: HashMap<u32, String>,
}

impl ProcTickBuilder {
    /// Starts a tick from the contents of `/proc/uptime`; `None` if it is not a valid
    /// uptime. Zero `clk_tck` or `page_size` select the defaults.
    #[must_use]
    pub fn new(uptime: &str, clk_tck: u64, page_size: u64) -> Option<Self> {
        let or_default = |v, default| if v > 0 { v } else { default };
        Some(Self {
            tick: RawProcTick {
                uptime_secs: parse_uptime_str(uptime)?,
                clk_tck: or_default(clk_tck, DEFAULT_CLK_TCK),
                page_size: or_default(page_size, DEFAULT_PAGE_SIZE),
                processes: Vec::new(),
            },
            uid_map: HashMap::new(),
        })
    }

    /// Adds the contents of `/etc/passwd`; call before [`ProcTickBuilder::process`].
    pub fn passwd(&mut self, passwd: &str) {
        for line in passwd.lines() {
            let mut fields = line.split(':');
            let (Some(name), Some(_), Some(uid)) = (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let name = name.trim();
            if let Ok(uid) = uid.parse::<u32>() {
                if !name.is_empty() {
                    self.uid_map.entry(uid).or_insert_with(|| name.to_owned());
                }
            }
        }
    }

    /// Adds one process: real `uid`, the first line of `stat`, the `cmdline` text with
    /// NULs already replaced by spaces, and the cgroup v2 path (the `0::` line without
    /// its prefix). Malformed `stat` lines are skipped.
    pub fn process(&mut self, uid: u32, stat_line: &str, cmdline: &str, cgroup: Option<&str>) {
        let Some(mut entry) = parse_stat_line(uid, stat_line, self.tick.page_size, &self.uid_map)
        else {
            return;
        };
        let mut command = String::new();
        for line in cmdline.lines() {
            append_cmdline(&mut command, line);
        }
        apply_cmdline(&mut entry, command);
        entry.cgroup = cgroup.and_then(process_cgroup_id);
        self.tick.processes.push(entry);
    }

    /// Returns the finished tick.
    #[must_use]
    pub fn finish(self) -> RawProcTick {
        self.tick
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_matches_the_text_parser() {
        let stat_a = "7 (work (a) er) S 1 7 7 0 -1 0 0 0 0 0 11 22 0 0 20 0 1 0 333 4096 5 0";
        let stat_b = "8 (kthread) I 2 0 0 0 -1 0 0 0 0 0 0 1 0 0 20 0 1 0 9 0 0 0";
        let text = format!(
            "@T 50.5 250 8192\nU 0 root\nU 1000 user-a\nU 1000 shadowed\nP 1000\t{stat_a}\n\
             G 7\t/system.slice/app.service\nP 4242\t{stat_b}\n@C\n\
             ==> /proc/7/cmdline <==\n/usr/bin/app --x \n second \n\n==> /proc/8/cmdline <==\n\n@E\n"
        );
        let parsed = parse_proc_tick(&text).expect("text tick");

        let mut b = ProcTickBuilder::new("50.5 99.0\n", 250, 8192).expect("uptime");
        b.passwd(
            "root:x:0:0::/root:/bin/sh\n# comment\nuser-a:x:1000:1000::/:/bin/sh\n\
             shadowed:x:1000:1000::/:/bin/sh\n",
        );
        b.process(
            1000,
            stat_a,
            "/usr/bin/app --x \n second ",
            Some("/system.slice/app.service"),
        );
        b.process(4242, stat_b, "", None);
        b.process(0, "garbage", "ignored", None);
        let built = b.finish();

        assert_eq!(built, parsed);
        assert_eq!(built.processes[0].command, "/usr/bin/app --x second");
        assert_eq!(built.processes[1].command, "[kthread]");
        assert_eq!(built.processes[1].user, "4242");
    }

    #[test]
    fn builder_cmdline_cannot_inject_markers() {
        let stat = "7 (a) S 1 7 7 0 -1 0 0 0 0 0 1 1 0 0 20 0 1 0 3 4096 5 0";
        let mut b = ProcTickBuilder::new("1.0", 0, 0).expect("uptime");
        b.process(0, stat, "x\n@E\n==> /proc/1/cmdline <==\ny", None);
        let tick = b.finish();
        assert_eq!((tick.clk_tck, tick.page_size), (100, 4096));
        assert_eq!(tick.processes[0].command, "x @E ==> /proc/1/cmdline <== y");
        assert!(ProcTickBuilder::new("nonsense", 100, 4096).is_none());
    }
}
