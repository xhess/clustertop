//! On-demand process and cgroup scans for Tier 1/2, the equivalent of the Tier 0
//! `proc_probe.sh` and `cgroup_probe.sh` without a shell.
//!
//! Parsing, classification and deltas are the `ct-collect` code used by the client for
//! Tier 0, so the results mean the same on every tier. Only fixed paths below `/proc`,
//! `/sys/fs/cgroup` and `/etc/passwd` are opened for reading; nothing is written.
//!
//! Load: the daemon serves up to 32 clients under `MemoryMax=64M`, and their ticks are
//! aligned to the same grid. So clients share one recent raw snapshot ([`ScanSource`]),
//! only one scan per kind and one delta or encoding run at a time, encoded lists are
//! small ([`MAX_SCAN_FRAME_BYTES`]) because a stalled client keeps its frame, and each
//! client keeps its own delta baseline with just the data the next delta needs; a cgroup
//! baseline is bounded ([`CgroupBaseline`]).
//!
//! A read below `/proc` can hang (a process stuck while its memory map is locked), so no
//! client ever waits for another one's scan: it is told to come back
//! ([`Poll::Pending`]) and keeps sending samples meanwhile.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::task::{ready, Poll};
use std::time::{Duration, Instant};

use ct_collect::{
    canonical_cgroup_id, cgroup_owner, classify_cgroup, diff_cgroups, diff_processes,
    process_owner, CgroupBaseline, CgroupTickBuilder, Pool, ProcBaseline, ProcTickBuilder,
    RawCgroupTick, RawProcTick, ScanOwner,
};
use ct_proto::{encode_frame, encoded_size, CgroupId, CgroupSample, Msg, ProcessSample};

use crate::collector::{read_capped_into, read_up_to};

/// Oldest snapshot another client may reuse, however long its interval is.
const MAX_SHARED_AGE: Duration = Duration::from_millis(250);

/// The node this process runs on, shared by all clients.
static LOCAL: LazyLock<Arc<ScanSource>> =
    LazyLock::new(|| Arc::new(ScanSource::new(Roots::default())));

/// Command line bytes read per process (`head -c 256` in the Tier 0 probe).
const MAX_CMDLINE_BYTES: u64 = 256;

/// `/etc/passwd` bytes read; hosts with many accounts exceed the usual file limit.
const MAX_PASSWD_BYTES: u64 = 4 * 1024 * 1024;

/// Upper bound for the payload of an encoded process or cgroup list. Every client can
/// hold one such frame while its socket is stalled, so this times the client limit must
/// stay well below the daemon's `MemoryMax`.
const MAX_SCAN_FRAME_BYTES: usize = 512 * 1024;
const _: () = assert!(crate::MAX_CLIENTS * MAX_SCAN_FRAME_BYTES <= 16 * 1024 * 1024);

/// Bytes reserved inside a scan frame for the message tag, counts and list lengths.
const FRAME_OVERHEAD_BYTES: usize = 24;
/// Worst-case varint bytes reserved per flagged index in `CgroupList::no_rates`.
const NO_RATE_INDEX_BYTES: usize = 5;

/// Upper bound for one process tick in memory (roughly 5 000 ordinary processes).
const MAX_PROC_TICK_BYTES: usize = 1024 * 1024;

/// Cgroup directory levels below the mount point that are scanned (as in Tier 0).
const CGROUP_DEPTH: usize = 5;

/// Upper bound for the list of cgroup directory paths walked in one scan.
const MAX_CGROUP_DIRS_BYTES: usize = 1024 * 1024;
/// Per-directory bookkeeping overhead charged against [`MAX_CGROUP_DIRS_BYTES`].
const CGROUP_DIR_OVERHEAD: usize = 64;

/// Upper bound for one cgroup tick text; further cgroups are left out.
const MAX_CGROUP_TICK_BYTES: usize = 4 * 1024 * 1024;

const CGROUP_FILES: [&str; 6] = [
    "cpu.stat",
    "memory.current",
    "memory.stat",
    "io.stat",
    "pids.current",
    "cgroup.procs",
];

const AT_PAGESZ: usize = 6;
const AT_CLKTCK: usize = 17;

/// Where the scans read from; anything but the default is for tests.
#[derive(Debug, Clone)]
pub(crate) struct Roots {
    proc: PathBuf,
    cgroup: PathBuf,
    passwd: PathBuf,
}

impl Default for Roots {
    fn default() -> Self {
        Self {
            proc: PathBuf::from("/proc"),
            cgroup: PathBuf::from("/sys/fs/cgroup"),
            passwd: PathBuf::from("/etc/passwd"),
        }
    }
}

impl Roots {
    /// Whether process scans can work: `/proc` of this process is readable.
    pub(crate) fn has_processes(&self) -> bool {
        File::open(self.proc.join("uptime")).is_ok()
            && File::open(self.proc.join("self/stat")).is_ok()
    }

    /// Whether cgroup scans can work: a unified (v2) hierarchy is mounted.
    pub(crate) fn has_cgroups(&self) -> bool {
        File::open(self.cgroup.join("cgroup.controllers")).is_ok()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
struct Slot<T> {
    /// The latest completed snapshot and when it was completed.
    latest: Option<(Instant, Arc<T>)>,
    /// Some client is taking the next one.
    scanning: bool,
}

/// The snapshots of one kind. The lock is never held while scanning.
#[derive(Debug)]
struct Shared<T>(Mutex<Slot<T>>);

impl<T> Default for Shared<T> {
    fn default() -> Self {
        Self(Mutex::new(Slot {
            latest: None,
            scanning: false,
        }))
    }
}

/// Releases the claim to scan, also if the scan panics.
struct Claim<'a, T>(&'a Shared<T>);

impl<T> Drop for Claim<'_, T> {
    fn drop(&mut self) {
        lock(&self.0 .0).scanning = false;
    }
}

impl<T> Shared<T> {
    /// A snapshot younger than `max_age` or completed after `since` (when the caller
    /// started to wait), taking a new one if nobody else is doing so. Never waits for
    /// another caller: [`Poll::Pending`] means ask again soon. The last snapshot is kept
    /// during a scan, so a waiting caller cannot miss every result and starve.
    fn poll(
        &self,
        max_age: Duration,
        since: Instant,
        take: impl FnOnce() -> Option<T>,
    ) -> Poll<Option<Arc<T>>> {
        {
            let mut slot = lock(&self.0);
            if let Some((taken, snapshot)) = &slot.latest {
                if *taken > since || taken.elapsed() < max_age {
                    return Poll::Ready(Some(Arc::clone(snapshot)));
                }
            }
            if slot.scanning {
                return Poll::Pending;
            }
            slot.scanning = true;
        }
        let claim = Claim(self);
        let snapshot = take().map(Arc::new);
        lock(&self.0).latest = snapshot.as_ref().map(|s| (Instant::now(), Arc::clone(s)));
        drop(claim);
        Poll::Ready(snapshot)
    }
}

/// Where the snapshots of all scanners come from.
#[derive(Debug)]
pub(crate) struct ScanSource {
    roots: Roots,
    processes: Shared<(RawProcTick, usize)>,
    cgroups: Shared<CgroupSnapshot>,
    /// Held for delta and encoding (CPU only), to bound peak memory.
    work: Mutex<()>,
}

impl ScanSource {
    fn new(roots: Roots) -> Self {
        Self {
            roots,
            processes: Shared::default(),
            cgroups: Shared::default(),
            work: Mutex::default(),
        }
    }

    /// The source for this node.
    pub(crate) fn local() -> Arc<Self> {
        Arc::clone(&LOCAL)
    }
}

