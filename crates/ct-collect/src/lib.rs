//! Tier 0 probe script, `/proc` tick parser, and delta computation for `clustertop`.

mod delta;
mod parser;

pub use delta::delta;
pub use parser::{parse_header, parse_tick, ParseError};

/// Embedded Tier 0 POSIX `sh` probe script (v1).
///
/// Fed to `ssh -T <node> sh -s` on stdin; writes nothing to remote disk.
pub const PROBE_SCRIPT: &str = include_str!("probe.sh");
