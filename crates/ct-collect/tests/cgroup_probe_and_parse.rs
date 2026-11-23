use std::io::Write;
use std::process::{Command, Stdio};

use ct_collect::{
    diff_cgroups, parse_cgroup_header, parse_cgroup_tick, ParseError, CGROUP_PROBE_SCRIPT,
};
use ct_proto::{CgroupId, CgroupKind, CgroupNet};

fn cgroup_tick_1() -> &'static str {
    "\
CTCGPROBE 1
@T 1000.00 2000.00
N 1 net:[4026531992]
N 1200 net:[4026532500]
N 1500 net:[4026532600]
N 450 net:[4026531992]
@F
==> /dev/null <==

==> /proc/net/dev <==
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:   10000     100    0    0    0     0          0         0    10000     100    0    0    0     0       0          0
  eth0:  500000    1000    0    0    0     0          0         0   250000     500    0    0    0     0       0          0
==> /proc/1200/net/dev <==
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:    1000      10    0    0    0     0          0         0     1000      10    0    0    0     0       0          0
  eth0:  100000     200    0    0    0     0          0         0    50000     100    0    0    0     0       0          0
==> /proc/1500/net/dev <==
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:       0       0    0    0    0     0          0         0        0       0    0    0    0     0       0          0
  eth0:   20000      40    0    0    0     0          0         0    10000      20    0    0    0     0       0          0
==> /proc/450/net/dev <==
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:   10000     100    0    0    0     0          0         0    10000     100    0    0    0     0       0          0
  eth0:  500000    1000    0    0    0     0          0         0   250000     500    0    0    0     0       0          0
==> /sys/fs/cgroup/lxc.payload.web-01/cpu.stat <==
usage_usec 1000000
user_usec 700000
system_usec 300000
==> /sys/fs/cgroup/lxc.payload.web-01/memory.current <==
268435456
==> /sys/fs/cgroup/lxc.payload.web-01/memory.stat <==
anon 134217728
file 104857600
==> /sys/fs/cgroup/lxc.payload.web-01/io.stat <==
8:0 rbytes=10000 wbytes=20000 rios=10 wios=2 dbytes=0 dios=0
259:0 rbytes=5000 wbytes=10000 rios=5 wios=10 dbytes=0 dios=0
==> /sys/fs/cgroup/lxc.payload.web-01/pids.current <==
24
==> /sys/fs/cgroup/lxc.payload.web-01/cgroup.procs <==
1200
1201
==> /sys/fs/cgroup/lxc.payload.web-01/init.scope/cpu.stat <==
usage_usec 500000
==> /sys/fs/cgroup/lxc.monitor.web-01/cpu.stat <==
usage_usec 1000
==> /sys/fs/cgroup/lxc.payload.app-01/cpu.stat <==
usage_usec 2000000
==> /sys/fs/cgroup/lxc.payload.app-01/memory.current <==
536870912
==> /sys/fs/cgroup/lxc.payload.app-01/memory.stat <==
anon 200000000
file 100000000
==> /sys/fs/cgroup/lxc.payload.app-01/io.stat <==
==> /sys/fs/cgroup/lxc.payload.app-01/pids.current <==
10
==> /sys/fs/cgroup/lxc.payload.app-01/cgroup.procs <==
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/cpu.stat <==
usage_usec 500000
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/memory.current <==
67108864
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/memory.stat <==
anon 33554432
file 16777216
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/io.stat <==
8:0 rbytes=1000 wbytes=2000 rios=1 wios=1
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/pids.current <==
3
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/cgroup.procs <==
1500
==> /sys/fs/cgroup/system.slice/sshd.service/cpu.stat <==
usage_usec 100000
==> /sys/fs/cgroup/system.slice/sshd.service/memory.current <==
8388608
==> /sys/fs/cgroup/system.slice/sshd.service/pids.current <==
2
==> /sys/fs/cgroup/system.slice/sshd.service/cgroup.procs <==
450
==> /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/cpu.stat <==
usage_usec 300000
==> /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/memory.current <==
16777216
==> /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/pids.current <==
4
==> /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/cgroup.procs <==
2100
==> /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-conmon-abcdef0123456789.scope/cpu.stat <==
usage_usec 5000
@E
"
}

