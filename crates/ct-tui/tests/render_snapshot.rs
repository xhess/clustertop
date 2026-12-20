//! Snapshot and unit tests for the `ct-tui` theming engine and multi-node renderer.

use std::collections::VecDeque;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ct_proto::{
    CoreSample, CpuModes, CpuSample, DiskSample, DownReason, LoadAvg, MemSample, NetIfaceSample,
    NodeEvent, NodeId, NodeSample, NodeState, Tier,
};
use ct_tui::{
    aggregate_net_stats, is_whole_disk, okabe_ito_color, render, CpuViewMode, NetChartWidget,
    Theme, ThemeColor, TuiState, OKABE_ITO_PALETTE,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;
use ratatui::Terminal;

fn synthetic_sample() -> NodeSample {
    NodeSample {
        timestamp_ms: 0,
        uptime_secs: 3725.0,
        interval_secs: 2.0,
        rebooted: false,
        cpu: Some(CpuSample {
            total_pct: 42.5,
            user_pct: 28.0,
            system_pct: 12.0,
            iowait_pct: 2.5,
            modes: CpuModes::default(),
            cores: vec![
                CoreSample {
                    id: 0,
                    total_pct: 15.0,
                },
                CoreSample {
                    id: 1,
                    total_pct: 55.0,
                },
                CoreSample {
                    id: 2,
                    total_pct: 80.0,
                },
                CoreSample {
                    id: 3,
                    total_pct: 20.0,
                },
            ],
        }),
        mem: Some(MemSample {
            total_bytes: 16 * 1024 * 1024 * 1024,
            used_bytes: 6 * 1024 * 1024 * 1024,
            available_bytes: 10 * 1024 * 1024 * 1024,
            swap_total_bytes: 4 * 1024 * 1024 * 1024,
            swap_used_bytes: 512 * 1024 * 1024,
        }),
        loadavg: Some(LoadAvg {
            one: 0.75,
            five: 0.50,
            fifteen: 0.35,
        }),
        net: vec![NetIfaceSample {
            name: "eth0".to_owned(),
            rx_bytes_per_sec: 1024.0,
            tx_bytes_per_sec: 512.0,
            rx_packets_per_sec: 10.0,
            tx_packets_per_sec: 5.0,
            rx_errs_per_sec: 0.0,
            tx_errs_per_sec: 0.0,
        }],
        disks: vec![DiskSample {
            name: "sda".to_owned(),
            read_bytes_per_sec: 4096.0,
            write_bytes_per_sec: 8192.0,
            reads_per_sec: 2.0,
            writes_per_sec: 4.0,
            util_pct: 1.5,
        }],
        kernel: Some("6.12.0-amd64".to_owned()),
    }
}

fn buffer_to_string(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn render_to_string(state: &TuiState, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create TestBackend terminal");
    terminal
        .draw(|frame| render(frame, state))
        .expect("draw frame");
    buffer_to_string(terminal.backend().buffer())
}

#[test]
fn theme_gradient_interpolates_and_clamps() {
    let mut theme = Theme::btop_default();
    theme.grad_low = ThemeColor::new(0, 200, 0);
    theme.grad_mid = ThemeColor::new(200, 200, 0);
    theme.grad_high = ThemeColor::new(200, 0, 0);

    assert_eq!(theme.gradient(0.0), Color::Rgb(0, 200, 0));
    assert_eq!(theme.gradient(25.0), Color::Rgb(100, 200, 0));
    assert_eq!(theme.gradient(50.0), Color::Rgb(200, 200, 0));
    assert_eq!(theme.gradient(75.0), Color::Rgb(200, 100, 0));
    assert_eq!(theme.gradient(100.0), Color::Rgb(200, 0, 0));

    // Clamping and NaN safety
    assert_eq!(theme.gradient(-25.0), Color::Rgb(0, 200, 0));
    assert_eq!(theme.gradient(150.0), Color::Rgb(200, 0, 0));
    assert_eq!(theme.gradient(f64::NAN), Color::Rgb(0, 200, 0));
}

#[test]
fn builtin_themes_registry_and_cycling() {
    let all = Theme::all_builtins();
    assert_eq!(all.len(), 5);
    assert_eq!(Theme::builtin_names().len(), 5);

    for name in Theme::builtin_names() {
        let found = Theme::builtin(name).expect("builtin theme should exist");
        assert!(found.name.eq_ignore_ascii_case(name));
    }
    assert!(Theme::builtin("NO-SUCH-THEME").is_none());

    let t1 = Theme::next("btop-default");
    assert_eq!(t1.name, "nord");
    let t2 = Theme::next(&t1.name);
    assert_eq!(t2.name, "gruvbox");
    let t3 = Theme::next(&t2.name);
    assert_eq!(t3.name, "dracula");
    let t4 = Theme::next(&t3.name);
    assert_eq!(t4.name, "catppuccin-mocha");
    let t5 = Theme::next(&t4.name);
    assert_eq!(t5.name, "btop-default");
}

#[test]
fn custom_theme_json_round_trip() {
    let custom = Theme {
        name: "custom-ocean".to_owned(),
        ..Theme::nord()
    };
    let json = serde_json::to_string_pretty(&custom).expect("serialize custom theme");
    assert!(json.contains("#2e3440"));
    let back: Theme = serde_json::from_str(&json).expect("deserialize custom theme");
    assert_eq!(back, custom);

    assert!(ThemeColor::from_hex("2e3440").is_err());
    assert!(ThemeColor::from_hex("#zzzzzz").is_err());
}

#[test]
fn render_100x30_and_80x24_and_theme_switch() {
    let mut state = TuiState::new(vec![NodeId::new("node-a")], Theme::btop_default());
    state.apply_event(NodeEvent::StateChanged {
        node: NodeId::new("node-a"),
        state: NodeState::Up { tier: Tier::Tier0 },
    });
    for pct in [10.0, 22.5, 42.5] {
        let mut sample = synthetic_sample();
        if let Some(cpu) = &mut sample.cpu {
            cpu.total_pct = pct;
        }
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-a"),
            sample,
        });
    }

    for (w, h) in [(100, 30), (80, 24)] {
        let screen = render_to_string(&state, w, h);
        assert!(screen.contains('╭'), "expected top-left rounded border");
        assert!(screen.contains('╮'), "expected top-right rounded border");
        assert!(screen.contains('╰'), "expected bottom-left rounded border");
        assert!(screen.contains('╯'), "expected bottom-right rounded border");
        assert!(screen.contains("CPU"), "expected CPU panel title");
        assert!(screen.contains("Cores"), "expected Cores panel title");
        assert!(screen.contains("Memory"), "expected Memory panel title");
        assert!(screen.contains("node-a"), "expected node-a in header");
        assert!(screen.contains("UP (Tier0)"), "expected UP (Tier0) state");
        assert!(screen.contains("btop-default"), "expected theme name");
        assert!(screen.contains("42.5%"), "expected CPU total percentage");
        assert!(screen.contains("6.0GiB"), "expected RAM used");
    }

    // Pressing 't' cycles theme to nord
    state.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    assert_eq!(state.theme.name, "nord");
    let screen_after = render_to_string(&state, 80, 24);
    assert!(screen_after.contains("nord"));

    // Pressing 'q' sets should_quit
    state.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(state.should_quit);
}

#[test]
fn render_tiny_terminal_20x5_is_panic_free() {
    let mut state = TuiState::new(vec![NodeId::new("node-a")], Theme::btop_default());
    state.apply_event(NodeEvent::StateChanged {
        node: NodeId::new("node-a"),
        state: NodeState::Stale,
    });
    state.apply_event(NodeEvent::Sample {
        node: NodeId::new("node-a"),
        sample: synthetic_sample(),
    });

    let screen = render_to_string(&state, 20, 5);
    assert!(screen.contains("node-a"));

    // Even 0x0 and 1x1 must not panic
    let _ = render_to_string(&state, 0, 0);
    let _ = render_to_string(&state, 1, 1);
}

fn sample_with_cores(core_count: usize, total_pct: f64) -> NodeSample {
    let mut s = synthetic_sample();
    let cores = (0..core_count)
        .map(|i| CoreSample {
            id: u32::try_from(i).unwrap_or(0),
            total_pct,
        })
        .collect();
    s.cpu = Some(CpuSample {
        total_pct,
        user_pct: total_pct * 0.7,
        system_pct: total_pct * 0.3,
        iowait_pct: 0.0,
        modes: CpuModes::default(),
        cores,
    });
    s
}

fn render_to_buffer(state: &TuiState, width: u16, height: u16) -> Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create TestBackend terminal");
    terminal
        .draw(|frame| render(frame, state))
        .expect("draw frame");
    terminal.backend().buffer().clone()
}

fn has_braille(buf: &Buffer) -> bool {
    buf.content().iter().any(|cell| {
        cell.symbol()
            .chars()
            .any(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
    })
}

#[test]
fn ring_buffer_tracks_chart_width_times_two_on_resize() {
    let mut state = TuiState::new(
        vec![
            NodeId::new("node-a"),
            NodeId::new("node-b"),
            NodeId::new("node-a"), // duplicate should be ignored
        ],
        Theme::btop_default(),
    );
    assert_eq!(state.node_order.len(), 2);

    state.set_chart_width(10);
    assert_eq!(state.history_cap, 20);

    for i in 0..30 {
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-a"),
            sample: sample_with_cores(4, f64::from(i)),
        });
    }
    assert_eq!(state.nodes[&NodeId::new("node-a")].history.len(), 20);
    // Oldest kept sample should be 10.0 (samples 0..10 evicted).
    assert_eq!(
        state.nodes[&NodeId::new("node-a")]
            .history
            .front()
            .and_then(|s| s.cpu.as_ref())
            .map(|c| c.total_pct),
        Some(10.0)
    );

    // Shrinking chart_width trims existing ring buffers immediately.
    state.set_chart_width(4);
    assert_eq!(state.history_cap, 8);
    assert_eq!(state.nodes[&NodeId::new("node-a")].history.len(), 8);
    assert_eq!(
        state.nodes[&NodeId::new("node-a")]
            .history
            .front()
            .and_then(|s| s.cpu.as_ref())
            .map(|c| c.total_pct),
        Some(22.0)
    );
}

#[test]
fn multi_node_stacked_and_normalized_modes_and_c_toggle() {
    let nodes = vec![
        NodeId::new("node-a"),
        NodeId::new("node-b"),
        NodeId::new("node-c"),
    ];
    let mut state = TuiState::new(nodes.clone(), Theme::btop_default());
    state.truecolor = true;

    for node in &nodes {
        state.apply_event(NodeEvent::StateChanged {
            node: node.clone(),
            state: NodeState::Up { tier: Tier::Tier0 },
        });
    }

    // Feed 20 ticks for 4 + 4 + 8 = 16 total cores.
    // Give node-b a tiny 1% load to verify minimum 1-dot height visibility.
    for _ in 0..20 {
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-a"),
            sample: sample_with_cores(4, 75.0),
        });
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-b"),
            sample: sample_with_cores(4, 1.0),
        });
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-c"),
            sample: sample_with_cores(8, 50.0),
        });
    }

    assert_eq!(state.cpu_mode, CpuViewMode::StackedCores);
    let stacked_buf = render_to_buffer(&state, 100, 30);
    let stacked_str = buffer_to_string(&stacked_buf);
    assert!(stacked_str.contains("CPU [stacked]"));
    assert!(stacked_str.contains("16c"), "expected 16c Y-axis max");
    assert!(stacked_str.contains("0c"), "expected 0c Y-axis min");
    assert!(stacked_str.contains("node-a"));
    assert!(stacked_str.contains("node-b"));
    assert!(stacked_str.contains("node-c"));
    assert!(
        has_braille(&stacked_buf),
        "expected braille dots in stacked mode"
    );

    // Verify StackedCores uses the theme's height gradient on braille plot cells.
    let grad_low = state.theme.gradient_color(0.0, true);
    let is_braille_cell = |sym: &str| sym.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c));
    assert!(
        stacked_buf
            .content()
            .iter()
            .any(|cell| is_braille_cell(cell.symbol()) && cell.fg == grad_low),
        "expected theme low-gradient color {grad_low:?} on stacked braille plot cells"
    );
    assert!(OKABE_ITO_PALETTE.len() >= 8);

    // Toggle Net between sum and per-node with 'n' when Processes is not open.
    assert!(stacked_str.contains("Net [sum]"));
    state.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    assert_eq!(state.net_mode, ct_tui::NetViewMode::PerNode);
    let net_per_node_str = buffer_to_string(&render_to_buffer(&state, 100, 30));
    // 3 nodes at 100x30 (chart_h=5) uses compact 1-row/node mode.
    assert!(
        net_per_node_str.contains("Net [per-node · compact]"),
        "{net_per_node_str}"
    );
    state.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    assert_eq!(state.net_mode, ct_tui::NetViewMode::Sum);

    // Toggle to NormalizedPerNode with 'c'.
    state.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
    assert_eq!(state.cpu_mode, CpuViewMode::NormalizedPerNode);
    assert!(!state.should_quit);

    let norm_buf = render_to_buffer(&state, 100, 30);
    let norm_str = buffer_to_string(&norm_buf);
    assert!(norm_str.contains("CPU [normalized]"));
    assert!(
        has_braille(&norm_buf),
        "expected braille dots in normalized mode"
    );
    assert!(
        norm_buf
            .content()
            .iter()
            .any(|cell| is_braille_cell(cell.symbol()) && cell.fg == okabe_ito_color(1, true)),
        "expected node-b Okabe-Ito color on normalized braille cells"
    );

    // Alt-modified keys must not toggle mode, cycle theme, or quit.
    state.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT));
    assert_eq!(state.cpu_mode, CpuViewMode::NormalizedPerNode);
    state.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT));
    assert!(!state.should_quit);

    // Ctrl-C must still quit rather than toggling CPU mode.
    state.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(state.should_quit);
}

#[test]
fn min_one_dot_height_vs_zero_load_and_256_color_and_adversarial_samples() {
    let nodes = vec![NodeId::new("node-a"), NodeId::new("node-b")];
    let mut state = TuiState::new(nodes, Theme::btop_default());
    state.truecolor = false;

    // 0.0% load on both nodes -> zero braille dots rendered.
    for _ in 0..5 {
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-a"),
            sample: sample_with_cores(8, 0.0),
        });
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-b"),
            sample: sample_with_cores(8, 0.0),
        });
    }
    let zero_buf = render_to_buffer(&state, 80, 24);
    let cpu_has_braille = (1..10u16).any(|y| {
        (0..80u16).any(|x| {
            zero_buf[(x, y)]
                .symbol()
                .chars()
                .any(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
        })
    });
    assert!(
        !cpu_has_braille,
        "expected no CPU braille dots when all nodes are at 0.0%"
    );

    // Tiny non-zero load (0.5% on 1 of 16 total cores) -> minimum 1-dot height renders braille
    // using the 256-color fallback (`Color::Indexed`).
    let mut state_tiny = TuiState::new(
        vec![NodeId::new("node-a"), NodeId::new("node-b")],
        Theme::btop_default(),
    );
    state_tiny.truecolor = false;
    for _ in 0..5 {
        state_tiny.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-a"),
            sample: sample_with_cores(8, 0.0),
        });
        state_tiny.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-b"),
            sample: sample_with_cores(8, 0.5),
        });
    }
    let tiny_buf = render_to_buffer(&state_tiny, 80, 24);
    let grad_low_256 = state_tiny.theme.gradient_color(0.0, false);
    assert!(matches!(grad_low_256, Color::Indexed(_)));
    assert!(
        tiny_buf.content().iter().any(|cell| {
            cell.symbol()
                .chars()
                .any(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
                && cell.fg == grad_low_256
        }),
        "expected minimum 1-dot braille cell with 256-color fallback {grad_low_256:?}"
    );

    // Adversarial samples: NaN, INFINITY, negative %, and 0 cores must not panic.
    let mut adv = TuiState::new(
        vec![NodeId::new("node-a"), NodeId::new("node-b")],
        Theme::btop_default(),
    );
    for val in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -42.0, 250.0] {
        adv.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-a"),
            sample: sample_with_cores(0, val),
        });
        adv.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-b"),
            sample: sample_with_cores(4, val),
        });
    }
    for mode in [CpuViewMode::StackedCores, CpuViewMode::NormalizedPerNode] {
        adv.cpu_mode = mode;
        let _ = render_to_string(&adv, 80, 24);
        let _ = render_to_string(&adv, 20, 5);
    }
}

#[test]
fn multi_node_renders_panic_free_across_sizes_and_modes() {
    let nodes = vec![
        NodeId::new("node-a"),
        NodeId::new("node-b"),
        NodeId::new("node-c"),
    ];
    let mut state = TuiState::new(nodes, Theme::nord());
    for i in 0..15 {
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-a"),
            sample: sample_with_cores(4, f64::from((i * 13) % 101)),
        });
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-b"),
            sample: sample_with_cores(4, f64::from((i * 29) % 101)),
        });
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-c"),
            sample: sample_with_cores(8, f64::from((i * 7) % 101)),
        });
    }

    for mode in [CpuViewMode::StackedCores, CpuViewMode::NormalizedPerNode] {
        state.cpu_mode = mode;
        for (w, h) in [(0, 0), (1, 1), (20, 5), (40, 10), (80, 24), (120, 40)] {
            let _ = render_to_string(&state, w, h);
        }
    }
}

fn three_node_state(truecolor: bool) -> TuiState {
    let nodes = vec![
        NodeId::new("node-a"),
        NodeId::new("node-b"),
        NodeId::new("node-c"),
    ];
    let mut state = TuiState::new(nodes.clone(), Theme::btop_default());
    state.truecolor = truecolor;

    for node in &nodes {
        state.apply_event(NodeEvent::StateChanged {
            node: node.clone(),
            state: NodeState::Up { tier: Tier::Tier0 },
        });
    }

    let make_sample = |cores: usize, base_pct: f64, rx: f64, tx: f64, disk_name: &str| {
        let mut s = sample_with_cores(cores, base_pct);
        if let Some(cpu) = &mut s.cpu {
            for (i, c) in cpu.cores.iter_mut().enumerate() {
                #[allow(clippy::cast_precision_loss)]
                {
                    c.total_pct = ((base_pct + (i as f64) * 10.0) % 100.0).max(5.0);
                }
            }
        }
        s.net = vec![NetIfaceSample {
            name: "eth0".to_owned(),
            rx_bytes_per_sec: rx,
            tx_bytes_per_sec: tx,
            rx_packets_per_sec: 120.0,
            tx_packets_per_sec: 80.0,
            rx_errs_per_sec: 0.0,
            tx_errs_per_sec: 0.0,
        }];
        s.disks = vec![DiskSample {
            name: disk_name.to_owned(),
            read_bytes_per_sec: 512.0 * 1024.0,
            write_bytes_per_sec: 256.0 * 1024.0,
            reads_per_sec: 25.0,
            writes_per_sec: 12.0,
            util_pct: 37.5,
        }];
        s
    };

    for tick in 0..12 {
        let factor = f64::from(tick + 1);
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-a"),
            sample: make_sample(4, 20.0, 2048.0 * factor, 1024.0 * factor, "sda"),
        });
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-b"),
            sample: make_sample(4, 55.0, 4096.0 * factor, 2048.0 * factor, "nvme0n1"),
        });
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-c"),
            sample: make_sample(8, 80.0, 8192.0 * factor, 4096.0 * factor, "vda"),
        });
    }

    state
}

