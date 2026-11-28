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

/// `sh`, and busybox `sh` with busybox `head` and `grep` where there is one.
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
        for applet in ["head", "grep"] {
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

/// The command line files are listed 8000 times over: about 190 KiB of arguments, as
/// tens of thousands of processes would need.
#[test]
fn proc_probe_reads_command_lines_beyond_one_exec() {
    let dir = TempDir::new("proc");
    let pid = std::process::id();
    let (all, each) = ("/proc/[0-9]*/cmdline", "for ct_p in /proc/[0-9]*");
    assert!(PROC_PROBE_SCRIPT.contains(all) && PROC_PROBE_SCRIPT.contains(each));
    let script = PROC_PROBE_SCRIPT
        .replace(all, &format!("/proc/{pid}/cmdline ").repeat(8000))
        .replace(
            each,
            &format!("for ct_p in{}", format!(" /proc/{pid}").repeat(8000)),
        )
        .replace("sleep \"$ct_gap\" || exit 0", "exit 0");

    for (shell, path) in shells(&dir.0) {
        let output = run(SMALL_ARG_MAX, &shell, &path, &script);
        let text = String::from_utf8_lossy(&output);
        let prefix = format!("C {pid}\t");
        assert_eq!(
            text.lines().filter(|l| l.starts_with(&prefix)).count(),
            1,
            "{shell:?}"
        );
    }
}
