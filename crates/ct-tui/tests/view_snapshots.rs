//! Text snapshots of every view, rendered from deterministic fixtures (no `/proc`, no clock).
//!
//! Review changes with `cargo insta review` (see `docs/testing.md`).

#![allow(clippy::similar_names, clippy::too_many_arguments)]

use ct_proto::{
    AgentRelease, CgroupId, CgroupKind, CgroupNet, CgroupSample, CoreSample, CpuModes, CpuSample,
    DiskSample, DownReason, LoadAvg, MemSample, NetIfaceSample, NodeEvent, NodeId, NodeSample,
    NodeState, ProcessSample, Tier, PROTOCOL_VERSION,
};
use ct_tui::{render, Theme, TuiState};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

const SIZES: [(u16, u16); 2] = [(190, 43), (100, 30)];
const T0_MS: u64 = 1_700_000_000_000;
const GIB: u64 = 1024 * 1024 * 1024;

/// Deterministic wave in `0.0..=100.0`.
fn wave(seed: u32, tick: u32) -> f64 {
    let x = (seed * 37 + tick * 11) % 100;
    let tri = if x < 50 { x * 2 } else { (99 - x) * 2 };
    f64::from(tri).min(100.0)
}

fn node_sample(node: usize, tick: u32) -> NodeSample {
    let n = u32::try_from(node).unwrap_or(0);
    let core_count = if node == 0 { 12 } else { 4 };
    let cores: Vec<CoreSample> = (0..core_count)
        .map(|id| CoreSample {
            id,
            total_pct: wave(id + 7 * n, tick),
        })
        .collect();
    let total = cores.iter().map(|c| c.total_pct).sum::<f64>() / f64::from(core_count);
    NodeSample {
        timestamp_ms: T0_MS + u64::from(tick) * 2000,
        uptime_secs: 3.0 * 86_400.0
            + 4.0 * 3600.0
            + 125.0 * f64::from(n + 1)
            + f64::from(tick) * 2.0,
        interval_secs: 2.0,
        rebooted: false,
        cpu: Some(CpuSample {
            total_pct: total,
            user_pct: total * 0.6,
            system_pct: total * 0.3,
            iowait_pct: total * 0.05,
            modes: CpuModes {
                user: total * 0.5,
                nice: total * 0.05 * wave(1 + n, tick) / 50.0,
                system: total * 0.25,
                iowait: total * 0.1 * wave(2 + n, tick) / 50.0,
                irq: total * 0.04,
                steal: total * 0.02 * wave(4 + n, tick) / 50.0,
            },
            cores,
        }),
        mem: Some(MemSample {
            total_bytes: if node == 0 { 64 * GIB } else { 16 * GIB },
            used_bytes: if node == 0 {
                23 * GIB + GIB / 3
            } else {
                14 * GIB
            },
            available_bytes: 8 * GIB,
            swap_total_bytes: if node == 0 { 8 * GIB } else { 0 },
            swap_used_bytes: if node == 0 { GIB / 2 } else { 0 },
        }),
        loadavg: Some(LoadAvg {
            one: 1.25 + f64::from(n),
            five: 0.9,
            fifteen: 0.5,
        }),
        net: vec![NetIfaceSample {
            name: "eth0".to_owned(),
            rx_bytes_per_sec: 1_500_000.0 * wave(3 + n, tick) / 50.0,
            tx_bytes_per_sec: 300_000.0 * wave(9 + n, tick) / 50.0,
            rx_packets_per_sec: 1000.0,
            tx_packets_per_sec: 500.0,
            rx_errs_per_sec: 0.0,
            tx_errs_per_sec: 0.0,
        }],
        disks: vec![
            DiskSample {
                name: "nvme0n1".to_owned(),
                read_bytes_per_sec: 25_000_000.0 * wave(5 + n, tick) / 100.0,
                write_bytes_per_sec: 4_000_000.0,
                reads_per_sec: 100.0,
                writes_per_sec: 50.0,
                util_pct: wave(5 + n, tick) * 0.6,
            },
            DiskSample {
                name: "sda".to_owned(),
                read_bytes_per_sec: 0.0,
                write_bytes_per_sec: 120_000.0,
                reads_per_sec: 0.0,
                writes_per_sec: 10.0,
                util_pct: 3.0,
            },
            DiskSample {
                name: "sda1".to_owned(),
                read_bytes_per_sec: 0.0,
                write_bytes_per_sec: 120_000.0,
                reads_per_sec: 0.0,
                writes_per_sec: 10.0,
                util_pct: 3.0,
            },
        ],
        kernel: Some("6.12.0-fixture".to_owned()),
    }
}

