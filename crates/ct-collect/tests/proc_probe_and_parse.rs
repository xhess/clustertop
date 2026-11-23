use ct_collect::{
    diff_processes, parse_proc_header, parse_proc_tick, ParseError, PROC_PROBE_SCRIPT,
};

fn debian_proc_tick_1() -> &'static str {
    "\
CTPROCPROBE 1
@T 1000.00 100 4096
U 0 root
U 1000 alice
U 65534 nobody
P 0\t1 (systemd) S 0 1 1 0 -1 4194560 100 0 0 0 10 5 0 0 20 0 1 0 10 1048576 1024 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0
P 0\t2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 0 0 0 20 0 1 0 12 0 0 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0
P 1000\t420 (foo (bar) baz) R 1 420 420 0 -1 4194304 50 0 0 0 150 50 0 0 20 0 1 0 5000 8388608 4096 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 1 0 0 0 0 0 0 0 0 0 0 0 0 0
P 65534\t555 (dnsmasq) S 1 555 555 0 -1 4194304 10 0 0 0 20 10 0 0 20 0 1 0 6000 4194304 512 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0
@C
==> /dev/null <==

==> /proc/1/cmdline <==
/sbin/init 
==> /proc/2/cmdline <==

==> /proc/420/cmdline <==
/usr/bin/python3 -m http.server 
==> /proc/555/cmdline <==
/usr/sbin/dnsmasq 
@E
"
}

fn debian_proc_tick_2() -> &'static str {
    "\
@T 1002.00 100 4096
U 0 root
U 1000 alice
U 65534 nobody
P 0\t1 (systemd) S 0 1 1 0 -1 4194560 100 0 0 0 12 7 0 0 20 0 1 0 10 1048576 1024 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0
P 1000\t420 (foo (bar) baz) R 1 420 420 0 -1 4194304 50 0 0 0 250 100 0 0 20 0 1 0 5000 8388608 4096 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 1 0 0 0 0 0 0 0 0 0 0 0 0 0
P 1000\t555 (sleep) S 1 555 555 0 -1 4194304 10 0 0 0 90 10 0 0 20 0 1 0 9999 4194304 256 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0
@C
==> /proc/1/cmdline <==
/sbin/init
==> /proc/420/cmdline <==
/usr/bin/python3 -m http.server
==> /proc/555/cmdline <==
/bin/sleep 10
@E
"
}

fn arch_proc_tick() -> &'static str {
    "\
CTPROCPROBE 1
@T 54321.50 100 4096
U 0 root
U 999 systemd-journal
P 0\t1 (systemd) S 0 1 1 0 -1 4194560 0 0 0 0 50 25 0 0 20 0 1 0 1 16777216 2048 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0
P 1500\t314 (Web Content (1)) S 1 314 314 0 -1 4194304 0 0 0 0 100 50 0 0 20 0 8 0 8000 67108864 8192 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 2 0 0 0 0 0 0 0 0 0 0 0 0 0
@C
==> /proc/1/cmdline <==
/usr/lib/systemd/systemd --switched-root
@E
"
}

#[test]
fn parses_proc_header_and_rejects_invalid() {
    assert_eq!(parse_proc_header("CTPROCPROBE 1").unwrap(), 1);
    assert!(matches!(
        parse_proc_header("CTPROBE 1"),
        Err(ParseError::InvalidHeader(_))
    ));
    assert!(matches!(
        parse_proc_header("CTPROCPROBE"),
        Err(ParseError::InvalidHeader(_))
    ));
    assert!(matches!(
        parse_proc_tick("CTPROCPROBE\n@T 10.0\n@E\n"),
        Err(ParseError::InvalidHeader(_))
    ));
    assert!(matches!(
        parse_proc_header("CTPROCPROBE 99"),
        Err(ParseError::UnsupportedVersion(99))
    ));
}

