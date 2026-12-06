//! No string from any source may put control or bidi characters into the screen buffer (#0014).

use ct_proto::{
    AgentRelease, CgroupId, CgroupKind, CgroupNet, CgroupSample, CpuSample, DiskSample, DownReason,
    MemSample, NetIfaceSample, NodeEvent, NodeId, NodeSample, NodeState, ProcessSample, Tier,
};
use ct_tui::{
    render, ConfigNodeEntry, ConfigSnapshot, ConfigTier, ConfigUiState, SshSuggestionItem, Theme,
    TuiState,
};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::Terminal;

/// ESC, C1 CSI, right-to-left override, isolate, BEL, CR LF, tab and DEL.
const EVIL: &str = "q\u{1b}\u{9b}\u{202e}\u{2066}\u{7}\r\n\t\u{7f}";

/// Every string of the fixture is a tag followed by `suffix`.
fn tagged(tag: &str, suffix: &str) -> String {
    format!("{tag}{suffix}")
}

fn forbidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn sample(suffix: &str) -> NodeSample {
    let evil = |tag| tagged(tag, suffix);
    NodeSample {
        timestamp_ms: 1,
        uptime_secs: 100.0,
        interval_secs: 2.0,
        rebooted: false,
        cpu: Some(CpuSample {
            total_pct: 10.0,
            user_pct: 5.0,
            system_pct: 5.0,
            iowait_pct: 0.0,
            modes: ct_proto::CpuModes::default(),
            cores: Vec::new(),
        }),
        mem: Some(MemSample {
            total_bytes: 8,
            used_bytes: 4,
            available_bytes: 4,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
        }),
        loadavg: None,
        net: vec![NetIfaceSample {
            name: evil("if"),
            rx_bytes_per_sec: 1000.0,
            tx_bytes_per_sec: 1000.0,
            rx_packets_per_sec: 1.0,
            tx_packets_per_sec: 1.0,
            rx_errs_per_sec: 0.0,
            tx_errs_per_sec: 0.0,
        }],
        disks: vec![DiskSample {
            name: evil("sd"),
            read_bytes_per_sec: 1000.0,
            write_bytes_per_sec: 1000.0,
            reads_per_sec: 1.0,
            writes_per_sec: 1.0,
            util_pct: 50.0,
        }],
        kernel: Some(evil("kr")),
    }
}

/// Delivers the scan results; applied again after switching to a view that scans.
fn scans(st: &mut TuiState, suffix: &str) {
    let evil = |tag| tagged(tag, suffix);
    let up = NodeId::new(evil("na"));
    st.apply_event(NodeEvent::Processes {
        node: up.clone(),
        processes: vec![ProcessSample {
            pid: 42,
            ppid: 0,
            uid: 0,
            user: evil("us"),
            cpu_pct: 50.0,
            mem_bytes: 1024,
            state: '\u{1b}',
            command: evil("cm"),
            cgroup: Some(CgroupId::new(evil("/cg"))),
        }],
        omitted: 0,
    });
    st.apply_event(NodeEvent::Cgroups {
        node: up,
        cgroups: vec![CgroupSample {
            id: CgroupId::new(evil("/cg")),
            kind: CgroupKind::Docker,
            name: evil("ct"),
            runtime_id: Some(evil("rt")),
            parent: None,
            cpu_pct: 50.0,
            mem_bytes: 1024,
            mem_anon_bytes: 512,
            mem_file_bytes: 256,
            io_read_bytes_per_sec: 1.0,
            io_write_bytes_per_sec: 1.0,
            pids: 1,
            net: CgroupNet::Isolated {
                rx_bytes_per_sec: 1.0,
                tx_bytes_per_sec: 1.0,
                ifaces: sample(suffix).net,
            },
        }],
        omitted: 0,
        no_rates: vec![],
    });
}