#[test]
fn per_core_heatmap_mem_net_disk_render_all_nodes() {
    let state = three_node_state(true);
    let buf = render_to_buffer(&state, 100, 44);
    let screen = buffer_to_string(&buf);

    // All four lower panels + CPU panel are present.
    assert!(screen.contains("CPU [stacked]"));
    assert!(screen.contains("Cores"));
    assert!(screen.contains("Memory"));
    assert!(screen.contains("Net"));
    assert!(screen.contains("Disk"));

    // Heatmap: node labels use Okabe-Ito colors, and core cells use gradient background colors.
    let c0 = okabe_ito_color(0, true);
    let c2 = okabe_ito_color(2, true);
    assert!(buf.content().iter().any(|cell| cell.fg == c0));
    assert!(buf.content().iter().any(|cell| cell.fg == c2));

    let grad_mid = state.theme.gradient_color(55.0, true);
    let grad_high = state.theme.gradient_color(80.0, true);
    let bar_fg = |c: Color| {
        buf.content()
            .iter()
            .any(|cell| cell.fg == c && (cell.symbol() == "■"))
    };
    assert!(
        bar_fg(grad_mid),
        "expected mid-gradient core bar {grad_mid:?}"
    );
    assert!(
        bar_fg(grad_high),
        "expected high-gradient core bar {grad_high:?}"
    );
    assert!(screen.contains("[■"), "expected IO-style core bars");
    assert!(screen.contains(" 55.0%") && screen.contains(" 80.0%"));

    // Memory dense bars + totals.
    assert!(screen.contains('■'));
    assert!(screen.contains("6.0GiB"));

    // Net mirrored braille + rates.
    assert!(screen.contains('▲'));
    assert!(screen.contains('▼'));
    assert!(has_braille(&buf));

    // Disk devices + rates.
    assert!(screen.contains("sda"));
    assert!(screen.contains("nvme0n1"));
    assert!(screen.contains("vda"));
    assert!(screen.contains("37.5%"));
}

#[test]
fn tabs_and_help_overlay_keybindings_and_rendering() {
    let mut state = three_node_state(true);
    assert_eq!(state.active_tab, 0);
    assert_eq!(state.tab_count(), 6);

    let all_screen = render_to_string(&state, 100, 30);
    assert!(all_screen.contains("[All]"));

    // Tab -> node-a (index 1)
    state.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(state.active_tab, 1);
    let tab_one_screen = render_to_string(&state, 100, 30);
    assert!(tab_one_screen.contains("[node-a]"));
    assert!(tab_one_screen.contains("UP (Tier0)"));
    assert!(tab_one_screen.contains("sda"));
    assert!(!tab_one_screen.contains("nvme0n1"));

    // '3' -> tab index 2 (node-b)
    state.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
    assert_eq!(state.active_tab, 2);
    let tab_two_screen = render_to_string(&state, 100, 30);
    assert!(tab_two_screen.contains("[node-b]"));
    assert!(tab_two_screen.contains("nvme0n1"));

    // BackTab -> back to node-a (index 1), Left -> All (index 0)
    state.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert_eq!(state.active_tab, 1);
    state.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    assert_eq!(state.active_tab, 0);

    // Out-of-range digit '9' is ignored
    state.handle_key(KeyEvent::new(KeyCode::Char('9'), KeyModifiers::NONE));
    assert_eq!(state.active_tab, 0);

    // '?' toggles Help overlay on, Esc closes it
    assert!(!state.show_help);
    state.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(state.show_help);
    let help_screen = render_to_string(&state, 100, 30);
    assert!(help_screen.contains("Help"));
    assert!(help_screen.contains("Next tab"));
    assert!(help_screen.contains("Quit clustertop"));

    state.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!state.show_help);
}

#[test]
fn truecolor_false_uses_256_color_across_theme_and_heatmap() {
    let state = three_node_state(false);
    let buf = render_to_buffer(&state, 100, 44);

    for cell in buf.content() {
        assert!(
            !matches!(cell.fg, Color::Rgb(_, _, _)),
            "unexpected truecolor fg {:?} when truecolor=false",
            cell.fg
        );
        assert!(
            !matches!(cell.bg, Color::Rgb(_, _, _)),
            "unexpected truecolor bg {:?} when truecolor=false",
            cell.bg
        );
    }

    let grad_high_256 = state.theme.gradient_color(80.0, false);
    assert!(matches!(grad_high_256, Color::Indexed(_)));
    assert!(
        buf.content()
            .iter()
            .any(|cell| cell.fg == grad_high_256 && cell.symbol() == "■"),
        "expected 256-color core bar {grad_high_256:?}"
    );
}

#[test]
fn panic_free_across_sizes_tabs_and_help_overlay() {
    let mut state = three_node_state(true);
    for tab in 0..state.tab_count() {
        state.select_tab(tab);
        for help in [false, true] {
            state.show_help = help;
            for (w, h) in [(0, 0), (1, 1), (20, 5), (80, 24), (120, 40)] {
                let _ = render_to_string(&state, w, h);
            }
        }
    }
}

#[test]
fn is_whole_disk_filters_partitions_and_virtual_devices() {
    assert!(is_whole_disk("sda"));
    assert!(!is_whole_disk("sda1"));
    assert!(!is_whole_disk("sda12"));
    assert!(is_whole_disk("nvme0n1"));
    assert!(!is_whole_disk("nvme0n1p1"));
    assert!(!is_whole_disk("loop0"));
    assert!(is_whole_disk("mmcblk0"));
    assert!(!is_whole_disk("mmcblk0p2"));
    assert!(is_whole_disk("vda"));
    assert!(!is_whole_disk("vda1"));
    assert!(is_whole_disk("hda"));
    assert!(!is_whole_disk("hda1"));
    assert!(is_whole_disk("xvda"));
    assert!(!is_whole_disk("xvda1"));
    assert!(!is_whole_disk("ram0"));
    assert!(!is_whole_disk("zram0"));
    assert!(!is_whole_disk(""));
}

#[test]
fn all_view_disk_panel_shows_all_nodes_and_filters_partitions() {
    let nodes = vec![
        NodeId::new("node-a"),
        NodeId::new("node-b"),
        NodeId::new("node-c"),
        NodeId::new("node-d"),
    ];
    let mut state = TuiState::new(nodes.clone(), Theme::btop_default());
    for (idx, node) in nodes.iter().enumerate() {
        state.apply_event(NodeEvent::StateChanged {
            node: node.clone(),
            state: NodeState::Up { tier: Tier::Tier0 },
        });
        let mut s = synthetic_sample();
        #[allow(clippy::cast_precision_loss)]
        let util = 10.0 + (idx as f64) * 15.0;
        s.disks = vec![
            DiskSample {
                name: "loop0".to_owned(),
                read_bytes_per_sec: 100.0,
                write_bytes_per_sec: 100.0,
                reads_per_sec: 1.0,
                writes_per_sec: 1.0,
                util_pct: 99.0,
            },
            DiskSample {
                name: "sda".to_owned(),
                read_bytes_per_sec: 1024.0 * 1024.0,
                write_bytes_per_sec: 512.0 * 1024.0,
                reads_per_sec: 10.0,
                writes_per_sec: 5.0,
                util_pct: util,
            },
            DiskSample {
                name: "sda1".to_owned(),
                read_bytes_per_sec: 512.0 * 1024.0,
                write_bytes_per_sec: 256.0 * 1024.0,
                reads_per_sec: 5.0,
                writes_per_sec: 2.0,
                util_pct: util,
            },
            DiskSample {
                name: "sda2".to_owned(),
                read_bytes_per_sec: 512.0 * 1024.0,
                write_bytes_per_sec: 256.0 * 1024.0,
                reads_per_sec: 5.0,
                writes_per_sec: 3.0,
                util_pct: util,
            },
            DiskSample {
                name: "sdb".to_owned(),
                read_bytes_per_sec: 2048.0 * 1024.0,
                write_bytes_per_sec: 1024.0 * 1024.0,
                reads_per_sec: 20.0,
                writes_per_sec: 10.0,
                util_pct: util * 0.5,
            },
            DiskSample {
                name: "sdb1".to_owned(),
                read_bytes_per_sec: 2048.0 * 1024.0,
                write_bytes_per_sec: 1024.0 * 1024.0,
                reads_per_sec: 20.0,
                writes_per_sec: 10.0,
                util_pct: util * 0.5,
            },
        ];
        state.apply_event(NodeEvent::Sample {
            node: node.clone(),
            sample: s,
        });
    }

    let screen = render_to_string(&state, 120, 32);
    for node in &nodes {
        assert!(
            screen.contains(node.as_str()),
            "expected node {} in All view Disk panel",
            node.as_str()
        );
    }
    assert!(!screen.contains("sda1"));
    assert!(!screen.contains("sda2"));
    assert!(!screen.contains("sdb1"));
    assert!(!screen.contains("loop0"));
    assert!(screen.contains('■'));
    assert!(screen.contains('□'));
}

#[test]
fn net_chart_and_aggregate_align_by_timestamp_bucket() {
    let make_net_sample = |ts_ms: u64, rx: f64, tx: f64| -> NodeSample {
        let mut s = synthetic_sample();
        s.timestamp_ms = ts_ms;
        s.net = vec![NetIfaceSample {
            name: "eth0".to_owned(),
            rx_bytes_per_sec: rx,
            tx_bytes_per_sec: tx,
            rx_packets_per_sec: 10.0,
            tx_packets_per_sec: 10.0,
            rx_errs_per_sec: 0.0,
            tx_errs_per_sec: 0.0,
        }];
        s
    };

    // node-a has 3 samples across buckets 1, 2, 3; node-b has 2 samples across buckets 1, 2.
    let mut h_a = VecDeque::new();
    h_a.push_back(make_net_sample(2_000, 100.0, 50.0));
    h_a.push_back(make_net_sample(4_000, 400.0, 200.0));
    h_a.push_back(make_net_sample(6_000, 150.0, 75.0));

    let mut h_b = VecDeque::new();
    h_b.push_back(make_net_sample(2_000, 100.0, 50.0));
    h_b.push_back(make_net_sample(4_000, 500.0, 300.0));

    let histories = vec![&h_a, &h_b];
    let agg = aggregate_net_stats(&histories);

    // Bucket 2 (4_000ms) is the peak: 400+500 = 900 rx, 200+300 = 500 tx.
    assert!((agg.peak_rx - 900.0).abs() < f64::EPSILON);
    assert!((agg.peak_tx - 500.0).abs() < f64::EPSILON);

    // The latest column (6_000ms): node-a ticked (150 rx, 75 tx) and node-b's 4_000ms sample is
    // held (sample-and-hold, still within 2x its interval): 150+500 rx, 75+300 tx.
    assert!((agg.cur_rx - 650.0).abs() < f64::EPSILON);
    assert!((agg.cur_tx - 375.0).abs() < f64::EPSILON);

    // Render NetChartWidget into a TestBackend buffer and verify braille output is deterministic.
    let backend = TestBackend::new(10, 4);
    let mut terminal = Terminal::new(backend).expect("create TestBackend terminal");
    terminal
        .draw(|frame| {
            NetChartWidget {
                histories: histories.clone(),
                tx_color: Color::Yellow,
                rx_color: Color::Blue,
                axis_style: Style::default(),
                bg_style: Style::default(),
                bucket_ms: None,
            }
            .render(Rect::new(0, 0, 10, 4), frame.buffer_mut());
        })
        .expect("draw NetChartWidget");
    assert!(has_braille(terminal.backend().buffer()));
}

fn sample_processes_state() -> TuiState {
    let nodes = vec![NodeId::new("node-a"), NodeId::new("node-b")];
    let mut state = TuiState::new(nodes, Theme::builtin("btop-default").unwrap());
    for (i, n) in ["node-a", "node-b"].iter().enumerate() {
        let node = NodeId::new(*n);
        state.apply_event(NodeEvent::StateChanged {
            node: node.clone(),
            state: NodeState::Up { tier: Tier::Tier0 },
        });
        let mut s = synthetic_sample();
        s.timestamp_ms = (i as u64 + 1) * 2000;
        state.apply_event(NodeEvent::Sample { node, sample: s });
    }
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-a"),
        processes: vec![
            ct_proto::ProcessSample {
                pid: 1,
                ppid: 0,
                uid: 0,
                user: "root".to_owned(),
                cpu_pct: 1.0,
                mem_bytes: 16 * 1024 * 1024,
                state: 'S',
                command: "/sbin/init".to_owned(),
                cgroup: None,
            },
            ct_proto::ProcessSample {
                pid: 42,
                ppid: 1,
                uid: 1000,
                user: "alice".to_owned(),
                cpu_pct: 65.5,
                mem_bytes: 128 * 1024 * 1024,
                state: 'R',
                command: "python3 -m worker".to_owned(),
                cgroup: None,
            },
            ct_proto::ProcessSample {
                pid: 99,
                ppid: 42,
                uid: 1000,
                user: "alice".to_owned(),
                cpu_pct: 5.0,
                mem_bytes: 32 * 1024 * 1024,
                state: 'S',
                command: "worker-child".to_owned(),
                cgroup: None,
            },
        ],
        omitted: 0,
    });
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-b"),
        processes: vec![ct_proto::ProcessSample {
            pid: 10,
            ppid: 1,
            uid: 0,
            user: "root".to_owned(),
            cpu_pct: 25.0,
            mem_bytes: 512 * 1024 * 1024,
            state: 'S',
            command: "postgres: writer".to_owned(),
            cgroup: None,
        }],
        omitted: 0,
    });
    state
}

#[test]
fn tree_mode_shows_processes_in_ppid_cycle() {
    let mut state = sample_processes_state();
    let mk = |pid: u32, ppid: u32, cmd: &str| ct_proto::ProcessSample {
        pid,
        ppid,
        uid: 0,
        user: "root".to_owned(),
        cpu_pct: 1.0,
        mem_bytes: 1024 * 1024,
        state: 'S',
        command: cmd.to_owned(),
        cgroup: None,
    };
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-b"),
        processes: vec![mk(500, 501, "cycle-alpha"), mk(501, 500, "cycle-beta")],
        omitted: 0,
    });
    state.show_processes = true;
    state.toggle_proc_tree();
    let screen = render_to_string(&state, 160, 50);
    assert!(screen.contains("cycle-alpha"), "{screen}");
    assert!(screen.contains("cycle-beta"), "{screen}");
}

#[test]
fn process_toggle_notifies_watch_and_clears_when_hidden() {
    let (vis_tx, vis_rx) = tokio::sync::watch::channel(false);
    let mut state = sample_processes_state();
    state.set_proc_visible_tx(vis_tx);
    assert!(!state.show_processes);
    assert!(!*vis_rx.borrow());

    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    assert!(state.show_processes);
    assert!(*vis_rx.borrow());

    let screen = render_to_string(&state, 100, 30);
    assert!(screen.contains("Processes (4)"));
    assert!(screen.contains("python3 -m worker"));
    assert!(screen.contains("postgres: writer"));

    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    assert!(!state.show_processes);
    assert!(!*vis_rx.borrow());
    assert_eq!(state.nodes[&NodeId::new("node-a")].processes, []);
    assert_eq!(state.nodes[&NodeId::new("node-b")].processes, []);
}

#[test]
fn process_sort_reverse_and_filter_controls() {
    let mut state = sample_processes_state();
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));

    // Default sort: Cpu desc -> python3 (65.5%) before postgres (25.0%).
    let s1 = render_to_string(&state, 100, 30);
    let python_pos = s1.find("python3 -m worker").unwrap();
    let postgres_pos = s1.find("postgres: writer").unwrap();
    assert!(python_pos < postgres_pos);

    // Cycle sort (`s` -> Mem desc): postgres (512MiB) before python3 (128MiB).
    state.handle_key(KeyEvent::from(KeyCode::Char('s')));
    assert_eq!(state.proc_sort, ct_tui::ProcSort::Mem);
    let s2 = render_to_string(&state, 100, 30);
    assert!(s2.find("postgres: writer").unwrap() < s2.find("python3 -m worker").unwrap());

    // Reverse sort (`r` -> Mem asc): init (16MiB) before postgres (512MiB).
    state.handle_key(KeyEvent::from(KeyCode::Char('r')));
    assert!(!state.proc_sort_desc);
    let s3 = render_to_string(&state, 100, 30);
    assert!(s3.find("/sbin/init").unwrap() < s3.find("postgres: writer").unwrap());

    // Enter `/` filter mode, type "POST", accept with Enter.
    state.handle_key(KeyEvent::from(KeyCode::Char('/')));
    assert!(state.proc_filter_active);
    for ch in ['P', 'O', 'S', 'T'] {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(!state.proc_filter_active);
    assert_eq!(state.proc_filter, "POST");
    let s4 = render_to_string(&state, 100, 30);
    assert!(s4.contains("Processes (1)"));
    assert!(s4.contains("postgres: writer"));
    assert!(!s4.contains("python3 -m worker"));

    // Re-enter `/` and press Esc to clear filter.
    state.handle_key(KeyEvent::from(KeyCode::Char('/')));
    state.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(!state.proc_filter_active);
    assert_eq!(state.proc_filter, "");
    let s5 = render_to_string(&state, 100, 30);
    assert!(s5.contains("Processes (4)"));
}

#[test]
fn process_tree_toggle_renders_tree_and_keeps_lowercase_t_for_theme() {
    let mut state = sample_processes_state();
    let initial_theme = state.theme.name.clone();
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    state.handle_key(KeyEvent::from(KeyCode::Char('T')));
    assert!(state.proc_tree);
    assert_eq!(state.theme.name, initial_theme);

    let screen = render_to_string(&state, 100, 30);
    assert!(screen.contains("[tree]"));
    assert!(screen.contains("└─ python3 -m worker") || screen.contains("├─ python3 -m worker"));
    assert!(screen.contains("└─ worker-child"));

    // Lowercase `t` cycles theme without toggling tree.
    state.handle_key(KeyEvent::from(KeyCode::Char('t')));
    assert_ne!(state.theme.name, initial_theme);
    assert!(state.proc_tree);
}

#[test]
fn process_view_renders_cleanly_at_80x24_and_panic_free_on_tiny_terminals() {
    let mut state = sample_processes_state();
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    state.handle_key(KeyEvent::from(KeyCode::Char('T')));

    let screen_80x24 = render_to_string(&state, 80, 24);
    assert!(screen_80x24.contains("Processes (4)"));
    assert!(screen_80x24.contains("python3"));

    for (w, h) in [(0, 0), (1, 1), (20, 5), (40, 12), (80, 24)] {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).expect("create TestBackend");
        terminal
            .draw(|frame| render(frame, &state))
            .expect("panic-free render with processes visible");
    }
}

#[test]
fn custom_themes_cycle_alongside_builtins_and_render() {
    let mut custom = Theme::btop_default();
    custom.name = "solar-custom".to_owned();

    let mut state = TuiState::new(vec![NodeId::new("node-a")], custom.clone())
        .with_custom_themes(vec![custom.clone()]);

    assert_eq!(state.theme.name, "solar-custom");
    assert_eq!(
        state.available_themes().len(),
        Theme::builtin_names().len() + 1
    );

    // Pressing `t` wraps from the custom theme back to the first built-in,
    // and cycling through all built-ins reaches the custom theme again.
    state.handle_key(KeyEvent::from(KeyCode::Char('t')));
    assert_eq!(state.theme.name, Theme::builtin_names()[0]);

    for _ in 0..Theme::builtin_names().len() {
        state.handle_key(KeyEvent::from(KeyCode::Char('t')));
    }
    assert_eq!(state.theme.name, "solar-custom");

    let screen = render_to_string(&state, 80, 24);
    assert!(screen.contains("node-a"));
}

#[allow(clippy::too_many_arguments)]
fn make_cgroup_sample(
    id: &str,
    kind: ct_proto::CgroupKind,
    name: &str,
    runtime_id: Option<&str>,
    parent: Option<&str>,
    cpu_pct: f64,
    mem_mib: u64,
    io_rw: (f64, f64),
    pids: u64,
    net: ct_proto::CgroupNet,
) -> ct_proto::CgroupSample {
    ct_proto::CgroupSample {
        id: ct_proto::CgroupId::new(id),
        kind,
        name: name.to_owned(),
        runtime_id: runtime_id.map(ToOwned::to_owned),
        parent: parent.map(ct_proto::CgroupId::new),
        cpu_pct,
        mem_bytes: mem_mib * 1024 * 1024,
        mem_anon_bytes: (mem_mib / 2) * 1024 * 1024,
        mem_file_bytes: (mem_mib / 4) * 1024 * 1024,
        io_read_bytes_per_sec: io_rw.0,
        io_write_bytes_per_sec: io_rw.1,
        pids,
        net,
    }
}

