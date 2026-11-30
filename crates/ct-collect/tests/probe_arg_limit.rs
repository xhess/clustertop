//! The probes keep every `exec` below the kernel's argument limit, however many cgroups or
//! processes a node has (#0023).

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ct_collect::{parse_cgroup_tick, CGROUP_PROBE_SCRIPT, PROC_PROBE_SCRIPT};

const NET_DEV: &str = " eth0: 7 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0\n";

/// A 512 KiB stack lowers the argument limit to the kernel's minimum of 128 KiB.
const SMALL_ARG_MAX: &str = "ulimit -s 512 && exec \"$@\"";

/// A throwaway directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ct-arg-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `sh`, and busybox `sh` with busybox `head` and `awk` where there is one.
fn shells(dir: &Path) -> Vec<(Vec<String>, String)> {
    let path = std::env::var("PATH").unwrap_or_default();
    let mut shells = vec![(vec!["sh".to_owned()], path.clone())];
    let candidates = [
        "/usr/lib/initcpio/busybox",
        "/bin/busybox",
        "/usr/bin/busybox",
    ];
    if let Some(busybox) = candidates.iter().find(|p| Path::new(p).exists()) {
        let applets = dir.join("applets");
        fs::create_dir_all(&applets).expect("applets");
        for applet in ["head", "awk"] {
            std::os::unix::fs::symlink(busybox, applets.join(applet)).expect("symlink");
        }
        shells.push((
            vec![(*busybox).to_owned(), "sh".to_owned()],
            format!("{}:{path}", applets.display()),
        ));
    }
    shells
}

fn run(wrapper: &str, shell: &[String], path: &str, script: &str) -> Vec<u8> {
    let mut child = Command::new("sh")
        .args(["-c", wrapper, "sh"])
        .args(shell)
        .arg("-s")
        .env("CT_ONE_SHOT", "1")
        .env("PATH", path)
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn sh");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    child.wait_with_output().expect("wait sh").stdout
}

/// `count` cgroups named so that their file paths are long, in glob order. `cgroup.procs`
/// ends without a newline, so the next header must not be glued to it.
fn cgroup_tree(root: &Path, count: usize) -> Vec<String> {
    (0..count)
        .map(|i| {
            let name = format!("s{i:04}-{}.service", "x".repeat(200));
            let dir = root.join(&name);
            fs::create_dir_all(&dir).expect("cgroup dir");
            for (file, content) in [
                ("cpu.stat", "usage_usec 7\n"),
                ("memory.current", "2048\n"),
                ("memory.stat", "anon 1024\nfile 512\n"),
                ("io.stat", "8:0 rbytes=3 wbytes=4\n"),
                ("pids.current", "2\n"),
                ("cgroup.procs", "999999999"),
            ] {
                fs::write(dir.join(file), content).expect("cgroup file");
            }
            name
        })
        .collect()
}

/// The cgroup probe reading `tree` and a fixed host `net/dev`.
fn cgroup_script(tree: &str, net_dev: &str) -> String {
    CGROUP_PROBE_SCRIPT
        .replace("/sys/fs/cgroup", tree)
        .replace("/proc/net/dev", net_dev)
        // Readable without privileges, so the namespace lines are exercised too.
        .replace("/proc/1/ns/net", "/proc/self/ns/net")
}

fn restore(output: &[u8], tree: &str, net_dev: &str) -> String {
    String::from_utf8(output.to_vec())
        .expect("utf-8 output")
        .replace(net_dev, "/proc/net/dev")
        .replace(tree, "/sys/fs/cgroup")
}

