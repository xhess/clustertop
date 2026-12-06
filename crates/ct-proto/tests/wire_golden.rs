//! Golden test of the wire format, pinned per protocol version (ADR 0009).
//!
//! For every sample message, `golden/wire-v<PROTOCOL_VERSION>.txt` holds
//!
//! - `frame`: the bytes of [`encode_frame`]. They change when fields or variants are
//!   added, removed or reordered, or when `postcard` or the framing changes.
//! - `shape`: the serde types in encoding order. Some retypings keep the bytes
//!   (`u32` to `u64`, `bool` to `u8`, `String` to a byte vector) and only show here.
//!
//! What to do on a failure: `docs/versioning.md`, "When the wire format test fails".
//!
//! Rules for the samples: no `..` in struct literals (a new field must break the
//! build), neighbouring fields of one type get different values (a swap must change
//! the bytes), every `Option` is `Some` and every `Vec` is filled at least once.

mod shape;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ct_proto::{
    encode_frame, AgentCaps, CgroupId, CgroupKind, CgroupNet, CgroupSample, CoreSample, CpuModes,
    CpuSample, DiskSample, FrameDecoder, Hello, LoadAvg, MemSample, Msg, NetIfaceSample,
    NodeSample, ProcessSample, Reject, RejectReason, Scans, Subscribe, Welcome, WireError,
    PROTOCOL_MIN_VERSION, PROTOCOL_VERSION,
};

/// Set to create the golden file of a new protocol version.
const BLESS_VAR: &str = "CT_BLESS_WIRE";

const HELP: &str = "see docs/versioning.md, \"When the wire format test fails\"";

/// Lists the variants of every enum on the wire.
///
/// The `match` is exhaustive, so a new variant breaks the build until it is listed
/// here, and a listed variant fails [`every_variant_has_a_sample`] until it has one.
macro_rules! wire_enums {
    ($($enum:ident { $($variant:ident),+ })+) => {
        $(const _: fn(&$enum) = |v| match v {
            $($enum::$variant { .. })|+ => {}
        };)+

        const WIRE_VARIANTS: &[(&str, &str)] =
            &[$($((stringify!($enum), stringify!($variant)),)+)+];
    };
}

wire_enums! {
    Msg { Hello, Welcome, Reject, Subscribe, Sample, Processes, Cgroups, ProcessList, CgroupList }
    RejectReason { NoCommonVersion, UnexpectedMessage, InvalidSubscribe, TooManyClients }
    CgroupKind { IncusLxc, Docker, Podman, Nspawn, Kubernetes, SystemdUnit, SystemdUser }
    CgroupNet { Host, Unreadable, Isolated }
}

fn welcome(proto: u32, processes: bool, cgroups: bool, privileged: bool) -> Msg {
    Msg::Welcome(Welcome {
        proto,
        agent_version: "agent-b".to_owned(),
        caps: AgentCaps {
            processes,
            cgroups,
            privileged,
        },
    })
}

fn reject(reason: RejectReason) -> Msg {
    Msg::Reject(Reject { reason })
}

fn subscribe(interval_ms: u32, processes: bool, cgroups: bool) -> Msg {
    Msg::Subscribe(Subscribe {
        interval_ms,
        scans: Scans { processes, cgroups },
    })
}

fn iface(name: &str, base: f64) -> NetIfaceSample {
    NetIfaceSample {
        name: name.to_owned(),
        rx_bytes_per_sec: base + 0.1,
        tx_bytes_per_sec: base + 0.2,
        rx_packets_per_sec: base + 0.3,
        tx_packets_per_sec: base + 0.4,
        rx_errs_per_sec: base + 0.5,
        tx_errs_per_sec: base + 0.6,
    }
}

fn disk(name: &str, base: f64) -> DiskSample {
    DiskSample {
        name: name.to_owned(),
        read_bytes_per_sec: base + 0.1,
        write_bytes_per_sec: base + 0.2,
        reads_per_sec: base + 0.3,
        writes_per_sec: base + 0.4,
        util_pct: base + 0.5,
    }
}

fn node_sample_full() -> NodeSample {
    NodeSample {
        timestamp_ms: 1_700_000_000_123,
        uptime_secs: 1000.25,
        interval_secs: 2.5,
        rebooted: true,
        cpu: Some(CpuSample {
            total_pct: 91.0,
            user_pct: 51.0,
            system_pct: 31.0,
            iowait_pct: 9.0,
            modes: CpuModes {
                user: 41.0,
                nice: 10.0,
                system: 21.0,
                iowait: 8.0,
                irq: 7.0,
                steal: 4.0,
            },
            cores: vec![
                CoreSample {
                    id: 1,
                    total_pct: 11.5,
                },
                CoreSample {
                    id: 200,
                    total_pct: 22.5,
                },
            ],
        }),
        mem: Some(MemSample {
            total_bytes: 5_000_000_000,
            used_bytes: 3_000_000_000,
            available_bytes: 2_000_000_000,
            swap_total_bytes: 1_000_000,
            swap_used_bytes: 400_000,
        }),
        loadavg: Some(LoadAvg {
            one: 1.25,
            five: 5.25,
            fifteen: 15.25,
        }),
        net: vec![iface("net-a", 100.0), iface("net-b", 200.0)],
        disks: vec![disk("disk-a", 300.0), disk("disk-b", 400.0)],
        kernel: Some("kernel-a".to_owned()),
    }
}

