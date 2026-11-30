//! Sibling cgroups whose names differ only in whitespace stay apart (#0015). Runs the real
//! probes on throwaway trees, with the line handling of the client in between.

use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ct_collect::{
    diff_cgroups, parse_cgroup_tick, parse_proc_tick, CgroupTickBuffer, ProcTickBuffer,
    RawCgroupTick, CGROUP_PROBE_SCRIPT, PROC_PROBE_SCRIPT,
};

/// Names next to `x.service`. cgroupfs refuses only newlines (and `/`).
const NAMES: &[&str] = &[
    "x.service",
    "x.service ",
    "x.service  ",
    "x.service\t",
    "x.service\r",
    "x.service\u{a0}",
    " x.service",
];

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ct-names-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dir");
    dir
}

fn add_cgroup(root: &Path, name: &OsStr, value: usize) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("cgroup dir");
    fs::write(dir.join("cpu.stat"), format!("usage_usec {value}\n")).expect("cpu.stat");
    fs::write(dir.join("io.stat"), format!("8:0 rbytes={value}\n")).expect("io.stat");
    fs::write(dir.join("cgroup.procs"), "").expect("cgroup.procs");
}

/// The first tick of `script` as lines, split and decoded as the client's transport does.
fn first_tick_lines(script: &str, path: &str) -> Vec<String> {
    let mut child = Command::new("sh")
        .arg("-s")
        .env("CT_ONE_SHOT", "1")
        .env("PATH", path)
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
    let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
    let mut lines = Vec::new();
    let mut raw = Vec::new();
    loop {
        raw.clear();
        if reader.read_until(b'\n', &mut raw).expect("read") == 0 {
            break;
        }
        let line = raw.strip_suffix(b"\n").unwrap_or(&raw);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        lines.push(String::from_utf8_lossy(line).into_owned());
        if line == b"@E" {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    lines
}

/// `PATH`s with the local `head`, and with busybox `head` where there is one.
fn head_paths(scratch: &Path) -> Vec<String> {
    let local = std::env::var("PATH").unwrap_or_default();
    let mut paths = vec![local.clone()];
    let candidates = [
        "/usr/lib/initcpio/busybox",
        "/bin/busybox",
        "/usr/bin/busybox",
    ];
    if let Some(busybox) = candidates.iter().find(|p| Path::new(p).exists()) {
        let applets = scratch.join("applets");
        fs::create_dir_all(&applets).expect("applets");
        std::os::unix::fs::symlink(busybox, applets.join("head")).expect("symlink");
        paths.push(format!("{}:{local}", applets.display()));
    }
    paths
}

/// The tick of the real cgroup probe on `tree`, through the client's tick buffer.
fn cgroup_tick(tree: &Path, path: &str) -> RawCgroupTick {
    let tree = tree.to_str().expect("utf-8 temp dir");
    let script = CGROUP_PROBE_SCRIPT.replace("/sys/fs/cgroup", tree);
    let mut buffer = CgroupTickBuffer::default();
    for line in first_tick_lines(&script, path) {
        let line = line.replace(tree, "/sys/fs/cgroup");
        if line.starts_with("@T ") {
            buffer.start(&line);
        } else if line != "@E" && !line.starts_with("CTCGPROBE") {
            buffer.push(&line);
        }
    }
    parse_cgroup_tick(&buffer.finish().0).expect("tick")
}

#[test]
fn siblings_differing_in_whitespace_stay_apart() {
    let root = temp_dir("space");
    let tree = root.join("tree");
    for (i, name) in NAMES.iter().enumerate() {
        add_cgroup(&tree.join("system.slice"), OsStr::new(name), i + 1);
    }
    for path in head_paths(&root) {
        let tick = cgroup_tick(&tree, &path);
        assert_eq!(tick.cgroups.len(), NAMES.len(), "{path}: {tick:?}");
        for (i, name) in NAMES.iter().enumerate() {
            let id = format!("/system.slice/{name}");
            let entry = tick
                .cgroups
                .iter()
                .find(|c| c.id.as_str() == id)
                .unwrap_or_else(|| panic!("{path}: no {id:?}"));
            assert_eq!(entry.cpu_usage_usec, i as u64 + 1, "{id:?}");
            assert_eq!(entry.io_rbytes, i as u64 + 1, "{id:?}");
        }
        // Only names that really end in `.service` are units.
        let mut units: Vec<String> = diff_cgroups(&tick, &tick)
            .into_iter()
            .map(|s| s.name)
            .collect();
        units.sort_unstable();
        assert_eq!(units, [" x.service", "x.service"], "{path}");
    }
    let _ = fs::remove_dir_all(&root);
}

/// The process probe names the same cgroup as the cgroup probe, to the last byte.
#[test]
fn process_cgroup_paths_keep_trailing_whitespace() {
    let root = temp_dir("proc");
    let cgroup_file = root.join("cgroup");
    // Every process reads the fixture in place of its own `/proc/<pid>/cgroup`.
    let own = r#"cfile = dir "/cgroup""#;
    assert!(PROC_PROBE_SCRIPT.contains(own));
    let script = PROC_PROBE_SCRIPT.replace(own, &format!("cfile = \"{}\"", cgroup_file.display()));
    let path = std::env::var("PATH").unwrap_or_default();

    for name in NAMES {
        fs::write(&cgroup_file, format!("0::/system.slice/{name}\n")).expect("cgroup");
        let mut buffer = ProcTickBuffer::default();
        for line in first_tick_lines(&script, &path) {
            if line.starts_with("@T ") {
                buffer.start(&line);
            } else if line != "@E" {
                buffer.push(&line);
            }
        }
        let tick = parse_proc_tick(&buffer.finish().0).expect("tick");
        let me = tick
            .processes
            .iter()
            .find(|p| p.pid == std::process::id())
            .expect("own process");
        assert_eq!(
            me.cgroup.as_ref().map(ct_proto::CgroupId::as_str),
            Some(format!("/system.slice/{name}").as_str())
        );
    }
    let _ = fs::remove_dir_all(&root);
}

/// Names are decoded lossily, so these two siblings still share one id (#0035).
#[test]
#[ignore = "#0035: names differing only in invalid UTF-8 share a CgroupId"]
fn siblings_differing_in_invalid_utf8_stay_apart() {
    let root = temp_dir("utf8");
    let tree = root.join("tree");
    add_cgroup(&tree, OsStr::from_bytes(b"a\xfe.service"), 1);
    add_cgroup(&tree, OsStr::from_bytes(b"a\xff.service"), 2);
    for path in head_paths(&root) {
        let tick = cgroup_tick(&tree, &path);
        assert_eq!(tick.cgroups.len(), 2, "{path}: {:?}", tick.cgroups);
    }
    let _ = fs::remove_dir_all(&root);
}