#[test]
fn parses_debian_and_arch_fixtures_with_spaces_and_parens_in_comm() {
    let t1 = parse_proc_tick(debian_proc_tick_1()).expect("debian tick 1");
    assert!((t1.uptime_secs - 1000.0).abs() < 1e-6);
    assert_eq!(t1.processes.len(), 4);

    let kthreadd = &t1.processes[1];
    assert_eq!(kthreadd.pid, 2);
    assert_eq!(kthreadd.user, "root");
    assert_eq!(kthreadd.command, "[kthreadd]");

    let py = &t1.processes[2];
    assert_eq!(py.pid, 420);
    assert_eq!(py.ppid, 1);
    assert_eq!(py.uid, 1000);
    assert_eq!(py.user, "alice");
    assert_eq!(py.state, 'R');
    assert_eq!(py.cpu_ticks, 200);
    assert_eq!(py.mem_bytes, 4096 * 4096);
    assert_eq!(py.command, "/usr/bin/python3 -m http.server");

    let arch = parse_proc_tick(arch_proc_tick()).expect("arch tick");
    assert_eq!(arch.processes.len(), 2);
    let unmapped = &arch.processes[1];
    assert_eq!(unmapped.uid, 1500);
    assert_eq!(unmapped.user, "1500");
    assert_eq!(unmapped.command, "[Web Content (1)]");
}

#[test]
fn diff_handles_cpu_pct_exit_pid_reuse_and_reboot() {
    let t1 = parse_proc_tick(debian_proc_tick_1()).unwrap();
    let t2 = parse_proc_tick(debian_proc_tick_2()).unwrap();

    let samples = diff_processes(&t1, &t2);
    assert_eq!(samples.len(), 3);

    // PID 1: +4 ticks over 2.0s * 100 Hz = 2.0%
    let init = samples.iter().find(|p| p.pid == 1).unwrap();
    assert!((init.cpu_pct - 2.0).abs() < 1e-6);

    // PID 2 exited, so not in samples.
    assert!(samples.iter().all(|p| p.pid != 2));

    // PID 420: +150 ticks over 2.0s * 100 Hz = 75.0%
    let py = samples.iter().find(|p| p.pid == 420).unwrap();
    assert!((py.cpu_pct - 75.0).abs() < 1e-6);

    // PID 555 was reused (start_ticks 6000 -> 9999): cpu_pct must reset to 0.0%
    let reused = samples.iter().find(|p| p.pid == 555).unwrap();
    assert!((reused.cpu_pct - 0.0).abs() < 1e-6);
    assert_eq!(reused.user, "alice");

    // Reboot / negative dt: all cpu_pct must be 0.0%
    let reboot_samples = diff_processes(&t2, &t1);
    assert!(reboot_samples.iter().all(|p| p.cpu_pct == 0.0));
}

#[test]
fn proc_probe_script_passes_shell_syntax_checks() {
    use std::io::Write;
    use std::process::{Command, Stdio};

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
                .write_all(PROC_PROBE_SCRIPT.as_bytes())
                .expect("write proc_probe.sh");
        }
        let status = child.wait().expect("wait shell");
        assert!(status.success(), "{shell} -n failed on proc_probe.sh");
    }
}

#[test]
fn proc_probe_script_executes_against_local_proc_and_parses() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let mut child = Command::new("sh")
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn sh");

    {
        let mut stdin = child.stdin.take().expect("stdin");
        stdin
            .write_all(b"CT_INTERVAL=1\n")
            .and_then(|()| stdin.write_all(PROC_PROBE_SCRIPT.as_bytes()))
            .expect("write script");
    }

    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut header = String::new();
    reader.read_line(&mut header).expect("read header");
    assert_eq!(parse_proc_header(&header).expect("valid proc header"), 1);

    let mut tick_buf = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read tick line");
        assert!(n > 0, "unexpected EOF before @E");
        tick_buf.push_str(&line);
        if line.trim_end_matches(['\r', '\n']) == "@E" {
            break;
        }
    }

    let _ = child.kill();
    let _ = child.wait();

    let tick = parse_proc_tick(&tick_buf).expect("parse live proc tick");
    assert!(tick.uptime_secs > 0.0);
    assert!(
        !tick.processes.is_empty(),
        "expected at least one process from /proc"
    );
    assert!(
        tick.processes.iter().any(|p| !p.command.is_empty()),
        "expected non-empty commands"
    );
}

