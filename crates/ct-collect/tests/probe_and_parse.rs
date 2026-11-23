use std::io::Write;
use std::process::{Command, Stdio};

use ct_collect::{delta, parse_header, parse_tick, ParseError, PROBE_SCRIPT};
use ct_proto::{CoreJiffies, CpuJiffies, DiskRaw, NetIfaceRaw, PROBE_SCRIPT_VERSION};

const DEBIAN_FIXTURE: &str = include_str!("fixtures/debian-node-a.txt");
const ARCH_FIXTURE: &str = include_str!("fixtures/arch-node-b.txt");
const ALPINE_FIXTURE: &str = include_str!("fixtures/alpine-busybox.txt");

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn parses_debian_fixture() {
    let tick = parse_tick(DEBIAN_FIXTURE).expect("debian fixture should parse");
    assert!(approx_eq(tick.uptime_secs, 12345.67));

    let cpu = tick.cpu.as_ref().expect("cpu present");
    assert_eq!(cpu.total.user, 101_321);
    assert_eq!(cpu.total.steal, 120);
    assert_eq!(cpu.cores.len(), 4);
    assert_eq!(cpu.cores[0].id, 0);
    assert_eq!(cpu.cores[3].id, 3);

    let mem = tick.mem.as_ref().expect("mem present");
    assert_eq!(mem.total_bytes, 16_384_000 * 1024);
    assert_eq!(mem.available_bytes, Some(10_240_000 * 1024));
    assert_eq!(mem.swap_total_bytes, 2_097_152 * 1024);

    let load = tick.loadavg.as_ref().expect("loadavg present");
    assert!(approx_eq(load.one, 0.42));
    assert!(approx_eq(load.five, 0.38));
    assert!(approx_eq(load.fifteen, 0.31));

    assert_eq!(tick.net.len(), 2);
    assert_eq!(tick.net[1].name, "eth0");
    assert_eq!(tick.net[1].rx_bytes, 98_765_432);
    assert_eq!(tick.net[1].tx_bytes, 12_345_678);

    assert_eq!(tick.disks.len(), 2);
    assert_eq!(tick.disks[0].name, "sda");
    assert_eq!(tick.disks[0].sectors_read, 960_000);
    assert_eq!(tick.disks[0].time_io_ms, 9500);
}

#[test]
fn parses_arch_fixture() {
    let tick = parse_tick(ARCH_FIXTURE).expect("arch fixture should parse");
    assert!(approx_eq(tick.uptime_secs, 86400.0));
    assert_eq!(tick.cpu.as_ref().map(|c| c.cores.len()), Some(2));
    assert_eq!(tick.net[1].name, "enp3s0");
    assert_eq!(tick.disks[0].name, "nvme0n1");
}

#[test]
fn parses_alpine_fixture_without_mem_available() {
    let tick = parse_tick(ALPINE_FIXTURE).expect("alpine fixture should parse");
    let mem = tick.mem.as_ref().expect("mem present");
    assert_eq!(mem.available_bytes, None);
    assert_eq!(tick.disks[0].name, "vda");

    // Delta fallback computes available = MemFree + Buffers + Cached.
    let sample = delta(&tick, &tick);
    let mem_sample = sample.mem.expect("mem sample");
    let expected_avail = (1_024_000 + 128_000 + 512_000) * 1024;
    assert_eq!(mem_sample.available_bytes, expected_avail);
    assert_eq!(
        mem_sample.used_bytes,
        mem_sample.total_bytes - expected_avail
    );
}

#[test]
fn rejects_unknown_or_invalid_probe_header() {
    assert_eq!(parse_header("CTPROBE 1"), Ok(PROBE_SCRIPT_VERSION));
    assert_eq!(
        parse_header("CTPROBE 2"),
        Err(ParseError::UnsupportedVersion(2))
    );
    assert!(matches!(
        parse_header("CTPROBE nope"),
        Err(ParseError::InvalidHeader(_))
    ));
    assert!(matches!(
        parse_header("WRONG 1"),
        Err(ParseError::InvalidHeader(_))
    ));

    let bad_tick = "CTPROBE 99\n@T 10.0 20.0\n@E\n";
    assert_eq!(
        parse_tick(bad_tick),
        Err(ParseError::UnsupportedVersion(99))
    );
}

#[test]
fn tolerates_missing_proc_sections() {
    let minimal = "@T 100.5 200.0\n==> /proc/uptime <==\n100.5 200.0\n@E\n";
    let tick = parse_tick(minimal).expect("minimal tick should parse");
    assert!(approx_eq(tick.uptime_secs, 100.5));
    assert!(tick.cpu.is_none());
    assert!(tick.mem.is_none());
    assert!(tick.loadavg.is_none());
    assert_eq!(tick.net, Vec::new());
    assert_eq!(tick.disks, Vec::new());
}

