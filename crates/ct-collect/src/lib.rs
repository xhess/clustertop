//! Tier 0 probe scripts, `/proc` tick parsers, and delta computation for `clustertop`.

mod delta;
mod parser;
mod proc_parser;

pub use delta::delta;
pub use parser::{parse_header, parse_tick, ParseError};
pub use proc_parser::{
    diff_processes, parse_proc_header, parse_proc_tick, RawProcEntry, RawProcTick,
};

/// Embedded Tier 0 POSIX `sh` probe script (v1).
///
/// Fed to `ssh -T <node> sh -s` on stdin; writes nothing to remote disk.
pub const PROBE_SCRIPT: &str = include_str!("probe.sh");

/// Embedded Tier 0 on-demand POSIX `sh` process probe script (v1).
///
/// Spawned in a separate `ssh -T <node> sh -s` session only while the process
/// table is visible.
pub const PROC_PROBE_SCRIPT: &str = include_str!("proc_probe.sh");