fn sample_cgroups_state() -> TuiState {
    let nodes = vec![NodeId::new("node-a"), NodeId::new("node-b")];
    let mut state = TuiState::new(nodes, Theme::btop_default());
    for n in ["node-a", "node-b"] {
        let node = NodeId::new(n);
        state.apply_event(NodeEvent::StateChanged {
            node: node.clone(),
            state: NodeState::Up { tier: Tier::Tier0 },
        });
        state.apply_event(NodeEvent::Sample {
            node,
            sample: synthetic_sample(),
        });
    }

    // Switch to Containers tab (index 3: All=0, node-a=1, node-b=2, Containers=3).
    state.select_tab(state.containers_tab_index());

    // Feed 3 ticks so sparklines accumulate history.
    for tick in 1..=3 {
        let factor = f64::from(tick);
        state.apply_event(NodeEvent::Cgroups {
            node: NodeId::new("node-a"),
            cgroups: vec![
                make_cgroup_sample(
                    "/lxc.payload.web-01",
                    ct_proto::CgroupKind::IncusLxc,
                    "web-01",
                    None,
                    None,
                    15.0 * factor,
                    256,
                    (1024.0, 2048.0),
                    24,
                    ct_proto::CgroupNet::Isolated {
                        rx_bytes_per_sec: 4096.0,
                        tx_bytes_per_sec: 2048.0,
                        ifaces: Vec::new(),
                    },
                ),
                make_cgroup_sample(
                    "/lxc.payload.web-01/docker/abc123def456",
                    ct_proto::CgroupKind::Docker,
                    "api-proxy",
                    Some("abc123def4567890"),
                    Some("/lxc.payload.web-01"),
                    5.0 * factor,
                    64,
                    (0.0, 512.0),
                    8,
                    ct_proto::CgroupNet::Unreadable,
                ),
                make_cgroup_sample(
                    "/system.slice/ssh.service",
                    ct_proto::CgroupKind::SystemdUnit,
                    "ssh.service",
                    None,
                    None,
                    0.5,
                    8,
                    (0.0, 0.0),
                    2,
                    ct_proto::CgroupNet::Host,
                ),
            ],
            omitted: 0,
            no_rates: Vec::new(),
        });
        state.apply_event(NodeEvent::Cgroups {
            node: NodeId::new("node-b"),
            cgroups: vec![
                make_cgroup_sample(
                    "/user.slice/user-1000.slice/user@1000.service",
                    ct_proto::CgroupKind::SystemdUser,
                    "user@1000",
                    None,
                    None,
                    2.0,
                    32,
                    (0.0, 0.0),
                    5,
                    ct_proto::CgroupNet::Host,
                ),
                make_cgroup_sample(
                    "/user.slice/user-1000.slice/user@1000.service/app.slice/libpod-deadbeef1234.scope",
                    ct_proto::CgroupKind::Podman,
                    "deadbeef1234",
                    Some("deadbeef1234567890"),
                    Some("/user.slice/user-1000.slice/user@1000.service"),
                    12.0 * factor,
                    128,
                    (2048.0, 4096.0),
                    12,
                    ct_proto::CgroupNet::Isolated {
                        rx_bytes_per_sec: 1024.0,
                        tx_bytes_per_sec: 512.0,
                        ifaces: Vec::new(),
                    },
                ),
            ],
            omitted: 0,
            no_rates: Vec::new(),
        });
    }

    state
}

#[test]
fn containers_tab_switching_notifies_watch_and_clears_on_leave() {
    let (cg_tx, cg_rx) = tokio::sync::watch::channel(false);
    let mut state = sample_cgroups_state();
    // Already on Containers tab when attaching tx -> immediate true.
    assert!(state.is_containers_tab());
    state.set_cgroup_visible_tx(cg_tx);
    assert!(*cg_rx.borrow());
    assert_ne!(state.nodes[&NodeId::new("node-a")].cgroups.len(), 0);
    assert!(!state.cgroup_history.is_empty());

    // Tab -> Config -> All -> notifies false and clears cgroups/history.
    state.handle_key(KeyEvent::from(KeyCode::Tab));
    assert!(state.is_config_tab());
    assert!(!state.is_containers_tab());
    assert!(!*cg_rx.borrow());
    assert_eq!(state.nodes[&NodeId::new("node-a")].cgroups.len(), 0);
    assert_eq!(state.nodes[&NodeId::new("node-b")].cgroups.len(), 0);
    assert!(state.cgroup_history.is_empty());

    state.handle_key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(state.active_tab, 0);

    // BackTab -> Config -> BackTab -> Containers -> notifies true.
    state.handle_key(KeyEvent::from(KeyCode::BackTab));
    assert!(state.is_config_tab());
    state.handle_key(KeyEvent::from(KeyCode::BackTab));
    assert!(state.is_containers_tab());
    assert!(*cg_rx.borrow());
}

#[test]
fn containers_table_renders_sparklines_nesting_net_grouping_sort_and_filter() {
    let mut state = sample_cgroups_state();
    let screen = render_to_string(&state, 120, 30);

    assert!(screen.contains("[Containers]"));
    assert!(screen.contains("Containers (5) [grp:none] [cpu↓]"));
    assert!(screen.contains("web-01"));
    assert!(screen.contains("└─ api-proxy"));
    assert!(screen.contains("deadbeef1234"));
    assert!(screen.contains("ssh.service"));
    assert!(screen.contains("4.0KiB/2.0KiB"));
    assert!(screen.contains("host"));
    assert!(screen.contains("n/a"));
    // Sparkline block glyphs present.
    assert!(screen
        .chars()
        .any(|c| ('\u{2581}'..='\u{2588}').contains(&c)));

    // Cycle grouping `g`: None -> Container -> Unit -> User -> Node -> None.
    state.handle_key(KeyEvent::from(KeyCode::Char('g')));
    assert_eq!(state.cgroup_group, ct_tui::CgroupGroup::Container);
    let s_container = render_to_string(&state, 120, 30);
    assert!(s_container.contains("Containers (3) [grp:container]"));
    assert!(s_container.contains("Incus / LXC"));
    assert!(!s_container.contains("ssh.service"));

    state.handle_key(KeyEvent::from(KeyCode::Char('g')));
    assert_eq!(state.cgroup_group, ct_tui::CgroupGroup::Unit);
    let s_unit = render_to_string(&state, 120, 30);
    assert!(s_unit.contains("Containers (1) [grp:unit]"));
    assert!(s_unit.contains("ssh.service"));

    state.handle_key(KeyEvent::from(KeyCode::Char('g')));
    assert_eq!(state.cgroup_group, ct_tui::CgroupGroup::User);
    let s_user = render_to_string(&state, 120, 30);
    assert!(s_user.contains("Containers (2) [grp:user]"));
    assert!(s_user.contains("user@1000"));
    assert!(s_user.contains("└─ deadbeef1234"));

    state.handle_key(KeyEvent::from(KeyCode::Char('g')));
    assert_eq!(state.cgroup_group, ct_tui::CgroupGroup::Node);
    let s_node = render_to_string(&state, 120, 30);
    assert!(s_node.contains("── node-a (3) ──"));
    assert!(s_node.contains("── node-b (2) ──"));

    state.handle_key(KeyEvent::from(KeyCode::Char('g')));
    assert_eq!(state.cgroup_group, ct_tui::CgroupGroup::None);

    // Cycle sort `s` to Mem and reverse `r` to ascending: ssh.service (8MiB) before web-01 (256MiB).
    state.handle_key(KeyEvent::from(KeyCode::Char('s')));
    assert_eq!(state.cgroup_sort, ct_tui::CgroupSort::Mem);
    state.handle_key(KeyEvent::from(KeyCode::Char('r')));
    assert!(!state.cgroup_sort_desc);
    let s_mem_asc = render_to_string(&state, 120, 30);
    assert!(s_mem_asc.find("ssh.service").unwrap() < s_mem_asc.find("web-01").unwrap());

    // Filter `/` for "podman".
    state.handle_key(KeyEvent::from(KeyCode::Char('/')));
    assert!(state.cgroup_filter_active);
    for ch in ['p', 'o', 'd', 'm', 'a', 'n'] {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(!state.cgroup_filter_active);
    let s_filtered = render_to_string(&state, 120, 30);
    assert!(s_filtered.contains("Containers (1)"));
    assert!(s_filtered.contains("deadbeef1234"));
    assert!(!s_filtered.contains("web-01"));
}

#[test]
fn container_enter_drills_down_to_filtered_processes_and_esc_clears() {
    let (proc_tx, proc_rx) = tokio::sync::watch::channel(false);
    let (cg_tx, cg_rx) = tokio::sync::watch::channel(false);
    let mut state = sample_cgroups_state();
    state.set_proc_visible_tx(proc_tx);
    state.set_cgroup_visible_tx(cg_tx);
    assert!(!*proc_rx.borrow());
    assert!(*cg_rx.borrow());

    // Populate processes with cgroup paths on node-a (including child cgroups and sibling prefix).
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-a"),
        processes: vec![
            ct_proto::ProcessSample {
                pid: 100,
                ppid: 0,
                uid: 0,
                user: "root".to_owned(),
                cpu_pct: 2.0,
                mem_bytes: 16 * 1024 * 1024,
                state: 'S',
                command: "/sbin/init".to_owned(),
                cgroup: Some(ct_proto::CgroupId::new("/lxc.payload.web-01/init.scope")),
            },
            ct_proto::ProcessSample {
                pid: 101,
                ppid: 100,
                uid: 0,
                user: "root".to_owned(),
                cpu_pct: 10.0,
                mem_bytes: 32 * 1024 * 1024,
                state: 'S',
                command: "nginx -g daemon off;".to_owned(),
                cgroup: Some(ct_proto::CgroupId::new(
                    "/lxc.payload.web-01/system.slice/nginx.service",
                )),
            },
            ct_proto::ProcessSample {
                pid: 150,
                ppid: 1,
                uid: 0,
                user: "root".to_owned(),
                cpu_pct: 5.0,
                mem_bytes: 16 * 1024 * 1024,
                state: 'S',
                command: "sibling-web-010".to_owned(),
                cgroup: Some(ct_proto::CgroupId::new("/lxc.payload.web-010/init.scope")),
            },
            ct_proto::ProcessSample {
                pid: 202,
                ppid: 1,
                uid: 0,
                user: "root".to_owned(),
                cpu_pct: 1.0,
                mem_bytes: 8 * 1024 * 1024,
                state: 'S',
                command: "/usr/sbin/sshd".to_owned(),
                cgroup: Some(ct_proto::CgroupId::new("/system.slice/ssh.service")),
            },
        ],
        omitted: 0,
    });

    // Top row by CPU desc is web-01 (45.0%). Press Enter to drill down.
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(state.active_tab, 0);
    assert!(!state.is_containers_tab());
    assert!(state.show_processes);
    assert!(*proc_rx.borrow());
    assert!(!*cg_rx.borrow());
    assert_eq!(
        state.proc_cgroup_filter,
        Some((
            NodeId::new("node-a"),
            ct_proto::CgroupId::new("/lxc.payload.web-01")
        ))
    );

    let s_procs = render_to_string(&state, 120, 30);
    assert!(s_procs.contains("Processes (2)"));
    assert!(s_procs.contains("[cg:node-a:/lxc.payload.web-01]"));
    assert!(s_procs.contains("/sbin/init"));
    assert!(s_procs.contains("nginx -g daemon off;"));
    assert!(!s_procs.contains("sibling-web-010"));
    assert!(!s_procs.contains("/usr/sbin/sshd"));

    // Pressing Esc clears proc_cgroup_filter so all processes show again.
    state.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(state.proc_cgroup_filter.is_none());
    let s_all_procs = render_to_string(&state, 120, 30);
    assert!(s_all_procs.contains("Processes (4)"));
    assert!(s_all_procs.contains("sibling-web-010"));
    assert!(s_all_procs.contains("/usr/sbin/sshd"));
}

#[test]
fn containers_tab_renders_panic_free_at_20x5_and_tiny_sizes() {
    let state = sample_cgroups_state();
    for (w, h) in [(0, 0), (1, 1), (20, 5), (80, 24), (100, 30)] {
        let _ = render_to_string(&state, w, h);
    }
}

#[test]
fn all_view_renders_nodes_panel_uptime_load_kernel_and_version_label() {
    let mut state = TuiState::new(
        vec![NodeId::new("node-a"), NodeId::new("node-b")],
        Theme::btop_default(),
    );
    state.apply_event(NodeEvent::StateChanged {
        node: NodeId::new("node-a"),
        state: NodeState::Up { tier: Tier::Tier0 },
    });
    state.apply_event(NodeEvent::StateChanged {
        node: NodeId::new("node-b"),
        state: NodeState::Stale,
    });

    let mut sample_a = synthetic_sample();
    sample_a.uptime_secs = 90061.0; // 1d 1h 1m
    sample_a.kernel = Some("6.12.17-amd64".to_owned());
    state.apply_event(NodeEvent::Sample {
        node: NodeId::new("node-a"),
        sample: sample_a,
    });

    let mut sample_b = synthetic_sample();
    sample_b.uptime_secs = 3665.0; // 1h 1m
    sample_b.loadavg = Some(LoadAvg {
        one: 1.25,
        five: 0.90,
        fifteen: 0.70,
    });
    sample_b.kernel = Some("6.14.2-arch1-1".to_owned());
    state.apply_event(NodeEvent::Sample {
        node: NodeId::new("node-b"),
        sample: sample_b,
    });

    // All view at 100x30 and 80x24 shows Nodes panel, uptime, load, kernel, and version label.
    for (w, h) in [(100, 30), (80, 24)] {
        let screen = render_to_string(&state, w, h);
        assert!(screen.contains("Nodes"), "expected Nodes panel at {w}x{h}");
        assert!(screen.contains("UP"), "expected UP status");
        assert!(screen.contains("STALE"), "expected STALE status");
        assert!(screen.contains("up 1d 1h 1m"), "expected node-a uptime");
        assert!(screen.contains("up 1h 1m"), "expected node-b uptime");
        assert!(
            screen.contains("load 0.75 0.50 0.35"),
            "expected node-a load"
        );
        assert!(
            screen.contains("load 1.25 0.90 0.70"),
            "expected node-b load"
        );
        assert!(screen.contains("6.12.17-amd64"), "expected node-a kernel");
        assert!(screen.contains("6.14.2-arch1-1"), "expected node-b kernel");
        assert!(
            screen.contains(&format!("clustertop v{}", env!("CARGO_PKG_VERSION"))),
            "expected version label at {w}x{h}"
        );
    }

    // Tiny terminal 20x5 degrades gracefully without panicking.
    let _ = render_to_string(&state, 20, 5);

    // Single-node tab shows kernel in header.
    state.handle_key(KeyEvent::from(KeyCode::Char('2')));
    let single_screen = render_to_string(&state, 120, 30);
    assert!(single_screen.contains("6.12.17-amd64"));
}

#[test]
fn containers_tab_page_up_and_page_down_navigation() {
    let mut state = TuiState::new(vec![NodeId::new("node-a")], Theme::btop_default());
    let cgroups: Vec<ct_proto::CgroupSample> = (0..25)
        .map(|i| {
            make_cgroup_sample(
                &format!("/lxc.payload.app-{i:02}"),
                ct_proto::CgroupKind::IncusLxc,
                &format!("app-{i:02}"),
                None,
                None,
                f64::from(25 - i),
                64,
                (0.0, 0.0),
                2,
                ct_proto::CgroupNet::Host,
            )
        })
        .collect();
    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups,
        omitted: 0,
        no_rates: Vec::new(),
    });
    // Switch to Containers tab (index 2 for 1 node).
    state.handle_key(KeyEvent::from(KeyCode::Char('3')));
    assert!(state.is_containers_tab());
    assert_eq!(state.cgroup_selected, 0);

    // PageDown moves by 10, clamped to count - 1 (24).
    state.handle_key(KeyEvent::from(KeyCode::PageDown));
    assert_eq!(state.cgroup_selected, 10);
    state.handle_key(KeyEvent::from(KeyCode::PageDown));
    assert_eq!(state.cgroup_selected, 20);
    state.handle_key(KeyEvent::from(KeyCode::PageDown));
    assert_eq!(state.cgroup_selected, 24);

    // PageUp moves by 10, saturating at 0.
    state.handle_key(KeyEvent::from(KeyCode::PageUp));
    assert_eq!(state.cgroup_selected, 14);
    state.handle_key(KeyEvent::from(KeyCode::PageUp));
    assert_eq!(state.cgroup_selected, 4);
    state.handle_key(KeyEvent::from(KeyCode::PageUp));
    assert_eq!(state.cgroup_selected, 0);
}

#[test]
fn containers_selection_follows_container_across_resort() {
    let mut state = TuiState::new(vec![NodeId::new("node-a")], Theme::btop_default());
    let cgroups: Vec<ct_proto::CgroupSample> = (0..5)
        .map(|i| {
            make_cgroup_sample(
                &format!("/lxc.payload.app-{i:02}"),
                ct_proto::CgroupKind::IncusLxc,
                &format!("app-{i:02}"),
                None,
                None,
                f64::from(5 - i),
                64,
                (0.0, 0.0),
                2,
                ct_proto::CgroupNet::Host,
            )
        })
        .collect();
    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups,
        omitted: 0,
        no_rates: Vec::new(),
    });
    state.handle_key(KeyEvent::from(KeyCode::Char('3')));
    state.handle_key(KeyEvent::from(KeyCode::Down));
    state.handle_key(KeyEvent::from(KeyCode::Down));
    let before = state.selected_cgroup_target_for_test();
    assert!(before.is_some());
    state.handle_key(KeyEvent::from(KeyCode::Char('r')));
    assert_eq!(state.selected_cgroup_target_for_test(), before);
}

fn two_node_state(truecolor: bool) -> TuiState {
    let nodes = vec![NodeId::new("node-a"), NodeId::new("node-b")];
    let mut state = TuiState::new(nodes.clone(), Theme::btop_default());
    state.truecolor = truecolor;
    for node in &nodes {
        state.apply_event(NodeEvent::StateChanged {
            node: node.clone(),
            state: NodeState::Up { tier: Tier::Tier0 },
        });
    }
    state
}

#[test]
fn config_tab_renders_cleanly_and_panic_free_on_tiny_terminal() {
    use ct_tui::{ConfigNodeEntry, ConfigSnapshot, ConfigTier, ConfigUiState, SshSuggestionItem};

    let mut state = two_node_state(true);
    let snap = ConfigSnapshot {
        interval_secs: 2.0,
        theme: Some("btop-default".to_owned()),
        palette: "okabe-ito".to_owned(),
        nodes: vec![
            ConfigNodeEntry {
                name: "node-a".to_owned(),
                host: "node-a.example".to_owned(),
                enabled: true,
                interval_secs: Some(5.0),
                tier: ConfigTier::Tier0,
                color: Some(ThemeColor::from_hex("#E69F00").unwrap()),
            },
            ConfigNodeEntry {
                name: "node-b".to_owned(),
                host: "node-b.example".to_owned(),
                enabled: false,
                interval_secs: None,
                tier: ConfigTier::Auto,
                color: None,
            },
        ],
        ..ConfigSnapshot::default()
    };
    state = state.with_config_ui(ConfigUiState::new(
        snap,
        vec![SshSuggestionItem {
            host: "node-c".to_owned(),
            source_label: "ssh_config".to_owned(),
        }],
        3,
    ));
    state.select_tab(state.config_tab_index());
    assert!(state.is_config_tab());

    let screen = render_to_string(&state, 100, 30);
    assert!(screen.contains("[Config]"));
    assert!(screen.contains("Global"));
    assert!(screen.contains("Interval: 2s"));
    assert!(screen.contains("Theme   : < btop-default >"));
    assert!(screen.contains("palette: okabe-ito"));
    assert!(screen.contains("Nodes"));
    assert!(screen.contains("node-a.example"));
    assert!(screen.contains("#e69f00"));
    assert!(screen.contains("[x]"));
    assert!(screen.contains("[ ]"));

    // Tiny 20x5 terminal must not panic even with modals open.
    let tiny = render_to_string(&state, 20, 5);
    assert_ne!(tiny, "");
    state.handle_key(KeyEvent::from(KeyCode::Char('a')));
    let tiny_modal = render_to_string(&state, 20, 5);
    assert_ne!(tiny_modal, "");
}