fn cgroup_tick_2() -> &'static str {
    "\
@T 1002.00 2004.00
N 1 net:[4026531992]
N 1200 net:[4026532500]
N 1500 net:[4026532600]
N 450 net:[4026531992]
@F
==> /dev/null <==

==> /proc/net/dev <==
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:   10000     100    0    0    0     0          0         0    10000     100    0    0    0     0       0          0
  eth0:  504000    1010    0    0    0     0          0         0   252000     505    0    0    0     0       0          0
==> /proc/1200/net/dev <==
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:    2000      20    0    0    0     0          0         0     2000      20    0    0    0     0       0          0
  eth0:  110000     220    0    0    0     0          0         0    54000     108    0    0    0     0       0          0
==> /proc/1500/net/dev <==
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:       0       0    0    0    0     0          0         0        0       0    0    0    0     0       0          0
  eth0:   22000      44    0    0    0     0          0         0    11000      22    0    0    0     0       0          0
==> /proc/450/net/dev <==
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:   10000     100    0    0    0     0          0         0    10000     100    0    0    0     0       0          0
  eth0:  504000    1010    0    0    0     0          0         0   252000     505    0    0    0     0       0          0
==> /sys/fs/cgroup/lxc.payload.web-01/cpu.stat <==
usage_usec 2000000
==> /sys/fs/cgroup/lxc.payload.web-01/memory.current <==
268435456
==> /sys/fs/cgroup/lxc.payload.web-01/memory.stat <==
anon 134217728
file 104857600
==> /sys/fs/cgroup/lxc.payload.web-01/io.stat <==
8:0 rbytes=14000 wbytes=28000 rios=12 wios=4
259:0 rbytes=7000 wbytes=12000 rios=6 wios=11
==> /sys/fs/cgroup/lxc.payload.web-01/pids.current <==
25
==> /sys/fs/cgroup/lxc.payload.web-01/cgroup.procs <==
1200
==> /sys/fs/cgroup/lxc.payload.app-01/cpu.stat <==
usage_usec 2200000
==> /sys/fs/cgroup/lxc.payload.app-01/memory.current <==
536870912
==> /sys/fs/cgroup/lxc.payload.app-01/memory.stat <==
anon 200000000
file 100000000
==> /sys/fs/cgroup/lxc.payload.app-01/io.stat <==
==> /sys/fs/cgroup/lxc.payload.app-01/pids.current <==
10
==> /sys/fs/cgroup/lxc.payload.app-01/cgroup.procs <==
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/cpu.stat <==
usage_usec 700000
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/memory.current <==
67108864
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/memory.stat <==
anon 33554432
file 16777216
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/io.stat <==
8:0 rbytes=3000 wbytes=6000 rios=2 wios=2
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/pids.current <==
3
==> /sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef0123456789abcdef.scope/cgroup.procs <==
1500
==> /sys/fs/cgroup/system.slice/sshd.service/cpu.stat <==
usage_usec 120000
==> /sys/fs/cgroup/system.slice/sshd.service/memory.current <==
8388608
==> /sys/fs/cgroup/system.slice/sshd.service/pids.current <==
2
==> /sys/fs/cgroup/system.slice/sshd.service/cgroup.procs <==
450
==> /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/cpu.stat <==
usage_usec 340000
==> /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/memory.current <==
16777216
==> /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/pids.current <==
4
==> /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/cgroup.procs <==
2100
@E
"
}

