//! Tier 0 probe scripts, `/proc` and cgroup v2 tick parsers, and delta computation for `clustertop`.

mod cgroup_classify;
mod cgroup_parser;
mod delta;
mod parser;
mod proc_parser;
mod tick_buffer;

pub use cgroup_classify::{canonical_cgroup_id, classify_cgroup, CgroupClassification};
pub use cgroup_parser::{
    diff_cgroups, parse_cgroup_header, parse_cgroup_tick, CgroupBaseline, CgroupTickBuilder,
    RawCgroupEntry, RawCgroupTick,
};
pub use delta::delta;
pub use parser::{parse_header, parse_tick, ParseError};
pub use proc_parser::{
    diff_processes, parse_proc_header, parse_proc_tick, ProcBaseline, ProcTickBuilder,
    RawProcEntry, RawProcTick,
};
pub use tick_buffer::{
    cgroup_owner, process_owner, CgroupTickBuffer, Pool, ProcTickBuffer, ScanOwner,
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

/// Embedded Tier 0 on-demand POSIX `sh` cgroup v2 probe script (v1).
///
/// Spawned in a separate `ssh -T <node> sh -s` session only while the
/// container/cgroup view is visible.
pub const CGROUP_PROBE_SCRIPT: &str = include_str!("cgroup_probe.sh");