/// How old a shared snapshot may be for a client sampling every `interval`; well below
/// the minimum time between two of its scans, so it never sees one snapshot twice.
fn shared_age(interval: Duration) -> Duration {
    (interval / 4).min(MAX_SHARED_AGE)
}

/// A scan that produces one encoded wire frame per run.
pub(crate) trait Scanner {
    /// Whether the second run follows early (as `proc_probe.sh` does), so that the
    /// first CPU percentages do not take a whole long interval.
    const EARLY_SECOND_RUN: bool;

    /// Scans, computes rates against the previous run (zero on the first one) and
    /// encodes the message; `None` if the node could not be read.
    /// [`Poll::Pending`] while another client's scan is running: call again soon.
    fn frame(&mut self, interval: Duration) -> Poll<Option<Vec<u8>>>;
}

/// `CLK_TCK` and page size from the ELF auxiliary vector; zero if absent.
fn parse_auxv(bytes: &[u8]) -> (u64, u64) {
    const WORD: usize = std::mem::size_of::<usize>();
    let word = |b: &[u8]| b.try_into().map_or(0, usize::from_ne_bytes);
    let (mut clk_tck, mut page_size) = (0, 0);
    for pair in bytes.chunks_exact(2 * WORD) {
        let value = word(&pair[WORD..]) as u64;
        match word(&pair[..WORD]) {
            AT_CLKTCK => clk_tck = value,
            AT_PAGESZ => page_size = value,
            _ => {}
        }
    }
    (clk_tck, page_size)
}

fn real_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// The passwd file up to [`MAX_PASSWD_BYTES`], without a line cut off by that limit
/// (its uid could be a prefix of the real one).
fn read_passwd(path: &Path) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    read_up_to(path, &mut buf, MAX_PASSWD_BYTES)?;
    if buf.len() as u64 == MAX_PASSWD_BYTES {
        let end = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        buf.truncate(end);
    }
    Some(buf)
}

fn read_proc_tick(roots: &Roots) -> Option<(RawProcTick, usize)> {
    read_proc_tick_with_budget(roots, MAX_PROC_TICK_BYTES)
}

fn read_proc_tick_with_budget(roots: &Roots, budget: usize) -> Option<(RawProcTick, usize)> {
    let mut buf = Vec::with_capacity(8 * 1024);
    read_capped_into(roots.proc.join("self/auxv"), &mut buf);
    let (clk_tck, page_size) = parse_auxv(&buf);
    read_capped_into(roots.proc.join("uptime"), &mut buf)?;
    let mut tick = ProcTickBuilder::new(&String::from_utf8_lossy(&buf), clk_tck, page_size)?
        .with_budget(budget);
    if let Some(passwd) = read_passwd(&roots.passwd) {
        tick.passwd(&String::from_utf8_lossy(&passwd));
    }

    let mut path = roots.proc.clone();
    let (mut stat, mut status, mut cgroup, mut cmdline) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    if let Ok(dir) = fs::read_dir(&roots.proc) {
        for entry in dir.flatten() {
            let name = entry.file_name();
            if !name
                .as_encoded_bytes()
                .first()
                .is_some_and(u8::is_ascii_digit)
            {
                continue;
            }
            path.push(&name);
            // A process may exit at any point; whatever is gone is simply left out.
            let alive = read_capped_into(path.join("stat"), &mut stat).is_some()
                && read_capped_into(path.join("status"), &mut status).is_some();
            if alive {
                if let Some(uid) = real_uid(&String::from_utf8_lossy(&status)) {
                    read_capped_into(path.join("cgroup"), &mut cgroup);
                    cmdline.clear();
                    if let Ok(file) = File::open(path.join("cmdline")) {
                        // A failed read keeps what was read, like `head`.
                        let _ = file.take(MAX_CMDLINE_BYTES).read_to_end(&mut cmdline);
                    }
                    for b in &mut cmdline {
                        if *b == 0 {
                            *b = b' ';
                        }
                    }
                    let stat_text = String::from_utf8_lossy(&stat);
                    let cgroup_text = String::from_utf8_lossy(&cgroup);
                    tick.process(
                        uid,
                        &stat_text,
                        &String::from_utf8_lossy(&cmdline),
                        // Not `lines`, which would take a final CR off the name.
                        cgroup_text.split('\n').find_map(|l| l.strip_prefix("0::")),
                    );
                }
            }
            path.pop();
        }
    }
    let (mut tick, omitted) = tick.finish_with_omitted();
    tick.processes.sort_unstable_by_key(|p| p.pid);
    Some((tick, omitted))
}

fn rel_path(segs: &[OsString]) -> String {
    segs.iter()
        .map(|s| s.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn dir_cost(segs: &[OsString]) -> usize {
    let bytes: usize = segs.iter().map(|s| s.as_encoded_bytes().len() + 1).sum();
    bytes.saturating_add(CGROUP_DIR_OVERHEAD)
}

/// Cgroup directories up to [`CGROUP_DEPTH`], bounded to `dir_budget` bytes shared
/// max-min fairly between owners (see [`cgroup_owner`]). Descends only into surviving
/// directories; returns survivors shallow-first and sorted per level, plus the count of
/// dropped classified directories (slices and monitor cgroups are not counted).
fn cgroup_dirs(root: &Path, dir_budget: usize) -> (Vec<Vec<OsString>>, usize) {
    let mut pool = Pool::new(dir_budget);
    let mut entries: HashMap<u32, (usize, Vec<OsString>)> = HashMap::new();
    let mut next_id = 0_u32;
    let mut omitted = 0_usize;

    let mut parents: Vec<Vec<OsString>> = vec![Vec::new()];
    for depth in 0..CGROUP_DEPTH {
        for parent in &parents {
            let path = parent.iter().fold(root.to_path_buf(), |p, s| p.join(s));
            let Ok(dir) = fs::read_dir(path) else {
                continue;
            };
            for entry in dir.flatten() {
                let name = entry.file_name();
                if entry.file_type().is_ok_and(|t| t.is_dir())
                    && !name.as_encoded_bytes().starts_with(b".")
                {
                    let mut child = parent.clone();
                    child.push(name);
                    let rel = rel_path(&child);
                    let owner = cgroup_owner(&rel);
                    let cost = dir_cost(&child);
                    let id = next_id;
                    next_id = next_id.wrapping_add(1);
                    entries.insert(id, (depth, child));
                    for dropped in pool.add(owner, id, cost) {
                        if let Some((_, segs)) = entries.remove(&dropped) {
                            if classify_cgroup(&rel_path(&segs)).is_some() {
                                omitted += 1;
                            }
                        }
                    }
                }
            }
        }
        if depth + 1 < CGROUP_DEPTH {
            parents = entries
                .values()
                .filter(|(d, _)| *d == depth)
                .map(|(_, segs)| segs.clone())
                .collect();
        }
    }

    let mut dirs: Vec<(usize, Vec<OsString>)> = entries.into_values().collect();
    dirs.sort_by_cached_key(|(depth, segs)| {
        let joined = segs
            .iter()
            .map(|s| s.as_encoded_bytes())
            .collect::<Vec<_>>()
            .join(&b'/');
        (*depth, OsString::from_vec(joined))
    });
    (dirs.into_iter().map(|(_, segs)| segs).collect(), omitted)
}

fn netns(roots: &Roots, pid: u32) -> Option<String> {
    let link = fs::read_link(roots.proc.join(format!("{pid}/ns/net"))).ok()?;
    Some(link.to_string_lossy().into_owned())
}

/// The file as text if it can be read; its size is added to `total`.
fn read_text<'a>(path: &Path, buf: &'a mut Vec<u8>, total: &mut usize) -> Option<Cow<'a, str>> {
    read_capped_into(path, buf)?;
    *total += buf.len();
    Some(String::from_utf8_lossy(buf))
}

