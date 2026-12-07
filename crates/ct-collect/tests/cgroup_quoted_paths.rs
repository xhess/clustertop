//! GNU `head` shell-quotes unusual header paths; busybox `head` and the agent do not (#0012).

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use ct_collect::{parse_cgroup_tick, RawCgroupTick, CGROUP_PROBE_SCRIPT};

/// Header paths as printed by GNU coreutils 9.12 `head`, with the unit name they stand for.
const QUOTED: &[(&str, &str)] = &[
    // Backslash, as in systemd-escaped unit names.
    (
        r"'/sys/fs/cgroup/system.slice/a\x2db.service/cpu.stat'",
        r"a\x2db.service",
    ),
    // Space and shell metacharacters.
    (
        "'/sys/fs/cgroup/system.slice/a b$c.service/cpu.stat'",
        "a b$c.service",
    ),
    // A single quote switches to double quotes.
    (
        r#""/sys/fs/cgroup/system.slice/a'b.service/cpu.stat""#,
        "a'b.service",
    ),
    // A single quote together with a backslash.
    (
        r"'/sys/fs/cgroup/system.slice/a\x2d'\''b.service/cpu.stat'",
        r"a\x2d'b.service",
    ),
    // Non-ASCII in the C locale: octal bytes.
    (
        r"'/sys/fs/cgroup/system.slice/'$'\303\274''n.service/cpu.stat'",
        "ün.service",
    ),
    // Control characters.
    (
        r"'/sys/fs/cgroup/system.slice/a'$'\t''b'$'\001\177''.service/cpu.stat'",
        "a\tb\u{1}\u{7f}.service",
    ),
    // Not valid UTF-8: replaced like the agent does.
    (
        r"'/sys/fs/cgroup/system.slice/a'$'\377''.service/cpu.stat'",
        "a\u{fffd}.service",
    ),
    // Unquoted (busybox, agent): taken literally.
    (
        r"/sys/fs/cgroup/system.slice/raw\x2d 'q'.service/cpu.stat",
        r"raw\x2d 'q'.service",
    ),
];

fn ids(tick: &RawCgroupTick) -> Vec<&str> {
    tick.cgroups.iter().map(|c| c.id.as_str()).collect()
}

#[test]
fn unquotes_head_header_paths() {
    let mut input = String::from("CTCGPROBE 1\n@T 10.0\n@F\n");
    for (i, (header, _)) in QUOTED.iter().enumerate() {
        let _ = writeln!(input, "==> {header} <==\nusage_usec {i}");
    }
    input.push_str("@E\n");

    let tick = parse_cgroup_tick(&input).expect("parse");
    let expected: Vec<String> = QUOTED
        .iter()
        .map(|(_, name)| format!("/system.slice/{name}"))
        .collect();
    assert_eq!(ids(&tick), expected);
    for (i, entry) in tick.cgroups.iter().enumerate() {
        assert_eq!(entry.cpu_usage_usec, i as u64);
    }
}