fn proc(
    pid: u32,
    ppid: u32,
    user: &str,
    cpu: f64,
    mem_mib: u64,
    state: char,
    cmd: &str,
) -> ProcessSample {
    ProcessSample {
        pid,
        ppid,
        uid: 0,
        user: user.to_owned(),
        cpu_pct: cpu,
        mem_bytes: mem_mib * 1024 * 1024,
        state,
        command: cmd.to_owned(),
        cgroup: None,
    }
}

fn node_processes(node: usize) -> Vec<ProcessSample> {
    let scale = if node == 0 { 1.0 } else { 0.5 };
    vec![
        proc(1, 0, "root", 0.1, 12, 'S', "/sbin/init splash"),
        proc(2, 0, "root", 0.0, 0, 'S', "[kthreadd]"),
        proc(3, 2, "root", 0.0, 0, 'I', "[rcu_gp]"),
        proc(310, 1, "root", 0.3, 48, 'S', "/usr/lib/systemd/systemd-journald"),
        proc(642, 1, "root", 1.2, 96, 'S', "/usr/bin/dockerd -H fd:// --containerd=/run/containerd/containerd.sock --log-level=info"),
        proc(901, 1, "alice", 187.5 * scale, 2048, 'R', "/usr/bin/python3 /srv/app/worker.py --queue=default --concurrency=8 --max-tasks-per-child=1000 --loglevel=INFO"),
        proc(902, 901, "alice", 62.0 * scale, 512, 'R', "python3 worker child 1"),
        proc(903, 901, "alice", 12.4 * scale, 640, 'S', "python3 worker child 2"),
        proc(1200, 1, "postgres", 8.8, 1536, 'S', "postgres: main process"),
        proc(1201, 1200, "postgres", 2.1, 300, 'S', "postgres: checkpointer"),
        proc(2210, 1, "bob", 0.0, 6, 'S', "-bash"),
        proc(2300, 2210, "bob", 99.9, 1, 'R', "yes"),
    ]
}

fn container(
    id: &str,
    kind: CgroupKind,
    name: &str,
    parent: Option<&str>,
    cpu: f64,
    mem_mib: u64,
    io: (f64, f64),
    pids: u64,
    net: CgroupNet,
) -> CgroupSample {
    CgroupSample {
        id: CgroupId::new(id),
        kind,
        name: name.to_owned(),
        runtime_id: None,
        parent: parent.map(CgroupId::new),
        cpu_pct: cpu,
        mem_bytes: mem_mib * 1024 * 1024,
        mem_anon_bytes: mem_mib * 512 * 1024,
        mem_file_bytes: mem_mib * 256 * 1024,
        io_read_bytes_per_sec: io.0,
        io_write_bytes_per_sec: io.1,
        pids,
        net,
    }
}

