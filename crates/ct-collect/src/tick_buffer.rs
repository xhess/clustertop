//! Bounded accumulation of on-demand scan ticks (Tier 0).
//!
//! The client feeds the lines of one tick into a buffer and gets back a smaller tick of the
//! same framing for [`crate::parse_proc_tick`] or [`crate::parse_cgroup_tick`]. A tick that
//! exceeds a limit loses entries, never its framing, and memory stays bounded however much
//! the node sends (#0020).

use std::collections::{BTreeSet, HashMap};

use crate::cgroup_parser::unquote_header_path;

/// Bytes kept for process (`P`) and process cgroup (`G`) lines.
const MAX_PROC_BYTES: usize = 4 * 1024 * 1024;
/// Bytes kept for command line (`C`) lines.
const MAX_CMD_BYTES: usize = 2 * 1024 * 1024;
/// Bytes kept for user name (`U`) lines; further users show as numbers.
const MAX_USER_BYTES: usize = 256 * 1024;
/// Bytes kept of a cgroup tick.
const MAX_CGROUP_BYTES: usize = 2 * 1024 * 1024;
/// Bytes kept for network namespace (`N`) lines.
const MAX_NETNS_BYTES: usize = 256 * 1024;
/// Charged per stored line on top of its length, for the bookkeeping around it.
const LINE_COST: usize = 64;

/// The bytes one class of lines holds, shared max-min fairly between users: while over
/// the limit, the user holding the most loses their latest process.
#[derive(Debug)]
struct Pool {
    limit: usize,
    total: usize,
    users: HashMap<u32, (usize, Vec<(u32, usize)>)>,
    by_size: BTreeSet<(usize, u32)>,
}

impl Pool {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            total: 0,
            users: HashMap::new(),
            by_size: BTreeSet::new(),
        }
    }

    /// Charges `cost` for `pid` of `uid`; returns the processes to drop from this pool.
    fn add(&mut self, uid: u32, pid: u32, cost: usize) -> Vec<u32> {
        let (bytes, pids) = self.users.entry(uid).or_default();
        self.by_size.remove(&(*bytes, uid));
        match pids.last_mut() {
            Some((last, charged)) if *last == pid => *charged += cost,
            _ => pids.push((pid, cost)),
        }
        *bytes += cost;
        self.by_size.insert((*bytes, uid));
        self.total += cost;

        let mut dropped = Vec::new();
        while self.total > self.limit {
            let Some((_, largest)) = self.by_size.pop_last() else {
                break;
            };
            let Some((bytes, pids)) = self.users.get_mut(&largest) else {
                continue;
            };
            let Some((pid, cost)) = pids.pop() else {
                continue;
            };
            *bytes -= cost;
            self.total -= cost;
            dropped.push(pid);
            if pids.is_empty() {
                self.users.remove(&largest);
            } else {
                self.by_size.insert((*bytes, largest));
            }
        }
        dropped
    }
}

#[derive(Debug)]
struct ProcLines {
    uid: u32,
    /// Arrival order of the `P` line.
    seq: usize,
    stat: String,
    cgroup: Option<String>,
    cmdline: Option<String>,
}

/// One `CTPROCPROBE` tick with bounded size.
///
/// Command lines have their own budget, so long ones cost command text (the process shows
/// as `[comm]`) before they cost processes. Within each budget no user can displace the
/// processes of a user who holds less of it.
#[derive(Debug)]
pub struct ProcTickBuffer {
    start: String,
    users: String,
    entries: HashMap<u32, ProcLines>,
    procs: Pool,
    cmds: Pool,
    seq: usize,
    omitted: usize,
}

impl Default for ProcTickBuffer {
    fn default() -> Self {
        Self::with_limits(MAX_PROC_BYTES, MAX_CMD_BYTES)
    }
}

impl ProcTickBuffer {
    fn with_limits(proc_bytes: usize, cmd_bytes: usize) -> Self {
        Self {
            start: String::new(),
            users: String::new(),
            entries: HashMap::new(),
            procs: Pool::new(proc_bytes),
            cmds: Pool::new(cmd_bytes),
            seq: 0,
            omitted: 0,
        }
    }