#[test]
fn config_tab_space_toggle_and_jk_reorder_emit_apply() {
    use ct_tui::{ConfigAction, ConfigNodeEntry, ConfigSnapshot, ConfigTier, ConfigUiState};
    use tokio::sync::mpsc;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut state = two_node_state(true).with_config_ui(ConfigUiState::new(
        ConfigSnapshot {
            interval_secs: 2.0,
            theme: Some("btop-default".to_owned()),
            palette: "okabe-ito".to_owned(),
            nodes: vec![
                ConfigNodeEntry {
                    name: "node-a".to_owned(),
                    host: "node-a".to_owned(),
                    enabled: true,
                    interval_secs: None,
                    tier: ConfigTier::Auto,
                    color: None,
                },
                ConfigNodeEntry {
                    name: "node-b".to_owned(),
                    host: "node-b".to_owned(),
                    enabled: true,
                    interval_secs: None,
                    tier: ConfigTier::Auto,
                    color: None,
                },
            ],
            ..ConfigSnapshot::default()
        },
        Vec::new(),
        0,
    ));
    state.set_config_action_tx(tx);
    state.select_tab(state.config_tab_index());

    // Space disables node-a.
    state.handle_key(KeyEvent::from(KeyCode::Char(' ')));
    assert!(!state.config_ui.snapshot.nodes[0].enabled);
    assert_eq!(state.node_order, vec![NodeId::new("node-b")]);
    assert!(state.is_config_tab());
    match rx.try_recv().unwrap() {
        ConfigAction::Apply(snap) => assert!(!snap.nodes[0].enabled),
        other @ ConfigAction::Save(_) => panic!("expected Apply, got {other:?}"),
    }

    // Space re-enables node-a.
    state.handle_key(KeyEvent::from(KeyCode::Char(' ')));
    assert_eq!(
        state.node_order,
        vec![NodeId::new("node-a"), NodeId::new("node-b")]
    );
    let _ = rx.try_recv().unwrap();

    // Shift+J moves node-a down.
    state.handle_key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT));
    assert_eq!(state.config_ui.selected, 1);
    assert_eq!(
        state.node_order,
        vec![NodeId::new("node-b"), NodeId::new("node-a")]
    );
    let _ = rx.try_recv().unwrap();

    // Shift+K moves node-a back up.
    state.handle_key(KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT));
    assert_eq!(state.config_ui.selected, 0);
    assert_eq!(
        state.node_order,
        vec![NodeId::new("node-a"), NodeId::new("node-b")]
    );
    let _ = rx.try_recv().unwrap();
}

#[test]
fn config_tab_add_picker_fuzzy_filter_edit_delete_and_save() {
    use ct_tui::{ConfigAction, ConfigModal, ConfigUiState, SshSuggestionItem};
    use tokio::sync::mpsc;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut state = two_node_state(true);
    state.config_ui = ConfigUiState::new(
        state.config_ui.snapshot.clone(),
        vec![
            SshSuggestionItem {
                host: "gamma-box".to_owned(),
                source_label: "ssh_config".to_owned(),
            },
            SshSuggestionItem {
                host: "delta-box".to_owned(),
                source_label: "known_hosts".to_owned(),
            },
        ],
        4,
    );
    state.set_config_action_tx(tx);
    state.select_tab(state.config_tab_index());

    // Open Add modal.
    state.handle_key(KeyEvent::from(KeyCode::Char('a')));
    assert!(matches!(state.config_ui.modal, ConfigModal::AddNode(_)));
    let modal_screen = render_to_string(&state, 100, 30);
    assert!(modal_screen.contains("gamma-box"));
    assert!(modal_screen.contains("4 hashed entries not listable"));

    // Type 'q' and '1' in filter: must NOT quit or switch tabs!
    state.handle_key(KeyEvent::from(KeyCode::Char('q')));
    assert!(!state.should_quit);
    assert!(state.is_config_tab());
    state.handle_key(KeyEvent::from(KeyCode::Backspace));

    // Fuzzy filter for "gam" -> selects gamma-box, Enter adds it.
    for ch in ['g', 'a', 'm'] {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(matches!(state.config_ui.modal, ConfigModal::None));
    assert_eq!(state.config_ui.snapshot.nodes.len(), 3);
    assert_eq!(state.config_ui.snapshot.nodes[2].name, "gamma-box");
    assert!(matches!(rx.try_recv().unwrap(), ConfigAction::Apply(_)));

    // Edit selected node (gamma-box): change color to #FF00AA.
    state.handle_key(KeyEvent::from(KeyCode::Char('e')));
    assert!(matches!(state.config_ui.modal, ConfigModal::EditNode(_)));
    // Move to Color field (Name -> Host -> Interval -> Tier -> Color = 4 Downs).
    for _ in 0..4 {
        state.handle_key(KeyEvent::from(KeyCode::Down));
    }
    for ch in ['#', 'F', 'F', '0', '0', 'A', 'A'] {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(matches!(state.config_ui.modal, ConfigModal::None));
    assert_eq!(
        state.config_ui.snapshot.nodes[2].color,
        Some(ThemeColor::from_hex("#FF00AA").unwrap())
    );
    assert_eq!(
        state.node_colors.get(&NodeId::new("gamma-box")).copied(),
        Some(ThemeColor::from_hex("#FF00AA").unwrap())
    );
    assert!(matches!(rx.try_recv().unwrap(), ConfigAction::Apply(_)));

    // Delete confirm: 'd' then 'n' cancels; 'd' then 'y' deletes.
    state.handle_key(KeyEvent::from(KeyCode::Char('d')));
    assert!(matches!(
        state.config_ui.modal,
        ConfigModal::ConfirmDelete { .. }
    ));
    state.handle_key(KeyEvent::from(KeyCode::Char('n')));
    assert!(matches!(state.config_ui.modal, ConfigModal::None));
    assert_eq!(state.config_ui.snapshot.nodes.len(), 3);

    state.handle_key(KeyEvent::from(KeyCode::Char('d')));
    state.handle_key(KeyEvent::from(KeyCode::Char('y')));
    assert_eq!(state.config_ui.snapshot.nodes.len(), 2);
    assert!(matches!(rx.try_recv().unwrap(), ConfigAction::Apply(_)));

    // Save: 's' emits ConfigAction::Save.
    state.handle_key(KeyEvent::from(KeyCode::Char('s')));
    assert!(matches!(rx.try_recv().unwrap(), ConfigAction::Save(_)));
    let saved_screen = render_to_string(&state, 100, 30);
    assert!(saved_screen.contains("Saving config..."));
}

#[test]
fn per_node_custom_color_overrides_okabe_ito_in_tab_bar() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::collections::HashMap;

    let custom = ThemeColor::from_hex("#123456").unwrap();
    let mut colors = HashMap::new();
    colors.insert(NodeId::new("node-a"), custom);
    let state = two_node_state(true).with_node_colors(colors);

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ct_tui::render(f, &state)).unwrap();
    let buf = terminal.backend().buffer();
    let has_custom_fg = buf
        .content()
        .iter()
        .any(|cell| cell.symbol() == "■" && cell.fg == Color::Rgb(0x12, 0x34, 0x56));
    assert!(
        has_custom_fg,
        "expected custom node color #123456 on ■ indicator"
    );
}

#[test]
fn config_tab_blocks_process_keys_and_help_overlay_blocks_config_keys() {
    let mut state = two_node_state(true);
    state.select_tab(state.config_tab_index());
    assert!(state.is_config_tab());

    let initial_cpu_mode = state.cpu_mode;
    let initial_theme = state.theme.name.clone();

    // 'p' must not toggle show_processes on the Config tab.
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    assert!(!state.show_processes);

    // '/' must not activate proc_filter_active even if show_processes is true.
    state.show_processes = true;
    state.handle_key(KeyEvent::from(KeyCode::Char('/')));
    assert!(!state.proc_filter_active);

    // 'c' must not cycle the CPU mode on the Config tab; 't' cycles the theme (no text input
    // exists outside modals, which swallow every key).
    state.handle_key(KeyEvent::from(KeyCode::Char('c')));
    assert_eq!(state.cpu_mode, initial_cpu_mode);
    state.handle_key(KeyEvent::from(KeyCode::Char('t')));
    assert_ne!(state.theme.name, initial_theme);
    // Inside a modal, 't' is typed text and must not change the theme.
    let themed = state.theme.name.clone();
    state.handle_key(KeyEvent::from(KeyCode::Char('a')));
    state.handle_key(KeyEvent::from(KeyCode::Char('t')));
    assert_eq!(state.theme.name, themed);
    state.handle_key(KeyEvent::from(KeyCode::Esc));

    // '?' opens help; 'Space' behind help must not toggle node enabled state.
    state.handle_key(KeyEvent::from(KeyCode::Char('?')));
    assert!(state.show_help);
    assert!(state.config_ui.snapshot.nodes[0].enabled);
    state.handle_key(KeyEvent::from(KeyCode::Char(' ')));
    assert!(state.config_ui.snapshot.nodes[0].enabled);

    state.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(!state.show_help);
}

#[test]
fn config_tab_rejects_duplicate_node_names() {
    use ct_tui::{
        ConfigModal, ConfigNodeEntry, ConfigSnapshot, ConfigTier, ConfigUiState, SshSuggestionItem,
    };

    let snapshot = ConfigSnapshot {
        interval_secs: 2.0,
        theme: Some("btop-default".to_owned()),
        palette: "okabe-ito".to_owned(),
        nodes: vec![
            ConfigNodeEntry {
                name: "node-a".to_owned(),
                host: "10.0.0.1".to_owned(),
                enabled: true,
                interval_secs: None,
                tier: ConfigTier::Auto,
                color: None,
            },
            ConfigNodeEntry {
                name: "node-b".to_owned(),
                host: "10.0.0.2".to_owned(),
                enabled: true,
                interval_secs: None,
                tier: ConfigTier::Auto,
                color: None,
            },
        ],
        ..ConfigSnapshot::default()
    };
    let suggestions = vec![SshSuggestionItem {
        host: "node-a".to_owned(),
        source_label: "ssh config".to_owned(),
    }];
    let mut state =
        two_node_state(true).with_config_ui(ConfigUiState::new(snapshot, suggestions, 0));
    state.select_tab(state.config_tab_index());

    // 1. Suggestion pick with name matching existing node-a is rejected.
    state.handle_key(KeyEvent::from(KeyCode::Char('a')));
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    match &state.config_ui.modal {
        ConfigModal::AddNode(modal) => {
            assert!(modal
                .error
                .as_deref()
                .unwrap_or("")
                .contains("already exists"));
        }
        other => panic!("expected AddNode modal with error, got {other:?}"),
    }
    assert_eq!(state.config_ui.snapshot.nodes.len(), 2);

    // 2. Custom add form with duplicate name "node-a" is rejected.
    state.handle_key(KeyEvent::from(KeyCode::Tab));
    assert!(matches!(state.config_ui.modal, ConfigModal::EditNode(_)));
    // Host field is active; type "10.0.0.3", move to Name (Up), type "node-a".
    for ch in "10.0.0.3".chars() {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Up));
    for ch in "node-a".chars() {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    match &state.config_ui.modal {
        ConfigModal::EditNode(form) => {
            assert!(form
                .error
                .as_deref()
                .unwrap_or("")
                .contains("already exists"));
        }
        other => panic!("expected EditNode modal with error, got {other:?}"),
    }
    assert_eq!(state.config_ui.snapshot.nodes.len(), 2);
    state.handle_key(KeyEvent::from(KeyCode::Esc));

    // 3. Edit node-b (index 1) and try renaming to "node-a" -> rejected.
    state.handle_key(KeyEvent::from(KeyCode::Down));
    state.handle_key(KeyEvent::from(KeyCode::Char('e')));
    for _ in 0.."node-b".len() {
        state.handle_key(KeyEvent::from(KeyCode::Backspace));
    }
    for ch in "node-a".chars() {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    match &state.config_ui.modal {
        ConfigModal::EditNode(form) => {
            assert!(form
                .error
                .as_deref()
                .unwrap_or("")
                .contains("already exists"));
        }
        other => panic!("expected EditNode modal with error, got {other:?}"),
    }
    assert_eq!(state.config_ui.snapshot.nodes[1].name, "node-b");
}

#[test]
fn config_tab_resets_node_view_on_host_change_and_clears_stale_cgroup_filter() {
    use ct_proto::{CgroupId, NodeState};
    use ct_tui::ConfigModal;

    let mut state = two_node_state(true);
    let node_a = NodeId::new("node-a");
    let node_b = NodeId::new("node-b");
    state.apply_event(NodeEvent::Sample {
        node: node_a.clone(),
        sample: synthetic_sample(),
    });
    assert!(state.nodes[&node_a].latest.is_some());
    assert!(!state.nodes[&node_a].history.is_empty());

    state.proc_cgroup_filter = Some((node_b.clone(), CgroupId::from("system.slice")));
    state.select_tab(state.config_tab_index());

    // Edit node-a's host -> NodeView must be reset.
    state.handle_key(KeyEvent::from(KeyCode::Char('e')));
    assert!(matches!(state.config_ui.modal, ConfigModal::EditNode(_)));
    state.handle_key(KeyEvent::from(KeyCode::Down)); // Host field
    for ch in "-new".chars() {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(matches!(state.config_ui.modal, ConfigModal::None));

    let view_a = &state.nodes[&node_a];
    assert_eq!(view_a.state, NodeState::Connecting);
    assert!(view_a.latest.is_none());
    assert!(view_a.history.is_empty());
    assert_eq!(view_a.processes.len(), 0);
    assert_eq!(view_a.cgroups.len(), 0);

    // Disable node-b -> proc_cgroup_filter for node-b must be cleared.
    state.handle_key(KeyEvent::from(KeyCode::Down));
    state.handle_key(KeyEvent::from(KeyCode::Char(' ')));
    assert!(state.proc_cgroup_filter.is_none());
}

#[test]
fn tree_hides_kernel_threads_by_default_and_x_toggles_them() {
    let mut state = sample_processes_state();
    let mk = |pid: u32, ppid: u32, cmd: &str, mem: u64| ct_proto::ProcessSample {
        pid,
        ppid,
        uid: 0,
        user: "root".to_owned(),
        cpu_pct: 0.0,
        mem_bytes: mem,
        state: 'S',
        command: cmd.to_owned(),
        cgroup: None,
    };
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-b"),
        processes: vec![
            mk(1, 0, "/sbin/init", 1 << 20),
            mk(2, 0, "[kthreadd]", 0),
            mk(30, 2, "[kworker/0:1]", 0),
            mk(31, 2, "[rcu_gp]", 0),
            mk(77, 1, "user-daemon", 1 << 20),
        ],
        omitted: 0,
    });
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    state.handle_key(KeyEvent::from(KeyCode::Char('T')));
    let hidden = render_to_string(&state, 120, 40);
    assert!(hidden.contains("user-daemon"));
    assert!(!hidden.contains("kthreadd"));
    assert!(!hidden.contains("kworker/0:1"));

    state.handle_key(KeyEvent::from(KeyCode::Char('x')));
    assert!(state.proc_show_kthreads);
    let shown = render_to_string(&state, 120, 40);
    assert!(shown.contains("[tree +kthreads]"));
    assert!(shown.contains("[kthreadd]"));
    assert!(shown.contains("[kworker/0:1]"));

    let help = {
        state.handle_key(KeyEvent::from(KeyCode::Char('?')));
        render_to_string(&state, 120, 50)
    };
    assert!(help.contains("kernel threads"));
}

#[test]
fn process_node_column_fits_longest_node_name() {
    let mut state = sample_processes_state();
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    let screen = render_to_string(&state, 120, 40);
    assert!(screen.contains("node-a"));
    assert!(!screen.contains("node-~"));

    let nodes = vec![NodeId::new("localhost")];
    let mut state = TuiState::new(nodes, Theme::btop_default());
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("localhost"),
        processes: vec![ct_proto::ProcessSample {
            pid: 5,
            ppid: 1,
            uid: 0,
            user: "root".to_owned(),
            cpu_pct: 3.0,
            mem_bytes: 1 << 20,
            state: 'S',
            command: "svc".to_owned(),
            cgroup: None,
        }],
        omitted: 0,
    });
    state.show_processes = true;
    let screen = render_to_string(&state, 120, 40);
    assert!(screen.contains("localhost"));
    assert!(!screen.contains("localho~"));
}

#[test]
fn containers_children_render_directly_under_their_parent_with_branch_glyphs() {
    use ct_proto::{CgroupKind, CgroupNet};
    let mut state = TuiState::new(vec![NodeId::new("node-a")], Theme::btop_default());
    let unit = |id: &str, name: &str, parent: &str, cpu: f64| {
        make_cgroup_sample(
            id,
            CgroupKind::SystemdUnit,
            name,
            None,
            Some(parent),
            cpu,
            8,
            (0.0, 0.0),
            1,
            CgroupNet::Host,
        )
    };
    let ct = |id: &str, name: &str, cpu: f64| {
        make_cgroup_sample(
            id,
            CgroupKind::IncusLxc,
            name,
            None,
            None,
            cpu,
            64,
            (0.0, 0.0),
            5,
            CgroupNet::Unreadable,
        )
    };
    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups: vec![
            ct("/lxc.payload.alpha", "alpha", 9.0),
            ct("/lxc.payload.beta", "beta", 5.0),
            unit(
                "/lxc.payload.alpha/system.slice/a1.service",
                "a1.service",
                "/lxc.payload.alpha",
                2.0,
            ),
            unit(
                "/lxc.payload.alpha/system.slice/a2.service",
                "a2.service",
                "/lxc.payload.alpha",
                1.0,
            ),
            unit(
                "/lxc.payload.beta/system.slice/b1.service",
                "b1.service",
                "/lxc.payload.beta",
                0.0,
            ),
        ],
        omitted: 0,
        no_rates: Vec::new(),
    });
    state.select_tab(state.containers_tab_index());
    let screen = render_to_string(&state, 140, 20);
    let pos = |needle: &str| {
        screen
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle}"))
    };
    assert!(pos("alpha") < pos("├─ a1.service"));
    assert!(pos("├─ a1.service") < pos("└─ a2.service"));
    assert!(pos("└─ a2.service") < pos("beta"));
    assert!(pos("beta") < pos("└─ b1.service"));
    // Containers keep "n/a" for an unreadable netns; units without data show "-".
    assert!(screen.contains("n/a"));
}

#[test]
fn non_container_rows_without_net_data_show_dash_not_na() {
    use ct_proto::{CgroupKind, CgroupNet};
    let mut state = TuiState::new(vec![NodeId::new("node-a")], Theme::btop_default());
    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups: vec![make_cgroup_sample(
            "/user.slice/user-1000.slice/user@1000.service",
            CgroupKind::SystemdUser,
            "1000",
            None,
            None,
            1.0,
            8,
            (0.0, 0.0),
            3,
            CgroupNet::Unreadable,
        )],
        omitted: 0,
        no_rates: Vec::new(),
    });
    state.select_tab(state.containers_tab_index());
    let screen = render_to_string(&state, 140, 12);
    assert!(!screen.contains("n/a"));
}

fn single_node_state_with_cores(n: u32) -> TuiState {
    let node = NodeId::new("node-a");
    let mut state = TuiState::new(vec![node.clone()], Theme::btop_default());
    state.apply_event(NodeEvent::StateChanged {
        node: node.clone(),
        state: NodeState::Up { tier: Tier::Tier0 },
    });
    let mut sample = synthetic_sample();
    if let Some(cpu) = sample.cpu.as_mut() {
        cpu.cores = (0..n)
            .map(|id| ct_proto::CoreSample {
                id,
                total_pct: f64::from(id % 4) * 30.0,
            })
            .collect();
    }
    state.apply_event(NodeEvent::Sample { node, sample });
    state
}

#[test]
fn single_node_cores_panel_shows_a_bar_for_every_core() {
    let state = single_node_state_with_cores(16);
    let screen = render_to_string(&state, 120, 40);
    for id in 0..16 {
        assert!(
            screen
                .lines()
                .any(|l| l.contains(&format!("{id:>2} [■")) || l.contains(&format!("{id:>2} [□"))),
            "core {id} bar missing:\n{screen}"
        );
    }
    assert!(!screen.contains("more"));
}

#[test]
fn cores_panel_wraps_into_rows_and_marks_truncation() {
    let state = single_node_state_with_cores(256);
    let screen = render_to_string(&state, 60, 16);
    assert!(screen.contains("more"), "{screen}");
}