fn node_cgroups(tick: u32) -> Vec<CgroupSample> {
    let f = 1.0 + f64::from(tick);
    vec![
        container(
            "/lxc.payload.web-01",
            CgroupKind::IncusLxc,
            "web-01",
            None,
            15.0 * f,
            256,
            (1024.0, 2_621_440.0),
            24,
            CgroupNet::Isolated {
                rx_bytes_per_sec: 4096.0,
                tx_bytes_per_sec: 2_097_152.0,
                ifaces: Vec::new(),
            },
        ),
        container(
            "/lxc.payload.web-01/docker/abc123def456",
            CgroupKind::Docker,
            "api-proxy-with-a-rather-long-container-name-that-needs-cutting",
            Some("/lxc.payload.web-01"),
            5.0 * f,
            64,
            (0.0, 512.0),
            8,
            CgroupNet::Unreadable,
        ),
        container(
            "/system.slice/ssh.service",
            CgroupKind::SystemdUnit,
            "ssh.service",
            None,
            0.5,
            8,
            (0.0, 0.0),
            3,
            CgroupNet::Host,
        ),
    ]
}

const SNAPSHOT_VERSION: &str = "0000.00.0";

fn state(node_count: usize, theme: Theme) -> TuiState {
    let ids: Vec<NodeId> = [
        "node-a", "node-b", "node-c", "node-d", "node-e", "node-f", "node-g", "node-h",
    ]
    .iter()
    .take(node_count)
    .map(|n| NodeId::new(*n))
    .collect();
    let mut st = TuiState::new(ids.clone(), theme);
    SNAPSHOT_VERSION.clone_into(&mut st.version);
    st.truecolor = true;
    st.set_chart_width(180);
    for (i, id) in ids.iter().enumerate() {
        st.apply_event(NodeEvent::StateChanged {
            node: id.clone(),
            state: NodeState::Up { tier: Tier::Tier0 },
        });
        for tick in 0..400 {
            st.apply_event(NodeEvent::Sample {
                node: id.clone(),
                sample: node_sample(i, tick),
            });
        }
        st.apply_event(NodeEvent::Processes {
            node: id.clone(),
            processes: node_processes(i),
            omitted: 0,
        });
        for tick in 0..3 {
            st.apply_event(NodeEvent::Cgroups {
                node: id.clone(),
                cgroups: node_cgroups(tick),
                omitted: 0,
                no_rates: vec![],
            });
        }
    }
    st
}

