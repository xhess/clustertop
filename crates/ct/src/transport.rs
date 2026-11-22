//! Process transports for streaming the Tier 0 probe script.

use std::io;
use std::process::Stdio;

use ct_collect::PROBE_SCRIPT;
use ct_proto::NodeId;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::task::JoinHandle;

/// Maximum number of trailing stderr bytes retained per probe process.
pub const MAX_STDERR_BYTES: usize = 4096;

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
    stdout: Lines<BufReader<ChildStdout>>,
    child: Child,
    stdin_task: JoinHandle<()>,
    stderr_task: JoinHandle<String>,
}

impl SpawnedProbe {
    /// Reads the next line from the probe's stdout, or `None` on EOF.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if reading from stdout fails.
    pub async fn next_line(&mut self) -> io::Result<Option<String>> {
        self.stdout.next_line().await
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
        self.finish().await
    }
}

impl Drop for SpawnedProbe {
    fn drop(&mut self) {
        self.stdin_task.abort();
        self.stderr_task.abort();
    }
}

/// Spawns a Tier 0 probe process for a target node.
pub trait Transport: Send + Sync {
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
}

/// OpenSSH `ssh -T` transport using the user's `~/.ssh/config`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SshTransport;

impl Transport for SshTransport {
    fn spawn_script(
        &self,
        node: &NodeId,
        script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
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
            "sh -s",
        ]);
        spawn_command_with_script(cmd, script, interval_secs)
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
        stdout: BufReader::new(stdout).lines(),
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
