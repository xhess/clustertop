//! Local Tier 1/2 collector: reads the same `/proc` files as the Tier 0 probe and
//! reuses the `ct-collect` parsers and delta code (no shell involved).
//!
//! Together with `scan` this is the only code in the agent that touches the filesystem.
//! It opens a fixed list of read-only `/proc` paths; no path ever comes from a client.

use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use ct_collect::{delta, parse_tick};
use ct_proto::{NodeSample, RawTick};

/// Dynamic `/proc` files read on every tick (`/proc/uptime` is read separately
/// for `@T`, and `/proc/sys/kernel/osrelease` is cached once).
const PROC_FILES: [&str; 5] = [
    "/proc/stat",
    "/proc/meminfo",
    "/proc/loadavg",
    "/proc/net/dev",
    "/proc/diskstats",
];
const UPTIME_PATH: &str = "/proc/uptime";
const OSRELEASE_PATH: &str = "/proc/sys/kernel/osrelease";
const MAX_FILE_BYTES: u64 = 65_536;

/// Reads `path` (at most [`MAX_FILE_BYTES`]) into `buf`; missing or unreadable
/// files return `None` without retaining partial data.
pub(crate) fn read_capped_into(path: impl AsRef<Path>, buf: &mut Vec<u8>) -> Option<()> {
    read_up_to(path, buf, MAX_FILE_BYTES)
}

/// [`read_capped_into`] with an explicit limit.
pub(crate) fn read_up_to(path: impl AsRef<Path>, buf: &mut Vec<u8>, max: u64) -> Option<()> {
    buf.clear();
    File::open(path).ok()?.take(max).read_to_end(buf).ok()?;
    Some(())
}

/// Appends `bytes` as UTF-8 (lossy on invalid sequences) and ensures a trailing newline.
pub(crate) fn push_lossy_terminated(out: &mut String, bytes: &[u8]) {
    let mut ended_with_nl = false;
    for chunk in bytes.utf8_chunks() {
        let valid = chunk.valid();
        if !valid.is_empty() {
            out.push_str(valid);
            ended_with_nl = valid.ends_with('\n');
        }
        if !chunk.invalid().is_empty() {
            out.push('\u{FFFD}');
            ended_with_nl = false;
        }
    }
    if !ended_with_nl {
        out.push('\n');
    }
}

/// Kernel release string is static for the lifetime of the running kernel; cache once.
fn cached_osrelease() -> Option<&'static str> {
    static OSRELEASE: OnceLock<Option<String>> = OnceLock::new();
    OSRELEASE
        .get_or_init(|| {
            let mut buf = Vec::with_capacity(128);
            read_capped_into(OSRELEASE_PATH, &mut buf)?;
            Some(String::from_utf8_lossy(&buf).into_owned())
        })
        .as_deref()
}

/// Stateful collector producing a [`NodeSample`] from each pair of consecutive ticks.
#[derive(Debug)]
pub struct LocalCollector {
    prev: Option<RawTick>,
    file_buf: Vec<u8>,
    tick_buf: String,
}

impl Default for LocalCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalCollector {
    /// Creates a collector with no baseline and preallocated scratch buffers.
    #[must_use]
    pub fn new() -> Self {
        Self {
            prev: None,
            file_buf: Vec::with_capacity(8 * 1024),
            tick_buf: String::with_capacity(16 * 1024),
        }
    }

    /// Renders `/proc` files into `self.tick_buf` in the Tier 0 tick format
    /// (`@T`, `==> path <==`, `@E`), reusing scratch buffers across ticks.
    fn render_tick_text(&mut self) -> &str {
        self.tick_buf.clear();
        if read_capped_into(UPTIME_PATH, &mut self.file_buf).is_some() {
            let uptime = String::from_utf8_lossy(&self.file_buf);
            let _ = writeln!(self.tick_buf, "@T {}", uptime.trim());
        } else {
            self.tick_buf.push_str("@T \n");
        }
        for path in PROC_FILES {
            if read_capped_into(path, &mut self.file_buf).is_some() {
                let _ = writeln!(self.tick_buf, "==> {path} <==");
                push_lossy_terminated(&mut self.tick_buf, &self.file_buf);
            }
        }
        if let Some(osrelease) = cached_osrelease() {
            let _ = writeln!(self.tick_buf, "==> {OSRELEASE_PATH} <==");
            self.tick_buf.push_str(osrelease);
            if !osrelease.ends_with('\n') {
                self.tick_buf.push('\n');
            }
        }
        self.tick_buf.push_str("\n@E\n");
        &self.tick_buf
    }

    /// Reads one tick; returns the sample against the previous tick, or `None` for
    /// the first tick (baseline) or when `/proc/uptime` is unreadable.
    pub fn tick(&mut self) -> Option<NodeSample> {
        let cur = parse_tick(self.render_tick_text()).ok()?;
        let sample = self.prev.as_ref().map(|prev| {
            let mut s = delta(prev, &cur);
            s.timestamp_ms = now_unix_ms();
            s
        });
        self.prev = Some(cur);
        sample
    }

    /// Discards the baseline (used when the subscription interval changes).
    pub fn reset(&mut self) {
        self.prev = None;
    }
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_text_parses_against_local_proc() {
        let mut c = LocalCollector::new();
        let text = c.render_tick_text().to_owned();
        // /proc/uptime is read once for @T and not duplicated as a section.
        assert!(!text.contains("==> /proc/uptime <=="));
        assert!(text.contains("==> /proc/sys/kernel/osrelease <=="));
        let tick = parse_tick(&text).expect("tick");
        assert!(tick.uptime_secs > 0.0);
        assert!(tick.cpu.is_some());
        assert!(tick.mem.is_some());
        assert!(tick.kernel.is_some());
    }

    #[test]
    fn second_tick_yields_a_sample_and_reuses_buffers() {
        let mut c = LocalCollector::new();
        assert!(c.tick().is_none());
        let cap_after_first = c.tick_buf.capacity();
        let ptr_after_first = c.tick_buf.as_ptr();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let s = c.tick().expect("sample");
        assert!(s.timestamp_ms > 0);
        assert!(s.mem.is_some());
        assert_eq!(c.tick_buf.capacity(), cap_after_first);
        assert_eq!(c.tick_buf.as_ptr(), ptr_after_first);
        c.reset();
        assert!(c.tick().is_none());
    }

    #[test]
    fn missing_file_is_none() {
        let mut buf = Vec::from(b"stale".as_slice());
        assert!(read_capped_into("/proc/does-not-exist", &mut buf).is_none());
        assert_eq!(buf, b"");
    }
}