#[test]
fn rejects_missing_framing_markers() {
    assert_eq!(
        parse_tick("==> /proc/uptime <==\n1.0 2.0\n@E\n"),
        Err(ParseError::MissingTickStart)
    );
    assert_eq!(
        parse_tick("@T 1.0 2.0\n==> /proc/uptime <==\n1.0 2.0\n"),
        Err(ParseError::MissingTickEnd)
    );
}

#[test]
fn delta_computes_cpu_net_and_disk_rates() {
    let prev = parse_tick(DEBIAN_FIXTURE).expect("prev");
    let mut cur = prev.clone();
    cur.uptime_secs = prev.uptime_secs + 2.0;

    let cpu = cur.cpu.as_mut().expect("cpu");
    // Add 200 total jiffies: 50 user, 20 system, 10 iowait, 120 idle => 35% active.
    cpu.total.user += 50;
    cpu.total.system += 20;
    cpu.total.iowait += 10;
    cpu.total.idle += 120;
    cpu.cores[0].jiffies.user += 100;
    cpu.cores[0].jiffies.idle += 100;

    cur.net[1].rx_bytes += 2048;
    cur.net[1].tx_bytes += 1024;
    cur.net[1].rx_packets += 20;

    cur.disks[0].sectors_read += 16; // 16 * 512 = 8192 bytes => 4096 B/s
    cur.disks[0].time_io_ms += 500; // 500 ms over 2s => 25% util

    let sample = delta(&prev, &cur);
    assert!(!sample.rebooted);
    assert!(approx_eq(sample.interval_secs, 2.0));

    let cpu_s = sample.cpu.expect("cpu sample");
    assert!(approx_eq(cpu_s.total_pct, 35.0)); // (50+20)/200 = 35%
    assert!(approx_eq(cpu_s.user_pct, 25.0)); // 50/200 = 25%
    assert!(approx_eq(cpu_s.system_pct, 10.0)); // 20/200 = 10%
    assert!(approx_eq(cpu_s.iowait_pct, 5.0)); // 10/200 = 5%
    assert!(approx_eq(cpu_s.cores[0].total_pct, 50.0));

    let eth0 = &sample.net[1];
    assert!(approx_eq(eth0.rx_bytes_per_sec, 1024.0));
    assert!(approx_eq(eth0.tx_bytes_per_sec, 512.0));
    assert!(approx_eq(eth0.rx_packets_per_sec, 10.0));

    let sda = &sample.disks[0];
    assert!(approx_eq(sda.read_bytes_per_sec, 4096.0));
    assert!(approx_eq(sda.util_pct, 25.0));
}

#[test]
fn delta_splits_cpu_time_by_mode() {
    let prev = parse_tick(DEBIAN_FIXTURE).expect("prev");
    let mut cur = prev.clone();
    cur.uptime_secs = prev.uptime_secs + 2.0;

    let cpu = cur.cpu.as_mut().expect("cpu");
    // 400 jiffies: user 100, nice 20, system 60, iowait 40, irq 8, softirq 12, steal 4, idle 156.
    cpu.total.user += 100;
    cpu.total.nice += 20;
    cpu.total.system += 60;
    cpu.total.iowait += 40;
    cpu.total.irq += 8;
    cpu.total.softirq += 12;
    cpu.total.steal += 4;
    cpu.total.idle += 156;

    let m = delta(&prev, &cur).cpu.expect("cpu sample").modes;
    assert!(approx_eq(m.user, 25.0));
    assert!(approx_eq(m.nice, 5.0));
    assert!(approx_eq(m.system, 15.0));
    assert!(approx_eq(m.iowait, 10.0));
    assert!(approx_eq(m.irq, 5.0)); // (8+12)/400
    assert!(approx_eq(m.steal, 1.0));
    let busy: f64 = m.values().iter().sum();
    assert!(approx_eq(busy, 61.0)); // 100% minus 39% idle
}

#[test]
fn cpu_modes_are_zero_without_elapsed_jiffies_and_after_reboot() {
    let prev = parse_tick(DEBIAN_FIXTURE).expect("prev");
    let mut same = prev.clone();
    same.uptime_secs += 2.0;
    let m = delta(&prev, &same).cpu.expect("cpu").modes;
    assert!(m.values().iter().all(|v| approx_eq(*v, 0.0)));

    let mut rebooted = prev.clone();
    rebooted.uptime_secs = 1.0;
    rebooted.cpu.as_mut().expect("cpu").total.user += 500;
    let m = delta(&prev, &rebooted).cpu.expect("cpu").modes;
    assert!(m.values().iter().all(|v| approx_eq(*v, 0.0)));
}

