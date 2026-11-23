//! Guards the hard rules in the systemd units (AGENTS.md rules 2 and 6, ADR 0007).

use std::fs;
use std::path::PathBuf;

fn unit(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging/systemd")
        .join(name);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Non-comment `Key=value` lines.
fn settings(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

fn values<'a>(s: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    s.iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .collect()
}

#[test]
fn socket_is_unix_only_with_a_defined_group_and_mode() {
    let s = settings(&unit("clustertop-agent.socket"));
    assert_eq!(values(&s, "ListenStream"), ["/run/clustertop/agent.sock"]);
    assert_eq!(values(&s, "ListenDatagram").len(), 0);
    assert_eq!(values(&s, "SocketUser"), ["root"]);
    assert_eq!(values(&s, "SocketGroup"), ["clustertop"]);
    assert_eq!(values(&s, "SocketMode"), ["0660"]);
}

#[test]
fn service_is_unprivileged_with_only_the_two_read_capabilities() {
    let s = settings(&unit("clustertop-agent.service"));
    assert_eq!(values(&s, "User"), ["clustertop"]);
    let caps = ["CAP_SYS_PTRACE CAP_DAC_READ_SEARCH"];
    assert_eq!(values(&s, "AmbientCapabilities"), caps);
    assert_eq!(values(&s, "CapabilityBoundingSet"), caps);
    assert_eq!(values(&s, "NoNewPrivileges"), ["yes"]);
    assert_eq!(
        values(&s, "ExecStart"),
        ["/usr/bin/clustertop agent --serve"]
    );
}

#[test]
fn service_is_hardened_and_read_only() {
    let s = settings(&unit("clustertop-agent.service"));
    for (key, want) in [
        ("ProtectSystem", "strict"),
        ("ProtectHome", "yes"),
        ("PrivateTmp", "yes"),
        ("RestrictAddressFamilies", "AF_UNIX"),
        ("IPAddressDeny", "any"),
        ("ProtectProc", "default"),
        ("MemoryMax", "64M"),
        ("SystemCallArchitectures", "native"),
        ("MemoryDenyWriteExecute", "yes"),
    ] {
        assert_eq!(values(&s, key), [want], "{key}");
    }
    assert_eq!(
        values(&s, "SystemCallFilter"),
        [
            "@system-service",
            "~@privileged @resources open_by_handle_at name_to_handle_at"
        ]
    );
    for forbidden in ["ReadWritePaths", "ReadWriteDirectories", "BindPaths"] {
        assert!(
            values(&s, forbidden).is_empty(),
            "{forbidden} must not be set"
        );
    }
    // 32 client threads + acceptor must fit.
    let tasks: u32 = values(&s, "TasksMax")[0].parse().expect("TasksMax");
    assert!(tasks > 33, "TasksMax {tasks} too small for 32 clients");
}

#[test]
fn sysusers_creates_group_and_user() {
    let text = unit("sysusers.d/clustertop.conf");
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .collect();
    assert!(lines.iter().any(|l| l.starts_with("g clustertop ")));
    assert!(lines
        .iter()
        .any(|l| l.starts_with("u clustertop -:clustertop ")));
}