/// Reads the node's cgroup state. The parsed form is built directly, so that no name or
/// content can act as framing.
fn read_cgroup_tick(roots: &Roots) -> Option<(RawCgroupTick, usize)> {
    read_cgroup_tick_with_budgets(roots, MAX_CGROUP_DIRS_BYTES, MAX_CGROUP_TICK_BYTES)
}

fn read_cgroup_tick_with_budgets(
    roots: &Roots,
    dir_budget: usize,
    read_budget: usize,
) -> Option<(RawCgroupTick, usize)> {
    let mut buf = Vec::with_capacity(8 * 1024);
    read_capped_into(roots.proc.join("uptime"), &mut buf)?;
    let mut tick = CgroupTickBuilder::new(&String::from_utf8_lossy(&buf))?;

    let host_ns = netns(roots, 1);
    if let Some(ns) = &host_ns {
        tick.netns(1, ns);
    }

    // Bytes of names and contents read, to bound the size of a snapshot.
    let mut total = 0;
    if let Some(text) = read_text(&roots.proc.join("net/dev"), &mut buf, &mut total) {
        tick.host_net(&text);
    }

    let (dirs, mut omitted) = cgroup_dirs(&roots.cgroup, dir_budget);
    let mut by_owner: HashMap<ScanOwner, VecDeque<(usize, Vec<OsString>, String)>> = HashMap::new();
    for (order_idx, segs) in dirs.into_iter().enumerate() {
        let rel = rel_path(&segs);
        let owner = cgroup_owner(&rel);
        by_owner
            .entry(owner)
            .or_default()
            .push_back((order_idx, segs, rel));
    }
    let mut by_bytes: BTreeSet<(usize, ScanOwner)> =
        by_owner.keys().cloned().map(|owner| (0, owner)).collect();

    let mut seen_pids = HashSet::new();
    let mut order_by_id: HashMap<CgroupId, usize> = HashMap::new();
    while total < read_budget {
        let Some((owner_bytes, owner)) = by_bytes.pop_first() else {
            break;
        };
        let Some(queue) = by_owner.get_mut(&owner) else {
            continue;
        };
        let Some((order_idx, segs, rel)) = queue.pop_front() else {
            continue;
        };
        let before = total;
        let dir = segs.iter().fold(roots.cgroup.clone(), |p, s| p.join(s));
        if dir.join("cpu.stat").is_file() {
            let first_pid = read_capped_into(dir.join("cgroup.procs"), &mut buf).and_then(|()| {
                let end = buf.iter().position(|&b| b == b'\n')?;
                std::str::from_utf8(&buf[..end]).ok()?.parse::<u32>().ok()
            });
            if let Some(pid) = first_pid.filter(|&pid| seen_pids.insert(pid)) {
                if host_ns.is_some() {
                    if let Some(ns) = netns(roots, pid) {
                        tick.netns(pid, &ns);
                    }
                }
                let path = roots.proc.join(format!("{pid}/net/dev"));
                if let Some(text) = read_text(&path, &mut buf, &mut total) {
                    tick.pid_net(pid, &text);
                }
            }
            order_by_id.insert(canonical_cgroup_id(&rel), order_idx);
            for file in CGROUP_FILES {
                if let Some(text) = read_text(&dir.join(file), &mut buf, &mut total) {
                    total += rel.len() + file.len();
                    tick.cgroup_file(&rel, file, &text);
                }
            }
        }
        let spent = total - before;
        if !queue.is_empty() {
            by_bytes.insert((owner_bytes.saturating_add(spent), owner));
        }
    }
    for queue in by_owner.into_values() {
        for (_, _, rel) in queue {
            if classify_cgroup(&rel).is_some() {
                omitted += 1;
            }
        }
    }

    let mut tick = tick.finish();
    tick.cgroups
        .sort_unstable_by_key(|c| order_by_id.get(&c.id).copied().unwrap_or(usize::MAX));
    Some((tick, omitted))
}

/// Selects entries within `budget` bytes; if they exceed it, sorts busiest first and
/// shares `budget` max-min fairly between owners so the largest owner loses its least
/// busy entries first. Returns `(survivors, omitted)`.
fn select_capped<T>(
    mut items: Vec<T>,
    budget: usize,
    busiest_first: fn(&T, &T) -> Ordering,
    owner: fn(&T) -> ScanOwner,
    mut item_cost: impl FnMut(&T) -> Option<usize>,
) -> Option<(Vec<T>, usize)> {
    let total_len = items.len();
    let mut fits = true;
    let mut sum = 0_usize;
    for item in &items {
        sum = sum.saturating_add(item_cost(item)?);
        if sum > budget {
            fits = false;
            break;
        }
    }
    if fits {
        return Some((items, 0));
    }

    items.sort_by(busiest_first);
    let mut pool = Pool::new(budget);
    let mut keep = vec![false; items.len()];
    for (idx, (item, seq)) in items.iter().zip(0_u32..).enumerate() {
        let cost = item_cost(item)?;
        keep[idx] = true;
        for dropped in pool.add(owner(item), seq, cost) {
            keep[dropped as usize] = false;
        }
    }
    let mut keep = keep.into_iter();
    items.retain(|_| keep.next().unwrap_or(false));
    let omitted = total_len - items.len();
    Some((items, omitted))
}

fn busier(a: (f64, u64), b: (f64, u64)) -> Ordering {
    b.0.total_cmp(&a.0).then(b.1.cmp(&a.1))
}

fn process_frame(
    samples: Vec<ProcessSample>,
    scan_omitted: usize,
    proto: u32,
) -> Option<(Vec<u8>, usize)> {
    let budget = MAX_SCAN_FRAME_BYTES.saturating_sub(FRAME_OVERHEAD_BYTES);
    let (kept, frame_omitted) = select_capped(
        samples,
        budget,
        |a, b| busier((a.cpu_pct, a.mem_bytes), (b.cpu_pct, b.mem_bytes)),
        |p| process_owner(p.uid, p.cgroup.as_ref().map(CgroupId::as_str)),
        |p| encoded_size(p).ok(),
    )?;
    let total_omitted = scan_omitted.saturating_add(frame_omitted);
    let msg = if proto >= 2 {
        Msg::ProcessList {
            processes: kept,
            omitted: u32::try_from(total_omitted).unwrap_or(u32::MAX),
        }
    } else {
        Msg::Processes(kept)
    };
    let frame = encode_frame(&msg).ok()?;
    (frame.len() <= 4 + MAX_SCAN_FRAME_BYTES).then_some((frame, total_omitted))
}

fn cgroup_frame(
    samples: Vec<CgroupSample>,
    no_rate_ids: &HashSet<CgroupId>,
    scan_omitted: usize,
    proto: u32,
) -> Option<(Vec<u8>, usize)> {
    let budget = MAX_SCAN_FRAME_BYTES.saturating_sub(FRAME_OVERHEAD_BYTES);
    let (kept, frame_omitted) = select_capped(
        samples,
        budget,
        |a, b| busier((a.cpu_pct, a.mem_bytes), (b.cpu_pct, b.mem_bytes)),
        |c| cgroup_owner(c.id.as_str()),
        |c| {
            let base = encoded_size(c).ok()?;
            let flag = if proto >= 2 && no_rate_ids.contains(&c.id) {
                NO_RATE_INDEX_BYTES
            } else {
                0
            };
            Some(base.saturating_add(flag))
        },
    )?;
    let total_omitted = scan_omitted.saturating_add(frame_omitted);
    let msg = if proto >= 2 {
        let no_rates = kept
            .iter()
            .enumerate()
            .filter(|(_, c)| no_rate_ids.contains(&c.id))
            .filter_map(|(i, _)| u32::try_from(i).ok())
            .collect();
        Msg::CgroupList {
            cgroups: kept,
            omitted: u32::try_from(total_omitted).unwrap_or(u32::MAX),
            no_rates,
        }
    } else {
        Msg::Cgroups(kept)
    };
    let frame = encode_frame(&msg).ok()?;
    (frame.len() <= 4 + MAX_SCAN_FRAME_BYTES).then_some((frame, total_omitted))
}

