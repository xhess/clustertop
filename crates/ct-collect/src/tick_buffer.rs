//! Bounded accumulation of on-demand scan ticks (Tier 0).
//!
//! The client feeds the lines of one tick into a buffer and gets back a smaller tick of the
//! same framing for [`crate::parse_proc_tick`] or [`crate::parse_cgroup_tick`]. A tick that
//! exceeds a limit loses entries, never its framing, and memory stays bounded however much
//! the node sends (#0020).

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::Hash;

use crate::cgroup_classify::{classify_cgroup, normalize_segments, outermost_container};
use crate::cgroup_parser::unquote_header_path;
use crate::parser::parse_net_dev;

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

/// Who a scan budget share belongs to.
///
/// Entries under `user.slice/user-<uid>.slice` share the [`Uid`](Self::Uid) bucket with
/// plain processes of that UID. Everything else below a container cgroup shares the
/// [`Cgroup`](Self::Cgroup) bucket of its outermost container. Remaining processes fall
/// back to their own UID, and remaining cgroups to their path up to the first non-slice.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ScanOwner {
    /// A Linux UID, either directly or via `user.slice/user-<uid>.slice`.
    Uid(u32),
    /// A canonical cgroup path (`"/..."`), either the outermost container or the first
    /// non-slice segment.
    Cgroup(String),
}

fn user_slice_uid(segs: &[&str]) -> Option<u32> {
    if segs.len() < 2 || segs[0] != "user.slice" {
        return None;
    }
    let digits = segs[1].strip_prefix("user-")?.strip_suffix(".slice")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn shared_owner(segs: &[&str]) -> Option<ScanOwner> {
    if let Some(uid) = user_slice_uid(segs) {
        return Some(ScanOwner::Uid(uid));
    }
    outermost_container(segs).map(|end| ScanOwner::Cgroup(format!("/{}", segs[..end].join("/"))))
}

/// Who a process's budget share belongs to: its user slice UID, else its outermost
/// container cgroup, else its own UID.
#[must_use]
pub fn process_owner(uid: u32, cgroup: Option<&str>) -> ScanOwner {
    if let Some(path) = cgroup {
        let segs = normalize_segments(path);
        if let Some(owner) = shared_owner(&segs) {
            return owner;
        }
    }
    ScanOwner::Uid(uid)
}

/// Who a cgroup's budget share belongs to: its user slice UID, else its outermost
/// container cgroup, else its path up to the first segment that is not a `.slice`.
#[must_use]
pub fn cgroup_owner(path: &str) -> ScanOwner {
    let segs = normalize_segments(path);
    if let Some(owner) = shared_owner(&segs) {
        return owner;
    }
    let end = segs
        .iter()
        .position(|s| s.strip_suffix(".slice").is_none())
        .map_or(segs.len(), |idx| idx + 1);
    ScanOwner::Cgroup(format!("/{}", segs[..end].join("/")))
}

#[derive(Debug, Default)]
struct OwnerEntries {
    bytes: usize,
    /// Ordered by `(priority, Reverse(order), id)` so `pop_first()` evicts the
    /// lowest-priority entry, breaking ties by evicting the latest (`order`) first.
    entries: BTreeSet<(u64, Reverse<u64>, u32)>,
}

/// A byte budget shared max-min fairly between owners: while over the limit, the owner
/// holding the most loses its lowest-priority entry (ties broken by latest added).
#[derive(Debug)]
pub struct Pool<K> {
    limit: usize,
    total: usize,
    next_order: u64,
    owners: HashMap<K, OwnerEntries>,
    entry_meta: HashMap<u32, (K, u64, u64, usize)>,
    by_size: BTreeSet<(usize, K)>,
}

impl<K: Clone + Ord + Hash> Pool<K> {
    /// Creates an empty pool bounded to `limit` bytes.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            total: 0,
            next_order: 0,
            owners: HashMap::new(),
            entry_meta: HashMap::new(),
            by_size: BTreeSet::new(),
        }
    }

    /// Charges `cost` for entry `id` of `owner` with default priority; returns the entries
    /// to drop from this pool.
    pub fn add(&mut self, owner: K, id: u32, cost: usize) -> Vec<u32> {
        self.add_with_priority(owner, id, cost, 0)
    }

    /// Charges `cost` for entry `id` of `owner` with the given `priority` (higher values
    /// are kept longer); returns the entries to drop from this pool.
    pub fn add_with_priority(&mut self, owner: K, id: u32, cost: usize, priority: u64) -> Vec<u32> {
        if let Some((existing_owner, _, _, existing_cost)) = self.entry_meta.get_mut(&id) {
            if let Some(owner_entries) = self.owners.get_mut(existing_owner) {
                self.by_size
                    .remove(&(owner_entries.bytes, existing_owner.clone()));
                *existing_cost += cost;
                owner_entries.bytes += cost;
                self.by_size
                    .insert((owner_entries.bytes, existing_owner.clone()));
                self.total += cost;
            }
        } else {
            let order = self.next_order;
            self.next_order = self.next_order.wrapping_add(1);
            let owner_entries = self.owners.entry(owner.clone()).or_default();
            self.by_size.remove(&(owner_entries.bytes, owner.clone()));
            owner_entries.entries.insert((priority, Reverse(order), id));
            owner_entries.bytes += cost;
            self.by_size.insert((owner_entries.bytes, owner.clone()));
            self.entry_meta.insert(id, (owner, priority, order, cost));
            self.total += cost;
        }

        let mut dropped = Vec::new();
        while self.total > self.limit {
            let Some((_, largest)) = self.by_size.pop_last() else {
                break;
            };
            let Some(owner_entries) = self.owners.get_mut(&largest) else {
                continue;
            };
            let Some((_, _, id)) = owner_entries.entries.pop_first() else {
                continue;
            };
            let cost = self.entry_meta.remove(&id).map_or(0, |(_, _, _, c)| c);
            owner_entries.bytes -= cost;
            self.total -= cost;
            dropped.push(id);
            if owner_entries.entries.is_empty() {
                self.owners.remove(&largest);
            } else {
                self.by_size.insert((owner_entries.bytes, largest));
            }
        }
        dropped
    }
}

