//! Tier 2: unix-socket daemon (`agent --serve`) and the stdio bridge (`agent --connect`).
//!
//! The daemon has no network listener: it only accepts on a unix socket that is either
//! passed by systemd socket activation (`LISTEN_FDS`/`LISTEN_PID`) or bound by
//! [`bind_socket`] with well-defined permissions. Access control is the socket mode and
//! group (ADR 0007); the daemon itself performs no authentication.
//!
//! Every client gets one thread, its own subscription and its own delta baselines, so
//! `MemoryMax`/`TasksMax` in the unit are bounded by [`MAX_CLIENTS`]; process and cgroup
//! scans share recent snapshots and run once at a time per kind to bound load and peak
//! memory.

use std::fs;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ct_proto::{encode_frame, FrameDecoder, Msg, Reject, RejectReason};

use crate::session::{serve_connection, AgentInfo, Input, Recv, MAX_CLIENT_FRAME_BYTES};

/// Where the Tier 2 daemon listens by default (created by `clustertop-agent.socket`).
pub const DEFAULT_SOCKET: &str = "/run/clustertop/agent.sock";

/// Mode of a socket bound by [`bind_socket`]: owner and group may connect, nobody else.
pub const SOCKET_MODE: u32 = 0o660;

/// Maximum number of simultaneous clients.
pub const MAX_CLIENTS: usize = 32;

/// The daemon exits after this long without any client (socket activation restarts it).
pub const IDLE_EXIT: Duration = Duration::from_secs(60);

const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_POLL: Duration = Duration::from_millis(50);

/// Limits for [`serve`].
#[derive(Debug, Clone, Copy)]
pub struct ServeConfig {
    /// Maximum simultaneous clients; further ones get `TooManyClients`.
    pub max_clients: usize,
    /// Exit after this long without clients.
    pub idle_exit: Duration,
}

impl Default for ServeConfig {
    fn default() -> Self {
        Self {
            max_clients: MAX_CLIENTS,
            idle_exit: IDLE_EXIT,
        }
    }
}

/// Takes the listening unix socket passed by systemd (`LISTEN_FDS=1`, fd 3), if any.
///
/// # Errors
///
/// Returns an `io::Error` if the passed descriptor is not a unix stream socket.
pub fn listener_from_activation() -> io::Result<Option<UnixListener>> {
    listenfd::ListenFd::from_env().take_unix_listener(0)
}

/// Binds `path` and makes it reachable with mode [`SOCKET_MODE`] only.
///
/// The socket is created under a temporary name, chmod-ed, then renamed over `path`
/// atomically, so it is never visible with a wider mode. A stale socket at `path` is
/// replaced; anything else at `path` (regular file, directory, symlink) is refused.
///
/// # Errors
///
/// Returns an `io::Error` if binding, chmod or rename fails, or `path` is not a socket.
pub fn bind_socket(path: &Path) -> io::Result<UnixListener> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => match UnixStream::connect(path) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("{} is already in use by a running daemon", path.display()),
                ));
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) => {}
            Err(e) => return Err(e),
        },
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not a socket", path.display()),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut tmp = PathBuf::from(path);
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket path has no name"))?;
    tmp.set_file_name(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);
    let listener = UnixListener::bind(&tmp)?;
    let finish = fs::set_permissions(&tmp, fs::Permissions::from_mode(SOCKET_MODE))
        .and_then(|()| fs::rename(&tmp, path));
    if let Err(e) = finish {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(listener)
}

/// [`Input`] over a unix stream using the socket read timeout.
pub struct SocketInput {
    stream: UnixStream,
    decoder: FrameDecoder,
}

impl SocketInput {
    /// Wraps `stream` with the client-side frame size limit.
    #[must_use]
    pub fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            decoder: FrameDecoder::with_max_frame(MAX_CLIENT_FRAME_BYTES),
        }
    }
}

impl Input for SocketInput {
    fn recv(&mut self, timeout: Duration) -> io::Result<Recv> {
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 4096];
        loop {
            match self.decoder.next_msg() {
                Ok(Some(m)) => return Ok(Recv::Msg(m)),
                Ok(None) => {}
                Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e.to_string())),
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(Recv::Timeout);
            };
            if remaining.is_zero() {
                return Ok(Recv::Timeout);
            }
            self.stream
                .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))?;
            match self.stream.read(&mut buf) {
                Ok(0) => return Ok(Recv::Eof),
                Ok(n) => self.decoder.push(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(Recv::Timeout)
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

fn handle_client(stream: UnixStream) -> io::Result<()> {
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut out = stream.try_clone()?;
    let mut input = SocketInput::new(stream);
    serve_connection(&mut input, &mut out, &AgentInfo::current(true))
}

fn refuse(mut stream: UnixStream) {
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    if let Ok(bytes) = encode_frame(&Msg::Reject(Reject {
        reason: RejectReason::TooManyClients,
    })) {
        let _ = stream.write_all(&bytes);
    }
}

/// Accepts clients on `listener` until it has been idle for `cfg.idle_exit`.
///
/// # Errors
///
/// Returns an `io::Error` if `listener` cannot be switched to non-blocking mode.
pub fn serve(listener: &UnixListener, cfg: ServeConfig) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let active = Arc::new(AtomicUsize::new(0));
    let mut idle_since = Instant::now();
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Err(e) = stream.set_nonblocking(false) {
                    eprintln!("clustertop agent: client setup error: {e}");
                    continue;
                }
                idle_since = Instant::now();
                if active.fetch_add(1, Ordering::SeqCst) >= cfg.max_clients {
                    active.fetch_sub(1, Ordering::SeqCst);
                    refuse(stream);
                    continue;
                }
                let counter = Arc::clone(&active);
                let spawned = thread::Builder::new()
                    .name("ct-agent-client".to_owned())
                    .spawn(move || {
                        let _ = handle_client(stream);
                        counter.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if active.load(Ordering::SeqCst) > 0 {
                    idle_since = Instant::now();
                } else if idle_since.elapsed() >= cfg.idle_exit {
                    return Ok(());
                }
                thread::sleep(ACCEPT_POLL);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                eprintln!("clustertop agent: accept error: {e}");
                thread::sleep(ACCEPT_POLL);
            }
        }
    }
}

/// Copies bytes between `stream` and `stdin`/`stdout` until either side ends.
///
/// The bridge is protocol-agnostic: it cannot send anything the user could not send to
/// the socket directly, so it adds no capability.
///
/// # Errors
///
/// Returns an `io::Error` if cloning the stream, reading from `stream`, or writing to `stdout` fails.
pub fn bridge<R, W>(stream: UnixStream, mut stdin: R, stdout: &mut W) -> io::Result<()>
where
    R: Read + Send + 'static,
    W: Write,
{
    let mut up = stream.try_clone()?;
    thread::spawn(move || {
        let _ = io::copy(&mut stdin, &mut up);
        let _ = up.shutdown(Shutdown::Write);
    });
    let mut down = stream;
    let mut buf = [0u8; 16 * 1024];
    loop {
        match down.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                stdout.write_all(&buf[..n])?;
                stdout.flush()?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Connects to the daemon socket at `path`.
///
/// # Errors
///
/// Returns an `io::Error` if no daemon is listening or the caller may not connect.
pub fn connect(path: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(path)
}