    /// Discards what was collected and starts a tick with its `@T` line.
    pub fn start(&mut self, t_line: &str) {
        *self = Self::with_limits(self.procs.limit, self.cmds.limit);
        t_line.clone_into(&mut self.start);
    }

    /// Adds one line between `@T` and `@E`.
    pub fn push(&mut self, line: &str) {
        let cost = line.len().saturating_add(LINE_COST);
        if line.starts_with("U ") {
            if self.users.len().saturating_add(line.len()) < MAX_USER_BYTES {
                push_line(&mut self.users, line);
            }
        } else if let Some((uid, stat)) = line.strip_prefix("P ").and_then(|r| r.split_once('\t')) {
            let pid = stat.split(' ').next().and_then(|s| s.parse().ok());
            if let (Ok(uid), Some(pid)) = (uid.parse(), pid) {
                self.process(uid, pid, line, cost);
            }
        } else if let Some(pid) = line_pid(line, "G ") {
            let Some(entry) = self.entries.get_mut(&pid) else {
                return;
            };
            if entry.cgroup.is_none() {
                entry.cgroup = Some(line.to_owned());
                let dropped = self.procs.add(entry.uid, pid, cost);
                self.drop_processes(&dropped);
            }
        } else if let Some(pid) = line_pid(line, "C ") {
            let Some(entry) = self.entries.get_mut(&pid) else {
                return;
            };
            if entry.cmdline.is_none() {
                entry.cmdline = Some(line.to_owned());
                for pid in self.cmds.add(entry.uid, pid, cost) {
                    if let Some(entry) = self.entries.get_mut(&pid) {
                        entry.cmdline = None;
                    }
                }
            }
        }
    }

    fn process(&mut self, uid: u32, pid: u32, line: &str, cost: usize) {
        if self.entries.contains_key(&pid) {
            return;
        }
        let entry = ProcLines {
            uid,
            seq: self.seq,
            stat: line.to_owned(),
            cgroup: None,
            cmdline: None,
        };
        self.seq += 1;
        self.entries.insert(pid, entry);
        let dropped = self.procs.add(uid, pid, cost);
        self.drop_processes(&dropped);
    }

    fn drop_processes(&mut self, pids: &[u32]) {
        for pid in pids {
            if self.entries.remove(pid).is_some() {
                self.omitted += 1;
            }
        }
    }

    /// The tick text, ending in `@E`, and the number of processes left out of it.
    pub fn finish(&mut self) -> (String, usize) {
        let mut entries: Vec<_> = self.entries.values().collect();
        entries.sort_unstable_by_key(|e| e.seq);
        let mut text = String::new();
        push_line(&mut text, &self.start);
        text.push_str(&self.users);
        for e in &entries {
            push_line(&mut text, &e.stat);
            if let Some(cgroup) = &e.cgroup {
                push_line(&mut text, cgroup);
            }
        }
        for cmdline in entries.iter().filter_map(|e| e.cmdline.as_deref()) {
            push_line(&mut text, cmdline);
        }
        text.push_str("@E\n");
        let omitted = self.omitted;
        self.start("");
        (text, omitted)
    }
}

fn line_pid(line: &str, prefix: &str) -> Option<u32> {
    line.strip_prefix(prefix)?.split_once('\t')?.0.parse().ok()
}

fn push_line(text: &mut String, line: &str) {
    text.push_str(line);
    text.push('\n');
}

/// The file whose content lines follow a `head` header.
#[derive(Debug, Clone, Copy, Default)]
enum Content {
    /// Nothing more of this file is needed.
    #[default]
    Skip,
    /// Every line.
    All,
    /// The first line.
    First,
    /// Lines starting with one of these keys.
    Keys(&'static [&'static str]),
}

/// The lines of one cgroup, preceded by the `net/dev` of its first process if present.
#[derive(Debug, Default)]
struct Block {
    dir: Option<String>,
    text: String,
    too_big: bool,
}

