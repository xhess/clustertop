//! Snapshot and unit tests for the `ct-tui` theming engine and 1-node M1 renderer.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ct_proto::{
    CoreSample, CpuSample, DiskSample, LoadAvg, MemSample, NetIfaceSample, NodeEvent, NodeId,
    NodeSample, NodeState, Tier,
};
use ct_tui::{render, Theme, ThemeColor, TuiState};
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
    let mut state = TuiState::new(NodeId::new("node-a"), Theme::btop_default());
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
    let mut state = TuiState::new(NodeId::new("node-a"), Theme::btop_default());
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