#[test]
fn delta_handles_reboot_wraps_hotplug_and_missing_devices() {
    let prev = parse_tick(DEBIAN_FIXTURE).expect("prev");

    // 1. Reboot: uptime decreased.
    let mut reboot_cur = prev.clone();
    reboot_cur.uptime_secs = 5.0;
    let reboot_sample = delta(&prev, &reboot_cur);
    assert!(reboot_sample.rebooted);
    assert!(approx_eq(reboot_sample.interval_secs, 0.0));
    assert!(approx_eq(
        reboot_sample.cpu.as_ref().expect("cpu").total_pct,
        0.0
    ));
    assert!(approx_eq(reboot_sample.net[1].rx_bytes_per_sec, 0.0));
    assert!(reboot_sample.mem.is_some());

    // 2. Counter wrap, CPU hotplug, and new/removed iface & disk.
    let mut cur = prev.clone();
    cur.uptime_secs = prev.uptime_secs + 2.0;

    // Simulate counter wrap on eth0 rx_bytes (smaller than prev).
    cur.net[1].rx_bytes = 100;
    // Add a new interface wlan0.
    cur.net.push(NetIfaceRaw {
        name: "wlan0".to_owned(),
        rx_bytes: 5000,
        rx_packets: 10,
        rx_errs: 0,
        rx_drop: 0,
        tx_bytes: 1000,
        tx_packets: 5,
        tx_errs: 0,
        tx_drop: 0,
    });

    // Offline cpu1, online cpu4.
    let cpu = cur.cpu.as_mut().expect("cpu");
    cpu.cores.retain(|c| c.id != 1);
    cpu.cores.push(CoreJiffies {
        id: 4,
        jiffies: CpuJiffies {
            user: 100,
            idle: 100,
            ..CpuJiffies::default()
        },
    });

    // Add a new disk nvme0n1.
    cur.disks.push(DiskRaw {
        name: "nvme0n1".to_owned(),
        reads_completed: 10,
        sectors_read: 80,
        writes_completed: 5,
        sectors_written: 40,
        time_io_ms: 10,
    });

    let sample = delta(&prev, &cur);
    assert!(!sample.rebooted);
    assert!(approx_eq(sample.net[1].rx_bytes_per_sec, 0.0));
    assert_eq!(sample.net[2].name, "wlan0");
    assert!(approx_eq(sample.net[2].rx_bytes_per_sec, 0.0));

    let cpu_s = sample.cpu.expect("cpu");
    assert!(cpu_s.cores.iter().all(|c| c.id != 1));
    let core4 = cpu_s.cores.iter().find(|c| c.id == 4).expect("core 4");
    assert!(approx_eq(core4.total_pct, 0.0));

    let nvme = sample
        .disks
        .iter()
        .find(|d| d.name == "nvme0n1")
        .expect("nvme0n1");
    assert!(approx_eq(nvme.read_bytes_per_sec, 0.0));
}

fn check_shell_syntax(bin: &str, args: &[&str]) {
    let Ok(mut child) = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        // Shell binary not installed in this environment; skip cleanly.
        return;
    };

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(PROBE_SCRIPT.as_bytes())
            .expect("write probe script to shell stdin");
    }

    let output = child.wait_with_output().expect("wait for shell -n");
    assert!(
        output.status.success(),
        "{bin} {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn parses_osrelease_into_raw_tick_and_propagates_to_sample() {
    let raw = "\
CTPROBE 1
@T 100.0 200.0
==> /proc/uptime <==
100.0 200.0
==> /proc/sys/kernel/osrelease <==
6.12.17-amd64
@E
";
    let prev = parse_tick(raw).expect("tick with osrelease should parse");
    assert_eq!(prev.kernel.as_deref(), Some("6.12.17-amd64"));

    let mut cur = prev.clone();
    cur.uptime_secs = 102.0;
    let sample = delta(&prev, &cur);
    assert_eq!(sample.kernel.as_deref(), Some("6.12.17-amd64"));

    let empty_raw = "\
@T 100.0 200.0
==> /proc/uptime <==
100.0 200.0
==> /proc/sys/kernel/osrelease <==

@E
";
    let empty_tick = parse_tick(empty_raw).expect("empty osrelease should parse as None");
    assert_eq!(empty_tick.kernel, None);
}

#[test]
fn probe_script_passes_shell_syntax_checks() {
    check_shell_syntax("sh", &["-n", "-s"]);
    check_shell_syntax("dash", &["-n", "-s"]);
    check_shell_syntax("busybox", &["sh", "-n", "-s"]);
}