/// Extracts `(is_running, cpu_ticks, start_ticks, rss_pages)` from a `/proc/[pid]/stat`
/// payload (the part after `P <uid>\t`).
fn stat_activity(stat: &str) -> (bool, u64, u64, u64) {
    let Some(close_paren) = stat.rfind(')') else {
        return (false, 0, 0, 0);
    };
    let mut fields = stat[close_paren + 1..].split_whitespace();
    let is_running = fields.next().is_some_and(|s| s == "R");
    let utime: u64 = fields.nth(10).and_then(|s| s.parse().ok()).unwrap_or(0);
    let stime: u64 = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let start_ticks: u64 = fields.nth(6).and_then(|s| s.parse().ok()).unwrap_or(0);
    let rss_pages: u64 = fields
        .nth(1)
        .and_then(|s| s.parse::<i64>().ok())
        .and_then(|v| u64::try_from(v.max(0)).ok())
        .unwrap_or(0);
    (
        is_running,
        utime.saturating_add(stime),
        start_ticks,
        rss_pages,
    )
}

/// Computes eviction priority for a process; higher values are kept longer.
///
/// Active processes (consuming CPU since the last tick or currently running) rank highest,
/// followed by cumulative CPU and memory. Previously kept processes receive a hysteresis
/// bonus so entries near the budget boundary do not flap between ticks.
fn proc_priority(
    is_running: bool,
    cpu_delta: u64,
    cpu_ticks: u64,
    rss_pages: u64,
    was_kept: bool,
) -> u64 {
    let base = cpu_delta
        .saturating_mul(1_000_000)
        .saturating_add(if is_running { 100_000 } else { 0 })
        .saturating_add(cpu_ticks.saturating_mul(100))
        .saturating_add(rss_pages);
    if was_kept {
        base.saturating_add(base / 4).saturating_add(1_000)
    } else {
        base
    }
}

#[derive(Debug)]
struct ProcLines {
    owner: ScanOwner,
    /// Arrival order of the `P` line.
    seq: usize,
    priority: u64,
    start_ticks: u64,
    cpu_ticks: u64,
    stat: String,
    cgroup: Option<String>,
    cmdline: Option<String>,
}

#[derive(Debug)]
struct PendingProc {
    pid: u32,
    uid: u32,
    stat: String,
    cost: usize,
    is_running: bool,
    cpu_ticks: u64,
    start_ticks: u64,
    rss_pages: u64,
}

