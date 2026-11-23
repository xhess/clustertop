//! Local Tier 1/2 collector: reads the same `/proc` files as the Tier 0 probe and
//! reuses the `ct-collect` parsers and delta code (no shell involved).
//!
//! This is the only place in the agent that touches the filesystem. It opens a
//! fixed list of read-only `/proc` paths; no path ever comes from a client.

use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

use ct_collect::{delta, parse_tick};
use ct_proto::{NodeSample, RawTick};

/// Same files and per-file cap as the Tier 0 probe (`head -c 65536`).
const PROC_FILES: [&str; 7] = [
    "/proc/uptime",
    "/proc/stat",
    "/proc/meminfo",
    "/proc/loadavg",
    "/proc/net/dev",
    "/proc/diskstats",
    "/proc/sys/kernel/osrelease",
];
const MAX_FILE_BYTES: u64 = 65_536;

/// Reads `path` (at most [`MAX_FILE_BYTES`]); missing or unreadable files yield `None`.
fn read_capped(path: &str) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_FILE_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Renders the files in the Tier 0 tick text format (`@T`, `==> path <==`, `@E`).
fn render_tick_text() -> String {
    let uptime = read_capped("/proc/uptime").unwrap_or_default();
    let mut out = String::with_capacity(16 * 1024);
    let _ = writeln!(out, "@T {}", uptime.trim());
    for path in PROC_FILES {
        if let Some(body) = read_capped(path) {
            let _ = writeln!(out, "==> {path} <==");
            out.push_str(&body);
            if !body.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    out.push_str("\n@E\n");
    out
}

/// Stateful collector producing a [`NodeSample`] from each pair of consecutive ticks.
#[derive(Debug, Default)]
pub struct LocalCollector {
    prev: Option<RawTick>,
}

impl LocalCollector {
    /// Creates a collector with no baseline.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads one tick; returns the sample against the previous tick, or `None` for
    /// the first tick (baseline) or when `/proc/uptime` is unreadable.
    pub fn tick(&mut self) -> Option<NodeSample> {
        let cur = parse_tick(&render_tick_text()).ok()?;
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

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_text_parses_against_local_proc() {
        let tick = parse_tick(&render_tick_text()).expect("tick");
        assert!(tick.uptime_secs > 0.0);
        assert!(tick.cpu.is_some());
        assert!(tick.mem.is_some());
    }

    #[test]
    fn second_tick_yields_a_sample() {
        let mut c = LocalCollector::new();
        assert!(c.tick().is_none());
        std::thread::sleep(std::time::Duration::from_millis(30));
        let s = c.tick().expect("sample");
        assert!(s.timestamp_ms > 0);
        assert!(s.mem.is_some());
        c.reset();
        assert!(c.tick().is_none());
    }

    #[test]
    fn missing_file_is_none() {
        assert!(read_capped("/proc/does-not-exist").is_none());
    }
}