fn state(suffix: &str) -> TuiState {
    let evil = |tag| tagged(tag, suffix);
    let up = NodeId::new(evil("na"));
    let down = NodeId::new("node-b");
    let mut st = TuiState::new(vec![up.clone(), down.clone()], Theme::btop_default());
    st.truecolor = true;
    st.set_chart_width(180);
    st.apply_event(NodeEvent::StateChanged {
        node: up.clone(),
        state: NodeState::Up { tier: Tier::Tier1 },
    });
    st.apply_event(NodeEvent::StateChanged {
        node: down,
        state: NodeState::Down {
            reason: DownReason::ProbeError(evil("er")),
            retry_at_ms: 0,
        },
    });
    st.apply_event(NodeEvent::Sample {
        node: up.clone(),
        sample: sample(suffix),
    });
    st.apply_event(NodeEvent::AgentConnected {
        node: up.clone(),
        agent: AgentRelease {
            version: evil("av"),
            proto: 1,
        },
    });
    scans(&mut st, suffix);
    st.config_ui = ConfigUiState::new(
        ConfigSnapshot {
            nodes: vec![ConfigNodeEntry {
                name: evil("cn"),
                host: evil("ho"),
                enabled: true,
                interval_secs: None,
                tier: ConfigTier::Auto,
                color: None,
            }],
            ..ConfigSnapshot::default()
        },
        vec![SshSuggestionItem {
            host: evil("sg"),
            source_label: evil("sl"),
        }],
        0,
    );
    st.config_ui.status_message = Some((evil("st"), true));
    st
}

/// Renders, checks every cell and returns the screen text.
fn screen(view: &str, st: &TuiState, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    term.draw(|f| render(f, st)).expect("draw");
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            let symbol = buf[(x, y)].symbol();
            assert!(
                !symbol.chars().any(forbidden),
                "{view} {w}x{h}: cell ({x},{y}) holds {symbol:?}"
            );
            out.push_str(symbol);
        }
        out.push('\n');
    }
    out
}

/// Checks that the view really showed the hostile strings, with the controls replaced.
fn check(view: &str, st: &TuiState, tags: &[&str]) {
    for (w, h) in [(220, 50), (100, 30), (40, 4)] {
        let text = screen(view, st, w, h);
        if w == 220 {
            for tag in tags {
                assert!(
                    text.contains(&format!("{tag}q\u{fffd}")),
                    "{view}: {tag} not shown\n{text}"
                );
            }
        }
    }
}

#[test]
fn no_view_puts_control_characters_into_the_buffer() {
    visit_views(EVIL, check);
}

/// A tab is a space in every view, so columns and truncation are those of a space (#0017).
#[test]
fn a_tab_renders_exactly_like_a_space() {
    // Short enough to be shown in full, and long enough to be cut.
    for tail in ["end".to_owned(), "end\targ".repeat(40)] {
        let screens = |separator: &str| {
            let mut screens = Vec::new();
            let suffix = format!("q\t{tail}").replace('\t', separator);
            visit_views(&suffix, |view, st, tags| {
                for (w, h) in [(220, 50), (100, 30), (40, 4)] {
                    let text = screen(view, st, w, h);
                    screens.push((view.to_owned(), w, tags.to_vec(), text));
                }
            });
            screens
        };
        let spaced = screens(" ");
        for (view, w, tags, text) in &spaced {
            if *w == 220 && tail == "end" {
                for tag in tags {
                    assert!(text.contains(&format!("{tag}q ")), "{view}: {tag}\n{text}");
                }
            }
        }
        for (tabbed, spaced) in screens("\t").iter().zip(&spaced) {
            assert_eq!(tabbed.3, spaced.3, "{} at width {}", spaced.0, spaced.1);
        }
    }
}

/// Hands every view of the fixture, with the tags it shows, to `visit`.
fn visit_views(suffix: &str, mut visit: impl FnMut(&str, &TuiState, &[&'static str])) {
    let mut st = state(suffix);
    visit("overview", &st, &["na", "er"]);

    st.select_tab(1);
    visit("node", &st, &["kr", "sd"]);

    st.toggle_processes();
    scans(&mut st, suffix);
    visit("processes", &st, &["us", "cm"]);
    st.toggle_proc_tree();
    visit("tree", &st, &["cm"]);

    st.select_tab(st.containers_tab_index());
    scans(&mut st, suffix);
    visit("containers", &st, &["ct"]);
    st.handle_key(KeyEvent::from(KeyCode::Enter));
    visit("containers drill-down", &st, &["cm"]);

    st.select_tab(st.config_tab_index());
    visit("config", &st, &["cn", "ho", "st"]);
    st.handle_key(KeyEvent::from(KeyCode::Char('a')));
    visit("config add node", &st, &["sg"]);

    st.select_tab(0);
    st.toggle_help();
    visit("help", &st, &[]);
}