#[test]
fn cgroup_probe_delivers_more_cgroups_than_one_exec_can_take() {
    let dir = TempDir::new("many");
    let tree = dir.0.join("tree");
    // About 570 KiB of paths.
    let names = cgroup_tree(&tree, 400);
    // A cgroup in a late batch with a process that exists: this one.
    let pid = std::process::id();
    fs::write(
        tree.join(&names[300]).join("cgroup.procs"),
        format!("{pid}\n"),
    )
    .expect("procs");
    let net_dev = dir.0.join("net_dev");
    fs::write(&net_dev, NET_DEV).expect("net_dev");
    let net_dev = net_dev.to_str().expect("utf-8");
    let tree = tree.to_str().expect("utf-8");

    for (shell, path) in shells(&dir.0) {
        let output = run(SMALL_ARG_MAX, &shell, &path, &cgroup_script(tree, net_dev));
        let text = restore(&output, tree, net_dev);
        assert_eq!(text.lines().filter(|&l| l == "@E").count(), 1, "{shell:?}");
        let files = text.find("\n@F\n").expect("@F");
        assert!(!text[files..].contains("\nN "), "{shell:?}");

        let tick = parse_cgroup_tick(&text).expect("parse");
        assert_eq!(tick.cgroups.len(), names.len(), "{shell:?}");
        for (entry, name) in tick.cgroups.iter().zip(&names) {
            assert_eq!(entry.id.as_str(), format!("/{name}"));
            assert_eq!(
                (entry.cpu_usage_usec, entry.mem_bytes, entry.mem_anon_bytes),
                (7, 2048, 1024)
            );
            assert_eq!((entry.io_rbytes, entry.pids), (3, 2));
        }
        assert_eq!(tick.host_net.len(), 1, "{shell:?}");
        assert!(tick.pid_net.contains_key(&pid), "{shell:?}");
        assert!(tick.pid_netns.contains_key(&pid), "{shell:?}");
    }
}

/// Splitting the files over several `head` calls does not change a byte.
#[test]
fn cgroup_probe_output_equals_that_of_a_single_head_call() {
    let dir = TempDir::new("bytes");
    let tree = dir.0.join("tree");
    let names = cgroup_tree(&tree, 100);
    let net_dev = dir.0.join("net_dev");
    fs::write(&net_dev, NET_DEV).expect("net_dev");
    let net_dev = net_dev.to_str().expect("utf-8");
    let tree = tree.to_str().expect("utf-8");

    let mut files = vec!["/dev/null".to_owned(), net_dev.to_owned()];
    for name in &names {
        for file in [
            "cpu.stat",
            "memory.current",
            "memory.stat",
            "io.stat",
            "pids.current",
            "cgroup.procs",
        ] {
            files.push(format!("{tree}/{name}/{file}"));
        }
    }

    for (shell, path) in shells(&dir.0) {
        let single = Command::new("head")
            .args(["-c", "65536"])
            .args(&files)
            .env("PATH", &path)
            .env("LC_ALL", "C")
            .output()
            .expect("head");
        assert!(single.status.success());
        let output = run("exec \"$@\"", &shell, &path, &cgroup_script(tree, net_dev));
        let start = output.windows(4).position(|w| w == b"@F\n=").expect("@F") + 3;
        let body = output[start..].strip_suffix(b"\n@E\n").expect("tick end");
        assert!(body == single.stdout, "{shell:?}");
    }
}

#[test]
fn failing_cgroup_batches_keep_the_host_counters() {
    let dir = TempDir::new("fail");
    let tree = dir.0.join("tree");
    cgroup_tree(&tree, 2);
    let net_dev = dir.0.join("net_dev");
    fs::write(&net_dev, NET_DEV).expect("net_dev");
    let net_dev = net_dev.to_str().expect("utf-8");
    let tree = tree.to_str().expect("utf-8");
    // `head` as it behaves when it cannot be executed with more than a few files.
    let script = format!(
        "head() {{ [ $# -le 4 ] || return 126; command head \"$@\"; }}\n{}",
        cgroup_script(tree, net_dev)
    );
    for (shell, path) in shells(&dir.0) {
        let output = run("exec \"$@\"", &shell, &path, &script);
        let tick = parse_cgroup_tick(&restore(&output, tree, net_dev)).expect("parse");
        assert_eq!(tick.host_net.len(), 1, "{shell:?}");
        assert!(tick.cgroups.is_empty(), "{shell:?}");
    }
}