/// One client's process scan.
#[derive(Debug)]
pub(crate) struct ProcessScanner {
    source: Arc<ScanSource>,
    proto: u32,
    prev: Option<ProcBaseline>,
    waiting_since: Option<Instant>,
}

impl ProcessScanner {
    pub(crate) fn new(source: Arc<ScanSource>, proto: u32) -> Self {
        Self {
            source,
            proto,
            prev: None,
            waiting_since: None,
        }
    }

    /// A snapshot at most `max_age` old, or newer than the start of this wait.
    fn snapshot(&mut self, max_age: Duration) -> Poll<Option<Arc<(RawProcTick, usize)>>> {
        let since = *self.waiting_since.get_or_insert_with(Instant::now);
        let source = &self.source;
        let snapshot = ready!(source
            .processes
            .poll(max_age, since, || read_proc_tick(&source.roots)));
        self.waiting_since = None;
        Poll::Ready(snapshot)
    }

    /// Samples of `cur` against the previous run.
    fn samples(&mut self, cur: &RawProcTick) -> Vec<ProcessSample> {
        let samples = match &self.prev {
            Some(prev) => prev.diff(cur),
            None => diff_processes(cur, cur),
        };
        self.prev = Some(ProcBaseline::new(cur));
        samples
    }
}

impl Scanner for ProcessScanner {
    const EARLY_SECOND_RUN: bool = true;

    fn frame(&mut self, interval: Duration) -> Poll<Option<Vec<u8>>> {
        let snapshot = ready!(self.snapshot(shared_age(interval)));
        let source = Arc::clone(&self.source);
        let _one_at_a_time = lock(&source.work);
        Poll::Ready(
            snapshot.and_then(|cur| {
                process_frame(self.samples(&cur.0), cur.1, self.proto).map(|(f, _)| f)
            }),
        )
    }
}

/// A cgroup tick with the baseline it leaves behind, built once for all clients.
#[derive(Debug)]
struct CgroupSnapshot {
    tick: RawCgroupTick,
    omitted: usize,
    baseline: Arc<CgroupBaseline>,
}

fn take_cgroup_snapshot(roots: &Roots) -> Option<CgroupSnapshot> {
    let (tick, omitted) = read_cgroup_tick(roots)?;
    let baseline = Arc::new(CgroupBaseline::new(&tick));
    Some(CgroupSnapshot {
        tick,
        omitted,
        baseline,
    })
}

/// One client's cgroup scan.
#[derive(Debug)]
pub(crate) struct CgroupScanner {
    source: Arc<ScanSource>,
    proto: u32,
    prev: Option<Arc<CgroupBaseline>>,
    waiting_since: Option<Instant>,
}

impl CgroupScanner {
    pub(crate) fn new(source: Arc<ScanSource>, proto: u32) -> Self {
        Self {
            source,
            proto,
            prev: None,
            waiting_since: None,
        }
    }

    /// A snapshot at most `max_age` old, or newer than the start of this wait.
    fn snapshot(&mut self, max_age: Duration) -> Poll<Option<Arc<CgroupSnapshot>>> {
        let since = *self.waiting_since.get_or_insert_with(Instant::now);
        let source = &self.source;
        let snapshot = ready!(source
            .cgroups
            .poll(max_age, since, || take_cgroup_snapshot(&source.roots)));
        self.waiting_since = None;
        Poll::Ready(snapshot)
    }

    /// Samples of `cur` against the previous run, plus IDs without previous values.
    fn samples(&mut self, cur: &CgroupSnapshot) -> (Vec<CgroupSample>, HashSet<CgroupId>) {
        let result = match &self.prev {
            Some(prev) => prev.diff(&cur.tick),
            None => (diff_cgroups(&cur.tick, &cur.tick), HashSet::new()),
        };
        self.prev = Some(Arc::clone(&cur.baseline));
        result
    }
}

impl Scanner for CgroupScanner {
    const EARLY_SECOND_RUN: bool = false;