fn node_sample_empty() -> NodeSample {
    NodeSample {
        timestamp_ms: 1,
        uptime_secs: 2.0,
        interval_secs: 3.0,
        rebooted: false,
        cpu: None,
        mem: None,
        loadavg: None,
        net: vec![],
        disks: vec![],
        kernel: None,
    }
}

fn processes() -> Vec<ProcessSample> {
    vec![
        ProcessSample {
            pid: 4000,
            ppid: 300,
            uid: 1000,
            user: "user-a".to_owned(),
            cpu_pct: 150.5,
            mem_bytes: 6_000_000_000,
            state: 'R',
            command: "app --flag".to_owned(),
            cgroup: Some(CgroupId::new("/system.slice/app.service")),
        },
        ProcessSample {
            pid: 2,
            ppid: 1,
            uid: 0,
            user: "user-b".to_owned(),
            cpu_pct: 0.5,
            mem_bytes: 4096,
            state: 'S',
            command: "[worker]".to_owned(),
            cgroup: None,
        },
    ]
}

/// One cgroup per kind, covering every [`CgroupNet`] variant.
fn cgroups() -> Vec<CgroupSample> {
    let full = |kind, net| CgroupSample {
        id: CgroupId::new("/a.slice/app-01"),
        kind,
        name: "app-01".to_owned(),
        runtime_id: Some("0123abcd".to_owned()),
        parent: Some(CgroupId::new("/a.slice")),
        cpu_pct: 1.5,
        mem_bytes: 7_000_000_000,
        mem_anon_bytes: 200_000,
        mem_file_bytes: 100_000,
        io_read_bytes_per_sec: 4.5,
        io_write_bytes_per_sec: 5.5,
        pids: 600,
        net,
    };
    vec![
        full(CgroupKind::IncusLxc, CgroupNet::Host),
        full(CgroupKind::Docker, CgroupNet::Unreadable),
        full(
            CgroupKind::Podman,
            CgroupNet::Isolated {
                rx_bytes_per_sec: 10.5,
                tx_bytes_per_sec: 20.5,
                ifaces: vec![iface("net-c", 500.0)],
            },
        ),
        full(
            CgroupKind::Nspawn,
            CgroupNet::Isolated {
                rx_bytes_per_sec: 30.5,
                tx_bytes_per_sec: 40.5,
                ifaces: vec![],
            },
        ),
        full(CgroupKind::Kubernetes, CgroupNet::Host),
        full(CgroupKind::SystemdUnit, CgroupNet::Host),
        CgroupSample {
            id: CgroupId::new("/b"),
            kind: CgroupKind::SystemdUser,
            name: "b".to_owned(),
            runtime_id: None,
            parent: None,
            cpu_pct: 2.5,
            mem_bytes: 3,
            mem_anon_bytes: 2,
            mem_file_bytes: 1,
            io_read_bytes_per_sec: 6.5,
            io_write_bytes_per_sec: 7.5,
            pids: 8,
            net: CgroupNet::Unreadable,
        },
    ]
}

/// The pinned messages. Names are the keys in the golden file.
fn samples() -> Vec<(&'static str, Msg)> {
    vec![
        (
            "hello",
            Msg::Hello(Hello {
                proto_min: 300,
                proto_max: 70_000,
                client_version: "client-a".to_owned(),
            }),
        ),
        // The three flags differ in their pattern over these samples.
        ("welcome_a", welcome(301, true, false, false)),
        ("welcome_b", welcome(302, false, true, false)),
        ("welcome_c", welcome(303, true, true, true)),
        (
            "reject_no_common_version",
            reject(RejectReason::NoCommonVersion {
                agent_min: 400,
                agent_max: 500,
            }),
        ),
        (
            "reject_unexpected_message",
            reject(RejectReason::UnexpectedMessage),
        ),
        (
            "reject_invalid_subscribe",
            reject(RejectReason::InvalidSubscribe),
        ),
        (
            "reject_too_many_clients",
            reject(RejectReason::TooManyClients),
        ),
        ("subscribe_processes", subscribe(2000, true, false)),
        ("subscribe_cgroups", subscribe(3000, false, true)),
        ("sample_full", Msg::Sample(node_sample_full())),
        ("sample_empty", Msg::Sample(node_sample_empty())),
        ("processes", Msg::Processes(processes())),
        ("processes_empty", Msg::Processes(vec![])),
        ("cgroups", Msg::Cgroups(cgroups())),
        ("cgroups_empty", Msg::Cgroups(vec![])),
        (
            "process_list",
            Msg::ProcessList {
                processes: processes(),
                omitted: 12,
            },
        ),
        (
            "process_list_empty",
            Msg::ProcessList {
                processes: vec![],
                omitted: 0,
            },
        ),
        (
            "cgroup_list",
            Msg::CgroupList {
                cgroups: cgroups(),
                omitted: 34,
                no_rates: vec![1, 4],
            },
        ),
        (
            "cgroup_list_empty",
            Msg::CgroupList {
                cgroups: vec![],
                omitted: 0,
                no_rates: vec![],
            },
        ),
    ]
}

