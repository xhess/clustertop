//! Snapshot and unit tests for the `ct-tui` theming engine and multi-node renderer.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ct_proto::{
    CoreSample, CpuSample, DiskSample, LoadAvg, MemSample, NetIfaceSample, NodeEvent, NodeId,
    NodeSample, NodeState, Tier,
};
use ct_tui::{
    okabe_ito_color, render, CpuViewMode, Theme, ThemeColor, TuiState, OKABE_ITO_PALETTE,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::Terminal;

fn synthetic_sample() -> NodeSample {
    NodeSample {
        uptime_secs: 3725.0,
        interval_secs: 2.0,
        rebooted: false,
        cpu: Some(CpuSample {
            total_pct: 42.5,
            user_pct: 28.0,
            system_pct: 12.0,
            iowait_pct: 2.5,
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
        assert!(screen.contains("Up (Tier0)"), "expected Up (Tier0) state");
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

    // Verify Okabe-Ito colors appear on actual braille plot cells (not just the legend).
    let c0 = okabe_ito_color(0, true);
    let c2 = okabe_ito_color(2, true);
    let is_braille_cell = |sym: &str| sym.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c));
    assert!(
        stacked_buf
            .content()
            .iter()
            .any(|cell| is_braille_cell(cell.symbol()) && cell.fg == c0),
        "expected node-a Okabe-Ito color {c0:?} on braille plot cells"
    );
    assert!(
        stacked_buf
            .content()
            .iter()
            .any(|cell| is_braille_cell(cell.symbol()) && cell.fg == c2),
        "expected node-c Okabe-Ito color {c2:?} on braille plot cells"
    );
    assert!(OKABE_ITO_PALETTE.len() >= 8);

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
    assert!(
        !has_braille(&zero_buf),
        "expected no braille dots when all nodes are at 0.0%"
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
    let c1_256 = okabe_ito_color(1, false);
    assert!(matches!(c1_256, Color::Indexed(_)));
    assert!(
        tiny_buf.content().iter().any(|cell| {
            cell.symbol()
                .chars()
                .any(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
                && cell.fg == c1_256
        }),
        "expected minimum 1-dot braille cell with 256-color fallback {c1_256:?}"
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