#[test]
fn cores_panel_groups_multi_node_cores_with_same_bar_style() {
    let state = three_node_state(true);
    let screen = render_to_string(&state, 100, 40);
    let rows: Vec<&str> = screen.lines().filter(|l| l.contains(" [")).collect();
    assert!(rows.iter().any(|l| l.contains("node-a")), "{screen}");
    assert!(rows.iter().any(|l| l.contains("node-b")), "{screen}");
    assert!(rows.iter().any(|l| l.contains("node-c")), "{screen}");
}

#[test]
fn footers_on_every_tab_offer_help_and_tab_hints() {
    let mut state = three_node_state(true);
    for tab in 0..state.tab_count() {
        state.select_tab(tab);
        let screen = render_to_string(&state, 120, 30);
        let footer = screen.lines().last().unwrap_or_default().to_owned();
        assert!(footer.contains("? help"), "tab {tab} footer: {footer}");
        assert!(
            footer.contains("Tab/1-9 tabs"),
            "tab {tab} footer: {footer}"
        );
    }
}

#[test]
fn narrow_all_view_disk_rows_keep_utilisation_visible() {
    let state = three_node_state(true);
    let screen = render_to_string(&state, 80, 40);
    assert!(
        screen.lines().any(|l| l.contains("37.5%")),
        "disk utilisation clipped:\n{screen}"
    );
}

#[test]
fn small_overview_keeps_every_node_visible_in_cores_panel() {
    let mut state = two_node_state(true);
    for id in ["node-a", "node-b"] {
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new(id),
            sample: sample_with_cores(32, 55.0),
        });
    }
    for (w, h) in [(100u16, 30u16), (80, 24), (120, 30)] {
        let screen = render_to_string(&state, w, h);
        let rows: Vec<&str> = screen.lines().collect();
        for id in ["node-a", "node-b"] {
            // The label shows up in the Cores panel (a row with a core bar) for every node.
            assert!(
                rows.iter().any(|l| l.contains(id) && l.contains('[')),
                "{id} missing from Cores panel at {w}x{h}:\n{screen}"
            );
        }
    }
}

#[test]
fn tier_fallback_badge_renders_on_overview_and_node_tab() {
    let mut state = two_node_state(true);
    state.apply_event(NodeEvent::TierFallback {
        node: NodeId::new("node-a"),
        reason: Some(ct_proto::FallbackReason::AgentTooOld),
    });
    state.apply_event(NodeEvent::TierFallback {
        node: NodeId::new("node-b"),
        reason: Some(ct_proto::FallbackReason::AgentTooNew),
    });

    let overview = render_to_string(&state, 140, 30);
    assert!(
        overview.contains("UP (Tier0, agent too old)"),
        "missing too-old badge on overview:\n{overview}"
    );
    assert!(
        overview.contains("UP (Tier0, agent too new)"),
        "missing too-new badge on overview:\n{overview}"
    );

    state.select_tab(1);
    let node_a_tab = render_to_string(&state, 140, 30);
    assert!(
        node_a_tab.contains("UP (Tier0, agent too old)"),
        "missing too-old badge on node tab:\n{node_a_tab}"
    );
}

#[test]
fn processes_seven_digit_pid_aligns_header_and_rows() {
    let mut state = sample_processes_state();
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-a"),
        processes: vec![
            ct_proto::ProcessSample {
                pid: 1,
                ppid: 0,
                uid: 0,
                user: "root".to_owned(),
                cpu_pct: 5.0,
                mem_bytes: 16 * 1024 * 1024,
                state: 'S',
                command: "/sbin/init".to_owned(),
                cgroup: None,
            },
            ct_proto::ProcessSample {
                pid: 3_859_490,
                ppid: 1,
                uid: 1000,
                user: "alice".to_owned(),
                cpu_pct: 75.0,
                mem_bytes: 128 * 1024 * 1024,
                state: 'R',
                command: "big-pid-worker".to_owned(),
                cgroup: None,
            },
        ],
        omitted: 0,
    });
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    let screen = render_to_string(&state, 120, 30);

    let header = screen
        .lines()
        .find(|l| l.contains("PID") && l.contains("USER") && l.contains("COMMAND"))
        .expect("process header line missing");
    let row_big = screen
        .lines()
        .find(|l| l.contains("big-pid-worker"))
        .expect("7-digit PID row missing");
    let row_init = screen
        .lines()
        .find(|l| l.contains("/sbin/init"))
        .expect("PID 1 row missing");

    let user_col_hdr = header.find("USER").unwrap();
    let user_col_big = row_big.find("alice").unwrap();
    let user_col_init = row_init.find("root").unwrap();
    assert_eq!(user_col_hdr, user_col_big, "{header}\n{row_big}");
    assert_eq!(user_col_hdr, user_col_init, "{header}\n{row_init}");

    let cmd_col_hdr = header.find("COMMAND").unwrap();
    let cmd_col_big = row_big.find("big-pid-worker").unwrap();
    let cmd_col_init = row_init.find("/sbin/init").unwrap();
    assert_eq!(cmd_col_hdr, cmd_col_big, "{header}\n{row_big}");
    assert_eq!(cmd_col_hdr, cmd_col_init, "{header}\n{row_init}");
}

#[test]
fn process_per_node_limit_l_key_limits_each_node_fairly() {
    let mut state = TuiState::new(
        vec![NodeId::new("node-a"), NodeId::new("node-b")],
        Theme::btop_default(),
    );
    let mk = |pid: u32, cpu: f64, cmd: &str| ct_proto::ProcessSample {
        pid,
        ppid: 1,
        uid: 0,
        user: "root".to_owned(),
        cpu_pct: cpu,
        mem_bytes: 16 * 1024 * 1024,
        state: 'S',
        command: cmd.to_owned(),
        cgroup: None,
    };
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-a"),
        processes: vec![
            mk(101, 90.0, "a-top1"),
            mk(102, 80.0, "a-top2"),
            mk(103, 10.0, "a-low3"),
            mk(104, 5.0, "a-low4"),
        ],
        omitted: 0,
    });
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-b"),
        processes: vec![
            mk(201, 30.0, "b-top1"),
            mk(202, 20.0, "b-top2"),
            mk(203, 2.0, "b-low3"),
        ],
        omitted: 0,
    });
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    assert_eq!(state.proc_per_node_limit, None);

    // Cycle `l`: None -> 1 -> 2 -> 3 -> 5 -> None.
    state.handle_key(KeyEvent::from(KeyCode::Char('l')));
    assert_eq!(state.proc_per_node_limit, Some(1));
    let s1 = render_to_string(&state, 120, 30);
    assert!(s1.contains("Processes (2)"), "{s1}");
    assert!(s1.contains("[top 1/node]"), "{s1}");
    assert!(s1.contains("a-top1"));
    assert!(s1.contains("b-top1"));
    assert!(!s1.contains("a-top2"));
    assert!(!s1.contains("b-top2"));

    state.handle_key(KeyEvent::from(KeyCode::Char('l')));
    assert_eq!(state.proc_per_node_limit, Some(2));
    let s2 = render_to_string(&state, 120, 30);
    assert!(s2.contains("Processes (4)"), "{s2}");
    assert!(s2.contains("[top 2/node]"), "{s2}");
    assert!(s2.contains("a-top1") && s2.contains("a-top2"));
    assert!(s2.contains("b-top1") && s2.contains("b-top2"));
    assert!(!s2.contains("a-low3"));
    assert!(!s2.contains("b-low3"));

    // Also verify tree mode respects per-node limit.
    state.handle_key(KeyEvent::from(KeyCode::Char('T')));
    let s2_tree = render_to_string(&state, 120, 30);
    assert!(s2_tree.contains("Processes (4)"), "{s2_tree}");
    assert!(s2_tree.contains("a-top2") && s2_tree.contains("b-top2"));
    assert!(!s2_tree.contains("a-low3"));
    state.handle_key(KeyEvent::from(KeyCode::Char('T')));

    state.handle_key(KeyEvent::from(KeyCode::Char('l')));
    assert_eq!(state.proc_per_node_limit, Some(3));
    state.handle_key(KeyEvent::from(KeyCode::Char('l')));
    assert_eq!(state.proc_per_node_limit, Some(5));
    state.handle_key(KeyEvent::from(KeyCode::Char('l')));
    assert_eq!(state.proc_per_node_limit, None);
    let s_all = render_to_string(&state, 120, 30);
    assert!(s_all.contains("Processes (7)"), "{s_all}");
    assert!(!s_all.contains("[top "), "{s_all}");
}

#[test]
fn process_basename_b_key_strips_exe_path_and_keeps_args_and_kthreads() {
    let mut state = TuiState::new(vec![NodeId::new("node-a")], Theme::btop_default());
    let mk = |pid: u32, ppid: u32, cpu: f64, mem: u64, cmd: &str| ct_proto::ProcessSample {
        pid,
        ppid,
        uid: 0,
        user: "root".to_owned(),
        cpu_pct: cpu,
        mem_bytes: mem,
        state: 'S',
        command: cmd.to_owned(),
        cgroup: None,
    };
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-a"),
        processes: vec![
            mk(
                10,
                1,
                40.0,
                64 * 1024 * 1024,
                "/usr/lib/jvm/java-25/bin/java -Xmx4G -jar /opt/srv/app.jar",
            ),
            mk(20, 1, 15.0, 16 * 1024 * 1024, "/usr/bin/ceph-osd -n osd.0"),
            mk(30, 2, 1.0, 0, "[kworker/0:1-events]"),
            mk(40, 1, 0.5, 8 * 1024 * 1024, "python3 /srv/app/worker.py"),
        ],
        omitted: 0,
    });
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    assert!(!state.proc_basename);

    let full = render_to_string(&state, 140, 30);
    assert!(full.contains("/usr/lib/jvm/java-25/bin/java -Xmx4G -jar /opt/srv/app.jar"));
    assert!(full.contains("[kworker/0:1-events]"));

    state.handle_key(KeyEvent::from(KeyCode::Char('b')));
    assert!(state.proc_basename);
    let base = render_to_string(&state, 140, 30);
    assert!(base.contains("[base]"), "{base}");
    assert!(base.contains("java -Xmx4G -jar /opt/srv/app.jar"), "{base}");
    assert!(!base.contains("/usr/lib/jvm/java-25/bin/java"), "{base}");
    assert!(base.contains("ceph-osd -n osd.0"), "{base}");
    assert!(!base.contains("/usr/bin/ceph-osd"), "{base}");
    assert!(base.contains("[kworker/0:1-events]"), "{base}");
    assert!(base.contains("python3 /srv/app/worker.py"), "{base}");

    // Toggle off restores full paths.
    state.handle_key(KeyEvent::from(KeyCode::Char('b')));
    assert!(!state.proc_basename);
    let restored = render_to_string(&state, 140, 30);
    assert!(restored.contains("/usr/bin/ceph-osd -n osd.0"));
}

#[test]
fn containers_kind_filter_f_key_filters_kinds_and_promotes_nested_children() {
    let mut state = sample_cgroups_state();
    assert_eq!(state.cgroup_kind_filter, ct_tui::CgroupKindFilter::All);

    // Cycle `f` -> IncusLxc.
    state.handle_key(KeyEvent::from(KeyCode::Char('f')));
    assert_eq!(state.cgroup_kind_filter, ct_tui::CgroupKindFilter::IncusLxc);
    let s_incus = render_to_string(&state, 120, 30);
    assert!(
        s_incus.contains("Containers (1) [grp:none] [cpu↓] [kind:incus]"),
        "{s_incus}"
    );
    assert!(s_incus.contains("web-01"));
    assert!(!s_incus.contains("api-proxy"));
    assert!(!s_incus.contains("deadbeef1234"));
    assert!(!s_incus.contains("ssh.service"));

    // Cycle `f` -> Docker (nested under web-01; parent filtered out -> promoted to root).
    state.handle_key(KeyEvent::from(KeyCode::Char('f')));
    assert_eq!(state.cgroup_kind_filter, ct_tui::CgroupKindFilter::Docker);
    let s_docker = render_to_string(&state, 120, 30);
    assert!(
        s_docker.contains("Containers (1) [grp:none] [cpu↓] [kind:docker]"),
        "{s_docker}"
    );
    assert!(s_docker.contains("api-proxy"));
    assert!(!s_docker.contains("└─ api-proxy"), "{s_docker}");
    assert!(!s_docker.contains("web-01"));

    // Cycle `f` -> Podman.
    state.handle_key(KeyEvent::from(KeyCode::Char('f')));
    assert_eq!(state.cgroup_kind_filter, ct_tui::CgroupKindFilter::Podman);
    let s_podman = render_to_string(&state, 120, 30);
    assert!(s_podman.contains("[kind:podman]"), "{s_podman}");
    assert!(s_podman.contains("deadbeef1234"));
    assert!(!s_podman.contains("web-01"));

    // Cycle `f` -> Nspawn (0 matches) -> Kubernetes (0 matches): shows empty-match message.
    state.handle_key(KeyEvent::from(KeyCode::Char('f')));
    assert_eq!(state.cgroup_kind_filter, ct_tui::CgroupKindFilter::Nspawn);
    let s_empty = render_to_string(&state, 120, 30);
    assert!(s_empty.contains("(no matching containers)"), "{s_empty}");
    assert!(!s_empty.contains("waiting for container scan"), "{s_empty}");

    // Remaining cycles return to All.
    for expected in [
        ct_tui::CgroupKindFilter::Kubernetes,
        ct_tui::CgroupKindFilter::SystemdUnit,
        ct_tui::CgroupKindFilter::SystemdUser,
        ct_tui::CgroupKindFilter::All,
    ] {
        state.handle_key(KeyEvent::from(KeyCode::Char('f')));
        assert_eq!(state.cgroup_kind_filter, expected);
    }
}

fn find_text_xy(buf: &Buffer, needle: &str) -> (usize, usize) {
    let s = buffer_to_string(buf);
    for (y, line) in s.lines().enumerate() {
        if let Some(byte_idx) = line.find(needle) {
            let col = line[..byte_idx].chars().count();
            return (col, y);
        }
    }
    panic!("missing {needle} in:\n{s}");
}

fn side_pane_sample_cgroups() -> Vec<ct_proto::CgroupSample> {
    vec![
        make_cgroup_sample(
            "/lxc.payload.web-01",
            ct_proto::CgroupKind::IncusLxc,
            "web-01",
            None,
            None,
            33.0,
            256,
            (0.0, 0.0),
            10,
            ct_proto::CgroupNet::Host,
        ),
        make_cgroup_sample(
            "/system.slice/ssh.service",
            ct_proto::CgroupKind::SystemdUnit,
            "ssh.service",
            None,
            None,
            1.0,
            8,
            (0.0, 0.0),
            2,
            ct_proto::CgroupNet::Host,
        ),
    ]
}

#[test]
fn overview_side_pane_processes_layout_controls_and_tiny_sizes() {
    let mut state = sample_processes_state();
    state.handle_key(KeyEvent::from(KeyCode::Char('v')));
    assert_eq!(state.side_pane, ct_tui::SidePaneMode::Processes);

    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-a"),
        processes: vec![
            ct_proto::ProcessSample {
                pid: 42,
                ppid: 1,
                uid: 1000,
                user: "alice".to_owned(),
                cpu_pct: 65.5,
                mem_bytes: 128 * 1024 * 1024,
                state: 'R',
                command: "/usr/bin/python3 -m worker".to_owned(),
                cgroup: None,
            },
            ct_proto::ProcessSample {
                pid: 99,
                ppid: 42,
                uid: 1000,
                user: "alice".to_owned(),
                cpu_pct: 5.0,
                mem_bytes: 32 * 1024 * 1024,
                state: 'S',
                command: "/usr/bin/helper".to_owned(),
                cgroup: None,
            },
        ],
        omitted: 0,
    });
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-b"),
        processes: vec![ct_proto::ProcessSample {
            pid: 10,
            ppid: 1,
            uid: 0,
            user: "root".to_owned(),
            cpu_pct: 25.0,
            mem_bytes: 512 * 1024 * 1024,
            state: 'S',
            command: "postgres: writer".to_owned(),
            cgroup: None,
        }],
        omitted: 0,
    });

    let buf_procs = render_to_buffer(&state, 120, 36);
    let screen_procs = buffer_to_string(&buf_procs);
    let (cpu_col, cpu_row) = find_text_xy(&buf_procs, "CPU [stacked]");
    let (pane_col, pane_row) = find_text_xy(&buf_procs, "Processes (3)");
    let (mem_col, mem_row) = find_text_xy(&buf_procs, "Memory");
    assert_eq!(cpu_row, pane_row, "{screen_procs}");
    assert!(pane_col > cpu_col, "{screen_procs}");
    assert!(pane_row < mem_row, "{screen_procs}");
    assert!(mem_col >= pane_col.saturating_sub(2), "{screen_procs}");

    // `l` and `b` controls work directly on Processes side pane, while `n` toggles Net mode.
    state.handle_key(KeyEvent::from(KeyCode::Char('l')));
    state.handle_key(KeyEvent::from(KeyCode::Char('b')));
    state.handle_key(KeyEvent::from(KeyCode::Char('n')));
    assert_eq!(state.net_mode, ct_tui::NetViewMode::PerNode);
    let screen_procs_opts = render_to_string(&state, 120, 36);
    assert!(
        screen_procs_opts.contains("Net [per-node]"),
        "{screen_procs_opts}"
    );
    assert!(
        screen_procs_opts.contains("Processes (2)"),
        "{screen_procs_opts}"
    );
    assert!(
        screen_procs_opts.contains("python3 -m worker"),
        "{screen_procs_opts}"
    );
    assert!(
        !screen_procs_opts.contains("/usr/bin/python3"),
        "{screen_procs_opts}"
    );

    // Tiny terminal sizes (including 20x5 and threshold 76x5) stay panic-free.
    for (w, h) in [(0, 0), (1, 1), (20, 5), (75, 24), (76, 5), (76, 10)] {
        let _ = render_to_string(&state, w, h);
    }
}

#[test]
fn overview_side_pane_containers_layout_kind_filter_and_tiny_sizes() {
    let mut state = sample_processes_state();
    state.handle_key(KeyEvent::from(KeyCode::Char('v')));
    state.handle_key(KeyEvent::from(KeyCode::Char('v')));
    assert_eq!(state.side_pane, ct_tui::SidePaneMode::Containers);

    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups: side_pane_sample_cgroups(),
        omitted: 0,
        no_rates: Vec::new(),
    });

    let buf_cg = render_to_buffer(&state, 120, 36);
    let (cpu_left, cpu_top) = find_text_xy(&buf_cg, "CPU [stacked]");
    let (pane_left, pane_top) = find_text_xy(&buf_cg, "Containers (2)");
    let (_, mem_top) = find_text_xy(&buf_cg, "Memory");
    assert_eq!(cpu_top, pane_top);
    assert!(pane_left > cpu_left);
    assert!(pane_top < mem_top);

    state.handle_key(KeyEvent::from(KeyCode::Char('f')));
    assert_eq!(state.cgroup_kind_filter, ct_tui::CgroupKindFilter::IncusLxc);
    let screen_cg_filtered = render_to_string(&state, 120, 36);
    assert!(
        screen_cg_filtered.contains("Containers (1)"),
        "{screen_cg_filtered}"
    );
    assert!(
        screen_cg_filtered.contains("[kind:incus]"),
        "{screen_cg_filtered}"
    );
    assert!(screen_cg_filtered.contains("web-01"));
    assert!(!screen_cg_filtered.contains("ssh.service"));

    for (w, h) in [(0, 0), (1, 1), (20, 5), (75, 24), (76, 5), (76, 10)] {
        let _ = render_to_string(&state, w, h);
    }

    state.handle_key(KeyEvent::from(KeyCode::Char('v')));
    assert_eq!(state.side_pane, ct_tui::SidePaneMode::Off);
}

