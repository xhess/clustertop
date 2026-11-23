//! `clustertop agent`: read-only local collector and protocol server (Tier 1 and 2).
//!
//! The agent opens a fixed set of `/proc` files and speaks the closed message set of
//! `ct_proto::Msg`. It has no write, kill, exec or file-read request (AGENTS.md rule 2).
//! It is synchronous and uses only `std` threads to stay small.

mod collector;
mod session;

use std::io;

pub use collector::LocalCollector;
pub use session::{serve_connection, AgentInfo, ChannelInput, Input, Recv, HANDSHAKE_TIMEOUT};

/// Tier 1: serves exactly one client on stdin/stdout until EOF.
///
/// Nothing but protocol frames is written to stdout.
///
/// # Errors
///
/// Returns an `io::Error` on transport failure or protocol violation.
pub fn run_stdio() -> io::Result<()> {
    let mut input = ChannelInput::spawn(io::stdin());
    let mut out = io::BufWriter::new(io::stdout().lock());
    serve_connection(&mut input, &mut out, &AgentInfo::current(false))
}
