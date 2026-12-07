//! Process transports for streaming the Tier 0 probe script.

use std::io;
use std::process::Stdio;
use std::time::Duration;

use ct_collect::PROBE_SCRIPT;
use ct_proto::{encode_frame, FrameDecoder, Msg, NodeId};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;

/// Maximum number of trailing stderr bytes retained per probe process.
pub const MAX_STDERR_BYTES: usize = 4096;

/// Longest stdout line accepted from a probe; its `head` calls cap each file at 64 KiB.
pub const MAX_LINE_BYTES: usize = 512 * 1024;

/// How long the stderr of a killed child is awaited. A grandchild, such as the probe's
/// `sleep` under dash, outlives the shell and keeps the pipe open.
const KILLED_STDERR_WAIT: Duration = Duration::from_millis(500);

async fn killed_stderr_tail(task: &mut JoinHandle<String>) -> String {
    match tokio::time::timeout(KILLED_STDERR_WAIT, task).await {
        Ok(Ok(tail)) => tail,
        _ => String::new(),
    }
}

/// Exit status and captured stderr tail of a completed probe process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeExit {
    /// Process exit code, if terminated normally.
    pub code: Option<i32>,
    /// Last up to [`MAX_STDERR_BYTES`] bytes of stderr output, trimmed.
    pub stderr_tail: String,
}

/// Running probe child process with line-buffered stdout and background stderr/stdin tasks.
pub struct SpawnedProbe {
    stdout: BufReader<ChildStdout>,
    line_buf: Vec<u8>,
    child: Child,
    stdin_task: JoinHandle<()>,
    stderr_task: JoinHandle<String>,
}

impl SpawnedProbe {
    /// Reads the next line from the probe's stdout into `buf` (reusing its allocation),
    /// stripping any trailing `\n` or `\r\n`. Returns `Ok(None)` on EOF.
    ///
    /// Invalid UTF-8 (cut multibyte characters, raw names) is replaced with U+FFFD.
    ///
    /// Cancel-safe: partial bytes read before cancellation remain buffered internally
    /// and are completed on the next call.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if reading from stdout fails or the line exceeds
    /// [`MAX_LINE_BYTES`].
    pub async fn read_line_into(&mut self, buf: &mut String) -> io::Result<Option<usize>> {
        buf.clear();
        // One byte over the limit tells a too long line from one that just fits.
        let room = (MAX_LINE_BYTES + 1).saturating_sub(self.line_buf.len());
        let _ = (&mut self.stdout)
            .take(room as u64)
            .read_until(b'\n', &mut self.line_buf)
            .await?;
        if self.line_buf.is_empty() {
            return Ok(None);
        }
        if self.line_buf.last() == Some(&b'\n') {
            self.line_buf.pop();
            if self.line_buf.last() == Some(&b'\r') {
                self.line_buf.pop();
            }
        }
        if self.line_buf.len() > MAX_LINE_BYTES {
            self.line_buf.clear();
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "probe line too long",
            ));
        }
        buf.push_str(&String::from_utf8_lossy(&self.line_buf));
        self.line_buf.clear();
        Ok(Some(buf.len()))
    }

    /// Reads the next line from the probe's stdout, or `None` on EOF.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`SpawnedProbe::read_line_into`].
    pub async fn next_line(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        self.read_line_into(&mut line)
            .await
            .map(|opt| opt.map(|_| line))
    }

    /// Waits for the child process to exit and returns its exit code and stderr tail.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if waiting on the child process fails.
    pub async fn finish(mut self) -> io::Result<ProbeExit> {
        let status = self.child.wait().await?;
        let _ = (&mut self.stdin_task).await;
        let stderr_tail = (&mut self.stderr_task).await.unwrap_or_default();
        Ok(ProbeExit {
            code: status.code(),
            stderr_tail,
        })
    }

    /// Terminates the child process and returns its exit code and stderr tail.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if waiting on the child process fails.
    pub async fn kill_and_finish(mut self) -> io::Result<ProbeExit> {
        let _ = self.child.start_kill();
        let status = self.child.wait().await?;
        Ok(ProbeExit {
            code: status.code(),
            stderr_tail: killed_stderr_tail(&mut self.stderr_task).await,
        })
    }
}

impl Drop for SpawnedProbe {
    fn drop(&mut self) {
        self.stdin_task.abort();
        self.stderr_task.abort();
    }
}