#[test]
fn overview_side_pane_toggles_watch_channels_and_clears_caches() {
    let (proc_tx, proc_rx) = tokio::sync::watch::channel(false);
    let (cg_tx, cg_rx) = tokio::sync::watch::channel(false);

    let mut state = sample_processes_state();
    state.set_proc_visible_tx(proc_tx);
    state.set_cgroup_visible_tx(cg_tx);
    assert!(!*proc_rx.borrow());
    assert!(!*cg_rx.borrow());

    // `v`: Off -> Processes enables proc watch, keeps cgroup watch off.
    state.handle_key(KeyEvent::from(KeyCode::Char('v')));
    assert_eq!(state.side_pane, ct_tui::SidePaneMode::Processes);
    assert!(*proc_rx.borrow());
    assert!(!*cg_rx.borrow());

    // `v`: Processes -> Containers disables proc watch, clears proc cache, enables cgroup watch.
    state.handle_key(KeyEvent::from(KeyCode::Char('v')));
    assert_eq!(state.side_pane, ct_tui::SidePaneMode::Containers);
    assert!(!*proc_rx.borrow());
    assert!(*cg_rx.borrow());
    assert_eq!(state.nodes[&NodeId::new("node-a")].processes, []);

    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups: vec![make_cgroup_sample(
            "/lxc.payload.web-01",
            ct_proto::CgroupKind::IncusLxc,
            "web-01",
            None,
            None,
            33.0,
            256,
            (0.0, 0.0),
            10,
            ct_proto::CgroupNet::Host,
        )],
        omitted: 0,
        no_rates: Vec::new(),
    });

    // `p` while Containers side pane is active enables proc watch, stops cgroup watch, and blocks `v`.
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    assert!(state.show_processes);
    assert!(*proc_rx.borrow());
    assert!(!*cg_rx.borrow());
    state.handle_key(KeyEvent::from(KeyCode::Char('v')));
    assert_eq!(state.side_pane, ct_tui::SidePaneMode::Containers);

    // Closing `p` restores Containers side pane cgroup watch.
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    assert!(!state.show_processes);
    assert!(!*proc_rx.borrow());
    assert!(*cg_rx.borrow());

    // Switching to Config tab disables cgroup watch; returning to Overview re-enables it.
    state.select_tab(state.config_tab_index());
    assert!(!*cg_rx.borrow());
    state.select_tab(0);
    assert!(*cg_rx.borrow());

    // `v`: Containers -> Off disables cgroup watch and clears cgroup cache.
    state.handle_key(KeyEvent::from(KeyCode::Char('v')));
    assert_eq!(state.side_pane, ct_tui::SidePaneMode::Off);
    assert!(!*proc_rx.borrow());
    assert!(!*cg_rx.borrow());
    assert_eq!(state.nodes[&NodeId::new("node-a")].cgroups, []);
}

#[test]
fn panel_titles_say_how_many_entries_a_scan_omitted() {
    let mut state = sample_processes_state();
    state.handle_key(KeyEvent::from(KeyCode::Char('p')));
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-b"),
        processes: Vec::new(),
        omitted: 45,
    });
    assert!(render_to_string(&state, 120, 40).contains("45 omitted) ["));

    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-b"),
        processes: Vec::new(),
        omitted: 0,
    });
    assert!(!render_to_string(&state, 120, 40).contains("omitted"));
}

#[test]
fn containers_tab_title_says_how_many_cgroups_a_scan_omitted() {
    let mut state = sample_cgroups_state();
    assert!(state.is_containers_tab());
    assert!(!render_to_string(&state, 140, 30).contains("omitted"));

    for (node, omitted) in [("node-a", 40), ("node-b", 5)] {
        state.apply_event(NodeEvent::Cgroups {
            node: NodeId::new(node),
            cgroups: side_pane_sample_cgroups(),
            omitted,
            no_rates: Vec::new(),
        });
    }
    let screen = render_to_string(&state, 140, 30);
    assert!(screen.contains("45 omitted) [grp:"), "{screen}");
}

fn connect_agent(state: &mut TuiState, node: &str, version: &str, proto: u32) {
    let node = NodeId::new(node);
    state.apply_event(NodeEvent::AgentConnected {
        node: node.clone(),
        agent: ct_proto::AgentRelease {
            version: version.to_owned(),
            proto,
        },
    });
    state.apply_event(NodeEvent::StateChanged {
        node,
        state: NodeState::Up { tier: Tier::Tier1 },
    });
}

#[test]
fn agent_release_renders_on_overview_and_node_tab_and_marks_differences() {
    let mut state = two_node_state(true);
    "2.0.0".clone_into(&mut state.version);
    connect_agent(&mut state, "node-a", "2.0.0", ct_proto::PROTOCOL_VERSION);
    connect_agent(&mut state, "node-b", "1.9.0", ct_proto::PROTOCOL_VERSION);

    let overview = render_to_string(&state, 140, 30);
    let row = |id: &str| {
        overview
            .lines()
            .find(|l| l.contains(id) && l.contains("agent "))
            .unwrap_or_else(|| panic!("no agent row for {id}:\n{overview}"))
    };
    assert!(row("node-a").contains("agent 2.0.0 p2"), "{overview}");
    assert!(!row("node-a").contains("≠client"), "{overview}");
    assert!(
        row("node-b").contains("agent 1.9.0 p2 ≠client"),
        "{overview}"
    );

    state.select_tab(1);
    let tab = render_to_string(&state, 140, 30);
    assert!(tab.contains("agent 2.0.0 p2"), "{tab}");

    // A difference stays visible on a narrow terminal.
    state.select_tab(2);
    let narrow = render_to_string(&state, 100, 30);
    assert!(narrow.contains("agent 1.9.0 p2 ≠client"), "{narrow}");
}

#[test]
fn agent_release_is_forgotten_when_its_connection_ends() {
    let ends = [
        NodeState::Connecting,
        NodeState::Down {
            reason: DownReason::HostUnreachable,
            retry_at_ms: 0,
        },
        NodeState::Up { tier: Tier::Tier0 },
    ];
    for end in ends {
        let mut state = two_node_state(true);
        connect_agent(&mut state, "node-a", "1.9.0", 1);
        // Stale is the same connection.
        state.apply_event(NodeEvent::StateChanged {
            node: NodeId::new("node-a"),
            state: NodeState::Stale,
        });
        assert!(render_to_string(&state, 140, 30).contains("agent 1.9.0"));

        state.apply_event(NodeEvent::StateChanged {
            node: NodeId::new("node-a"),
            state: end.clone(),
        });
        let screen = render_to_string(&state, 140, 30);
        assert!(!screen.contains("agent 1.9.0"), "{end:?}:\n{screen}");
    }
}

#[test]
fn hostile_agent_version_is_cut_and_neutralised() {
    let mut state = two_node_state(true);
    let evil = format!("9\u{1b}[2J\n\u{202e}{}", "x".repeat(5000));
    connect_agent(&mut state, "node-a", &evil, 1);
    let screen = render_to_string(&state, 140, 30);
    assert!(
        !screen
            .chars()
            .any(|c| c != '\n' && ct_proto::is_terminal_unsafe(c)),
        "{screen}"
    );
    assert!(
        screen.contains("agent 9\u{fffd}[2J\u{fffd}\u{fffd}xxxxxxxxxxxx… p1 ≠client"),
        "{screen}"
    );
}

#[test]
fn matching_agent_is_visible_and_leaves_the_header_alone() {
    let single = || {
        let mut state = TuiState::new(vec![NodeId::new("node-a")], Theme::btop_default());
        "2026.11.19".clone_into(&mut state.version);
        state.apply_event(NodeEvent::StateChanged {
            node: NodeId::new("node-a"),
            state: NodeState::Up { tier: Tier::Tier1 },
        });
        let mut sample = synthetic_sample();
        sample.kernel = Some("6.12.0-fixture".to_owned());
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new("node-a"),
            sample,
        });
        state
    };
    let load = synthetic_sample().loadavg.expect("load");
    let load = format!(
        "load {:.2} / {:.2} / {:.2}",
        load.one, load.five, load.fifteen
    );
    let header = |screen: &str| screen.lines().next().unwrap_or_default().to_owned();

    // The single-node dashboard, with and without the process table, and its node tab.
    for (tab, processes) in [(0, false), (0, true), (1, false)] {
        let mut without = single();
        without.select_tab(tab);
        let mut with = single();
        connect_agent(
            &mut with,
            "node-a",
            "2026.11.19",
            ct_proto::PROTOCOL_VERSION,
        );
        with.select_tab(tab);
        if processes {
            without.toggle_processes();
            with.toggle_processes();
        }
        for width in 100..=190 {
            let screen = render_to_string(&with, width, 30);
            assert!(
                screen.contains("agent 2026.11.19 p2"),
                "tab {tab} width {width}:\n{screen}"
            );
            assert!(header(&screen).contains(&load), "{width}:\n{screen}");
            assert_eq!(
                header(&screen),
                header(&render_to_string(&without, width, 30)),
                "tab {tab} width {width}"
            );
        }
    }
}

#[test]
fn wide_characters_in_an_agent_version_keep_the_difference_marker() {
    let mut state = two_node_state(true);
    connect_agent(&mut state, "node-a", &"版".repeat(8), 1);
    connect_agent(&mut state, "node-b", &"版".repeat(40), 1);
    let screen = render_to_string(&state, 140, 30);
    let marked = screen.lines().filter(|l| l.contains("p1 ≠client")).count();
    assert_eq!(marked, 2, "{screen}");
}

fn find_text_in_buffer(buf: &Buffer, needle: &str) -> Option<(u16, u16)> {
    let area = buf.area;
    for y in 0..area.height {
        let mut line = String::new();
        let mut col_offsets = Vec::new();
        for x in 0..area.width {
            col_offsets.push((line.len(), x));
            line.push_str(buf[(x, y)].symbol());
        }
        if let Some(byte_idx) = line.find(needle) {
            if let Some(&(_, x)) = col_offsets.iter().find(|&&(b, _)| b >= byte_idx) {
                return Some((x, y));
            }
        }
    }
    None
}

fn mouse_left_click(col: u16, row: u16) -> crossterm::event::MouseEvent {
    crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn mouse_scroll_down(col: u16, row: u16) -> crossterm::event::MouseEvent {
    crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollDown,
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn mouse_scroll_up(col: u16, row: u16) -> crossterm::event::MouseEvent {
    crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollUp,
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn mouse_clicking_header_tabs_switches_tabs() {
    let mut state = two_node_state(true);
    let buf = render_to_buffer(&state, 120, 30);
    assert_eq!(state.active_tab, 0);

    // Clicking already-active [All] tab is a no-op.
    let (all_x, all_y) = find_text_in_buffer(&buf, "[All]").expect("All tab");
    assert!(!state.handle_mouse(mouse_left_click(all_x, all_y)));
    assert_eq!(state.active_tab, 0);

    // Click node-b tab.
    let (nb_x, nb_y) = find_text_in_buffer(&buf, "node-b").expect("node-b tab");
    assert_eq!(nb_y, 0);
    assert!(state.handle_mouse(mouse_left_click(nb_x, nb_y)));
    assert_eq!(state.active_tab, 2);

    // Re-render and click Containers tab.
    let buf = render_to_buffer(&state, 120, 30);
    let (containers_x, containers_y) =
        find_text_in_buffer(&buf, "Containers").expect("Containers tab");
    assert_eq!(containers_y, 0);
    assert!(state.handle_mouse(mouse_left_click(containers_x, containers_y)));
    assert!(state.is_containers_tab());

    // Re-render and click Config tab.
    let buf = render_to_buffer(&state, 120, 30);
    let (config_x, config_y) = find_text_in_buffer(&buf, "Config").expect("Config tab");
    assert_eq!(config_y, 0);
    assert!(state.handle_mouse(mouse_left_click(config_x, config_y)));
    assert!(state.is_config_tab());

    // Re-render and click All tab.
    let buf = render_to_buffer(&state, 120, 30);
    let (all_x, all_y) = find_text_in_buffer(&buf, " All ").expect("inactive All tab");
    assert_eq!(all_y, 0);
    assert!(state.handle_mouse(mouse_left_click(all_x, all_y)));
    assert_eq!(state.active_tab, 0);
}

#[test]
fn mouse_processes_sort_select_and_wheel_scroll() {
    let mut state = two_node_state(true);
    state.toggle_processes();

    let mut procs_a = Vec::new();
    let mut procs_b = Vec::new();
    for i in 1u32..=12 {
        let p = ct_proto::ProcessSample {
            pid: 1000 + i,
            ppid: 1,
            uid: 0,
            user: "root".to_owned(),
            state: 'S',
            cpu_pct: f64::from(100 - i * 5),
            mem_bytes: u64::from(i) * 10 * 1024 * 1024,
            command: format!("worker-{i:02}"),
            cgroup: None,
        };
        if i % 2 == 1 {
            procs_a.push(p);
        } else {
            procs_b.push(p);
        }
    }
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-a"),
        processes: procs_a,
        omitted: 0,
    });
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-b"),
        processes: procs_b,
        omitted: 0,
    });

    let buf = render_to_buffer(&state, 120, 24);

    // Click MEM header -> selects Mem descending; second click toggles ascending.
    let (mem_x, hdr_y) = find_text_in_buffer(&buf, "MEM").expect("MEM header");
    assert!(state.handle_mouse(mouse_left_click(mem_x, hdr_y)));
    assert_eq!(state.proc_sort, ct_tui::ProcSort::Mem);
    assert!(state.proc_sort_desc);

    let _ = render_to_buffer(&state, 120, 24);
    assert!(state.handle_mouse(mouse_left_click(mem_x, hdr_y)));
    assert_eq!(state.proc_sort, ct_tui::ProcSort::Mem);
    assert!(!state.proc_sort_desc);

    // Click PID header -> selects Pid ascending by default.
    let buf = render_to_buffer(&state, 120, 24);
    let (pid_x, pid_y) = find_text_in_buffer(&buf, "PID").expect("PID header");
    assert!(state.handle_mouse(mouse_left_click(pid_x, pid_y)));
    assert_eq!(state.proc_sort, ct_tui::ProcSort::Pid);
    assert!(!state.proc_sort_desc);

    // Click CPU% header -> selects Cpu descending by default.
    let buf = render_to_buffer(&state, 120, 24);
    let (cpu_x, cpu_y) = find_text_in_buffer(&buf, "CPU%").expect("CPU% header");
    assert!(state.handle_mouse(mouse_left_click(cpu_x, cpu_y)));
    assert_eq!(state.proc_sort, ct_tui::ProcSort::Cpu);
    assert!(state.proc_sort_desc);

    // Click a visible process row -> selects it and highlights with border bg.
    let buf = render_to_buffer(&state, 120, 24);
    let (row_x, row_y) = find_text_in_buffer(&buf, "worker-02").expect("worker-02 row");
    assert!(state.handle_mouse(mouse_left_click(row_x, row_y)));
    assert_eq!(state.proc_selected, Some((NodeId::new("node-b"), 1002)));
    let highlighted = render_to_buffer(&state, 120, 24);
    let expected_bg = state.theme.border.to_terminal_color(state.truecolor);
    assert_eq!(highlighted[(row_x, row_y)].bg, expected_bg);

    // Mouse wheel down scrolls proc_scroll by 3 and clamps at max_scroll without overshooting.
    assert_eq!(state.proc_scroll, 0);
    assert!(state.handle_mouse(mouse_scroll_down(row_x, row_y)));
    assert_eq!(state.proc_scroll, 3);
    let _ = render_to_buffer(&state, 120, 24);
    for _ in 0..10 {
        state.handle_mouse(mouse_scroll_down(row_x, row_y));
    }
    let max_seen = state.proc_scroll;
    assert!(max_seen > 0 && max_seen < 12);
    // Further wheel down at bottom is a no-op.
    assert!(!state.handle_mouse(mouse_scroll_down(row_x, row_y)));
    assert_eq!(state.proc_scroll, max_seen);

    // Wheel up scrolls back to 0.
    for _ in 0..10 {
        state.handle_mouse(mouse_scroll_up(row_x, row_y));
    }
    assert_eq!(state.proc_scroll, 0);
    assert!(!state.handle_mouse(mouse_scroll_up(row_x, row_y)));
}

#[test]
fn mouse_containers_sort_select_header_ignore_and_wheel() {
    let mut state = two_node_state(true);
    state.select_tab(state.containers_tab_index());
    state.cgroup_group = ct_tui::CgroupGroup::Node;

    let make_cg = |name: &str, cpu: f64, mem_mb: u64| ct_proto::CgroupSample {
        id: ct_proto::CgroupId::new(format!("/lxc/{name}")),
        name: name.to_owned(),
        kind: ct_proto::CgroupKind::IncusLxc,
        runtime_id: None,
        parent: None,
        cpu_pct: cpu,
        mem_bytes: mem_mb * 1024 * 1024,
        mem_anon_bytes: 0,
        mem_file_bytes: 0,
        io_read_bytes_per_sec: 0.0,
        io_write_bytes_per_sec: 0.0,
        net: ct_proto::CgroupNet::Host,
        pids: 4,
    };
    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups: vec![make_cg("alpha", 40.0, 256), make_cg("beta", 15.0, 512)],
        omitted: 0,
        no_rates: Vec::new(),
    });
    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-b"),
        cgroups: vec![make_cg("gamma", 25.0, 128)],
        omitted: 0,
        no_rates: Vec::new(),
    });

    let buf = render_to_buffer(&state, 120, 24);

    // Click MEM header -> selects Mem descending; second click toggles ascending.
    let (mem_x, hdr_y) = find_text_in_buffer(&buf, "MEM").expect("MEM header");
    assert!(state.handle_mouse(mouse_left_click(mem_x, hdr_y)));
    assert_eq!(state.cgroup_sort, ct_tui::CgroupSort::Mem);
    assert!(state.cgroup_sort_desc);

    let _ = render_to_buffer(&state, 120, 24);
    assert!(state.handle_mouse(mouse_left_click(mem_x, hdr_y)));
    assert_eq!(state.cgroup_sort, ct_tui::CgroupSort::Mem);
    assert!(!state.cgroup_sort_desc);

    // Click NAME header -> selects Name ascending by default.
    let buf = render_to_buffer(&state, 120, 24);
    let (name_x, name_y) = find_text_in_buffer(&buf, "NAME").expect("NAME header");
    assert!(state.handle_mouse(mouse_left_click(name_x, name_y)));
    assert_eq!(state.cgroup_sort, ct_tui::CgroupSort::Name);
    assert!(!state.cgroup_sort_desc);

    // Re-render and click a group header row -> no-op, does not panic or break selection.
    let buf = render_to_buffer(&state, 120, 24);
    let (grp_x, grp_y) = find_text_in_buffer(&buf, "── node-a").expect("node-a group header");
    let prev_sel = state.cgroup_selected;
    let prev_key = state.cgroup_selected_key.clone();
    assert!(!state.handle_mouse(mouse_left_click(grp_x, grp_y)));
    assert_eq!(state.cgroup_selected, prev_sel);
    assert_eq!(state.cgroup_selected_key, prev_key);

    // Click gamma row -> selects gamma on node-b.
    let (gamma_x, gamma_y) = find_text_in_buffer(&buf, "gamma").expect("gamma row");
    assert!(state.handle_mouse(mouse_left_click(gamma_x, gamma_y)));
    assert_eq!(
        state.cgroup_selected_key,
        Some((NodeId::new("node-b"), ct_proto::CgroupId::new("/lxc/gamma")))
    );

    // Mouse wheel up moves selection to previous container.
    let _ = render_to_buffer(&state, 120, 24);
    assert!(state.handle_mouse(mouse_scroll_up(gamma_x, gamma_y)));
    assert_eq!(
        state.cgroup_selected_key,
        Some((NodeId::new("node-a"), ct_proto::CgroupId::new("/lxc/beta")))
    );
}

#[test]
fn mouse_overlays_gate_background_hits() {
    let mut state = two_node_state(true);
    let buf = render_to_buffer(&state, 120, 30);
    let (cg_x, cg_y) = find_text_in_buffer(&buf, "Containers").expect("Containers tab");

    // Open Help overlay and render.
    state.show_help = true;
    let _ = render_to_buffer(&state, 120, 30);

    // Wheel while help is open is ignored.
    assert!(!state.handle_mouse(mouse_scroll_down(cg_x, cg_y)));
    assert!(state.show_help);

    // Left-click closes help and does NOT switch to Containers tab.
    assert!(state.handle_mouse(mouse_left_click(cg_x, cg_y)));
    assert!(!state.show_help);
    assert_eq!(state.active_tab, 0);

    // Switch to Config tab and open AddNode modal.
    state.select_tab(state.config_tab_index());
    let buf = render_to_buffer(&state, 120, 30);
    let (all_x, all_y) = find_text_in_buffer(&buf, " All ").expect("All tab");
    state.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(!matches!(state.config_ui.modal, ct_tui::ConfigModal::None));
    let _ = render_to_buffer(&state, 120, 30);

    // Clicking background tab while Config modal is open is ignored.
    assert!(!state.handle_mouse(mouse_left_click(all_x, all_y)));
    assert!(state.is_config_tab());
    assert!(!matches!(state.config_ui.modal, ct_tui::ConfigModal::None));
}