/// Runs the real probe, with the local `head`, against a throwaway cgroup tree.
#[test]
fn probe_lists_cgroups_with_unusual_names() {
    let names = [
        r"system-serial\x2dgetty.slice",
        "a b.service",
        "a'b.service",
        r"a\x2d'b.service",
        "a\"$b`.service",
        "node-ä.service",
        "ü 'q' \\x2d 日本.service",
        "a\tb.service",
        "plain.service",
    ];
    let root = std::env::temp_dir().join(format!("ct-quoted-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for name in names {
        fs::create_dir_all(root.join(name)).expect("dir");
        fs::write(root.join(name).join("cpu.stat"), "usage_usec 7\n").expect("cpu.stat");
        fs::write(root.join(name).join("cgroup.procs"), "").expect("cgroup.procs");
    }
    // Not UTF-8 at all: replaced, like the agent does.
    let raw = root.join(OsStr::from_bytes(b"raw\xff.service"));
    fs::create_dir_all(&raw).expect("dir");
    fs::write(raw.join("cpu.stat"), "usage_usec 7\n").expect("cpu.stat");
    fs::write(raw.join("cgroup.procs"), "").expect("cgroup.procs");
    let root_str = root.to_str().expect("utf-8 temp dir");
    let script = CGROUP_PROBE_SCRIPT.replace("/sys/fs/cgroup", root_str);

    let mut expected: Vec<String> = names.iter().map(|n| format!("/{n}")).collect();
    expected.push("/raw\u{fffd}.service".to_owned());
    expected.sort();

    for locale in ["C", "C.UTF-8"] {
        let mut child = Command::new("sh")
            .arg("-s")
            .env("CT_ONE_SHOT", "1")
            .env("LC_ALL", locale)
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
        let output = child.wait_with_output().expect("wait sh");
        assert!(output.status.success());

        // Where `head` quotes (not in older coreutils, such as 9.4), it runs in the C locale
        // whatever the session locale is, so its headers are ASCII.
        let headers: Vec<&[u8]> = output
            .stdout
            .split(|&b| b == b'\n')
            .filter(|line| line.starts_with(b"==> "))
            .collect();
        if headers.iter().any(|line| line.starts_with(b"==> '")) {
            assert!(
                headers.iter().all(|line| line.is_ascii()),
                "LC_ALL={locale}"
            );
        }

        // Decoded lossily, as the client does. The temp root needs no escaping, so it appears
        // literally even in quoted headers.
        let text = String::from_utf8_lossy(&output.stdout).replace(root_str, "/sys/fs/cgroup");
        let tick = parse_cgroup_tick(&text).expect("parse");
        let mut got = ids(&tick);
        got.sort_unstable();
        assert_eq!(got, expected, "LC_ALL={locale}");
        assert!(tick.cgroups.iter().all(|c| c.cpu_usage_usec == 7));
    }
    let _ = fs::remove_dir_all(&root);
}

/// cgroupfs refuses newlines in names, but busybox `head` would print them raw (#0018).
#[test]
fn probe_skips_names_with_newlines() {
    let root = std::env::temp_dir().join(format!("ct-newline-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let tree = root.join("tree");
    for name in ["a\n@E\nx.service", "plain.service"] {
        fs::create_dir_all(tree.join(name)).expect("dir");
        fs::write(tree.join(name).join("cpu.stat"), "usage_usec 7\n").expect("cpu.stat");
        fs::write(tree.join(name).join("cgroup.procs"), "").expect("cgroup.procs");
    }
    let tree_str = tree.to_str().expect("utf-8 temp dir");
    let script = CGROUP_PROBE_SCRIPT.replace("/sys/fs/cgroup", tree_str);

    // The local `head`, and busybox `head` where there is one.
    let mut paths = vec![std::env::var("PATH").unwrap_or_default()];
    let candidates = [
        "/usr/lib/initcpio/busybox",
        "/bin/busybox",
        "/usr/bin/busybox",
    ];
    if let Some(busybox) = candidates.iter().find(|p| Path::new(p).exists()) {
        let applets = root.join("applets");
        fs::create_dir_all(&applets).expect("applets");
        std::os::unix::fs::symlink(busybox, applets.join("head")).expect("symlink");
        paths.push(format!("{}:{}", applets.display(), paths[0]));
    }

    for path in paths {
        let mut child = Command::new("sh")
            .arg("-s")
            .env("CT_ONE_SHOT", "1")
            .env("PATH", &path)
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
        let output = child.wait_with_output().expect("wait sh");
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)
            .expect("utf-8 output")
            .replace(tree_str, "/sys/fs/cgroup");
        assert_eq!(text.lines().filter(|&l| l == "@E").count(), 1, "{path}");
        let tick = parse_cgroup_tick(&text).expect("parse");
        assert_eq!(ids(&tick), ["/plain.service"], "{path}");
    }
    let _ = fs::remove_dir_all(&root);
}