/// Remote dispatch prelude (plan 0006).
///
/// Run as `sh -c '<prelude>'` because ssh hands the command to the user's login shell,
/// which may be non-POSIX. With the binary installed it execs `clustertop agent --auto`
/// (first line `CTAGENT <tier> <proto>`); otherwise it prints `CTNEEDPROBE` and becomes
/// `sh -s`, ready to receive the Tier 0 probe on stdin. Nothing is written to disk.
///
/// `force_tier` (1 or 2) maps to `agent --auto --tier N`.
#[must_use]
pub fn agent_prelude(force_tier: Option<u8>) -> String {
    let tier = force_tier.map_or_else(String::new, |t| format!(" --tier {t}"));
    format!(
        "PATH=\"$PATH${{HOME:+:$HOME/.cargo/bin}}\"; \
         if command -v clustertop >/dev/null 2>&1; then exec clustertop agent --auto{tier}; \
         else echo CTNEEDPROBE; exec sh -s; fi"
    )
}

/// Process with a line-oriented dispatch prologue followed by either binary agent
/// frames or (after `CTNEEDPROBE`) the Tier 0 probe text.
pub struct SpawnedAgent {
    stdout: BufReader<ChildStdout>,
    stdin: ChildStdin,
    child: Child,
    stderr_task: JoinHandle<String>,
    decoder: FrameDecoder,
}

/// Longest dispatch line accepted before the stream is considered garbage.
const MAX_DISPATCH_LINE: u64 = 4096;

impl SpawnedAgent {
    /// Reads one text line (without the newline), or `None` on EOF.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` on read failure or an over-long line.
    pub async fn read_line(&mut self) -> io::Result<Option<String>> {
        let mut raw = Vec::new();
        let n = (&mut self.stdout)
            .take(MAX_DISPATCH_LINE)
            .read_until(b'\n', &mut raw)
            .await?;
        if n == 0 {
            return Ok(None);
        }
        if raw.last() != Some(&b'\n') && n as u64 >= MAX_DISPATCH_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "dispatch line too long",
            ));
        }
        Ok(Some(
            String::from_utf8_lossy(&raw)
                .trim_end_matches(['\r', '\n'])
                .to_owned(),
        ))
    }

    /// Pins the decoder to the negotiated protocol version after the handshake.
    pub fn set_protocol(&mut self, proto: u32) {
        self.decoder.set_protocol(proto);
    }

    /// Reads the next protocol message, or `None` on EOF. Cancel-safe.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` on read failure or an undecodable frame.
    pub async fn read_msg(&mut self) -> io::Result<Option<Msg>> {
        let mut buf = [0u8; 8192];
        loop {
            match self.decoder.next_msg() {
                Ok(Some(m)) => return Ok(Some(m)),
                Ok(None) => {}
                Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e.to_string())),
            }
            let n = self.stdout.read(&mut buf).await?;
            if n == 0 {
                return Ok(None);
            }
            self.decoder.push(&buf[..n]);
        }
    }

    /// Sends one protocol message.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if encoding or writing fails.
    pub async fn write_msg(&mut self, msg: &Msg) -> io::Result<()> {
        let bytes = encode_frame(msg)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        self.stdin.write_all(&bytes).await?;
        self.stdin.flush().await
    }

    /// Turns this connection into a Tier 0 probe session: writes
    /// `CT_INTERVAL=<n>` + `script` to stdin and closes it. Only valid after `CTNEEDPROBE`.
    #[must_use]
    pub fn into_probe(self, script: &str, interval_secs: f64) -> SpawnedProbe {
        let Self {
            stdout,
            mut stdin,
            child,
            stderr_task,
            ..
        } = self;
        let preamble = format!("CT_INTERVAL={interval_secs}\n");
        let script_bytes = script.as_bytes().to_vec();
        let stdin_task = tokio::spawn(async move {
            let _ = stdin.write_all(preamble.as_bytes()).await;
            let _ = stdin.write_all(&script_bytes).await;
            let _ = stdin.shutdown().await;
        });
        SpawnedProbe {
            stdout,
            line_buf: Vec::new(),
            child,
            stdin_task,
            stderr_task,
        }
    }

    /// Waits for the process to exit and returns exit code and stderr tail.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if waiting fails.
    pub async fn finish(mut self) -> io::Result<ProbeExit> {
        drop(self.stdin);
        let status = self.child.wait().await?;
        let stderr_tail = (&mut self.stderr_task).await.unwrap_or_default();
        Ok(ProbeExit {
            code: status.code(),
            stderr_tail,
        })
    }

    /// Terminates the process and returns its exit code and stderr tail.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if waiting fails.
    pub async fn kill_and_finish(mut self) -> io::Result<ProbeExit> {
        let _ = self.child.start_kill();
        let status = self.child.wait().await?;
        Ok(ProbeExit {
            code: status.code(),
            stderr_tail: killed_stderr_tail(&mut self.stderr_task).await,
        })
    }
}