#[test]
fn mouse_tab_click_clears_filter_and_side_panes_handle_headers_and_wheel() {
    let mut state = two_node_state(true);
    state.toggle_processes();
    state.proc_filter_active = true;
    let buf = render_to_buffer(&state, 120, 30);
    let (containers_x, containers_y) =
        find_text_in_buffer(&buf, "Containers").expect("Containers tab");
    assert!(state.handle_mouse(mouse_left_click(containers_x, containers_y)));
    assert!(state.is_containers_tab());
    assert!(
        !state.proc_filter_active,
        "switching tabs must clear active process filter input"
    );

    // Switch back to All, hide full process table, enable SidePaneMode::Processes.
    state.select_tab(0);
    state.toggle_processes();
    state.cycle_side_pane();
    assert_eq!(state.side_pane, ct_tui::SidePaneMode::Processes);
    state.apply_event(NodeEvent::Processes {
        node: NodeId::new("node-a"),
        processes: vec![ct_proto::ProcessSample {
            pid: 42,
            ppid: 1,
            uid: 0,
            user: "root".to_owned(),
            state: 'R',
            cpu_pct: 12.5,
            mem_bytes: 64 * 1024 * 1024,
            command: "side-proc".to_owned(),
            cgroup: None,
        }],
        omitted: 0,
    });
    let buf = render_to_buffer(&state, 120, 30);
    let (mem_x, mem_y) = find_text_in_buffer(&buf, "MEM").expect("side Processes MEM header");
    assert!(state.handle_mouse(mouse_left_click(mem_x, mem_y)));
    assert_eq!(state.proc_sort, ct_tui::ProcSort::Mem);
    assert!(state.proc_sort_desc);

    // Cycle to SidePaneMode::Containers and verify header sort works while wheel is a no-op.
    state.cycle_side_pane();
    assert_eq!(state.side_pane, ct_tui::SidePaneMode::Containers);
    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups: vec![
            ct_proto::CgroupSample {
                id: ct_proto::CgroupId::new("/lxc/one"),
                name: "one".to_owned(),
                kind: ct_proto::CgroupKind::IncusLxc,
                runtime_id: None,
                parent: None,
                cpu_pct: 20.0,
                mem_bytes: 128 * 1024 * 1024,
                mem_anon_bytes: 0,
                mem_file_bytes: 0,
                io_read_bytes_per_sec: 0.0,
                io_write_bytes_per_sec: 0.0,
                net: ct_proto::CgroupNet::Host,
                pids: 2,
            },
            ct_proto::CgroupSample {
                id: ct_proto::CgroupId::new("/lxc/two"),
                name: "two".to_owned(),
                kind: ct_proto::CgroupKind::IncusLxc,
                runtime_id: None,
                parent: None,
                cpu_pct: 10.0,
                mem_bytes: 256 * 1024 * 1024,
                mem_anon_bytes: 0,
                mem_file_bytes: 0,
                io_read_bytes_per_sec: 0.0,
                io_write_bytes_per_sec: 0.0,
                net: ct_proto::CgroupNet::Host,
                pids: 2,
            },
        ],
        omitted: 0,
        no_rates: Vec::new(),
    });
    let buf = render_to_buffer(&state, 120, 30);
    let (name_x, name_y) = find_text_in_buffer(&buf, "NAME").expect("side Containers NAME header");
    assert!(state.handle_mouse(mouse_left_click(name_x, name_y)));
    assert_eq!(state.cgroup_sort, ct_tui::CgroupSort::Name);
    assert!(!state.cgroup_sort_desc);

    // Wheel over side Containers pane must NOT mutate Containers-tab selection.
    let (row_x, row_y) = find_text_in_buffer(&buf, "one").expect("side container row");
    assert_eq!(state.cgroup_selected, 0);
    assert!(state.cgroup_selected_key.is_none());
    assert!(!state.handle_mouse(mouse_scroll_down(row_x, row_y)));
    assert_eq!(state.cgroup_selected, 0);
    assert!(state.cgroup_selected_key.is_none());
}

#[test]
fn mouse_containers_kind_sort_header_and_toggle() {
    let mut state = two_node_state(true);
    state.select_tab(state.containers_tab_index());
    state.apply_event(NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups: vec![
            ct_proto::CgroupSample {
                id: ct_proto::CgroupId::new("/lxc/incus-box"),
                name: "incus-box".to_owned(),
                kind: ct_proto::CgroupKind::IncusLxc,
                runtime_id: None,
                parent: None,
                cpu_pct: 50.0,
                mem_bytes: 128 * 1024 * 1024,
                mem_anon_bytes: 0,
                mem_file_bytes: 0,
                io_read_bytes_per_sec: 0.0,
                io_write_bytes_per_sec: 0.0,
                net: ct_proto::CgroupNet::Host,
                pids: 2,
            },
            ct_proto::CgroupSample {
                id: ct_proto::CgroupId::new("/docker/web"),
                name: "docker-web".to_owned(),
                kind: ct_proto::CgroupKind::Docker,
                runtime_id: None,
                parent: None,
                cpu_pct: 5.0,
                mem_bytes: 64 * 1024 * 1024,
                mem_anon_bytes: 0,
                mem_file_bytes: 0,
                io_read_bytes_per_sec: 0.0,
                io_write_bytes_per_sec: 0.0,
                net: ct_proto::CgroupNet::Host,
                pids: 1,
            },
        ],
        omitted: 0,
        no_rates: Vec::new(),
    });
    let buf = render_to_buffer(&state, 120, 24);
    let (kind_x, kind_y) = find_text_in_buffer(&buf, "KIND").expect("KIND header");
    assert!(state.handle_mouse(mouse_left_click(kind_x, kind_y)));
    assert_eq!(state.cgroup_sort, ct_tui::CgroupSort::Kind);
    assert!(!state.cgroup_sort_desc);
    let asc_buf = render_to_buffer(&state, 120, 24);
    let (_, docker_y) = find_text_in_buffer(&asc_buf, "docker-web").expect("docker-web row");
    let (_, incus_y) = find_text_in_buffer(&asc_buf, "incus-box").expect("incus-box row");
    assert!(
        docker_y < incus_y,
        "ascending kind puts docker before incus"
    );

    // Second click toggles descending (incus before docker).
    assert!(state.handle_mouse(mouse_left_click(kind_x, kind_y)));
    assert_eq!(state.cgroup_sort, ct_tui::CgroupSort::Kind);
    assert!(state.cgroup_sort_desc);
    let desc_buf = render_to_buffer(&state, 120, 24);
    let (_, docker_y) = find_text_in_buffer(&desc_buf, "docker-web").expect("docker-web row");
    let (_, incus_y) = find_text_in_buffer(&desc_buf, "incus-box").expect("incus-box row");
    assert!(
        incus_y < docker_y,
        "descending kind puts incus before docker"
    );
}

#[test]
fn mouse_overview_panel_title_toggles_and_node_clicks() {
    let mut state = two_node_state(true);
    for node in ["node-a", "node-b"] {
        state.apply_event(NodeEvent::Sample {
            node: NodeId::new(node),
            sample: synthetic_sample(),
        });
    }
    assert_eq!(state.cpu_mode, CpuViewMode::StackedCores);
    assert_eq!(state.net_mode, ct_tui::NetViewMode::Sum);
    let buf = render_to_buffer(&state, 120, 36);
    let (cpu_t_x, cpu_t_y) = find_text_in_buffer(&buf, "CPU [stacked]").expect("CPU title");
    assert!(state.handle_mouse(mouse_left_click(cpu_t_x, cpu_t_y)));
    assert_eq!(state.cpu_mode, CpuViewMode::NormalizedPerNode);

    let buf = render_to_buffer(&state, 120, 36);
    let (net_t_x, net_t_y) = find_text_in_buffer(&buf, "Net [sum]").expect("Net title");
    assert!(state.handle_mouse(mouse_left_click(net_t_x, net_t_y)));
    assert_eq!(state.net_mode, ct_tui::NetViewMode::PerNode);

    // 3. Clicking node rows/stripes in Memory, CPU [normalized], and Net [per-node] jumps to node tab.
    let buf = render_to_buffer(&state, 120, 36);

    // Memory panel node-b row (Memory title is on the right half; node-b row is below it).
    let (mem_title_x, mem_title_y) = find_text_in_buffer(&buf, "Memory").expect("Memory title");
    let mem_node_b_y = mem_title_y + 2;
    assert!(state.handle_mouse(mouse_left_click(mem_title_x, mem_node_b_y)));
    assert_eq!(
        state.active_tab, 2,
        "clicking Memory node-b row jumps to node-b tab"
    );

    // Back to Overview: click CPU [normalized] 1-row stripes; spare rows below stay inert.
    state.select_tab(0);
    let buf = render_to_buffer(&state, 120, 36);
    let (cpu_norm_x, cpu_norm_y) =
        find_text_in_buffer(&buf, "CPU [normalized]").expect("CPU [normalized] title");
    // Row +1 is legend, row +2 is node-a (1 row), row +3 is node-b (1 row), row +4 is spare/blank.
    assert!(state.handle_mouse(mouse_left_click(cpu_norm_x + 4, cpu_norm_y + 2)));
    assert_eq!(
        state.active_tab, 1,
        "clicking CPU normalized node-a row jumps to node-a tab"
    );
    state.select_tab(0);
    let _ = render_to_buffer(&state, 120, 36);
    assert!(state.handle_mouse(mouse_left_click(cpu_norm_x + 4, cpu_norm_y + 3)));
    assert_eq!(
        state.active_tab, 2,
        "clicking CPU normalized node-b row jumps to node-b tab"
    );
    state.select_tab(0);
    let _ = render_to_buffer(&state, 120, 36);
    assert!(!state.handle_mouse(mouse_left_click(cpu_norm_x + 4, cpu_norm_y + 4)));
    assert_eq!(
        state.active_tab, 0,
        "clicking spare row below CPU normalized stripes does not jump to any tab"
    );

    // Back to Overview: click Net [per-node] node-a (2 rows) and node-b (next 2 rows).
    state.select_tab(0);
    let buf = render_to_buffer(&state, 120, 36);
    let (net_pn_x, net_pn_y) =
        find_text_in_buffer(&buf, "Net [per-node]").expect("Net [per-node] title");
    // Row +1 is summary, rows +2..+4 are node-a (TX, RX), rows +4..+6 are node-b (TX, RX).
    for (row_off, expected_tab, label) in [
        (2, 1, "node-a TX row"),
        (3, 1, "node-a RX row"),
        (4, 2, "node-b TX row"),
        (5, 2, "node-b RX row"),
    ] {
        state.select_tab(0);
        let _ = render_to_buffer(&state, 120, 36);
        assert!(state.handle_mouse(mouse_left_click(net_pn_x + 2, net_pn_y + row_off)));
        assert_eq!(
            state.active_tab, expected_tab,
            "clicking Net per-node {label} jumps to expected node tab"
        );
    }
}