/// How often the probe reports the command line of `pid`, run once under `wrapper`.
fn command_lines_of(pid: u32, wrapper: &str, shell: &[String], path: &str, script: &str) -> usize {
    let script = script.replace("sleep \"$ct_gap\" || exit 0", "exit 0");
    let output = run(wrapper, shell, path, &script);
    let prefix = format!("C {pid}\t");
    String::from_utf8_lossy(&output)
        .lines()
        .filter(|l| l.starts_with(&prefix))
        .count()
}

/// A large environment leaves less than 28 KiB of the 128 KiB for arguments, too little
/// for the command line files of about a hundred processes in one `exec`.
#[test]
fn proc_probe_reads_command_lines_beyond_one_exec() {
    const PADDED: &str = "ulimit -s 512 && CT_PAD=$(printf '%0100000d' 0) exec env \"$@\"";
    let dir = TempDir::new("proc");
    let pid = std::process::id();
    // Enough processes to exceed the limit, whatever else runs here.
    let sleepers: Vec<_> = (0..100)
        .map(|_| Command::new("sleep").arg("30").spawn().expect("sleep"))
        .collect();

    for (shell, path) in shells(&dir.0) {
        // `env` passes the padding on: a shell need not export what it was given.
        let found = command_lines_of(pid, PADDED, &shell, &path, PROC_PROBE_SCRIPT);
        assert_eq!(found, 1, "{shell:?}");
    }
    for mut sleeper in sleepers {
        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }
}

/// Both levels of splitting by PID: every command line once. The probe reads a made-up
/// tree, so the calls do not depend on the processes of this host.
#[test]
fn proc_probe_splits_command_lines_by_pid() {
    let dir = TempDir::new("split");
    // 1..=19 and 100..=199: at most 12 files share a last digit, 2 the last two.
    let pids: Vec<u32> = (1..20).chain(100..200).collect();
    for pid in &pids {
        let process = dir.0.join(format!("proc/{pid}"));
        fs::create_dir_all(&process).expect("process dir");
        fs::write(process.join("cmdline"), format!("app\0{pid}\0")).expect("cmdline");
    }
    let expected: Vec<String> = pids.iter().map(|p| format!("C {p}\tapp {p} ")).collect();
    // Relative to `dir`, whose own digits would otherwise be read as the PID.
    let probe = PROC_PROBE_SCRIPT
        .replace("/proc$ct_long", "proc$ct_long")
        .replace("sleep \"$ct_gap\" || exit 0", "exit 0");
    let calls = dir.0.join("calls");
    let wrapper = format!("cd '{}' && exec \"$@\"", dir.0.display());
    let shells = shells(&dir.0);

    // The largest `$#` that `head` accepts (options and closing file included), and the
    // calls that then succeed: one; one per last digit; per last digit one for the
    // single-digit PID and one per last two digits.
    for (limit, succeeding) in [(1000, 1), (20, 10), (8, 110)] {
        // `head` as it behaves when it cannot be executed with more arguments.
        let script = format!(
            "head() {{ [ $# -le {limit} ] || return 126; echo >>calls; command head \"$@\"; }}\n{probe}"
        );
        for (shell, path) in &shells {
            let _ = fs::remove_file(&calls);
            let output = run(&wrapper, shell, path, &script);
            let text = String::from_utf8_lossy(&output);
            let mut seen: Vec<&str> = text.lines().filter(|l| l.starts_with("C ")).collect();
            seen.sort_by_key(|l| {
                l[2..]
                    .split('\t')
                    .next()
                    .and_then(|p| p.parse::<u32>().ok())
            });
            assert_eq!(seen, expected, "{shell:?} {limit}");
            let made = fs::read_to_string(&calls).expect("calls").lines().count();
            assert_eq!(made, succeeding, "{shell:?} {limit}");
        }
    }
}
