//! `clustertop agent`: read-only local collector and protocol server (Tier 1 and 2).
//!
//! The agent reads a fixed set of `/proc`, cgroup and `/etc/passwd` files and speaks the closed message set of
//! `ct_proto::Msg`. It has no write, kill, exec or file-read request (AGENTS.md rule 2).
//! It is synchronous and uses only `std` threads to stay small.

mod collector;
mod scan;
mod session;
mod socket;

use std::io::{self, Write};
use std::path::Path;

use ct_proto::{format_agent_line, Tier, PROTOCOL_VERSION};

pub use collector::LocalCollector;
pub use session::{
    serve_connection, serve_connection_with_timeout, AgentInfo, ChannelInput, Input, Recv,
    HANDSHAKE_TIMEOUT, MAX_CLIENT_FRAME_BYTES,
};
pub use socket::{
    bind_socket, bridge, connect, listener_from_activation, serve, ServeConfig, SocketInput,
    DEFAULT_SOCKET, IDLE_EXIT, MAX_CLIENTS, SOCKET_MODE,
};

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

/// Tier 2 daemon (`agent --serve`): uses the socket passed by systemd, or binds
/// `socket` (mode [`SOCKET_MODE`]) when given. Exits after [`IDLE_EXIT`] without clients.
///
/// # Errors
///
/// Returns an `io::Error` if there is neither an activated socket nor `socket`, or the
/// socket cannot be bound.
pub fn run_serve(socket: Option<&Path>) -> io::Result<()> {
    let listener = match listener_from_activation()? {
        Some(l) => l,
        None => match socket {
            Some(path) => bind_socket(path)?,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "not socket-activated (no LISTEN_FDS); pass --socket PATH to bind one",
                ))
            }
        },
    };
    serve(&listener, ServeConfig::default())
}

/// `agent --connect`: bridges stdin/stdout to the daemon socket at `socket`
/// ([`DEFAULT_SOCKET`] when `None`).
///
/// # Errors
///
/// Returns an `io::Error` if the daemon cannot be reached.
pub fn run_connect(socket: Option<&Path>) -> io::Result<()> {
    let stream = connect(socket.unwrap_or_else(|| Path::new(DEFAULT_SOCKET)))?;
    bridge(stream, io::stdin(), &mut io::stdout().lock())
}

/// Dispatch entry (`agent --auto`): prints `CTAGENT <tier> <proto>` as the first line,
/// then serves the session. Without `force_tier` the daemon socket is preferred
/// (Tier 2: bridge), else this process serves stdio itself (Tier 1). A forced tier that
/// is unavailable fails before anything is printed.
///
/// # Errors
///
/// Returns an `io::Error` on transport failure, protocol violation or when the forced
/// tier cannot be provided.
pub fn run_auto(force_tier: Option<u8>, socket: Option<&Path>) -> io::Result<()> {
    let path = socket.unwrap_or_else(|| Path::new(DEFAULT_SOCKET));
    let daemon = match force_tier {
        Some(1) => None,
        Some(_) => Some(connect(path)?),
        None => connect(path).ok(),
    };
    let mut out = io::stdout().lock();
    if let Some(stream) = daemon {
        writeln!(out, "{}", format_agent_line(Tier::Tier2, PROTOCOL_VERSION))?;
        out.flush()?;
        return bridge(stream, io::stdin(), &mut out);
    }
    let mut input = ChannelInput::spawn(io::stdin());
    let mut out = io::BufWriter::new(out);
    writeln!(out, "{}", format_agent_line(Tier::Tier1, PROTOCOL_VERSION))?;
    out.flush()?;
    serve_connection(&mut input, &mut out, &AgentInfo::current(false))
}