#[test]
fn parses_cgroup_header_and_rejects_invalid() {
    assert_eq!(parse_cgroup_header("CTCGPROBE 1").unwrap(), 1);
    assert!(matches!(
        parse_cgroup_header("CTPROBE 1"),
        Err(ParseError::InvalidHeader(_))
    ));
    assert!(matches!(
        parse_cgroup_header("CTCGPROBE"),
        Err(ParseError::InvalidHeader(_))
    ));
    assert!(matches!(
        parse_cgroup_header("CTCGPROBE 99"),
        Err(ParseError::UnsupportedVersion(99))
    ));
    assert!(matches!(
        parse_cgroup_tick("CTCGPROBE 2\n@T 10.0\n@F\n@E\n"),
        Err(ParseError::UnsupportedVersion(2))
    ));
    assert!(matches!(
        parse_cgroup_tick("@F\n@E\n"),
        Err(ParseError::MissingTickStart)
    ));
    assert!(matches!(
        parse_cgroup_tick("@T 10.0\n@F\n"),
        Err(ParseError::MissingTickEnd)
    ));
    assert!(matches!(
        parse_cgroup_tick("@T bad\n@F\n@E\n"),
        Err(ParseError::InvalidUptime(_))
    ));
}

#[test]
fn diffs_cgroup_metrics_classification_and_netns() {
    let t1 = parse_cgroup_tick(cgroup_tick_1()).expect("parse tick 1");
    let t2 = parse_cgroup_tick(cgroup_tick_2()).expect("parse tick 2");
    let samples = diff_cgroups(&t1, &t2);

    // 5 classified cgroups: web-01, app-01, nested docker, sshd.service, rootless podman.
    // Ignored: init.scope, lxc.monitor.web-01, libpod-conmon-*.
    assert_eq!(samples.len(), 5);

    let web = samples
        .iter()
        .find(|s| s.id.as_str() == "/lxc.payload.web-01")
        .expect("web-01");
    assert_eq!(web.kind, CgroupKind::IncusLxc);
    assert_eq!(web.name, "web-01");
    assert_eq!(web.parent, None);
    // dt = 2.0s, d_usec = 1_000_000 -> 50.0%
    assert!((web.cpu_pct - 50.0).abs() < 1e-6);
    assert_eq!(web.mem_bytes, 268_435_456);
    assert_eq!(web.mem_anon_bytes, 134_217_728);
    assert_eq!(web.mem_file_bytes, 104_857_600);
    // io: rbytes (14000+7000) - (10000+5000) = 6000 / 2s = 3000.0 B/s
    //     wbytes (28000+12000) - (20000+10000) = 10000 / 2s = 5000.0 B/s
    assert!((web.io_read_bytes_per_sec - 3000.0).abs() < 1e-6);
    assert!((web.io_write_bytes_per_sec - 5000.0).abs() < 1e-6);
    assert_eq!(web.pids, 25);
    match &web.net {
        CgroupNet::Isolated {
            rx_bytes_per_sec,
            tx_bytes_per_sec,
            ifaces,
        } => {
            // lo is excluded from aggregate, so only eth0 counts:
            // rx: (110000 - 100000) / 2 = 5000.0, tx: (54000 - 50000) / 2 = 2000.0
            assert!((*rx_bytes_per_sec - 5000.0).abs() < 1e-6);
            assert!((*tx_bytes_per_sec - 2000.0).abs() < 1e-6);
            assert_eq!(ifaces.len(), 2);
        }
        other => panic!("expected Isolated net for web-01, got {other:?}"),
    }

    let app = samples
        .iter()
        .find(|s| s.id.as_str() == "/lxc.payload.app-01")
        .expect("app-01");
    assert_eq!(app.net, CgroupNet::Unreadable); // no init_pid in cgroup.procs

    let docker = samples
        .iter()
        .find(|s| s.kind == CgroupKind::Docker)
        .expect("nested docker");
    assert_eq!(docker.name, "0123456789ab");
    assert_eq!(
        docker.runtime_id.as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
    assert_eq!(
        docker.parent.as_ref().map(CgroupId::as_str),
        Some("/lxc.payload.app-01")
    );
    assert!((docker.cpu_pct - 10.0).abs() < 1e-6);

    let sshd = samples
        .iter()
        .find(|s| s.name == "sshd.service")
        .expect("sshd.service");
    assert_eq!(sshd.kind, CgroupKind::SystemdUnit);
    assert_eq!(sshd.net, CgroupNet::Host);

    let podman = samples
        .iter()
        .find(|s| s.kind == CgroupKind::Podman)
        .expect("podman");
    assert_eq!(podman.name, "abcdef012345");
    assert_eq!(
        podman.parent.as_ref().map(CgroupId::as_str),
        Some("/user.slice/user-1000.slice/user@1000.service")
    );
    assert_eq!(podman.net, CgroupNet::Unreadable);
}

#[test]
fn detects_host_net_via_iface_set_fallback_and_handles_reboot() {
    let tick_no_ns_1 = "\
CTCGPROBE 1
@T 500.00
@F
==> /proc/net/dev <==
    lo: 0 0 0 0 0 0 0 0 0 0 0 0
  eth0: 100 1 0 0 0 0 0 0 200 2 0 0
==> /proc/900/net/dev <==
    lo: 0 0 0 0 0 0 0 0 0 0 0 0
  eth0: 100 1 0 0 0 0 0 0 200 2 0 0
==> /sys/fs/cgroup/system.slice/cron.service/cpu.stat <==
usage_usec 10000
==> /sys/fs/cgroup/system.slice/cron.service/cgroup.procs <==
900
@E
";
    let tick_no_ns_2 = "\
@T 502.00
@F
==> /proc/net/dev <==
    lo: 0 0 0 0 0 0 0 0 0 0 0 0
  eth0: 500 5 0 0 0 0 0 0 600 6 0 0
==> /proc/900/net/dev <==
    lo: 0 0 0 0 0 0 0 0 0 0 0 0
  eth0: 500 5 0 0 0 0 0 0 600 6 0 0
==> /sys/fs/cgroup/system.slice/cron.service/cpu.stat <==
usage_usec 30000
==> /sys/fs/cgroup/system.slice/cron.service/cgroup.procs <==
900
@E
";
    let t1 = parse_cgroup_tick(tick_no_ns_1).expect("t1");
    let t2 = parse_cgroup_tick(tick_no_ns_2).expect("t2");
    let samples = diff_cgroups(&t1, &t2);
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].net, CgroupNet::Host);

    // Reboot: uptime decreased -> rates reset to 0.0
    let reboot_samples = diff_cgroups(&t2, &t1);
    assert_eq!(reboot_samples.len(), 1);
    assert!(reboot_samples[0].cpu_pct.abs() < f64::EPSILON);
    assert!(reboot_samples[0].io_read_bytes_per_sec.abs() < f64::EPSILON);
}

#[test]
fn cgroup_probe_script_passes_shell_syntax_checks() {
    for shell in ["sh", "dash", "busybox"] {
        let cmd = if shell == "busybox" {
            Command::new("busybox")
                .arg("sh")
                .arg("-n")
                .stdin(Stdio::piped())
                .spawn()
        } else {
            Command::new(shell).arg("-n").stdin(Stdio::piped()).spawn()
        };
        let Ok(mut child) = cmd else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(CGROUP_PROBE_SCRIPT.as_bytes())
                .expect("write cgroup_probe.sh");
        }
        let status = child.wait().expect("wait shell");
        assert!(status.success(), "{shell} -n failed on cgroup_probe.sh");
    }
}

#[test]
fn cgroup_probe_script_runs_one_shot_under_sh() {
    let mut child = Command::new("sh")
        .arg("-s")
        .env("CT_ONE_SHOT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sh");

    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(CGROUP_PROBE_SCRIPT.as_bytes())
        .expect("write script");

    let output = child.wait_with_output().expect("wait sh");
    assert!(
        output.status.success(),
        "sh exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let tick = parse_cgroup_tick(&stdout).expect("parse live cgroup probe tick");
    assert!(tick.uptime_secs > 0.0);
}