fn mouse_wheel(
    kind: crossterm::event::MouseEventKind,
    col: u16,
    row: u16,
) -> crossterm::event::MouseEvent {
    crossterm::event::MouseEvent {
        kind,
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn net_per_node_compact_overflow_scroll_and_clicks() {
    let mk_state = |names: &[&str]| {
        let ids: Vec<NodeId> = names.iter().map(|n| NodeId::new(*n)).collect();
        let mut st = TuiState::new(ids.clone(), Theme::btop_default());
        st.toggle_net_mode();
        for id in &ids {
            st.apply_event(NodeEvent::Sample {
                node: id.clone(),
                sample: synthetic_sample(),
            });
        }
        st
    };

    // 1. Compact mode: 4 nodes at 100x30 (chart_h=5, N=4 -> 1 row/node).
    let mut compact = mk_state(&["node-a", "node-b", "node-c", "node-d"]);
    let buf = render_to_buffer(&compact, 100, 30);
    let text = buffer_to_string(&buf);
    assert!(
        text.contains("Net [per-node · compact]"),
        "expected compact title:\n{text}"
    );
    let (title_x, title_y) =
        find_text_in_buffer(&buf, "Net [per-node · compact]").expect("compact Net title");

    // Clicking each of the 4 compact rows jumps to its corresponding node tab (1..=4).
    for (idx, expected_tab) in [1usize, 2, 3, 4].into_iter().enumerate() {
        compact.select_tab(0);
        let _ = render_to_buffer(&compact, 100, 30);
        let row_y = title_y + 2 + u16::try_from(idx).unwrap_or(0);
        assert!(compact.handle_mouse(mouse_left_click(title_x + 2, row_y)));
        assert_eq!(compact.active_tab, expected_tab);
    }

    // Clicking the compact title pill toggles to sum and back.
    compact.select_tab(0);
    let _ = render_to_buffer(&compact, 100, 30);
    assert!(compact.handle_mouse(mouse_left_click(title_x + 12, title_y)));
    assert_eq!(compact.net_mode, ct_tui::NetViewMode::Sum);
    let sum_buf = render_to_buffer(&compact, 100, 30);
    let (sx, sy) = find_text_in_buffer(&sum_buf, "Net [sum]").expect("sum title");
    assert!(compact.handle_mouse(mouse_left_click(sx + 2, sy)));
    assert_eq!(compact.net_mode, ct_tui::NetViewMode::PerNode);

    // 2. Overflow mode: 6 nodes at 100x30 (Nodes grows to 8 -> Net chart_h=3 -> 2 visible + 1 marker row).
    let mut over = mk_state(&["node-a", "node-b", "node-c", "node-d", "node-e", "node-f"]);
    let buf = render_to_buffer(&over, 100, 30);
    let text = buffer_to_string(&buf);
    assert!(text.contains("Net [per-node 1–2/6]"), "{text}");
    assert!(text.contains("… +4 more"), "{text}");
    let (ox, oy) = find_text_in_buffer(&buf, "Net [per-node 1–2/6]").expect("overflow Net title");
    let net_inner_y = oy + 2;

    // Title-pill click still toggles Net mode even with the wider range title.
    assert!(over.handle_mouse(mouse_left_click(ox + 16, oy)));
    assert_eq!(over.net_mode, ct_tui::NetViewMode::Sum);
    let _ = render_to_buffer(&over, 100, 30);
    assert!(over.handle_mouse(mouse_left_click(ox + 2, oy)));
    assert_eq!(over.net_mode, ct_tui::NetViewMode::PerNode);
    assert_eq!(over.net_scroll, 0);

    // Wheel down once -> middle (2–3/6).
    let _ = render_to_buffer(&over, 100, 30);
    assert!(over.handle_mouse(mouse_wheel(
        crossterm::event::MouseEventKind::ScrollDown,
        ox + 2,
        net_inner_y
    )));
    assert_eq!(over.net_scroll, 1);
    let mid_text = buffer_to_string(&render_to_buffer(&over, 100, 30));
    assert!(mid_text.contains("Net [per-node 2–3/6]"), "{mid_text}");
    assert!(mid_text.contains("… ↑1 above · +3 more"), "{mid_text}");

    // Wheel down to bottom (5–6/6); another wheel down clamps at 4.
    for _ in 0..3 {
        assert!(over.handle_mouse(mouse_wheel(
            crossterm::event::MouseEventKind::ScrollDown,
            ox + 2,
            net_inner_y
        )));
        let _ = render_to_buffer(&over, 100, 30);
    }
    assert_eq!(over.net_scroll, 4);
    let bot_buf = render_to_buffer(&over, 100, 30);
    let bot_text = buffer_to_string(&bot_buf);
    assert!(bot_text.contains("Net [per-node 5–6/6]"), "{bot_text}");
    assert!(bot_text.contains("… ↑4 above"), "{bot_text}");
    assert!(!over.handle_mouse(mouse_wheel(
        crossterm::event::MouseEventKind::ScrollDown,
        ox + 2,
        net_inner_y
    )));
    assert_eq!(over.net_scroll, 4);

    // Clicking scrolled visible rows maps to node-e (tab 5) and node-f (tab 6); marker row is inert.
    for (slot, expected_tab) in [(0u16, 5usize), (1u16, 6usize)] {
        over.select_tab(0);
        let _ = render_to_buffer(&over, 100, 30);
        assert!(over.handle_mouse(mouse_left_click(ox + 2, net_inner_y + slot)));
        assert_eq!(over.active_tab, expected_tab);
    }
    over.select_tab(0);
    let _ = render_to_buffer(&over, 100, 30);
    assert!(!over.handle_mouse(mouse_left_click(ox + 2, net_inner_y + 2)));
    assert_eq!(over.active_tab, 0);

    // Resizing taller (190x43) fits all 6 nodes in compact mode (no overflow marker) cleanly.
    let tall_text = buffer_to_string(&render_to_buffer(&over, 190, 43));
    assert!(
        tall_text.contains("Net [per-node · compact]"),
        "{tall_text}"
    );
    assert!(!tall_text.contains("↑4 above"), "{tall_text}");
    assert!(!tall_text.contains("+4 more"), "{tall_text}");

    // Tiny heights stay panic-free.
    for h in [1, 3, 5, 10, 15, 20, 24] {
        let _ = render_to_buffer(&over, 100, h);
    }
}

#[test]
fn cpu_normalized_overflow_scroll_and_clicks() {
    let names = [
        "node-a", "node-b", "node-c", "node-d", "node-e", "node-f", "node-g", "node-h",
    ];
    let ids: Vec<NodeId> = names.iter().map(|n| NodeId::new(*n)).collect();
    let mut st = TuiState::new(ids.clone(), Theme::btop_default());
    st.toggle_cpu_mode();
    for id in &ids {
        st.apply_event(NodeEvent::Sample {
            node: id.clone(),
            sample: synthetic_sample(),
        });
    }

    // 8 nodes at 100x30: Nodes=9, rem=19, CPU=7 (inner=5, chart_h=4) -> 3 visible + 1 marker row.
    let buf = render_to_buffer(&st, 100, 30);
    let text = buffer_to_string(&buf);
    assert!(text.contains("CPU [normalized 1–3/8]"), "{text}");
    assert!(text.contains("… +5 more"), "{text}");
    let (ox, oy) = find_text_in_buffer(&buf, "CPU [normalized 1–3/8]").expect("overflow CPU title");
    let cpu_inner_y = oy + 2;

    // Title-pill click still toggles CPU mode even with the wider range title.
    assert!(st.handle_mouse(mouse_left_click(ox + 16, oy)));
    assert_eq!(st.cpu_mode, CpuViewMode::StackedCores);
    let _ = render_to_buffer(&st, 100, 30);
    assert!(st.handle_mouse(mouse_left_click(ox + 2, oy)));
    assert_eq!(st.cpu_mode, CpuViewMode::NormalizedPerNode);
    assert_eq!(st.cpu_scroll, 0);

    // Wheel down once -> middle (2–4/8).
    let _ = render_to_buffer(&st, 100, 30);
    assert!(st.handle_mouse(mouse_wheel(
        crossterm::event::MouseEventKind::ScrollDown,
        ox + 2,
        cpu_inner_y
    )));
    assert_eq!(st.cpu_scroll, 1);
    let mid_text = buffer_to_string(&render_to_buffer(&st, 100, 30));
    assert!(mid_text.contains("CPU [normalized 2–4/8]"), "{mid_text}");
    assert!(mid_text.contains("… ↑1 above · +4 more"), "{mid_text}");

    // Wheel down to bottom (6–8/8); another wheel down clamps at 5.
    for _ in 0..4 {
        assert!(st.handle_mouse(mouse_wheel(
            crossterm::event::MouseEventKind::ScrollDown,
            ox + 2,
            cpu_inner_y
        )));
        let _ = render_to_buffer(&st, 100, 30);
    }
    assert_eq!(st.cpu_scroll, 5);
    let bot_text = buffer_to_string(&render_to_buffer(&st, 100, 30));
    assert!(bot_text.contains("CPU [normalized 6–8/8]"), "{bot_text}");
    assert!(bot_text.contains("… ↑5 above"), "{bot_text}");
    assert!(!st.handle_mouse(mouse_wheel(
        crossterm::event::MouseEventKind::ScrollDown,
        ox + 2,
        cpu_inner_y
    )));
    assert_eq!(st.cpu_scroll, 5);

    // Clicking scrolled visible rows maps to node-f (tab 6)..node-h (tab 8); marker row is inert.
    for (slot, expected_tab) in [(0u16, 6usize), (2u16, 8usize)] {
        st.select_tab(0);
        let _ = render_to_buffer(&st, 100, 30);
        assert!(st.handle_mouse(mouse_left_click(ox + 2, cpu_inner_y + slot)));
        assert_eq!(st.active_tab, expected_tab);
    }
    st.select_tab(0);
    let _ = render_to_buffer(&st, 100, 30);
    assert!(!st.handle_mouse(mouse_left_click(ox + 2, cpu_inner_y + 3)));
    assert_eq!(st.active_tab, 0);

    // Resizing taller (190x43) fits all 8 nodes with no overflow marker.
    let tall_text = buffer_to_string(&render_to_buffer(&st, 190, 43));
    assert!(tall_text.contains("CPU [normalized]"), "{tall_text}");
    assert!(!tall_text.contains("↑5 above"), "{tall_text}");
    assert!(!tall_text.contains("+5 more"), "{tall_text}");

    // Tiny heights stay panic-free.
    for h in [1, 3, 5, 10, 15, 20, 24] {
        let _ = render_to_buffer(&st, 100, h);
    }
}

#[test]
fn cgroup_rows_without_rates_show_placeholder_and_sort_as_zero() {
    let mut state = two_node_state(true);
    state.select_tab(state.containers_tab_index());
    let event = NodeEvent::Cgroups {
        node: NodeId::new("node-a"),
        cgroups: vec![
            make_cgroup_sample(
                "/lxc.payload.busy",
                ct_proto::CgroupKind::IncusLxc,
                "busy",
                None,
                None,
                25.0,
                64,
                (1024.0, 0.0),
                10,
                ct_proto::CgroupNet::Isolated {
                    rx_bytes_per_sec: 2048.0,
                    tx_bytes_per_sec: 0.0,
                    ifaces: vec![],
                },
            ),
            make_cgroup_sample(
                "/lxc.payload.no-rate-iso",
                ct_proto::CgroupKind::IncusLxc,
                "no-rate-iso",
                None,
                None,
                0.0,
                32,
                (0.0, 0.0),
                5,
                ct_proto::CgroupNet::Isolated {
                    rx_bytes_per_sec: 0.0,
                    tx_bytes_per_sec: 0.0,
                    ifaces: vec![],
                },
            ),
            make_cgroup_sample(
                "/system.slice/no-rate-host.service",
                ct_proto::CgroupKind::SystemdUnit,
                "no-rate-host.service",
                None,
                None,
                0.0,
                16,
                (0.0, 0.0),
                2,
                ct_proto::CgroupNet::Host,
            ),
        ],
        omitted: 0,
        // Includes an out-of-bounds index (99) which must be ignored.
        no_rates: vec![1, 2, 99],
    };
    state.apply_event(event.clone());

    let screen = render_to_string(&state, 140, 24);
    let busy_line = screen
        .lines()
        .find(|l| l.contains("busy"))
        .expect("busy row");
    let iso_line = screen
        .lines()
        .find(|l| l.contains("no-rate-iso"))
        .expect("no-rate-iso row");
    let host_line = screen
        .lines()
        .find(|l| l.contains("no-rate-host.service"))
        .expect("no-rate-host row");

    assert!(busy_line.contains("25.0%"), "{busy_line}");
    assert!(!busy_line.contains('—'), "{busy_line}");

    // Isolated no-rate row shows `—` for CPU, IO, and NET (3 occurrences), never 0.0% or 0B/0B/s.
    assert_eq!(iso_line.matches('—').count(), 3, "{iso_line}");
    assert!(
        !iso_line.contains("0.0%") && !iso_line.contains("0B/0B/s"),
        "{iso_line}"
    );

    // Host-network no-rate row shows `—` for CPU and IO (2 occurrences) and keeps `host` for NET.
    assert_eq!(host_line.matches('—').count(), 2, "{host_line}");
    assert!(host_line.contains("host"), "{host_line}");
    assert!(
        !host_line.contains("0.0%") && !host_line.contains("0B/0B/s"),
        "{host_line}"
    );

    // Overview side pane also shows `—` for CPU% on no-rate rows.
    state.select_tab(0);
    state.cycle_side_pane(); // Processes
    state.cycle_side_pane(); // Containers
    state.apply_event(event);
    let side = render_to_string(&state, 140, 24);
    let side_iso = side
        .lines()
        .find(|l| l.contains("no-rate-iso"))
        .expect("side no-rate-iso");
    assert!(
        side_iso.contains('—') && !side_iso.contains("0.0%"),
        "{side_iso}"
    );
}

#[test]
fn selected_container_row_stays_readable_in_every_builtin_theme() {
    for name in [
        "btop-default",
        "nord",
        "gruvbox",
        "dracula",
        "catppuccin-mocha",
    ] {
        for truecolor in [true, false] {
            let mut state = sample_cgroups_state();
            state.theme = Theme::builtin(name).expect("builtin theme");
            state.truecolor = truecolor;
            state.select_tab(state.containers_tab_index());
            let buf = render_to_buffer(&state, 120, 24);
            let selected_bg = state.theme.border.to_terminal_color(truecolor);
            let selected: Vec<_> = buf
                .content()
                .iter()
                .filter(|c| c.bg == selected_bg && c.symbol() != " ")
                .collect();
            assert!(!selected.is_empty(), "{name}: no selected row");
            assert!(
                selected.iter().all(|c| c.fg != c.bg),
                "{name} (truecolor {truecolor}): text vanishes on the selected row"
            );
        }
    }
}

#[test]
fn config_tab_inline_interval_edit_validate_error_cancel_and_key_swallow() {
    use ct_tui::{ConfigAction, ConfigFocus, ConfigModal};
    use tokio::sync::mpsc;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut state = two_node_state(true);
    state.set_config_action_tx(tx);
    state.select_tab(state.config_tab_index());
    assert_eq!(state.config_ui.focus, ConfigFocus::Nodes);
    assert_eq!(state.config_ui.selected, 0);

    // 'g' / 'G' no longer open any popup.
    state.handle_key(KeyEvent::from(KeyCode::Char('g')));
    assert!(matches!(state.config_ui.modal, ConfigModal::None));
    state.handle_key(KeyEvent::from(KeyCode::Char('G')));
    assert!(matches!(state.config_ui.modal, ConfigModal::None));

    // Up from Nodes row 0 -> GlobalTheme -> GlobalInterval.
    state.handle_key(KeyEvent::from(KeyCode::Up));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalTheme);
    state.handle_key(KeyEvent::from(KeyCode::Char('k')));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalInterval);

    // 'Space', 'J', 'K', 'd' are no-ops on GlobalInterval.
    state.handle_key(KeyEvent::from(KeyCode::Char(' ')));
    state.handle_key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT));
    state.handle_key(KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT));
    state.handle_key(KeyEvent::from(KeyCode::Char('d')));
    assert!(matches!(state.config_ui.modal, ConfigModal::None));
    assert!(state.config_ui.snapshot.nodes[0].enabled);

    // 'e' starts inline edit with current formatted duration.
    state.handle_key(KeyEvent::from(KeyCode::Char('e')));
    assert_eq!(state.config_ui.global_interval_input.as_deref(), Some("2s"));
    let editing_screen = render_to_string(&state, 100, 30);
    assert!(editing_screen.contains("> Interval: 2s_"));

    // Swallow non-editing keys while editing (no quit, save, theme cycle, help, tab switch).
    let before_theme = state.theme.name.clone();
    for key in [
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
    ] {
        state.handle_key(KeyEvent::from(key));
        assert!(state.is_config_tab());
        assert_eq!(state.config_ui.focus, ConfigFocus::GlobalInterval);
    }
    state.handle_key(KeyEvent::from(KeyCode::Char('q')));
    assert!(!state.should_quit);
    state.handle_key(KeyEvent::from(KeyCode::Char('s')));
    assert!(rx.try_recv().is_err());
    state.handle_key(KeyEvent::from(KeyCode::Char('t')));
    assert_eq!(state.theme.name, before_theme);
    state.handle_key(KeyEvent::from(KeyCode::Char('1')));
    assert!(state.is_config_tab());
    state.handle_key(KeyEvent::from(KeyCode::Char('?')));
    assert!(!state.show_help);

    // Esc cancels edit and restores buffer + clears error.
    state.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(state.config_ui.global_interval_input.is_none());
    assert!(state.config_ui.global_error.is_none());
    assert!((state.config_ui.snapshot.interval_secs - 2.0).abs() < f64::EPSILON);

    // Enter starts inline edit; invalid value keeps edit mode and renders inline error.
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    for _ in 0..2 {
        state.handle_key(KeyEvent::from(KeyCode::Backspace));
    }
    for ch in "500ms".chars() {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(state.config_ui.global_interval_input.is_some());
    assert!(state.config_ui.global_error.is_some());
    assert!(rx.try_recv().is_err());
    let err_screen = render_to_string(&state, 100, 30);
    assert!(err_screen.contains("invalid duration '500ms'"));
    // Height does not jump: Nodes panel still starts on the same row.
    assert_eq!(
        editing_screen.lines().position(|l| l.contains("Nodes")),
        err_screen.lines().position(|l| l.contains("Nodes"))
    );

    // Typing clears error; valid input applies and exits edit mode.
    for _ in 0..5 {
        state.handle_key(KeyEvent::from(KeyCode::Backspace));
    }
    assert!(state.config_ui.global_error.is_none());
    for ch in "5s".chars() {
        state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
    }
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(state.config_ui.global_interval_input.is_none());
    assert!(state.config_ui.global_error.is_none());
    assert!((state.config_ui.snapshot.interval_secs - 5.0).abs() < f64::EPSILON);
    match rx.try_recv().unwrap() {
        ConfigAction::Apply(snap) => assert!((snap.interval_secs - 5.0).abs() < f64::EPSILON),
        other @ ConfigAction::Save(_) => panic!("expected Apply, got {other:?}"),
    }

    // Leaving Config tab while editing clears edit buffer and error.
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    for _ in 0..2 {
        state.handle_key(KeyEvent::from(KeyCode::Backspace));
    }
    state.handle_key(KeyEvent::from(KeyCode::Char('x')));
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(state.config_ui.global_interval_input.is_some());
    assert!(state.config_ui.global_error.is_some());
    state.select_tab(0);
    assert!(state.config_ui.global_interval_input.is_none());
    assert!(state.config_ui.global_error.is_none());
}

#[test]
fn config_tab_global_theme_cycles_and_blocks_tab_switch_on_arrows() {
    use ct_tui::{ConfigAction, ConfigFocus};
    use tokio::sync::mpsc;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut state = two_node_state(true);
    state.set_config_action_tx(tx);
    state.select_tab(state.config_tab_index());

    // Focus GlobalTheme.
    state.handle_key(KeyEvent::from(KeyCode::Up));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalTheme);
    let initial_theme = state.config_ui.snapshot.theme.clone();

    // Left wraps from btop-default (idx 1) to None "(default)" without switching tabs.
    state.handle_key(KeyEvent::from(KeyCode::Left));
    assert!(state.is_config_tab());
    assert_eq!(state.config_ui.snapshot.theme, None);
    assert!(render_to_string(&state, 100, 30).contains("< (default) >"));
    match rx.try_recv().unwrap() {
        ConfigAction::Apply(snap) => assert_eq!(snap.theme, None),
        other @ ConfigAction::Save(_) => panic!("expected Apply, got {other:?}"),
    }

    // Right goes back to btop-default without switching tabs.
    state.handle_key(KeyEvent::from(KeyCode::Right));
    assert!(state.is_config_tab());
    assert_eq!(state.config_ui.snapshot.theme, initial_theme);
    assert!(matches!(rx.try_recv().unwrap(), ConfigAction::Apply(_)));

    // Space and Enter cycle forward and emit Apply.
    state.handle_key(KeyEvent::from(KeyCode::Char(' ')));
    let after_space = state.config_ui.snapshot.theme.clone();
    assert_ne!(after_space, initial_theme);
    assert!(matches!(rx.try_recv().unwrap(), ConfigAction::Apply(_)));

    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_ne!(state.config_ui.snapshot.theme, after_space);
    assert!(matches!(rx.try_recv().unwrap(), ConfigAction::Apply(_)));

    // Left/Right on Nodes still switch tabs normally.
    state.handle_key(KeyEvent::from(KeyCode::Down));
    assert_eq!(state.config_ui.focus, ConfigFocus::Nodes);
    state.handle_key(KeyEvent::from(KeyCode::Right));
    assert!(!state.is_config_tab());
}

#[test]
fn config_tab_focus_handles_empty_nodes_list() {
    use ct_tui::{ConfigFocus, ConfigSnapshot, ConfigUiState};

    let mut state = two_node_state(true).with_config_ui(ConfigUiState::new(
        ConfigSnapshot {
            nodes: Vec::new(),
            ..ConfigSnapshot::default()
        },
        Vec::new(),
        0,
    ));
    state.select_tab(state.config_tab_index());
    assert_eq!(state.config_ui.focus, ConfigFocus::Nodes);

    // Up moves to GlobalTheme -> GlobalInterval.
    state.handle_key(KeyEvent::from(KeyCode::Up));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalTheme);
    state.handle_key(KeyEvent::from(KeyCode::Up));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalInterval);

    // Down goes to GlobalTheme and stays there because nodes is empty.
    state.handle_key(KeyEvent::from(KeyCode::Down));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalTheme);
    state.handle_key(KeyEvent::from(KeyCode::Down));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalTheme);
}

#[test]
fn config_tab_mouse_clicks_focus_edit_cycle_and_respect_modals() {
    use ct_tui::{ConfigAction, ConfigFocus, ConfigModal};
    use tokio::sync::mpsc;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut state = two_node_state(true);
    state.set_config_action_tx(tx);
    state.select_tab(state.config_tab_index());

    let buf = render_to_buffer(&state, 100, 30);
    let (int_x, int_y) = find_text_in_buffer(&buf, "Interval: 2s").expect("Interval row");
    let (theme_x, theme_y) = find_text_in_buffer(&buf, "Theme   :").expect("Theme row");
    let (nb_x, nb_y) = find_text_in_buffer(&buf, "[x]  node-b").expect("node-b row");

    // Clicking Interval focuses it and starts inline edit.
    assert!(state.handle_mouse(mouse_left_click(int_x, int_y)));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalInterval);
    assert_eq!(state.config_ui.global_interval_input.as_deref(), Some("2s"));

    // Clicking Theme focuses it, cancels interval edit, and cycles theme.
    let before_theme = state.config_ui.snapshot.theme.clone();
    assert!(state.handle_mouse(mouse_left_click(theme_x, theme_y)));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalTheme);
    assert!(state.config_ui.global_interval_input.is_none());
    assert_ne!(state.config_ui.snapshot.theme, before_theme);
    assert!(matches!(rx.try_recv().unwrap(), ConfigAction::Apply(_)));

    // Clicking node-b focuses Nodes and selects index 1.
    assert!(state.handle_mouse(mouse_left_click(nb_x, nb_y)));
    assert_eq!(state.config_ui.focus, ConfigFocus::Nodes);
    assert_eq!(state.config_ui.selected, 1);

    // Opening a modal clears hit map and blocks mouse clicks.
    state.handle_key(KeyEvent::from(KeyCode::Char('a')));
    assert!(matches!(state.config_ui.modal, ConfigModal::AddNode(_)));
    let _ = render_to_buffer(&state, 100, 30);
    assert!(!state.handle_mouse(mouse_left_click(int_x, int_y)));
    assert_eq!(state.config_ui.focus, ConfigFocus::Nodes);
}

#[test]
fn config_tab_inline_interval_up_down_steps_clamps_and_recovers() {
    use ct_tui::config_ui::{format_duration_secs, MAX_INTERVAL_SECS, MIN_INTERVAL_SECS};
    use ct_tui::{ConfigAction, ConfigFocus};
    use tokio::sync::mpsc;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut state = two_node_state(true);
    state.set_config_action_tx(tx);
    state.select_tab(state.config_tab_index());

    // Focus GlobalInterval and start inline edit ("2s").
    state.handle_key(KeyEvent::from(KeyCode::Up));
    state.handle_key(KeyEvent::from(KeyCode::Up));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalInterval);
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(state.config_ui.global_interval_input.as_deref(), Some("2s"));

    // Up steps 2s -> 3s without applying yet; focus stays on GlobalInterval.
    state.handle_key(KeyEvent::from(KeyCode::Up));
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalInterval);
    assert_eq!(state.config_ui.global_interval_input.as_deref(), Some("3s"));
    assert!((state.config_ui.snapshot.interval_secs - 2.0).abs() < f64::EPSILON);
    assert!(rx.try_recv().is_err());

    // Down steps 3s -> 2s -> 1s and clamps at MIN_INTERVAL_SECS.
    state.handle_key(KeyEvent::from(KeyCode::Down));
    assert_eq!(state.config_ui.global_interval_input.as_deref(), Some("2s"));
    state.handle_key(KeyEvent::from(KeyCode::Down));
    assert_eq!(state.config_ui.global_interval_input.as_deref(), Some("1s"));
    state.handle_key(KeyEvent::from(KeyCode::Down));
    assert_eq!(
        state.config_ui.global_interval_input.as_deref(),
        Some(format_duration_secs(MIN_INTERVAL_SECS).as_str())
    );
    assert_eq!(state.config_ui.focus, ConfigFocus::GlobalInterval);

    // Esc cancels without modifying snapshot.interval_secs.
    state.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(state.config_ui.global_interval_input.is_none());
    assert!((state.config_ui.snapshot.interval_secs - 2.0).abs() < f64::EPSILON);
    assert!(rx.try_recv().is_err());

    // Enter reopens, Up steps to 3s, Enter applies.
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    state.handle_key(KeyEvent::from(KeyCode::Up));
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(state.config_ui.global_interval_input.is_none());
    assert!((state.config_ui.snapshot.interval_secs - 3.0).abs() < f64::EPSILON);
    match rx.try_recv().unwrap() {
        ConfigAction::Apply(snap) => assert!((snap.interval_secs - 3.0).abs() < f64::EPSILON),
        other @ ConfigAction::Save(_) => panic!("expected Apply, got {other:?}"),
    }

    // Clamp at MAX_INTERVAL_SECS.
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    state.config_ui.global_interval_input = Some(format_duration_secs(MAX_INTERVAL_SECS));
    state.handle_key(KeyEvent::from(KeyCode::Up));
    assert_eq!(
        state.config_ui.global_interval_input.as_deref(),
        Some(format_duration_secs(MAX_INTERVAL_SECS).as_str())
    );
    state.handle_key(KeyEvent::from(KeyCode::Esc));

    // Recover from invalid/out-of-range inputs ("abc", "500ms") using snapshot interval (3s).
    for invalid in ["abc", "500ms"] {
        state.handle_key(KeyEvent::from(KeyCode::Enter));
        state.config_ui.global_interval_input = Some(invalid.to_owned());
        state.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(state.config_ui.global_error.is_some());

        state.handle_key(KeyEvent::from(KeyCode::Up));
        assert_eq!(state.config_ui.global_interval_input.as_deref(), Some("4s"));
        assert!(state.config_ui.global_error.is_none());
        assert_eq!(state.config_ui.focus, ConfigFocus::GlobalInterval);
        assert!((state.config_ui.snapshot.interval_secs - 3.0).abs() < f64::EPSILON);
        state.handle_key(KeyEvent::from(KeyCode::Esc));
    }

    // Ctrl/Alt+Up/Down are swallowed without stepping.
    state.handle_key(KeyEvent::from(KeyCode::Enter));
    state.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL));
    assert_eq!(state.config_ui.global_interval_input.as_deref(), Some("3s"));
}