/// One `CTCGPROBE` tick with bounded size.
///
/// Only the lines the parser reads are kept. When the tick is still too big, the cgroups
/// from there on are left out as a whole; the probe lists shallow levels first, so deeply
/// nested (delegated) cgroups go before system services and containers.
#[derive(Debug)]
pub struct CgroupTickBuffer {
    limit: usize,
    text: String,
    netns_bytes: usize,
    block: Block,
    content: Content,
    in_files: bool,
    full: bool,
    omitted: usize,
}

impl Default for CgroupTickBuffer {
    fn default() -> Self {
        Self::with_limit(MAX_CGROUP_BYTES)
    }
}

impl CgroupTickBuffer {
    fn with_limit(limit: usize) -> Self {
        Self {
            limit,
            text: String::new(),
            netns_bytes: 0,
            block: Block::default(),
            content: Content::Skip,
            in_files: false,
            full: false,
            omitted: 0,
        }
    }

    /// Discards what was collected and starts a tick with its `@T` line.
    pub fn start(&mut self, t_line: &str) {
        *self = Self::with_limit(self.limit);
        push_line(&mut self.text, t_line);
    }

    /// Adds one line between `@T` and `@E`.
    pub fn push(&mut self, line: &str) {
        if !self.in_files {
            if line.trim() == "@F" {
                self.in_files = true;
                push_line(&mut self.text, "@F");
            } else if line.starts_with("N ")
                && self.netns_bytes.saturating_add(line.len()) < MAX_NETNS_BYTES
            {
                self.netns_bytes += line.len() + 1;
                push_line(&mut self.text, line);
            }
            return;
        }
        if let Some(path) = line
            .strip_prefix("==> ")
            .and_then(|s| s.strip_suffix(" <=="))
        {
            self.header(line, &unquote_header_path(path.trim()));
            return;
        }
        if line.is_empty() {
            return;
        }
        match self.content {
            Content::Skip => return,
            Content::All => {}
            Content::First => self.content = Content::Skip,
            Content::Keys(keys) => {
                if !keys.iter().any(|k| line.starts_with(k)) {
                    return;
                }
            }
        }
        self.append(line);
    }

    fn header(&mut self, line: &str, path: &str) {
        let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
        let net = file == "dev" && dir.ends_with("/net");
        self.content = if net {
            Content::All
        } else {
            match file {
                "cpu.stat" => Content::Keys(&["usage_usec "]),
                "memory.stat" => Content::Keys(&["anon ", "file "]),
                "io.stat" => Content::All,
                "memory.current" | "pids.current" | "cgroup.procs" => Content::First,
                _ => Content::Skip,
            }
        };
        if net {
            // A process's `net/dev` comes just before the files of its cgroup.
            self.flush();
        } else if self.block.dir.as_deref() != Some(dir) {
            if self.block.dir.is_some() {
                self.flush();
            }
            self.block.dir = Some(dir.to_owned());
        }
        self.append(line);
    }

    fn append(&mut self, line: &str) {
        let size = self.block.text.len().saturating_add(line.len());
        if size >= self.limit {
            self.block.too_big = true;
        } else {
            push_line(&mut self.block.text, line);
        }
    }

    fn flush(&mut self) {
        let block = std::mem::take(&mut self.block);
        if block.text.is_empty() && !block.too_big {
            return;
        }
        self.full |= block.too_big || self.text.len().saturating_add(block.text.len()) > self.limit;
        if !self.full {
            self.text.push_str(&block.text);
        } else if block.dir.is_some() {
            self.omitted += 1;
        }
    }