/// One `CTPROCPROBE` tick with bounded size.
///
/// Command lines have their own budget, so long ones cost command text (the process shows
/// as `[comm]`) before they cost processes. Within each budget no owner (see
/// [`process_owner`]) can displace the entries of an owner who holds less of it.
#[derive(Debug)]
pub struct ProcTickBuffer {
    start: String,
    users: String,
    pending: Option<PendingProc>,
    entries: HashMap<u32, ProcLines>,
    procs: Pool<ScanOwner>,
    cmds: Pool<ScanOwner>,
    seq: usize,
    omitted: usize,
    /// `(start_ticks, cpu_ticks)` of processes kept in the previous finished tick.
    prev_kept: HashMap<u32, (u64, u64)>,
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
            pending: None,
            entries: HashMap::new(),
            procs: Pool::new(proc_bytes),
            cmds: Pool::new(cmd_bytes),
            seq: 0,
            omitted: 0,
            prev_kept: HashMap::new(),
        }
    }

    /// Discards what was collected and starts a tick with its `@T` line.
    pub fn start(&mut self, t_line: &str) {
        let prev_kept = std::mem::take(&mut self.prev_kept);
        *self = Self::with_limits(self.procs.limit, self.cmds.limit);
        self.prev_kept = prev_kept;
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
            self.flush_pending();
            let pid = stat.split(' ').next().and_then(|s| s.parse().ok());
            if let (Ok(uid), Some(pid)) = (uid.parse(), pid) {
                if !self.entries.contains_key(&pid) {
                    let (is_running, cpu_ticks, start_ticks, rss_pages) = stat_activity(stat);
                    self.pending = Some(PendingProc {
                        pid,
                        uid,
                        stat: line.to_owned(),
                        cost,
                        is_running,
                        cpu_ticks,
                        start_ticks,
                        rss_pages,
                    });
                }
            }
        } else if let Some((pid, cg_path)) = line_pid_rest(line, "G ") {
            if self.pending.as_ref().is_some_and(|p| p.pid == pid) {
                if let Some(pending) = self.pending.take() {
                    self.commit_proc(pending, Some((line, cg_path, cost)));
                }
                return;
            }
            self.flush_pending();
            let Some(entry) = self.entries.get_mut(&pid) else {
                return;
            };
            if entry.cgroup.is_none() {
                entry.cgroup = Some(line.to_owned());
                let owner = entry.owner.clone();
                let dropped = self.procs.add(owner, pid, cost);
                self.drop_processes(&dropped);
            }
        } else if let Some((pid, _)) = line_pid_rest(line, "C ") {
            self.flush_pending();
            let Some(entry) = self.entries.get_mut(&pid) else {
                return;
            };
            if entry.cmdline.is_none() {
                entry.cmdline = Some(line.to_owned());
                let owner = entry.owner.clone();
                let priority = entry.priority;
                for pid in self.cmds.add_with_priority(owner, pid, cost, priority) {
                    if let Some(entry) = self.entries.get_mut(&pid) {
                        entry.cmdline = None;
                    }
                }
            }
        }
    }

    fn flush_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.commit_proc(pending, None);
        }
    }

    fn commit_proc(&mut self, pending: PendingProc, cgroup: Option<(&str, &str, usize)>) {
        let (cgroup_line, cg_path, cg_cost) = match cgroup {
            Some((line, path, cost)) => (Some(line.to_owned()), Some(path), cost),
            None => (None, None, 0),
        };
        let owner = process_owner(pending.uid, cg_path);
        let prev = self
            .prev_kept
            .get(&pending.pid)
            .copied()
            .filter(|&(st, _)| st == pending.start_ticks);
        let was_kept = prev.is_some();
        let cpu_delta = prev.map_or(0, |(_, prev_cpu)| {
            pending.cpu_ticks.saturating_sub(prev_cpu)
        });
        let priority = proc_priority(
            pending.is_running,
            cpu_delta,
            pending.cpu_ticks,
            pending.rss_pages,
            was_kept,
        );
        let entry = ProcLines {
            owner: owner.clone(),
            seq: self.seq,
            priority,
            start_ticks: pending.start_ticks,
            cpu_ticks: pending.cpu_ticks,
            stat: pending.stat,
            cgroup: cgroup_line,
            cmdline: None,
        };
        self.seq += 1;
        self.entries.insert(pending.pid, entry);
        let dropped = self.procs.add_with_priority(
            owner,
            pending.pid,
            pending.cost.saturating_add(cg_cost),
            priority,
        );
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
        self.flush_pending();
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
        self.prev_kept = self
            .entries
            .iter()
            .map(|(&pid, e)| (pid, (e.start_ticks, e.cpu_ticks)))
            .collect();
        self.start("");
        (text, omitted)
    }
}

fn line_pid_rest<'a>(line: &'a str, prefix: &str) -> Option<(u32, &'a str)> {
    let (pid, rest) = line.strip_prefix(prefix)?.split_once('\t')?;
    Some((pid.parse().ok()?, rest))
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
    /// The first line holding an interface.
    FirstIface,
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
    /// Holds the host's `net/dev`, which belongs to no cgroup.
    host_net: bool,
}

#[derive(Debug)]
struct StoredBlock {
    rel: String,
    text: String,
    listed: bool,
}