#[test]
fn parses_cgroup_v2_lines_into_process_sample() {
    use ct_proto::CgroupId;

    let tick_with_cgroups = "\
CTPROCPROBE 1
@T 1000.00 100 4096
U 0 root
U 1000 alice
P 0\t1 (systemd) S 0 1 1 0 -1 4194560 100 0 0 0 10 5 0 0 20 0 1 0 10 1048576 1024 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0
G 1\t/init.scope
P 1000\t420 (worker) R 1 420 420 0 -1 4194304 50 0 0 0 150 50 0 0 20 0 1 0 5000 8388608 4096 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 1 0 0 0 0 0 0 0 0 0 0 0 0 0
G 420\t/lxc.payload.app-01/system.slice/worker.service
@C
==> /proc/1/cmdline <==
/sbin/init
==> /proc/420/cmdline <==
/usr/bin/worker
@E
";
    let t1 = parse_proc_tick(tick_with_cgroups).expect("parse tick with G lines");
    assert_eq!(t1.processes[0].cgroup, Some(CgroupId::new("/init.scope")));
    assert_eq!(
        t1.processes[1].cgroup,
        Some(CgroupId::new(
            "/lxc.payload.app-01/system.slice/worker.service"
        ))
    );

    let samples = diff_processes(&t1, &t1);
    let worker = samples.iter().find(|p| p.pid == 420).unwrap();
    assert_eq!(
        worker.cgroup,
        Some(CgroupId::new(
            "/lxc.payload.app-01/system.slice/worker.service"
        ))
    );
}

#[test]
fn diff_handles_comm_with_spaces_parens_and_fractional_dt() {
    let a = "\
CTPROCPROBE 1
@T 100.00 100 4096
U 1000 alice
P 1000\t77 (my (odd) job) R 1 77 77 0 -1 4194304 0 0 0 0 100 20 0 0 20 0 1 0 500 8388608 4096 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 1 0 0 0 0 0 0 0 0 0 0 0 0 0
@C
@E
";
    let b = a
        .replace("@T 100.00", "@T 100.50")
        .replace(" 100 20 0 0 20", " 130 30 0 0 20");
    let t1 = parse_proc_tick(a).unwrap();
    let t2 = parse_proc_tick(&b).unwrap();
    let p = &diff_processes(&t1, &t2)[0];
    assert_eq!(p.command, "[my (odd) job]");
    // +40 ticks over 0.5s * 100 Hz = 80%
    assert!((p.cpu_pct - 80.0).abs() < 1e-6, "got {}", p.cpu_pct);
}

#[test]
fn proc_probe_yields_cpu_delta_quickly_even_with_long_interval() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut busy = Command::new("sh")
        .args(["-c", "while :; do :; done"])
        .spawn()
        .expect("spawn busy loop");
    let busy_pid = busy.id();

    let mut child = Command::new("sh")
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn sh");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        stdin
            .write_all(b"CT_INTERVAL=30\n")
            .and_then(|()| stdin.write_all(PROC_PROBE_SCRIPT.as_bytes()))
            .expect("write script");
    }
    let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
    let started = Instant::now();
    let mut header = String::new();
    reader.read_line(&mut header).expect("header");

    let mut ticks = Vec::new();
    let mut buf = String::new();
    let mut line = String::new();
    while ticks.len() < 2 {
        line.clear();
        assert!(reader.read_line(&mut line).expect("read") > 0, "EOF");
        buf.push_str(&line);
        if line.trim_end() == "@E" {
            ticks.push(parse_proc_tick(&buf).expect("parse tick"));
            buf.clear();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = busy.kill();
    let _ = busy.wait();

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "second tick must not wait for the full interval"
    );
    let samples = diff_processes(&ticks[0], &ticks[1]);
    let p = samples
        .iter()
        .find(|p| p.pid == busy_pid)
        .expect("busy process present");
    assert!(p.cpu_pct > 20.0, "busy loop cpu_pct = {}", p.cpu_pct);
}