/// Renders the golden file content (without comments) for protocol version `version`.
fn render(version: u32) -> String {
    let mut out = String::new();
    for (name, msg) in samples() {
        if !msg.versions().contains(&version) {
            continue;
        }
        let frame = encode_frame(&msg).expect("encode");
        let hex = frame.iter().fold(String::new(), |mut hex, b| {
            write!(hex, "{b:02x}").expect("write to String");
            hex
        });
        let shape = shape::of(&msg).text;
        writeln!(out, "[{name}]\nshape {shape}").expect("write to String");
        // Wrapped so that a diff points at the changed region.
        for chunk in hex.as_bytes().chunks(64) {
            let chunk = std::str::from_utf8(chunk).expect("ASCII");
            writeln!(out, "frame {chunk}").expect("write to String");
        }
    }
    out
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn golden_path(version: u32) -> PathBuf {
    golden_dir().join(format!("wire-v{version}.txt"))
}

/// Splits golden content into one block per sample.
fn blocks(text: &str) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        if line.starts_with('[') {
            blocks.push(String::new());
        }
        let block = blocks.last_mut().expect("golden file starts with [name]");
        block.push_str(line);
        block.push('\n');
    }
    blocks
}

#[test]
fn wire_format_matches_the_pinned_protocol_versions() {
    for v in PROTOCOL_MIN_VERSION..=PROTOCOL_VERSION {
        let path = golden_path(v);
        let actual = render(v);
        if !path.exists() {
            assert!(
                v == PROTOCOL_VERSION && std::env::var_os(BLESS_VAR).is_some(),
                "no golden file for protocol version {v}: {}\n{HELP}",
                path.display()
            );
            let header = format!(
                "# Wire format of protocol version {v}. Generated by \
                 tests/wire_golden.rs; do not edit.\n"
            );
            std::fs::create_dir_all(golden_dir()).expect("create golden directory");
            std::fs::write(&path, header + &actual).expect("write golden file");
            continue;
        }

        let pinned = std::fs::read_to_string(&path).expect("read golden file");
        let (pinned, actual) = (blocks(&pinned), blocks(&actual));
        for (want, got) in pinned.iter().zip(&actual) {
            assert!(
                want == got,
                "wire format of protocol version {v} changed; {HELP}\n\
                 --- pinned\n{want}--- this build\n{got}"
            );
        }
        assert_eq!(
            pinned.len(),
            actual.len(),
            "number of samples differs from {}; {HELP}",
            path.display()
        );
    }
}

#[test]
fn no_golden_file_is_newer_than_the_protocol_version() {
    for entry in std::fs::read_dir(golden_dir()).expect("golden directory") {
        let name = entry.expect("directory entry").file_name();
        let name = name.to_string_lossy();
        let version: u32 = name
            .strip_prefix("wire-v")
            .and_then(|n| n.strip_suffix(".txt"))
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("unexpected file in tests/golden: {name}"));
        assert!(
            version <= PROTOCOL_VERSION,
            "{name} exists, but PROTOCOL_VERSION is {PROTOCOL_VERSION}"
        );
    }
}

/// The samples decode back under their own versions and are refused outside them.
#[test]
fn samples_decode_to_themselves() {
    for v in PROTOCOL_MIN_VERSION..=PROTOCOL_VERSION {
        for (name, msg) in samples() {
            let mut dec = FrameDecoder::new();
            dec.set_protocol(v);
            dec.push(&encode_frame(&msg).expect("encode"));
            if msg.versions().contains(&v) {
                assert_eq!(dec.next_msg().expect(name), Some(msg), "v{v} {name}");
                assert_eq!(dec.buffered(), 0, "v{v} {name}");
            } else {
                assert!(
                    matches!(dec.next_msg(), Err(WireError::Decode(_))),
                    "v{v} should reject {name}"
                );
            }
        }
    }
}

#[test]
fn every_variant_has_a_sample() {
    let mut seen = BTreeSet::new();
    for (_, msg) in samples() {
        seen.extend(shape::of(&msg).variants);
    }
    let listed: BTreeSet<_> = WIRE_VARIANTS.iter().copied().collect();
    let missing: Vec<_> = listed.difference(&seen).collect();
    assert!(missing.is_empty(), "variants without a sample: {missing:?}");
    // A new enum type on the wire must be added to `wire_enums!`.
    let unlisted: Vec<_> = seen.difference(&listed).collect();
    assert!(
        unlisted.is_empty(),
        "enums missing in wire_enums!: {unlisted:?}"
    );
}

#[test]
fn sample_names_are_unique() {
    let names: BTreeSet<_> = samples().iter().map(|(n, _)| *n).collect();
    assert_eq!(names.len(), samples().len());
}