/// One `CTCGPROBE` tick with bounded size.
///
/// Only the lines the parser reads are kept, and of the `net/dev` of a process in the host
/// network namespace (whose counters are discarded) a single interface. When the tick is
/// still too big, cgroups are left out as a whole. The budget is shared max-min fairly
/// between owners (see [`cgroup_owner`]), so a subtree with very many cgroups loses its
/// own latest ones, which are the deepest, as the probe lists shallow levels first.
#[derive(Debug)]
pub struct CgroupTickBuffer {
    limit: usize,
    /// What precedes the cgroups: `@T`, the namespaces and the host counters.
    text: String,
    netns_bytes: usize,
    host_netns: Option<String>,
    pid_netns: HashMap<u32, String>,
    block: Block,
    /// The kept cgroups, by arrival order.
    blocks: HashMap<u32, StoredBlock>,
    pool: Pool<ScanOwner>,
    seq: u32,
    content: Content,
    in_files: bool,
    omitted: usize,
    /// Relative paths of cgroups kept in the previous finished tick.
    prev_kept: HashSet<String>,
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
            host_netns: None,
            pid_netns: HashMap::new(),
            block: Block::default(),
            blocks: HashMap::new(),
            pool: Pool::new(limit),
            seq: 0,
            content: Content::Skip,
            in_files: false,
            omitted: 0,
            prev_kept: HashSet::new(),
        }
    }

    /// Discards what was collected and starts a tick with its `@T` line.
    pub fn start(&mut self, t_line: &str) {
        let prev_kept = std::mem::take(&mut self.prev_kept);
        *self = Self::with_limit(self.limit);
        self.prev_kept = prev_kept;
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
                self.netns(line);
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
            Content::FirstIface => {
                if parse_net_dev(&[line]).is_empty() {
                    return;
                }
                self.content = Content::Skip;
            }
            Content::Keys(keys) => {
                if !keys.iter().any(|k| line.starts_with(k)) {
                    return;
                }
            }
        }
        self.append(line);
    }

    /// Notes an `N <pid> <netns>` line the way the parser reads it.
    fn netns(&mut self, line: &str) {
        let mut parts = line.split_whitespace().skip(1);
        let (Some(Ok(pid)), Some(ns)) = (parts.next().map(str::parse), parts.next()) else {
            return;
        };
        if pid == 1 {
            self.host_netns = Some(ns.to_owned());
        } else {
            self.pid_netns.insert(pid, ns.to_owned());
        }
    }

    /// Whether `dir` is `/proc/<pid>/net` of a process known to share the host's network
    /// namespace. PID 1 stands for the host itself, so the parser does not know its own.
    fn in_host_netns(&self, dir: &str) -> bool {
        let pid = dir
            .strip_prefix("/proc/")
            .and_then(|s| s.strip_suffix("/net"))
            .and_then(|s| s.parse::<u32>().ok());
        let ns = pid.and_then(|pid| self.pid_netns.get(&pid));
        ns.is_some() && ns == self.host_netns.as_ref()
    }

    fn header(&mut self, line: &str, path: &str) {
        let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
        let net = file == "dev" && dir.ends_with("/net");
        self.content = if net && self.in_host_netns(dir) {
            Content::FirstIface
        } else if net {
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
            self.block.host_net = path == "/proc/net/dev";
        } else if self.block.dir.as_deref() != Some(dir) {
            if self.block.dir.is_some() || self.block.host_net {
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
        let rel = block
            .dir
            .as_deref()
            .and_then(|dir| dir.strip_prefix("/sys/fs/cgroup/"));
        let Some(rel) = rel else {
            // Not a cgroup: never displaced by one.
            if self.text.len().saturating_add(block.text.len()) <= self.limit {
                self.text.push_str(&block.text);
            }
            return;
        };
        let listed = classify_cgroup(rel).is_some();
        if block.too_big {
            if listed {
                self.omitted += 1;
            }
            return;
        }
        let owner = cgroup_owner(rel);
        let cost = block.text.len().saturating_add(LINE_COST);
        let priority = u64::from(self.prev_kept.contains(rel));
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        self.blocks.insert(
            seq,
            StoredBlock {
                rel: rel.to_owned(),
                text: block.text,
                listed,
            },
        );
        self.pool.limit = self.limit.saturating_sub(self.text.len());
        for seq in self.pool.add_with_priority(owner, seq, cost, priority) {
            if let Some(evicted) = self.blocks.remove(&seq) {
                if evicted.listed {
                    self.omitted += 1;
                }
            }
        }
    }

    /// The tick text, ending in `@E`, and the number of listed cgroups left out of it.
    pub fn finish(&mut self) -> (String, usize) {
        self.flush();
        let mut text = std::mem::take(&mut self.text);
        let mut blocks: Vec<_> = std::mem::take(&mut self.blocks).into_iter().collect();
        blocks.sort_unstable_by_key(|&(seq, _)| seq);
        let mut next_prev_kept = HashSet::with_capacity(blocks.len());
        for (_, block) in blocks {
            next_prev_kept.insert(block.rel);
            text.push_str(&block.text);
        }
        text.push_str("@E\n");
        let omitted = self.omitted;
        *self = Self::with_limit(self.limit);
        self.prev_kept = next_prev_kept;
        (text, omitted)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::{diff_cgroups, parse_cgroup_tick, parse_proc_tick};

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
            // The flooding user keeps what fits, in listing order (the probe's glob order
            // is lexicographic, so not by numeric PID).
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
            assert!(pool.owners.len() <= 10);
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
    fn over_cap_cgroup_tick_keeps_whole_cgroups() {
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

    #[test]
    fn a_flooding_subtree_does_not_displace_others() {
        // Probe order: by depth, then glob order, so the flood precedes `system.slice`.
        let mut rels = vec!["lxc.payload.app".to_owned(), "system.slice".to_owned()];
        rels.extend((0..6000).map(|i| format!("lxc.payload.app/c{i:04}")));
        rels.extend((0..50).map(|i| format!("system.slice/docker-{i:064}.scope")));
        rels.extend((0..20).map(|i| format!("system.slice/s{i:02}.service")));

        let mut buffer = CgroupTickBuffer::default();
        buffer.start("@T 10.0 1.0");
        buffer.push("@F");
        // As `head` starts: `/dev/null`, then the host counters, then a cgroup without
        // processes, so no `net/dev` header separates the two.
        buffer.push("==> /dev/null <==");
        buffer.push("==> /proc/net/dev <==");
        buffer.push(" eth0: 1 1 0 0 0 0 0 0 1 1 0 0 0 0 0 0");
        buffer.push("==> /sys/fs/cgroup/init.scope/cpu.stat <==");
        buffer.push("usage_usec 1");
        for (i, rel) in (0..).zip(&rels) {
            cgroup(&mut buffer, rel, 100 + i * 2);
        }
        let (text, omitted) = buffer.finish();
        assert!(text.len() <= MAX_CGROUP_BYTES + 8, "{}", text.len());
        let tick = parse_cgroup_tick(&text).expect("framing intact");
        assert_ne!(tick.host_net, Vec::new());
        // The dropped `lxc.payload.app/c*` entries are unlisted sub-cgroups, so they do
        // not inflate `omitted`.
        assert_eq!(omitted, 0);
        assert!(tick.cgroups.len() < rels.len() + 1);

        let kept: Vec<&str> = tick.cgroups.iter().map(|c| c.id.as_str()).collect();
        for rel in rels.iter().filter(|r| !r.starts_with("lxc.payload.app/")) {
            assert!(kept.contains(&format!("/{rel}").as_str()), "lost {rel}");
        }
        // The flooding subtree gets the rest of the budget, in listing order.
        assert!(kept.contains(&"/lxc.payload.app/c0000"));
        assert!(!kept.contains(&"/lxc.payload.app/c5999"));
        assert!(kept.len() > 1000, "{}", kept.len());
    }

    #[test]
    fn owner_rule_user_slice_container_and_fallbacks() {
        let cg = |s: &str| ScanOwner::Cgroup(s.to_owned());

        // User slice takes precedence over process UID and nested containers (rootless Podman).
        for path in [
            "user.slice/user-1000.slice",
            "/user.slice/user-1000.slice/session-42.scope/",
            "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/a.scope",
            "/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/container",
        ] {
            assert_eq!(process_owner(100_005, Some(path)), ScanOwner::Uid(1000), "{path}");
            assert_eq!(cgroup_owner(path), ScanOwner::Uid(1000), "{path}");
        }

        // Invalid user slice names fall back instead of matching Rule 1.
        for path in [
            "user.slice/user-+1000.slice/a.scope",
            "user.slice/user-abc.slice/a.scope",
            "user.slice/user-.slice/a.scope",
        ] {
            assert_eq!(
                process_owner(500, Some(path)),
                ScanOwner::Uid(500),
                "{path}"
            );
            assert_eq!(cgroup_owner(path), cg(&format!("/{path}")), "{path}");
        }

        // Containers: outermost container wins, including nested containers and inner user slices.
        for (path, expected) in [
            ("lxc.payload.app/system.slice/a.service", "/lxc.payload.app"),
            (
                "/lxc.payload.app/system.slice/docker-0123456789abcdef.scope/sub",
                "/lxc.payload.app",
            ),
            (
                "/lxc.payload.app/user.slice/user-1000.slice/session-1.scope",
                "/lxc.payload.app",
            ),
            (
                "/system.slice/docker-0123456789abcdef.scope/sub",
                "/system.slice/docker-0123456789abcdef.scope",
            ),
            ("/docker/fedcba9876543210/nested", "/docker/fedcba9876543210"),
            (
                "/system.slice/libpod-abcdef0123456789.scope/container",
                "/system.slice/libpod-abcdef0123456789.scope",
            ),
            (
                "/machine.slice/machine-debian\\x2d01.scope/payload/system.slice/nginx.service",
                "/machine.slice/machine-debian\\x2d01.scope",
            ),
            (
                "/kubepods/burstable/pod1234/aabbcc/sub",
                "/kubepods/burstable/pod1234/aabbcc",
            ),
            (
                "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod9988.slice/crio-1122.scope/sub",
                "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod9988.slice/crio-1122.scope",
            ),
            (
                "/system.slice/containerd.service/docker/abc123/sub",
                "/system.slice/containerd.service/docker/abc123",
            ),
        ] {
            assert_eq!(process_owner(100_005, Some(path)), cg(expected), "{path}");
            assert_eq!(cgroup_owner(path), cg(expected), "{path}");
        }

        // Ignored prefixes are not containers; they fall back to UID / first non-slice.
        assert_eq!(
            process_owner(0, Some("/lxc.monitor.web-01")),
            ScanOwner::Uid(0)
        );
        assert_eq!(
            cgroup_owner("/lxc.monitor.web-01"),
            cg("/lxc.monitor.web-01")
        );
        assert_eq!(
            process_owner(0, Some("/system.slice/libpod-conmon-1234.scope")),
            ScanOwner::Uid(0)
        );
        assert_eq!(
            cgroup_owner("/system.slice/libpod-conmon-1234.scope"),
            cg("/system.slice/libpod-conmon-1234.scope")
        );

        // Fallbacks: process -> UID; cgroup -> path up to first non-slice.
        assert_eq!(process_owner(42, None), ScanOwner::Uid(42));
        assert_eq!(process_owner(42, Some("")), ScanOwner::Uid(42));
        assert_eq!(
            process_owner(42, Some("/system.slice/sshd.service")),
            ScanOwner::Uid(42)
        );
        for (rel, owner) in [
            ("", "/"),
            ("/", "/"),
            ("system.slice", "/system.slice"),
            ("system.slice/a.service/x", "/system.slice/a.service"),
        ] {
            assert_eq!(cgroup_owner(rel), cg(owner), "{rel}");
        }
    }

    #[test]
    fn subordinate_uids_in_user_slice_do_not_displace_another_user() {
        let mut buffer = ProcTickBuffer::with_limits(16 * 1024, 4 * 1024);
        buffer.start("@T 10.0 100 4096");
        buffer.push("U 0 root");

        // 2000 distinct subordinate UIDs inside user-1000.slice.
        for i in 1..=2000_u32 {
            let sub_uid = 100_000 + i;
            buffer.push(&format!("P {sub_uid}\t{}", stat(i)));
            buffer.push(&format!(
                "G {i}\t/user.slice/user-1000.slice/user@1000.service/app.slice/job.scope/"
            ));
        }
        // A plain UID 1000 process outside user.slice shares the same owner as user-1000.slice.
        buffer.push(&format!("P 1000\t{}", stat(2001)));
        buffer.push("G 2001\t/system.slice/cron.service/");
        // Another user's processes arrive after the flood.
        for pid in 2002..=2006_u32 {
            buffer.push(&format!("P 1001\t{}", stat(pid)));
            buffer.push(&format!(
                "G {pid}\t/user.slice/user-1001.slice/session-1.scope/"
            ));
        }
        for pid in 2007..=2010_u32 {
            buffer.push(&format!("P 0\t{}", stat(pid)));
            buffer.push(&format!("G {pid}\t/system.slice/sshd.service/"));
        }
        for pid in 1..=2010_u32 {
            buffer.push(&format!("C {pid}\t/usr/bin/app --id {pid}"));
        }

        let (text, omitted) = buffer.finish();
        let tick = parse_proc_tick(&text).expect("framing intact");
        assert_eq!(tick.processes.len() + omitted, 2010);
        assert!(omitted > 1800, "omitted={omitted}");

        // UID 1001 and UID 0 survive intact with their command lines.
        let others: Vec<_> = tick
            .processes
            .iter()
            .filter(|p| p.uid == 1001 || p.uid == 0)
            .collect();
        assert_eq!(others.len(), 9);
        for p in others {
            assert_eq!(p.command, format!("/usr/bin/app --id {}", p.pid));
            assert!(p.cgroup.is_some());
        }
        // Plain UID 1000 shared the flooded user-1000.slice owner, so it was evicted as the latest.
        assert!(!tick.processes.iter().any(|p| p.pid == 2001));
    }

    #[test]
    fn subordinate_uids_in_container_do_not_displace_another_user() {
        let mut buffer = ProcTickBuffer::with_limits(16 * 1024, 4 * 1024);
        buffer.start("@T 10.0 100 4096");

        // 2000 distinct UIDs inside a nested container (Docker inside Incus -> outermost Incus).
        for i in 1..=2000_u32 {
            let sub_uid = 200_000 + i;
            let cg = if i % 2 == 0 {
                "/lxc.payload.app/system.slice/docker-0123456789abcdef.scope/"
            } else {
                "/lxc.payload.app/user.slice/user-1000.slice/session-1.scope/"
            };
            buffer.push(&format!("P {sub_uid}\t{}", stat(i)));
            buffer.push(&format!("G {i}\t{cg}"));
        }
        for pid in 2001..=2005_u32 {
            buffer.push(&format!("P 1000\t{}", stat(pid)));
            buffer.push(&format!(
                "G {pid}\t/user.slice/user-1000.slice/session-1.scope/"
            ));
        }
        for pid in 1..=2005_u32 {
            buffer.push(&format!("C {pid}\t/usr/bin/app --id {pid}"));
        }

        let (text, omitted) = buffer.finish();
        let tick = parse_proc_tick(&text).expect("framing intact");
        assert_eq!(tick.processes.len() + omitted, 2005);
        assert!(omitted > 1800, "omitted={omitted}");

        let host_user: Vec<_> = tick.processes.iter().filter(|p| p.uid == 1000).collect();
        assert_eq!(host_user.len(), 5);
        for p in host_user {
            assert_eq!(p.command, format!("/usr/bin/app --id {}", p.pid));
        }
    }

    #[test]
    fn p_line_without_g_is_charged_to_its_uid() {
        let mut buffer = ProcTickBuffer::with_limits(8 * 1024, 4 * 1024);
        buffer.start("@T 10.0 100 4096");

        for pid in 1..=300_u32 {
            buffer.push(&format!("P 2000\t{}", stat(pid)));
        }
        // UID 0 process without G before C lines.
        buffer.push(&format!("P 0\t{}", stat(301)));
        for pid in 1..=301_u32 {
            buffer.push(&format!("C {pid}\t/usr/bin/app --id {pid}"));
        }
        // Trailing P line without G or C right before finish().
        buffer.push(&format!("P 1001\t{}", stat(302)));

        let (text, omitted) = buffer.finish();
        let tick = parse_proc_tick(&text).expect("framing intact");
        assert_eq!(tick.processes.len() + omitted, 302);
        assert!(omitted > 200, "omitted={omitted}");

        let p301 = tick
            .processes
            .iter()
            .find(|p| p.pid == 301)
            .expect("pid 301");
        assert_eq!(p301.uid, 0);
        assert_eq!(p301.cgroup, None);
        assert_eq!(p301.command, "/usr/bin/app --id 301");

        let p302 = tick
            .processes
            .iter()
            .find(|p| p.pid == 302)
            .expect("pid 302");
        assert_eq!(p302.uid, 1001);
        assert_eq!(p302.cgroup, None);
        assert_eq!(p302.command, "[app]");
    }

    #[test]
    fn command_lines_are_shared_by_the_same_owners() {
        // Large proc budget (all processes survive), tight cmd budget.
        let mut buffer = ProcTickBuffer::with_limits(512 * 1024, 4 * 1024);
        buffer.start("@T 10.0 100 4096");

        let long_arg = "x".repeat(120);
        for i in 1..=200_u32 {
            let sub_uid = 100_000 + i;
            buffer.push(&format!("P {sub_uid}\t{}", stat(i)));
            buffer.push(&format!(
                "G {i}\t/user.slice/user-1000.slice/session-{i}.scope/"
            ));
        }
        for i in 201..=400_u32 {
            let sub_uid = 200_000 + i;
            buffer.push(&format!("P {sub_uid}\t{}", stat(i)));
            buffer.push(&format!("G {i}\t/docker/abcdef0123456789/sub/"));
        }
        for pid in 401..=404_u32 {
            buffer.push(&format!("P 1001\t{}", stat(pid)));
            buffer.push(&format!(
                "G {pid}\t/user.slice/user-1001.slice/session-1.scope/"
            ));
        }
        for pid in 1..=400_u32 {
            buffer.push(&format!("C {pid}\t/usr/bin/app {long_arg} {pid}"));
        }
        for pid in 401..=404_u32 {
            buffer.push(&format!("C {pid}\t/usr/bin/keep --id {pid}"));
        }

        let (text, omitted) = buffer.finish();
        let tick = parse_proc_tick(&text).expect("framing intact");
        assert_eq!((tick.processes.len(), omitted), (404, 0));

        // UID 1001 keeps all its command lines.
        for p in tick.processes.iter().filter(|p| p.uid == 1001) {
            assert_eq!(p.command, format!("/usr/bin/keep --id {}", p.pid));
        }
        // Both flooding owners lost most of their command lines.
        let slice_dropped = tick
            .processes
            .iter()
            .filter(|p| p.pid <= 200 && p.command == "[app]")
            .count();
        let container_dropped = tick
            .processes
            .iter()
            .filter(|p| (201..=400).contains(&p.pid) && p.command == "[app]")
            .count();
        assert!(slice_dropped > 150, "slice_dropped={slice_dropped}");
        assert!(
            container_dropped > 150,
            "container_dropped={container_dropped}"
        );
    }

    #[test]
    fn cgroup_buffer_shares_budget_by_user_slice_and_container() {
        let mut buffer = CgroupTickBuffer::with_limit(24 * 1024);
        buffer.start("@T 10.0 1.0");
        buffer.push("@F");

        // Many sessions under one user slice share Uid(1000).
        for i in 0..80_u32 {
            cgroup(
                &mut buffer,
                &format!("user.slice/user-1000.slice/session-{i:03}.scope"),
                100 + i * 2,
            );
        }
        // Many sub-cgroups under one Docker container share Cgroup("/docker/aaa...").
        for i in 0..80_u32 {
            cgroup(
                &mut buffer,
                &format!("docker/aaaaaaaaaaaaaaaa/sub{i:03}"),
                500 + i * 2,
            );
        }
        // Other owners arrive last and must survive.
        let must_keep = [
            "user.slice/user-1001.slice/session-1.scope",
            "docker/bbbbbbbbbbbbbbbb",
            "system.slice/sshd.service",
        ];
        for (i, rel) in must_keep.iter().enumerate() {
            cgroup(&mut buffer, rel, 900 + u32::try_from(i).unwrap() * 2);
        }

        let (text, omitted) = buffer.finish();
        let tick = parse_cgroup_tick(&text).expect("framing intact");
        // All dropped entries (`session-*.scope`, `docker/.../sub*`) are unlisted.
        assert_eq!(omitted, 0);
        assert!(tick.cgroups.len() < 60, "kept={}", tick.cgroups.len());

        let kept: Vec<&str> = tick.cgroups.iter().map(|c| c.id.as_str()).collect();
        for rel in must_keep {
            assert!(kept.contains(&format!("/{rel}").as_str()), "lost {rel}");
        }
    }

    /// A tick with a host namespace cgroup (PID 10), an isolated one (20), one of unknown
    /// namespace (30) and the one of PID 1, each with several interfaces.
    fn netns_tick(uptime: u32) -> String {
        let mut net = String::from(
            "Inter-|   Receive                                                |  Transmit\n \
             face |bytes    packets errs drop fifo frame compressed multicast|bytes\n",
        );
        for i in 0..20 {
            let bytes = u64::from(uptime) * 100 + i;
            let _ = writeln!(net, "veth{i}: {bytes} 1 0 0 0 0 0 0 {bytes} 1 0 0 0 0 0 0");
        }
        let mut raw = format!(
            "@T {uptime}.0 1.0\nN 1 net:[1]\nN 10 net:[1]\nN 20 net:[2]\nN 1 net:[1]\n@F\n\
             ==> /proc/net/dev <==\n{net}"
        );
        for pid in [10, 20, 30, 1] {
            let _ = write!(
                raw,
                "==> /proc/{pid}/net/dev <==\n{net}\
                 ==> /sys/fs/cgroup/system.slice/s{pid}.service/cgroup.procs <==\n{pid}\n"
            );
        }
        raw.push_str("@E\n");
        raw
    }

    fn filtered(raw: &str) -> String {
        let mut buffer = CgroupTickBuffer::default();
        for line in raw.lines() {
            if line.starts_with("@T ") {
                buffer.start(line);
            } else if line != "@E" {
                buffer.push(line);
            }
        }
        buffer.finish().0
    }

    #[test]
    fn host_namespace_net_dev_copies_are_cut_to_one_interface() {
        let parse = |text: &str| parse_cgroup_tick(text).expect("tick");
        let (raw_prev, raw_cur) = (netns_tick(10), netns_tick(12));
        let (prev, cur) = (parse(&filtered(&raw_prev)), parse(&filtered(&raw_cur)));

        assert_eq!(cur.pid_net[&10].len(), 1);
        assert_eq!(cur.pid_net[&20].len(), 20);
        assert_eq!(cur.pid_net[&30].len(), 20);
        assert_eq!(cur.pid_net[&1].len(), 20);
        assert_eq!(cur.host_net.len(), 20);
        let samples = diff_cgroups(&prev, &cur);
        assert_eq!(samples, diff_cgroups(&parse(&raw_prev), &parse(&raw_cur)));
        assert_eq!(samples.len(), 4);
    }

    #[test]
    fn cgroup_omitted_count_excludes_unlisted_cgroups() {
        let mut buffer = CgroupTickBuffer::with_limit(24 * 1024);
        buffer.start("@T 10.0 1.0");
        buffer.push("@F");

        let mut total_listed = 0usize;
        // Flood with unlisted cgroups: slices, init.scope, monitor cgroups, plain subdirs.
        for i in 0..10_u32 {
            cgroup(&mut buffer, &format!("extra{i:02}.slice"), 100 + i * 2);
            cgroup(&mut buffer, &format!("lxc.monitor.vm{i:02}"), 300 + i * 2);
            cgroup(
                &mut buffer,
                &format!("system.slice/libpod-conmon-{i:04}.scope"),
                500 + i * 2,
            );
        }
        cgroup(&mut buffer, "init.scope", 700);
        // Also flood with listed cgroups so some listed ones are kept and some dropped.
        for i in 0..60_u32 {
            let rel = format!("system.slice/app{i:03}.service");
            assert!(classify_cgroup(&rel).is_some());
            total_listed += 1;
            cgroup(&mut buffer, &rel, 1000 + i * 2);
        }

        let (text, omitted) = buffer.finish();
        let tick = parse_cgroup_tick(&text).expect("framing intact");
        let kept_listed = tick
            .cgroups
            .iter()
            .filter(|c| classify_cgroup(c.id.as_str()).is_some())
            .count();
        assert_eq!(kept_listed + omitted, total_listed);
        assert!(omitted > 0);
        assert!(omitted < total_listed);
    }

    fn stat_custom(pid: u32, state: char, utime: u64, stime: u64, rss: u64) -> String {
        format!("{pid} (app) {state} 1 1 1 0 -1 0 0 0 0 0 {utime} {stime} 0 0 20 0 1 0 100 1000 {rss} 0")
    }

    #[test]
    fn busy_processes_survive_truncation() {
        let mut buffer = ProcTickBuffer::with_limits(12 * 1024, 4 * 1024);
        buffer.start("@T 10.0 100 4096");
        // 400 idle processes for UID 1000 arrive first.
        for pid in 1..=400_u32 {
            buffer.push(&format!("P 1000\t{}", stat_custom(pid, 'S', 5, 5, 10)));
            buffer.push(&format!("G {pid}\t/system.slice/app.service"));
        }
        // Three busy processes for the same UID arrive last.
        buffer.push(&format!("P 1000\t{}", stat_custom(401, 'R', 5, 5, 10)));
        buffer.push("G 401\t/system.slice/app.service");
        buffer.push(&format!("P 1000\t{}", stat_custom(402, 'S', 50_000, 0, 10)));
        buffer.push("G 402\t/system.slice/app.service");
        buffer.push(&format!("P 1000\t{}", stat_custom(403, 'S', 5, 5, 200_000)));
        buffer.push("G 403\t/system.slice/app.service");
        for pid in 1..=403_u32 {
            buffer.push(&format!("C {pid}\t/usr/bin/app --id {pid}"));
        }

        let (text, omitted) = buffer.finish();
        let tick = parse_proc_tick(&text).expect("framing intact");
        assert!(omitted > 200, "omitted={omitted}");
        for busy_pid in [401, 402, 403] {
            let p = tick
                .processes
                .iter()
                .find(|p| p.pid == busy_pid)
                .unwrap_or_else(|| panic!("busy pid {busy_pid} was dropped"));
            assert_eq!(p.command, format!("/usr/bin/app --id {busy_pid}"));
        }
    }

    #[test]
    fn proc_hysteresis_prevents_flapping_near_budget() {
        let mut buffer = ProcTickBuffer::with_limits(8 * 1024, 4 * 1024);
        let forward: Vec<(u32, u32)> = (1..=120).map(|pid| (1000, pid)).collect();
        let mut reversed = forward.clone();
        reversed.reverse();

        let (t1, o1) = proc_tick(&mut buffer, &forward);
        assert!(o1 > 0);
        let kept1: BTreeSet<u32> = parse_proc_tick(&t1)
            .expect("t1")
            .processes
            .into_iter()
            .map(|p| p.pid)
            .collect();

        // Next tick arrives in reversed order: previously kept PIDs must stay kept.
        let (t2, o2) = proc_tick(&mut buffer, &reversed);
        assert!(o2 > 0);
        let kept2: BTreeSet<u32> = parse_proc_tick(&t2)
            .expect("t2")
            .processes
            .into_iter()
            .map(|p| p.pid)
            .collect();

        assert_eq!(kept1, kept2);
    }

    #[test]
    fn cgroup_hysteresis_prevents_flapping_near_budget() {
        let mut buffer = CgroupTickBuffer::with_limit(8 * 1024);
        let run = |buf: &mut CgroupTickBuffer, reverse: bool| -> BTreeSet<String> {
            buf.start("@T 10.0 1.0");
            buf.push("@F");
            let mut ids: Vec<u32> = (0..80).collect();
            if reverse {
                ids.reverse();
            }
            for i in ids {
                cgroup(buf, &format!("system.slice/s{i:04}.service"), 100 + i * 2);
            }
            let (text, omitted) = buf.finish();
            assert!(omitted > 0);
            parse_cgroup_tick(&text)
                .expect("tick")
                .cgroups
                .into_iter()
                .map(|c| c.id.as_str().to_owned())
                .collect()
        };

        let kept1 = run(&mut buffer, false);
        let kept2 = run(&mut buffer, true);
        assert_eq!(kept1, kept2);
    }
}
