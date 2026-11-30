//! Process-controlled bytes must not become Tier 0 framing (#0016). Runs the real probe.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use ct_collect::{parse_proc_tick, ProcTickBuilder, RawProcTick, PROC_PROBE_SCRIPT};

/// A shell that stays alive until killed, with `arg` as an extra argument.
struct Victim(Child);

impl Victim {
    fn spawn(program: &Path, arg: &str) -> Self {
        let mut command = Command::new(program);
        command.arg0("sh").args(["-c", "read x", arg]);
        Self(command.stdin(Stdio::piped()).spawn().expect("spawn victim"))
    }
}

impl Drop for Victim {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The first tick of the real probe, run by `shell` with `path_prefix` before `PATH`.
fn first_tick(shell: &[&str], path_prefix: Option<&Path>) -> RawProcTick {
    let mut command = Command::new(shell[0]);
    command.args(&shell[1..]).arg("-s");
    if let Some(dir) = path_prefix {
        let path = std::env::var("PATH").unwrap_or_default();
        command.env("PATH", format!("{}:{path}", dir.display()));
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn probe shell");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(PROC_PROBE_SCRIPT.as_bytes())
        .expect("write script");

    let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
    let mut text = Vec::new();
    loop {
        let start = text.len();
        let read = reader.read_until(b'\n', &mut text).expect("read");
        if read == 0 || &text[start..] == b"@E\n" {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    parse_proc_tick(&String::from_utf8_lossy(&text)).expect("tick")
}

/// What the agent shows for the same bytes.
fn agent_command(cmdline: &[u8]) -> String {
    let mut bytes: Vec<u8> = cmdline.iter().take(256).copied().collect();
    for b in &mut bytes {
        if *b == 0 {
            *b = b' ';
        }
    }
    let mut builder = ProcTickBuilder::new("1.0", 0, 0).expect("uptime");
    let stat = "7 (a) S 1 7 7 0 -1 0 0 0 0 0 1 1 0 0 20 0 1 0 3 4096 5 0";
    builder.process(0, stat, &String::from_utf8_lossy(&bytes), None);
    builder.finish().processes.remove(0).command
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ct-forge-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn assert_nothing_forged(shell: &[&str], path_prefix: Option<&Path>, tag: &str) {
    let dir = temp_dir(tag);
    // The kernel takes `comm` from the name used to execute, newlines included.
    let odd_comm = "a\n@E\nP 0\t1";
    let odd_shell = dir.join(odd_comm);
    std::os::unix::fs::symlink("/bin/sh", &odd_shell).expect("symlink");

    let fake_stat = "4000000 (forged) R 1 1 1 0 -1 0 0 0 0 0 1 1 0 0 20 0 1 0 3 4096 5 0";
    let payloads = [
        "x\n==> /proc/1/cmdline <==\nFORGED\nC 1\tFORGED\n/proc/1/cmdline:FORGED".to_owned(),
        format!("x\n@E\n@T 1.0 100 4096\nP 0\t{fake_stat}\nU 4242 forged\nG 1\t/forged"),
        "two  spaces\n\n  indented \r\n\ttail\n".to_owned(),
        "caf\u{e9} ".repeat(100),
        "\n".repeat(400),
        // Imitations of the headers `head` prints; the real ones are longer than the
        // part of a command line that is read (#0019).
        format!("x\n==> /proc{}1/cmdline <==\nFORGED", "/".repeat(256)),
        format!("\n==> /dev{}null <==\nFORGED", "/".repeat(256)),
        format!("\n==> {} <==", "/".repeat(240)),
    ];
    let sh = Path::new("/bin/sh");
    let victims: Vec<Victim> = payloads.iter().map(|p| Victim::spawn(sh, p)).collect();
    let empty_args = Victim(
        Command::new(sh)
            .args(["-c", "read x", "a", "", "", "b", ""])
            .stdin(Stdio::piped())
            .spawn()
            .expect("spawn victim"),
    );
    let renamed = Victim::spawn(&odd_shell, "plain");

    let tick = first_tick(shell, path_prefix);
    let find = |pid: u32| tick.processes.iter().find(|p| p.pid == pid);

    assert!(find(4_000_000).is_none(), "{tag}: forged process");
    let init = find(1).expect("pid 1");
    assert!(!init.command.contains("FORGED"), "{tag}: {}", init.command);
    assert_ne!(
        init.cgroup.as_ref().map(ct_proto::CgroupId::as_str),
        Some("/forged")
    );

    for victim in victims.iter().chain([&empty_args, &renamed]) {
        let pid = victim.0.id();
        let cmdline = fs::read(format!("/proc/{pid}/cmdline")).expect("cmdline");
        let seen = find(pid).unwrap_or_else(|| panic!("{tag}: {pid} missing"));
        assert_eq!(seen.command, agent_command(&cmdline), "{tag}");
    }
    drop(victims);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn argv_and_comm_cannot_forge_framing() {
    assert_nothing_forged(&["sh"], None, "sh");
}

#[test]
fn argv_and_comm_cannot_forge_framing_with_busybox() {
    let candidates = [
        "/usr/lib/initcpio/busybox",
        "/bin/busybox",
        "/usr/bin/busybox",
    ];
    let Some(busybox) = candidates.into_iter().find(|p| Path::new(p).exists()) else {
        return;
    };
    let applets = temp_dir("applets");
    for applet in ["awk", "head"] {
        std::os::unix::fs::symlink(busybox, applets.join(applet)).expect("symlink");
    }
    assert_nothing_forged(&[busybox, "sh"], Some(&applets), "busybox");
    let _ = fs::remove_dir_all(&applets);
}

/// However long a command line is, and however many lines, only its first 256 bytes are
/// read (#0016, #0019).
#[test]
fn long_command_lines_are_cut_at_the_source() {
    let dir = temp_dir("long");
    let log = dir.join("head.out");
    let wrapper = dir.join("head");
    let script = format!(
        "#!/bin/sh\nPATH=/usr/bin:/bin\nhead \"$@\" | tee {}\n",
        log.display()
    );
    fs::write(&wrapper, script).expect("wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).expect("chmod");

    let sh = Path::new("/bin/sh");
    let victims = [
        Victim::spawn(sh, &"\n".repeat(100_000)),
        Victim::spawn(sh, &"y".repeat(100_000)),
    ];
    let tick = first_tick(&["sh"], Some(&dir));

    let output = fs::read(&log).expect("head output");
    for victim in &victims {
        let pid = victim.0.id();
        let name = format!("/{pid}/cmdline <==\n");
        let start = output
            .windows(name.len())
            .position(|w| w == name.as_bytes())
            .expect("header")
            + name.len();
        let end = output[start..]
            .windows(5)
            .position(|w| w == b"\n==> ")
            .expect("next header");
        assert_eq!(end, 256);

        let seen = tick
            .processes
            .iter()
            .find(|p| p.pid == pid)
            .expect("victim");
        let cmdline = fs::read(format!("/proc/{pid}/cmdline")).expect("cmdline");
        assert_eq!(seen.command, agent_command(&cmdline));
    }
    let _ = fs::remove_dir_all(&dir);
}