fn render_text(st: &TuiState, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    term.draw(|f| render(f, st)).expect("draw");
    let buf = term.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..h {
        let mut line = String::new();
        for x in 0..w {
            line.push_str(buf[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    // The release number would churn every snapshot.
    out.replace(SNAPSHOT_VERSION, "X.Y.Z")
}

fn snap(name: &str, st: &TuiState, w: u16, h: u16) {
    let text = render_text(st, w, h);
    insta::with_settings!({ snapshot_suffix => format!("{w}x{h}"), omit_expression => true }, {
        insta::assert_snapshot!(name, text);
    });
}

fn view_overview(st: &mut TuiState) {
    st.select_tab(0);
}

fn view_node(st: &mut TuiState) {
    st.select_tab(1);
}

fn view_processes(st: &mut TuiState) {
    st.select_tab(0);
    st.toggle_processes();
}

fn view_tree(st: &mut TuiState) {
    view_processes(st);
    st.toggle_proc_tree();
}

fn view_containers(st: &mut TuiState) {
    st.select_tab(st.containers_tab_index());
}

fn view_config(st: &mut TuiState) {
    st.select_tab(st.config_tab_index());
}

fn view_help(st: &mut TuiState) {
    st.select_tab(0);
    st.toggle_help();
}

fn all_sizes(prefix: &str, nodes: usize, view: fn(&mut TuiState)) {
    for (w, h) in SIZES {
        let mut st = state(nodes, Theme::btop_default());
        view(&mut st);
        snap(&format!("{prefix}_{nodes}n"), &st, w, h);
    }
}

#[test]
fn snapshots_overview() {
    for n in [1, 2] {
        all_sizes("overview", n, view_overview);
    }
}

#[test]
fn snapshots_node_tab() {
    for n in [1, 2] {
        all_sizes("node_tab", n, view_node);
    }
}

/// A node whose CPU time moves through user-heavy, system-heavy, iowait-heavy and
/// steal/irq-heavy phases, so the mode stacking is visible in the text snapshot.
fn mode_phase_state(legacy: bool) -> TuiState {
    let id = NodeId::new("node-a");
    let mut st = TuiState::new(vec![id.clone()], Theme::btop_default());
    SNAPSHOT_VERSION.clone_into(&mut st.version);
    st.truecolor = true;
    st.set_chart_width(180);
    st.apply_event(NodeEvent::StateChanged {
        node: id.clone(),
        state: NodeState::Up { tier: Tier::Tier0 },
    });
    for tick in 0..400u32 {
        let mut s = node_sample(0, tick);
        let (user, nice, system, iowait, irq, steal) = match (tick / 25) % 4 {
            0 => (30.0, 5.0, 5.0, 0.0, 1.0, 0.0),
            1 => (15.0, 0.0, 35.0, 5.0, 8.0, 0.0),
            2 => (5.0, 0.0, 5.0, 25.0, 2.0, 0.0),
            _ => (20.0, 10.0, 15.0, 5.0, 20.0, 25.0),
        };
        let cpu = s.cpu.as_mut().expect("cpu");
        cpu.modes = CpuModes {
            user,
            nice,
            system,
            iowait,
            irq,
            steal,
        };
        if legacy {
            // What an older agent sends: only the coarse fields.
            cpu.user_pct = user + nice;
            cpu.system_pct = system + irq;
            cpu.iowait_pct = iowait;
            cpu.modes = CpuModes::default();
        }
        cpu.total_pct = user + nice + system + irq + steal;
        st.apply_event(NodeEvent::Sample {
            node: id.clone(),
            sample: s,
        });
    }
    st.select_tab(1);
    st
}

#[test]
fn snapshots_cpu_mode_chart() {
    for (w, h) in SIZES {
        snap("cpu_mode_chart", &mode_phase_state(false), w, h);
    }
}

#[test]
fn snapshots_cpu_mode_chart_legacy_agent() {
    for (w, h) in SIZES {
        snap("cpu_mode_chart_legacy", &mode_phase_state(true), w, h);
    }
}

#[test]
fn snapshots_processes() {
    for n in [1, 2] {
        all_sizes("processes", n, view_processes);
    }
}

#[test]
fn snapshots_tree() {
    for n in [1, 2] {
        all_sizes("tree", n, view_tree);
    }
}

#[test]
fn snapshots_containers() {
    for n in [1, 2] {
        all_sizes("containers", n, view_containers);
    }
}

#[test]
fn snapshots_config() {
    for n in [1, 2] {
        all_sizes("config", n, view_config);
    }
}

#[test]
fn snapshots_help() {
    for n in [1, 2] {
        all_sizes("help", n, view_help);
    }
}

#[test]
fn node_states_read_the_same_in_overview_and_node_tab() {
    for (w, h) in SIZES {
        let mut st = state(2, Theme::btop_default());
        st.apply_event(NodeEvent::StateChanged {
            node: NodeId::new("node-b"),
            state: NodeState::Down {
                reason: DownReason::AuthFailed,
                retry_at_ms: 0,
            },
        });
        st.select_tab(0);
        let overview = render_text(&st, w, h);
        snap("states_overview", &st, w, h);
        st.select_tab(1);
        let node_a = render_text(&st, w, h);
        snap("states_node_a_tab", &st, w, h);
        assert!(overview.contains("UP (Tier0)") && node_a.contains("UP (Tier0)"));
        assert!(overview.contains("DOWN: auth failed"));
    }
}

#[test]
fn footer_hints_follow_the_active_view() {
    let mut st = state(2, Theme::btop_default());
    let footer = |st: &TuiState| {
        let text = render_text(st, 190, 43);
        text.lines().last().unwrap_or_default().to_owned()
    };
    view_overview(&mut st);
    assert!(footer(&st).contains("p procs"));
    view_processes(&mut st);
    assert!(footer(&st).contains("p dash") && !footer(&st).contains("p procs"));
    view_containers(&mut st);
    assert!(footer(&st).contains("t theme"));
}

#[test]
fn rates_always_carry_per_second_and_percentages_one_decimal() {
    let mut st = state(2, Theme::btop_default());
    view_containers(&mut st);
    let text = render_text(&st, 190, 43);
    for line in text.lines().filter(|l| l.contains("web-01")) {
        assert!(line.contains("MiB/s"), "IO/NET rates need /s: {line}");
    }
    view_overview(&mut st);
    let text = render_text(&st, 190, 43);
    assert!(!text.contains(" 20%"), "no zero-decimal percentages");
    assert!(text.contains("20.0%"));
}

#[test]
fn snapshots_agents() {
    for (w, h) in SIZES {
        // node-a runs the client's release, node-b an older one.
        let mut st = state(2, Theme::btop_default());
        // Not SNAPSHOT_VERSION: replacing it in the text would shift the columns.
        "2.0.0".clone_into(&mut st.version);
        for (id, version) in [("node-a", "2.0.0"), ("node-b", "1.9.0")] {
            let node = NodeId::new(id);
            st.apply_event(NodeEvent::AgentConnected {
                node: node.clone(),
                agent: AgentRelease {
                    version: version.to_owned(),
                    proto: PROTOCOL_VERSION,
                },
            });
            st.apply_event(NodeEvent::StateChanged {
                node,
                state: NodeState::Up { tier: Tier::Tier1 },
            });
        }
        st.select_tab(0);
        snap("agents_overview", &st, w, h);
        st.select_tab(1);
        snap("agents_node_a_tab", &st, w, h);
        st.select_tab(2);
        snap("agents_node_b_tab", &st, w, h);
    }
}

#[test]
fn snapshots_containers_no_rates() {
    let mut st = state(1, Theme::btop_default());
    let mut cgs = node_cgroups(2);
    // Flag the Docker isolated container (index 1) and systemd unit (index 2) as having no rates.
    for idx in [1usize, 2] {
        cgs[idx].cpu_pct = 0.0;
        cgs[idx].io_read_bytes_per_sec = 0.0;
        cgs[idx].io_write_bytes_per_sec = 0.0;
        if let CgroupNet::Isolated {
            rx_bytes_per_sec,
            tx_bytes_per_sec,
            ..
        } = &mut cgs[idx].net
        {
            *rx_bytes_per_sec = 0.0;
            *tx_bytes_per_sec = 0.0;
        }
    }
    st.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups: cgs,
        omitted: 5,
        no_rates: vec![1, 2],
    });
    view_containers(&mut st);
    snap("containers_no_rates", &st, 100, 30);
}

#[test]
fn snapshots_net_per_node() {
    all_sizes("net_per_node", 2, |st| {
        view_overview(st);
        st.toggle_net_mode();
    });
}

#[test]
fn snapshots_net_per_node_compact_and_overflow() {
    let mut compact = state(4, Theme::btop_default());
    view_overview(&mut compact);
    compact.toggle_net_mode();
    snap("net_per_node_compact_4n", &compact, 100, 30);

    let mut overflow = state(6, Theme::btop_default());
    view_overview(&mut overflow);
    overflow.toggle_net_mode();
    snap("net_per_node_overflow_6n", &overflow, 100, 30);
}

#[test]
fn snapshots_cpu_normalized() {
    let mut st = state(2, Theme::btop_default());
    view_overview(&mut st);
    st.toggle_cpu_mode();
    snap("cpu_normalized_2n", &st, 100, 30);
}

#[test]
fn snapshots_cpu_normalized_overflow() {
    let mut st = state(8, Theme::btop_default());
    view_overview(&mut st);
    st.toggle_cpu_mode();
    snap("cpu_normalized_overflow_8n", &st, 100, 30);
}