    /// The tick text, ending in `@E`, and the number of cgroups left out of it.
    pub fn finish(&mut self) -> (String, usize) {
        self.flush();
        let mut text = std::mem::take(&mut self.text);
        text.push_str("@E\n");
        let omitted = self.omitted;
        *self = Self::with_limit(self.limit);
        (text, omitted)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::{parse_cgroup_tick, parse_proc_tick};

    fn stat(pid: u32) -> String {
        format!("{pid} (app) S 1 1 1 0 -1 0 0 0 0 0 5 5 0 0 20 0 1 0 100 1000 10 0")
    }

    /// A tick in probe order: all `P`/`G` lines, then all `C` lines.
    fn proc_tick(buffer: &mut ProcTickBuffer, procs: &[(u32, u32)]) -> (String, usize) {
        buffer.start("@T 10.0 100 4096");
        buffer.push("U 0 root");
        for &(uid, pid) in procs {
            buffer.push(&format!("P {uid}\t{}", stat(pid)));
            buffer.push(&format!("G {pid}\t/system.slice/app.service"));
        }
        for &(_, pid) in procs {
            buffer.push(&format!("C {pid}\t/usr/bin/app --id {pid}"));
        }
        buffer.finish()
    }

    #[test]
    fn small_proc_tick_is_unchanged() {
        let mut buffer = ProcTickBuffer::default();
        let (text, omitted) = proc_tick(&mut buffer, &[(0, 1), (1000, 2)]);
        assert_eq!(omitted, 0);
        assert_eq!(
            text,
            format!(
                "@T 10.0 100 4096\nU 0 root\nP 0\t{}\nG 1\t/system.slice/app.service\nP 1000\t{}\n\
                 G 2\t/system.slice/app.service\nC 1\t/usr/bin/app --id 1\n\
                 C 2\t/usr/bin/app --id 2\n@E\n",
                stat(1),
                stat(2)
            )
        );
    }

    #[test]
    fn a_flooding_user_does_not_displace_others() {
        // The flood comes first and is interrupted by the other users' processes.
        let mut procs: Vec<(u32, u32)> = (1..=500).map(|pid| (1000, pid)).collect();
        procs.extend((501..=505).map(|pid| (0, pid)));
        procs.extend((506..=900).map(|pid| (1000, pid)));
        procs.extend((901..=905).map(|pid| (1001, pid)));

        let (proc_limit, cmd_limit) = (16 * 1024, 4 * 1024);
        let mut buffer = ProcTickBuffer::with_limits(proc_limit, cmd_limit);
        for _ in 0..2 {
            let (text, omitted) = proc_tick(&mut buffer, &procs);
            assert!(text.len() < proc_limit + cmd_limit, "{}", text.len());
            let tick = parse_proc_tick(&text).expect("framing intact");
            assert_eq!(tick.processes.len() + omitted, procs.len());
            assert!(omitted > 0);
            for other in tick.processes.iter().filter(|p| p.uid != 1000) {
                assert_eq!(other.command, format!("/usr/bin/app --id {}", other.pid));
                assert!(other.cgroup.is_some());
            }
            assert_eq!(tick.processes.iter().filter(|p| p.uid != 1000).count(), 10);
            // The flooding user keeps what fits, lowest PIDs first.
            assert_eq!(tick.processes[0].pid, 1);
        }
    }

    #[test]
    fn long_command_lines_cost_command_text_before_processes() {
        let mut buffer = ProcTickBuffer::with_limits(64 * 1024, 1024);
        let procs: Vec<(u32, u32)> = (1..=100).map(|pid| (1000, pid)).collect();
        let (text, omitted) = proc_tick(&mut buffer, &procs);
        let tick = parse_proc_tick(&text).expect("tick");
        assert_eq!((tick.processes.len(), omitted), (100, 0));
        assert!(tick.processes[0].command.starts_with("/usr/bin/app"));
        assert_eq!(tick.processes[99].command, "[app]");
    }

    #[test]
    fn pool_stays_within_its_limit() {
        let mut pool = Pool::new(1000);
        for pid in 0..10_000 {
            pool.add(pid % 700, pid, 100);
            assert!(pool.total <= 1000);
            assert!(pool.users.len() <= 10);
        }
    }

    /// A cgroup as `head` prints it, blank separator lines included.
    fn cgroup(buffer: &mut CgroupTickBuffer, rel: &str, pid: u32) {
        let mut files =
            format!("==> /proc/{pid}/net/dev <==\n eth0: 7 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0\n\n");
        let mut stat = String::new();
        for i in 0..50 {
            let _ = writeln!(stat, "other_{i} {i}");
        }
        for (file, content) in [
            ("cpu.stat", "usage_usec 9\nuser_usec 4\n".to_owned()),
            ("memory.current", "2048\n".to_owned()),
            ("memory.stat", format!("anon 1024\nfile 512\n{stat}")),
            ("io.stat", "8:0 rbytes=3 wbytes=4\n".to_owned()),
            ("pids.current", "2\n".to_owned()),
            ("cgroup.procs", format!("{pid}\n{}\n", pid + 1)),
        ] {
            let _ = write!(files, "==> /sys/fs/cgroup/{rel}/{file} <==\n{content}\n");
        }
        for line in files.lines() {
            buffer.push(line);
        }
    }

    fn cgroup_tick(buffer: &mut CgroupTickBuffer, count: u32) -> (String, usize) {
        buffer.start("@T 10.0 1.0");
        buffer.push("N 1 net:[1]");
        buffer.push("@F");
        buffer.push("==> /proc/net/dev <==");
        buffer.push(" eth0: 1 1 0 0 0 0 0 0 1 1 0 0 0 0 0 0");
        for i in 0..count {
            cgroup(
                buffer,
                &format!("system.slice/s{i:04}.service"),
                100 + i * 2,
            );
        }
        buffer.finish()
    }

    #[test]
    fn cgroup_filtering_keeps_what_the_parser_reads() {
        let mut buffer = CgroupTickBuffer::default();
        let (text, omitted) = cgroup_tick(&mut buffer, 3);
        assert_eq!(omitted, 0);
        assert!(!text.contains("other_") && !text.contains("user_usec"));

        let mut raw = String::from("@T 10.0 1.0\nN 1 net:[1]\n@F\n");
        raw.push_str("==> /proc/net/dev <==\n eth0: 1 1 0 0 0 0 0 0 1 1 0 0 0 0 0 0\n");
        let mut all = CgroupTickBuffer::default();
        all.start("@T 10.0 1.0");
        for i in 0..3 {
            let rel = format!("system.slice/s{i:04}.service");
            let pid = 100 + i * 2;
            let _ = write!(
                raw,
                "==> /proc/{pid}/net/dev <==\n eth0: 7 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0\n\
                 ==> /sys/fs/cgroup/{rel}/cpu.stat <==\nusage_usec 9\n\
                 ==> /sys/fs/cgroup/{rel}/memory.current <==\n2048\n\
                 ==> /sys/fs/cgroup/{rel}/memory.stat <==\nanon 1024\nfile 512\n\
                 ==> /sys/fs/cgroup/{rel}/io.stat <==\n8:0 rbytes=3 wbytes=4\n\
                 ==> /sys/fs/cgroup/{rel}/pids.current <==\n2\n\
                 ==> /sys/fs/cgroup/{rel}/cgroup.procs <==\n{pid}\n"
            );
        }
        raw.push_str("@E\n");
        assert_eq!(
            parse_cgroup_tick(&text).expect("filtered"),
            parse_cgroup_tick(&raw).expect("raw")
        );
    }

    #[test]
    fn over_cap_cgroup_tick_keeps_whole_leading_cgroups() {
        let limit = 8 * 1024;
        let mut buffer = CgroupTickBuffer::with_limit(limit);
        for _ in 0..2 {
            let (text, omitted) = cgroup_tick(&mut buffer, 200);
            assert!(text.len() <= limit + 8, "{}", text.len());
            let tick = parse_cgroup_tick(&text).expect("framing intact");
            assert_eq!(tick.cgroups.len() + omitted, 200);
            assert!(!tick.cgroups.is_empty() && omitted > 0);
            assert_ne!(tick.host_net, Vec::new());
            assert_eq!(tick.pid_net.len(), tick.cgroups.len());
            let complete = |c: &crate::RawCgroupEntry| c.pids == 2 && c.init_pid.is_some();
            assert!(tick.cgroups.iter().all(complete));
        }
    }
}