/// Spawns `cmd` with piped stdio for an agent dispatch (nothing is written yet).
///
/// # Errors
///
/// Returns an `io::Error` if spawning fails.
pub fn spawn_agent_command(mut cmd: Command) -> io::Result<SpawnedAgent> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing child stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing child stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing child stderr"))?;
    Ok(SpawnedAgent {
        stdout: BufReader::new(stdout),
        stdin,
        child,
        stderr_task: tokio::spawn(read_stderr_tail(stderr)),
        decoder: FrameDecoder::new(),
    })
}

/// Spawns a Tier 0 probe process for a target node.
pub trait Transport: Send + Sync {
    /// Starts the dispatch `prelude` (see [`agent_prelude`]) for `node` as a remote
    /// `sh -c`. The default reports `Unsupported`, which makes the session use Tier 0.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if the child process cannot be spawned.
    fn spawn_agent(&self, _node: &NodeId, _prelude: &str) -> io::Result<SpawnedAgent> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "transport has no agent dispatch",
        ))
    }

    /// Starts an arbitrary POSIX `sh` probe `script` for `node` with sampling interval `interval_secs`.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if the child process cannot be spawned.
    fn spawn_script(
        &self,
        node: &NodeId,
        script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe>;

    /// Starts the default [`PROBE_SCRIPT`] for `node` with sampling interval `interval_secs`.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if the child process cannot be spawned.
    fn spawn(&self, node: &NodeId, interval_secs: f64) -> io::Result<SpawnedProbe> {
        self.spawn_script(node, PROBE_SCRIPT, interval_secs)
    }
}

/// Local `sh -s` transport for `localhost` and integration tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalShTransport;

impl Transport for LocalShTransport {
    fn spawn_script(
        &self,
        _node: &NodeId,
        script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
        let mut cmd = Command::new("sh");
        cmd.arg("-s");
        spawn_command_with_script(cmd, script, interval_secs)
    }

    fn spawn_agent(&self, _node: &NodeId, prelude: &str) -> io::Result<SpawnedAgent> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", prelude]);
        spawn_agent_command(cmd)
    }
}

/// OpenSSH `ssh -T` transport using the user's `~/.ssh/config`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SshTransport;

impl SshTransport {
    fn command(node: &NodeId, remote: &str) -> Command {
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
            "ConnectTimeout=5",
            "--",
            node.as_str(),
            remote,
        ]);
        cmd
    }
}

impl Transport for SshTransport {
    fn spawn_script(
        &self,
        node: &NodeId,
        script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
        spawn_command_with_script(Self::command(node, "sh -s"), script, interval_secs)
    }

    fn spawn_agent(&self, node: &NodeId, prelude: &str) -> io::Result<SpawnedAgent> {
        debug_assert!(!prelude.contains('\''), "prelude is single-quoted");
        spawn_agent_command(Self::command(node, &format!("sh -c '{prelude}'")))
    }
}

/// Spawns `cmd` with piped stdio, writes `CT_INTERVAL=<n>\n` + [`PROBE_SCRIPT`]
/// to stdin, closes stdin, and captures up to [`MAX_STDERR_BYTES`] of stderr.
///
/// # Errors
///
/// Returns an `io::Error` if spawning `cmd` fails.
pub fn spawn_command(cmd: Command, interval_secs: f64) -> io::Result<SpawnedProbe> {
    spawn_command_with_script(cmd, PROBE_SCRIPT, interval_secs)
}

/// Spawns `cmd` with piped stdio, writes `CT_INTERVAL=<n>\n` + `script`
/// to stdin, closes stdin, and captures up to [`MAX_STDERR_BYTES`] of stderr.
///
/// # Errors
///
/// Returns an `io::Error` if spawning `cmd` fails.
pub fn spawn_command_with_script(
    mut cmd: Command,
    script: &str,
    interval_secs: f64,
) -> io::Result<SpawnedProbe> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing child stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing child stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing child stderr"))?;

    let preamble = format!("CT_INTERVAL={interval_secs}\n");
    let script_bytes = script.as_bytes().to_vec();
    let stdin_task = tokio::spawn(async move {
        let _ = stdin.write_all(preamble.as_bytes()).await;
        let _ = stdin.write_all(&script_bytes).await;
        let _ = stdin.shutdown().await;
    });

    let stderr_task = tokio::spawn(read_stderr_tail(stderr));

    Ok(SpawnedProbe {
        stdout: BufReader::new(stdout),
        line_buf: Vec::new(),
        child,
        stdin_task,
        stderr_task,
    })
}

async fn read_stderr_tail(mut stderr: ChildStderr) -> String {
    let mut ring = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stderr.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                ring.extend_from_slice(&buf[..n]);
                if ring.len() > MAX_STDERR_BYTES {
                    let excess = ring.len() - MAX_STDERR_BYTES;
                    ring.drain(..excess);
                }
            }
        }
    }
    String::from_utf8_lossy(&ring).trim().to_owned()
}