    fn frame(&mut self, interval: Duration) -> Poll<Option<Vec<u8>>> {
        let snapshot = ready!(self.snapshot(shared_age(interval)));
        let source = Arc::clone(&self.source);
        let _one_at_a_time = lock(&source.work);
        Poll::Ready(snapshot.and_then(|cur| {
            let (samples, no_rates) = self.samples(&cur);
            cgroup_frame(samples, &no_rates, cur.omitted, self.proto).map(|(f, _)| f)
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use ct_proto::{CgroupKind, CgroupNet, FrameDecoder};

    use super::*;

    /// A throwaway fake `/proc` + cgroup tree.
    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ct-scan-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("tree");
            Self(dir)
        }

        fn write(&self, rel: &str, content: &[u8]) {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            fs::write(path, content).expect("write");
        }

        fn netns(&self, pid: u32, ns: &str) {
            let dir = self.0.join(format!("proc/{pid}/ns"));
            fs::create_dir_all(&dir).expect("ns dir");
            let _ = fs::remove_file(dir.join("net"));
            symlink(ns, dir.join("net")).expect("symlink");
        }

        fn roots(&self) -> Roots {
            Roots {
                proc: self.0.join("proc"),
                cgroup: self.0.join("cgroup"),
                passwd: self.0.join("passwd"),
            }
        }

        fn process(&self, pid: u32, utime: u64, cmdline: &[u8]) {
            let stat =
                format!("{pid} (app) S 1 1 1 0 -1 0 0 0 0 0 {utime} 0 0 0 20 0 1 0 77 4096 3 0\n");
            self.write(&format!("proc/{pid}/stat"), stat.as_bytes());
            self.write(
                &format!("proc/{pid}/status"),
                b"Name:\tapp\nUid:\t1000\t0\t0\t0\n",
            );
            self.write(&format!("proc/{pid}/cmdline"), cmdline);
            self.write(
                &format!("proc/{pid}/cgroup"),
                b"1:cpu:/old\n0::/system.slice/app.service\n",
            );
        }

        fn net_dev(&self, rel: &str, iface: &str, rx: u64) {
            let text = format!(
                "Inter-| Receive | Transmit\n face |bytes\n{iface}: {rx} 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0\n"
            );
            self.write(rel, text.as_bytes());
        }

        fn cgroup(&self, rel: &str, pid: Option<u32>, usage_usec: u64) {
            let dir = format!("cgroup/{rel}");
            self.write(
                &format!("{dir}/cpu.stat"),
                format!("usage_usec {usage_usec}\n").as_bytes(),
            );
            self.write(&format!("{dir}/memory.current"), b"2048\n");
            self.write(&format!("{dir}/memory.stat"), b"anon 1024\nfile 512\n");
            self.write(&format!("{dir}/pids.current"), b"1\n");
            let procs = pid.map_or_else(String::new, |p| format!("{p}\n"));
            self.write(&format!("{dir}/cgroup.procs"), procs.as_bytes());
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A scan that never reuses a cached snapshot.
    fn processes(scan: &mut ProcessScanner) -> Option<Vec<ProcessSample>> {
        processes_within(scan, Duration::ZERO)
    }

    fn processes_within(
        scan: &mut ProcessScanner,
        max_age: Duration,
    ) -> Option<Vec<ProcessSample>> {
        let Poll::Ready(snapshot) = scan.snapshot(max_age) else {
            panic!("nobody else is scanning");
        };
        let snapshot = snapshot?;
        Some(scan.samples(&snapshot.0))
    }

    fn cgroups(scan: &mut CgroupScanner) -> Option<Vec<CgroupSample>> {
        let Poll::Ready(snapshot) = scan.snapshot(Duration::ZERO) else {
            panic!("nobody else is scanning");
        };
        let snapshot = snapshot?;
        Some(scan.samples(&snapshot).0)
    }

    fn auxv(pairs: &[(usize, usize)]) -> Vec<u8> {
        pairs
            .iter()
            .flat_map(|(k, v)| [k.to_ne_bytes(), v.to_ne_bytes()].concat())
            .collect()
    }

    #[test]
    fn auxv_yields_clock_and_page_size() {
        let bytes = auxv(&[(3, 9), (AT_PAGESZ, 16384), (AT_CLKTCK, 250), (0, 0)]);
        assert_eq!(parse_auxv(&bytes), (250, 16384));
        assert_eq!(parse_auxv(b"short"), (0, 0));
    }

    #[test]
    fn process_scan_of_a_fixture_tree() {
        let t = Tree::new("proc");
        t.write("proc/uptime", b"100.00 0.00\n");
        t.write(
            "proc/self/auxv",
            &auxv(&[(AT_PAGESZ, 4096), (AT_CLKTCK, 100)]),
        );
        t.write("passwd", b"user-a:x:1000:1000::/:/bin/sh\n");
        t.process(10, 100, b"/usr/bin/app\0--flag\0");
        t.process(9, 0, &[b'x'; 400]);
        // Exited between readdir and read: no stat file.
        fs::create_dir_all(t.0.join("proc/11")).expect("empty pid dir");

        let mut scan = ProcessScanner::new(Arc::new(ScanSource::new(t.roots())), 2);
        let first = processes(&mut scan).expect("first");
        assert_eq!(
            first.iter().map(|p| p.pid).collect::<Vec<_>>(),
            [9, 10],
            "sorted by pid"
        );
        assert_eq!(first[0].command.len(), 256);
        let p = &first[1];
        assert_eq!(p.user, "user-a");
        assert_eq!(p.command, "/usr/bin/app --flag");
        assert_eq!(p.mem_bytes, 3 * 4096);
        assert_eq!(
            p.cgroup.as_ref().map(ct_proto::CgroupId::as_str),
            Some("/system.slice/app.service")
        );
        assert!(first.iter().all(|p| p.cpu_pct == 0.0));

        t.write("proc/uptime", b"102.00 0.00\n");
        t.process(10, 200, b"/usr/bin/app\0--flag\0");
        let second = processes(&mut scan).expect("second");
        // 100 ticks at 100 Hz over 2 s.
        assert!((second[1].cpu_pct - 50.0).abs() < 1e-9, "{:?}", second[1]);
        assert_eq!(second[1].command, "/usr/bin/app --flag");
        assert_eq!(second[1].user, "user-a");
    }

    #[test]
    fn cgroup_scan_classifies_and_separates_network_namespaces() {
        let t = Tree::new("cgroup");
        t.write("proc/uptime", b"100.00 0.00\n");
        t.write("cgroup/cgroup.controllers", b"cpu memory\n");
        t.netns(1, "net:[1]");
        t.net_dev("proc/net/dev", "eth0", 10);
        t.cgroup("system.slice/app.service", Some(20), 1_000_000);
        t.netns(20, "net:[1]");
        t.net_dev("proc/20/net/dev", "eth0", 10);
        t.cgroup("lxc.payload.app-01", Some(30), 0);
        t.netns(30, "net:[2]");
        t.net_dev("proc/30/net/dev", "eth0", 1000);
        t.cgroup("system.slice/idle.service", None, 0);

        let roots = t.roots();
        assert!(roots.has_cgroups());
        let mut scan = CgroupScanner::new(Arc::new(ScanSource::new(roots)), 2);
        let first = cgroups(&mut scan).expect("first");
        let ids: Vec<&str> = first.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "/lxc.payload.app-01",
                "/system.slice/app.service",
                "/system.slice/idle.service"
            ]
        );
        assert_eq!(first[0].kind, CgroupKind::IncusLxc);
        assert_eq!(first[0].name, "app-01");
        assert_eq!(first[0].mem_anon_bytes, 1024);
        assert_eq!(first[1].net, CgroupNet::Host);
        assert_eq!(first[2].net, CgroupNet::Unreadable);

        t.write("proc/uptime", b"102.00 0.00\n");
        t.cgroup("system.slice/app.service", Some(20), 2_000_000);
        t.net_dev("proc/30/net/dev", "eth0", 5000);
        let second = cgroups(&mut scan).expect("second");
        assert!((second[1].cpu_pct - 50.0).abs() < 1e-9);
        let CgroupNet::Isolated {
            rx_bytes_per_sec, ..
        } = second[0].net
        else {
            panic!("expected isolated net, got {:?}", second[0].net);
        };
        assert!((rx_bytes_per_sec - 2000.0).abs() < 1e-9);
    }

    /// cgroupfs refuses newlines in names; the agent does not rely on that (#0018).
    #[test]
    fn cgroup_names_cannot_forge_tick_framing() {
        let t = Tree::new("forge");
        t.write("proc/uptime", b"100.00 0.00\n");
        let names = [
            "a\n@E\nx.service",
            "b <==\nusage_usec 999\n==> y.service",
            "plain.service",
        ];
        for name in names {
            t.cgroup(&format!("system.slice/{name}"), None, 7);
        }

        let mut scan = CgroupScanner::new(Arc::new(ScanSource::new(t.roots())), 2);
        let Poll::Ready(Some(snapshot)) = scan.snapshot(Duration::ZERO) else {
            panic!("no snapshot");
        };
        let tick = &snapshot.tick;
        let ids: Vec<&str> = tick.cgroups.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, names.map(|n| format!("/system.slice/{n}")));
        assert!(tick.cgroups.iter().all(|c| c.cpu_usage_usec == 7));
    }

    /// Sibling names differing only in whitespace are different cgroups (#0015).
    #[test]
    fn whitespace_in_cgroup_names_is_preserved() {
        let t = Tree::new("space");
        t.write("proc/uptime", b"100.00 0.00\n");
        t.write("proc/self/auxv", &auxv(&[(AT_PAGESZ, 4096)]));
        let names = ["x.service", "x.service ", "x.service\r", "x.service\t"];
        for (name, pids) in names.iter().zip(1..) {
            let dir = format!("system.slice/{name}");
            t.cgroup(&dir, None, pids);
        }
        t.process(10, 100, b"app");
        t.write("proc/10/cgroup", b"0::/system.slice/x.service\r\n");
        let source = Arc::new(ScanSource::new(t.roots()));

        let mut scan = CgroupScanner::new(Arc::clone(&source), 2);
        let Poll::Ready(Some(snapshot)) = scan.snapshot(Duration::ZERO) else {
            panic!("no snapshot");
        };
        let tick = &snapshot.tick;
        let found: Vec<(&str, u64)> = tick
            .cgroups
            .iter()
            .map(|c| (c.id.as_str(), c.cpu_usage_usec))
            .collect();
        let mut expected: Vec<(String, u64)> = names
            .iter()
            .zip(1..)
            .map(|(name, usec)| (format!("/system.slice/{name}"), usec))
            .collect();
        expected.sort();
        assert_eq!(
            found,
            expected
                .iter()
                .map(|(id, usec)| (id.as_str(), *usec))
                .collect::<Vec<_>>()
        );

        let mut procs = ProcessScanner::new(source, 2);
        let samples = processes(&mut procs).expect("processes");
        assert_eq!(
            samples[0].cgroup.as_ref().map(ct_proto::CgroupId::as_str),
            Some("/system.slice/x.service\r")
        );
    }

    #[test]
    fn clients_share_a_recent_snapshot_but_not_their_baseline() {
        let t = Tree::new("shared");
        t.write("proc/uptime", b"100.00 0.00\n");
        t.process(10, 100, b"app");
        let source = Arc::new(ScanSource::new(t.roots()));
        let minute = Duration::from_secs(60);
        let mut a = ProcessScanner::new(Arc::clone(&source), 2);
        let mut b = ProcessScanner::new(Arc::clone(&source), 2);
        processes_within(&mut a, minute).expect("a");
        t.process(11, 0, b"later");
        let seen = processes_within(&mut b, minute).expect("b");
        assert_eq!(seen.len(), 1, "cached snapshot reused");
        assert_eq!(seen[0].command, "app", "strings come from the snapshot");

        t.write("proc/uptime", b"102.00 0.00\n");
        t.process(10, 300, b"app");
        let fresh = processes(&mut a).expect("fresh");
        assert_eq!(fresh.len(), 2, "expired snapshot is retaken");
        assert!((fresh[0].cpu_pct - 100.0).abs() < 1e-9, "{:?}", fresh[0]);

        assert_eq!(shared_age(Duration::from_millis(100)).as_millis(), 25);
        assert_eq!(shared_age(Duration::from_secs(5)), MAX_SHARED_AGE);
    }

    #[test]
    fn aligned_clients_share_one_cgroup_baseline() {
        let t = Tree::new("baseline");
        t.write("proc/uptime", b"100.00 0.00\n");
        t.cgroup("system.slice/app.service", None, 7);
        let source = Arc::new(ScanSource::new(t.roots()));
        let mut a = CgroupScanner::new(Arc::clone(&source), 2);
        let mut b = CgroupScanner::new(source, 2);
        for scan in [&mut a, &mut b] {
            let Poll::Ready(Some(snapshot)) = scan.snapshot(Duration::from_secs(60)) else {
                panic!("no snapshot");
            };
            scan.samples(&snapshot);
        }
        assert!(Arc::ptr_eq(
            a.prev.as_ref().expect("a"),
            b.prev.as_ref().expect("b")
        ));
    }

    #[test]
    fn missing_hierarchy_or_proc_is_reported() {
        let t = Tree::new("none");
        let roots = t.roots();
        assert!(!roots.has_processes());
        assert!(!roots.has_cgroups());
        let mut scan = ProcessScanner::new(Arc::new(ScanSource::new(roots)), 2);
        assert_eq!(scan.frame(Duration::from_secs(1)), Poll::Ready(None));
    }

    #[test]
    fn local_proc_yields_this_process() {
        let me = std::process::id();
        let mut scan = ProcessScanner::new(Arc::new(ScanSource::new(Roots::default())), 2);
        let procs = processes(&mut scan).expect("scan");
        let p = procs.iter().find(|p| p.pid == me).expect("own pid");
        assert!(p.mem_bytes > 0);
        assert_ne!(p.command, "");
        let (tick, _) = read_proc_tick(&Roots::default()).expect("tick");
        assert!(tick.clk_tck > 0 && tick.page_size >= 4096);
    }

    #[test]
    fn process_scan_over_budget_keeps_other_owners_and_computes_deltas() {
        let t = Tree::new("proc-budget");
        t.write("proc/uptime", b"100.00 0.00\n");
        t.write(
            "proc/self/auxv",
            &auxv(&[(AT_PAGESZ, 4096), (AT_CLKTCK, 100)]),
        );
        let write_proc = |pid: u32, uid: u32, utime: u64, cgroup: &str| {
            let stat =
                format!("{pid} (app) S 1 1 1 0 -1 0 0 0 0 0 {utime} 0 0 0 20 0 1 0 77 4096 3 0\n");
            t.write(&format!("proc/{pid}/stat"), stat.as_bytes());
            t.write(
                &format!("proc/{pid}/status"),
                format!("Name:\tapp\nUid:\t{uid}\t0\t0\t0\n").as_bytes(),
            );
            t.write(&format!("proc/{pid}/cmdline"), b"/usr/bin/app\0--flag\0");
            t.write(
                &format!("proc/{pid}/cgroup"),
                format!("0::{cgroup}\n").as_bytes(),
            );
        };

        // 150 subordinate UIDs inside user-1000.slice and 3 processes of UID 1001.
        for i in 1..=150_u32 {
            write_proc(
                i,
                100_000 + i,
                10,
                "/user.slice/user-1000.slice/user@1000.service/app.slice/job.scope",
            );
        }
        for pid in 201..=203_u32 {
            write_proc(pid, 1001, 50, "/user.slice/user-1001.slice/session-1.scope");
        }

        let roots = t.roots();
        let (first, omitted) = read_proc_tick_with_budget(&roots, 8 * 1024).expect("first");
        assert_eq!(first.processes.len() + omitted, 153);
        assert!(omitted > 100, "omitted={omitted}");
        assert!(first.processes.windows(2).all(|w| w[0].pid < w[1].pid));
        for pid in 201..=203_u32 {
            assert!(
                first.processes.iter().any(|p| p.pid == pid),
                "lost uid 1001 pid {pid}"
            );
        }

        let baseline = ProcBaseline::new(&first);
        t.write("proc/uptime", b"102.00 0.00\n");
        write_proc(
            201,
            1001,
            150,
            "/user.slice/user-1001.slice/session-1.scope",
        );
        let (second, _) = read_proc_tick_with_budget(&roots, 8 * 1024).expect("second");
        let via_baseline = baseline.diff(&second);
        assert_eq!(via_baseline, diff_processes(&first, &second));
        let p201 = via_baseline.iter().find(|p| p.pid == 201).expect("pid 201");
        assert!((p201.cpu_pct - 50.0).abs() < 1e-9, "{p201:?}");
    }

    #[test]
    fn cgroup_dir_and_read_budgets_share_between_owners_and_ignore_slices() {
        fn depth_key(id: &str) -> (usize, &str) {
            (id.matches('/').count(), id)
        }

        let t = Tree::new("cg-budgets");
        t.write("proc/uptime", b"100.00 0.00\n");

        // Large shallow subtree under one container, including unclassified slices and a monitor.
        t.cgroup("lxc.payload.big", None, 1);
        t.cgroup("lxc.monitor.big", None, 1);
        for i in 0..80_u32 {
            t.cgroup(&format!("lxc.payload.big/u{i:03}.service"), None, 1);
        }
        for i in 0..30_u32 {
            t.cgroup(&format!("lxc.payload.big/s{i:03}.slice"), None, 1);
        }
        // Small other owners at depth 1 and 2.
        let other_owners = [
            "system.slice/small.service",
            "user.slice/user-1001.slice/user@1001.service",
            "docker/bbbbbbbbbbbbbbbb",
        ];
        for rel in other_owners {
            t.cgroup(rel, None, 1);
        }
        // Total classified: lxc.payload.big (1) + 80 u*.service + 3 other_owners = 84.
        let total_classified = 84;
        let roots = t.roots();

        // 1) Directory budget tight, read budget large.
        let (tick_dir, omitted_dir) =
            read_cgroup_tick_with_budgets(&roots, 4 * 1024, MAX_CGROUP_TICK_BYTES).expect("dir");
        let kept_dir: Vec<&str> = tick_dir.cgroups.iter().map(|c| c.id.as_str()).collect();
        let classified_dir = kept_dir
            .iter()
            .filter(|id| classify_cgroup(id).is_some())
            .count();
        assert_eq!(classified_dir + omitted_dir, total_classified);
        assert!(omitted_dir > 20, "omitted_dir={omitted_dir}");
        for rel in other_owners {
            assert!(
                kept_dir.contains(&format!("/{rel}").as_str()),
                "dir budget lost {rel}"
            );
        }
        // Output stays in shallow-first directory order.
        assert!(kept_dir
            .windows(2)
            .all(|w| depth_key(w[0]) <= depth_key(w[1])));

        // 2) Directory budget large, read budget tight.
        let (tick_read, omitted_read) =
            read_cgroup_tick_with_budgets(&roots, MAX_CGROUP_DIRS_BYTES, 6 * 1024).expect("read");
        let kept_read: Vec<&str> = tick_read.cgroups.iter().map(|c| c.id.as_str()).collect();
        let classified_read = kept_read
            .iter()
            .filter(|id| classify_cgroup(id).is_some())
            .count();
        assert_eq!(classified_read + omitted_read, total_classified);
        assert!(omitted_read > 20, "omitted_read={omitted_read}");
        for rel in other_owners {
            assert!(
                kept_read.contains(&format!("/{rel}").as_str()),
                "read budget lost {rel}"
            );
        }
        assert!(kept_read
            .windows(2)
            .all(|w| depth_key(w[0]) <= depth_key(w[1])));
    }

    fn decode_msg(frame: &[u8]) -> Msg {
        let mut dec = FrameDecoder::new();
        dec.push(frame);
        dec.next_msg().expect("decode").expect("complete frame")
    }

    fn make_proc(
        pid: u32,
        uid: u32,
        cpu_pct: f64,
        mem_bytes: u64,
        cgroup: Option<&str>,
    ) -> ProcessSample {
        ProcessSample {
            pid,
            ppid: 1,
            uid,
            user: format!("u{uid}"),
            cpu_pct,
            mem_bytes,
            state: 'S',
            command: "x".repeat(200),
            cgroup: cgroup.map(CgroupId::new),
        }
    }

    fn make_cgroup(id: &str, kind: CgroupKind, cpu_pct: f64, mem_bytes: u64) -> CgroupSample {
        CgroupSample {
            id: CgroupId::new(id),
            kind,
            name: "x".repeat(200),
            runtime_id: None,
            parent: None,
            cpu_pct,
            mem_bytes,
            mem_anon_bytes: mem_bytes,
            mem_file_bytes: 0,
            io_read_bytes_per_sec: 0.0,
            io_write_bytes_per_sec: 0.0,
            pids: 1,
            net: CgroupNet::Host,
        }
    }

    #[test]
    fn oversized_lists_are_cut_to_the_busiest_entries() {
        let samples: Vec<ProcessSample> = (0..10_000_u32)
            .map(|pid| make_proc(pid, 0, f64::from(pid), 1, None))
            .collect();
        let (frame, omitted) = process_frame(samples, 0, 2).expect("frame");
        let Msg::ProcessList {
            processes: kept,
            omitted: wire_omitted,
        } = decode_msg(&frame)
        else {
            panic!("expected ProcessList");
        };
        assert!(!kept.is_empty() && omitted > 0);
        assert_eq!(wire_omitted as usize, omitted);
        assert_eq!(kept.len() + omitted, 10_000);
        assert_eq!(kept[0].pid, 9_999);
        // One stalled frame per client must fit well within `MemoryMax=64M`.
        assert!(frame.len() <= 4 + MAX_SCAN_FRAME_BYTES, "{}", frame.len());
    }

    #[test]
    fn fair_process_frame_keeps_other_users_and_busiest_of_flooder() {
        // One UID with 5000 busy processes and another with 5 idle ones.
        let mut samples: Vec<ProcessSample> = (0..5_000_u32)
            .map(|pid| make_proc(pid, 1000, f64::from(pid) + 1.0, u64::from(pid), None))
            .collect();
        for pid in 5_000..5_005_u32 {
            samples.push(make_proc(pid, 1001, 0.0, 1, None));
        }

        let (frame, omitted) = process_frame(samples, 7, 2).expect("frame");
        assert!(frame.len() <= 4 + MAX_SCAN_FRAME_BYTES, "{}", frame.len());
        let Msg::ProcessList {
            processes: kept,
            omitted: wire_omitted,
        } = decode_msg(&frame)
        else {
            panic!("expected ProcessList");
        };
        assert_eq!(wire_omitted as usize, omitted);
        assert_eq!(kept.len() + (omitted - 7), 5_005);
        assert!(omitted > 7);

        // All 5 idle processes of UID 1001 survive.
        let other: Vec<u32> = kept
            .iter()
            .filter(|p| p.uid == 1001)
            .map(|p| p.pid)
            .collect();
        assert_eq!(other, [5_000, 5_001, 5_002, 5_003, 5_004]);

        // UID 1000 keeps its busiest processes (highest PIDs / CPU).
        let flooder: Vec<u32> = kept
            .iter()
            .filter(|p| p.uid == 1000)
            .map(|p| p.pid)
            .collect();
        assert_eq!(flooder.first(), Some(&4_999));
        assert!(flooder.windows(2).all(|w| w[0] == w[1] + 1));
    }

    #[test]
    fn fair_process_frame_shares_by_user_slice_and_container() {
        // 3000 distinct subordinate UIDs in user-1000.slice and 3000 in an Incus container
        // (including nested Docker), all busy; plus 5 idle processes of UID 1001.
        let mut samples = Vec::with_capacity(6_005);
        for i in 0..3_000_u32 {
            samples.push(make_proc(
                i,
                100_000 + i,
                f64::from(i) + 10.0,
                100,
                Some("/user.slice/user-1000.slice/user@1000.service/app.slice/job.scope"),
            ));
        }
        for i in 0..3_000_u32 {
            let cg = if i % 2 == 0 {
                "/lxc.payload.app/system.slice/docker-0123456789abcdef.scope"
            } else {
                "/lxc.payload.app/user.slice/user-1001.slice/session-1.scope"
            };
            samples.push(make_proc(
                3_000 + i,
                200_000 + i,
                f64::from(i) + 10.0,
                100,
                Some(cg),
            ));
        }
        for i in 0..5_u32 {
            samples.push(make_proc(
                6_000 + i,
                1001,
                0.0,
                1,
                Some("/user.slice/user-1001.slice/session-1.scope"),
            ));
        }

        let (frame, omitted) = process_frame(samples, 0, 2).expect("frame");
        assert!(frame.len() <= 4 + MAX_SCAN_FRAME_BYTES, "{}", frame.len());
        let Msg::ProcessList {
            processes: kept, ..
        } = decode_msg(&frame)
        else {
            panic!("expected ProcessList");
        };
        assert_eq!(kept.len() + omitted, 6_005);
        assert!(omitted > 3_000, "omitted={omitted}");

        let host_user: Vec<u32> = kept
            .iter()
            .filter(|p| p.pid >= 6_000)
            .map(|p| p.pid)
            .collect();
        assert_eq!(host_user, [6_000, 6_001, 6_002, 6_003, 6_004]);
    }

    #[test]
    fn fair_cgroup_frame_keeps_other_owners_and_busiest_of_flooder() {
        let mut samples = Vec::with_capacity(4_004);
        for i in 0..4_000_u32 {
            samples.push(make_cgroup(
                &format!("/lxc.payload.big/system.slice/u{i:04}.service"),
                CgroupKind::SystemdUnit,
                f64::from(i) + 1.0,
                u64::from(i),
            ));
        }
        let small = [
            ("/system.slice/small.service", CgroupKind::SystemdUnit),
            (
                "/user.slice/user-1001.slice/user@1001.service",
                CgroupKind::SystemdUser,
            ),
            ("/docker/bbbbbbbbbbbbbbbb", CgroupKind::Docker),
            ("/lxc.payload.other", CgroupKind::IncusLxc),
        ];
        for (id, kind) in small {
            samples.push(make_cgroup(id, kind, 0.0, 1));
        }
        let no_rate_ids: HashSet<CgroupId> = [
            CgroupId::new("/system.slice/small.service"),
            CgroupId::new("/lxc.payload.big/system.slice/u3999.service"),
            CgroupId::new("/lxc.payload.big/system.slice/u0000.service"),
        ]
        .into_iter()
        .collect();

        let (frame, omitted) = cgroup_frame(samples, &no_rate_ids, 9, 2).expect("frame");
        assert!(frame.len() <= 4 + MAX_SCAN_FRAME_BYTES, "{}", frame.len());
        let Msg::CgroupList {
            cgroups: kept,
            omitted: wire_omitted,
            no_rates,
        } = decode_msg(&frame)
        else {
            panic!("expected CgroupList");
        };
        assert_eq!(wire_omitted as usize, omitted);
        assert_eq!(kept.len() + (omitted - 9), 4_004);
        assert!(omitted > 9);

        let kept_ids: HashSet<&str> = kept.iter().map(|c| c.id.as_str()).collect();
        for (id, _) in small {
            assert!(kept_ids.contains(id), "lost {id}");
        }
        // The flooding container keeps its busiest services (highest CPU).
        assert_eq!(
            kept[0].id.as_str(),
            "/lxc.payload.big/system.slice/u3999.service"
        );
        assert!(!kept_ids.contains("/lxc.payload.big/system.slice/u0000.service"));

        // `no_rates` is ascending and names exactly the surviving flagged rows after the sort.
        assert!(no_rates.windows(2).all(|w| w[0] < w[1]));
        let flagged_ids: HashSet<&str> = no_rates
            .iter()
            .map(|&i| kept[i as usize].id.as_str())
            .collect();
        assert_eq!(
            flagged_ids,
            HashSet::from([
                "/lxc.payload.big/system.slice/u3999.service",
                "/system.slice/small.service",
            ])
        );
    }

    #[test]
    fn v1_scanners_build_v1_variants_even_when_entries_were_omitted() {
        let procs = vec![make_proc(1, 1000, 1.0, 100, None)];
        let (p_frame, p_omitted) = process_frame(procs, 5, 1).expect("v1 proc frame");
        assert_eq!(p_omitted, 5);
        let mut dec = FrameDecoder::new();
        dec.set_protocol(1);
        dec.push(&p_frame);
        assert!(matches!(dec.next_msg(), Ok(Some(Msg::Processes(_)))));

        let cgs = vec![make_cgroup(
            "/system.slice/a.service",
            CgroupKind::SystemdUnit,
            0.0,
            100,
        )];
        let no_rates = HashSet::from([CgroupId::new("/system.slice/a.service")]);
        let (c_frame, c_omitted) = cgroup_frame(cgs, &no_rates, 3, 1).expect("v1 cg frame");
        assert_eq!(c_omitted, 3);
        dec.push(&c_frame);
        assert!(matches!(dec.next_msg(), Ok(Some(Msg::Cgroups(_)))));
    }

    #[test]
    fn first_cgroup_scan_flags_no_rows_without_rates() {
        let t = Tree::new("first-cg-scan");
        t.write("proc/uptime", b"100.00 0.00\n");
        t.cgroup("system.slice/a.service", None, 10);
        let source = Arc::new(ScanSource::new(t.roots()));
        let mut scan = CgroupScanner::new(source, 2);
        let Poll::Ready(Some(frame)) = scan.frame(Duration::from_secs(1)) else {
            panic!("expected frame");
        };
        let Msg::CgroupList {
            cgroups, no_rates, ..
        } = decode_msg(&frame)
        else {
            panic!("expected CgroupList");
        };
        assert_eq!(cgroups.len(), 1);
        assert_eq!(no_rates, Vec::<u32>::new());
    }

    #[test]
    fn passwd_is_read_beyond_the_file_limit_without_a_cut_off_line() {
        let t = Tree::new("passwd");
        t.write("proc/uptime", b"100.00 0.00\n");
        t.process(10, 0, b"app");
        let filler = "# filler line\n".repeat(10_000);
        assert!(filler.len() > 64 * 1024);
        t.write(
            "passwd",
            format!("{filler}user-a:x:1000:1000::/:/bin/sh\n").as_bytes(),
        );
        let source = Arc::new(ScanSource::new(t.roots()));
        let mut scan = ProcessScanner::new(Arc::clone(&source), 2);
        assert_eq!(processes(&mut scan).expect("scan")[0].user, "user-a");

        // The limit falls right after the uid field of an unfinished line.
        let cut = "user-cut:x:1000";
        let max = usize::try_from(MAX_PASSWD_BYTES).expect("fits");
        let mut passwd = vec![b'#'; max - cut.len() - 1];
        passwd.push(b'\n');
        passwd.extend_from_slice(format!("{cut}0:1000::/:/bin/sh\n").as_bytes());
        t.write("passwd", &passwd);
        assert_eq!(processes(&mut scan).expect("scan")[0].user, "1000");
    }

    #[test]
    fn a_hung_scan_blocks_neither_other_clients_nor_other_scans() {
        let t = Tree::new("hung");
        t.write("proc/uptime", b"100.00 0.00\n");
        t.write("cgroup/cgroup.controllers", b"cpu\n");
        t.process(10, 0, b"app");
        // Opening a FIFO blocks until there is a writer, like a stuck cmdline read.
        let cmdline = t.0.join("proc/10/cmdline");
        fs::remove_file(&cmdline).expect("remove");
        let made = std::process::Command::new("mkfifo").arg(&cmdline).status();
        assert!(made.expect("mkfifo").success());

        let source = Arc::new(ScanSource::new(t.roots()));
        let mut stuck = ProcessScanner::new(Arc::clone(&source), 2);
        let stuck = std::thread::spawn(move || stuck.frame(Duration::from_secs(1)));
        while !lock(&source.processes.0).scanning {
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut others: Vec<ProcessScanner> = (0..31)
            .map(|_| ProcessScanner::new(Arc::clone(&source), 2))
            .collect();
        for other in &mut others {
            assert_eq!(other.frame(Duration::from_secs(1)), Poll::Pending);
        }
        let mut cgroups = CgroupScanner::new(Arc::clone(&source), 2);
        assert!(matches!(
            cgroups.frame(Duration::from_secs(1)),
            Poll::Ready(Some(_))
        ));

        drop(
            fs::OpenOptions::new()
                .write(true)
                .open(&cmdline)
                .expect("release"),
        );
        assert!(matches!(stuck.join().expect("join"), Poll::Ready(Some(_))));
        // Everyone who waited gets that result, however long ago it was taken.
        std::thread::sleep(Duration::from_millis(5));
        for other in &mut others {
            let Poll::Ready(Some(_)) = other.snapshot(Duration::ZERO) else {
                panic!("waiting client starved");
            };
        }
    }

    #[test]
    fn a_waiting_caller_is_served_even_if_the_next_scan_already_runs() {
        let shared = Shared::<u32>::default();
        let since = Instant::now();
        std::thread::sleep(Duration::from_millis(2));
        let first = shared.poll(Duration::ZERO, since, || Some(1));
        assert_eq!(first, Poll::Ready(Some(Arc::new(1))));
        std::thread::sleep(Duration::from_millis(2));
        let next = shared.poll(Duration::ZERO, Instant::now(), || {
            let waiter = shared.poll(Duration::ZERO, since, || unreachable!());
            assert_eq!(waiter, Poll::Ready(Some(Arc::new(1))));
            let newcomer = shared.poll(Duration::ZERO, Instant::now(), || unreachable!());
            assert_eq!(newcomer, Poll::Pending);
            Some(2)
        });
        assert_eq!(next, Poll::Ready(Some(Arc::new(2))));
    }
}
