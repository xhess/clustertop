//! Pure ratatui rendering functions for the M1 1-node TUI.

use ct_proto::{CoreSample, DownReason, MemSample, NodeSample, NodeState, Tier};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, Chart, Dataset, Gauge, GraphType, Paragraph};
use ratatui::Frame;

use crate::app::TuiState;
use crate::theme::Theme;

/// Renders the entire 1-node M1 TUI into `frame`.
///
/// Degrades gracefully on tiny terminals (down to `20x5` or smaller) without panicking.
pub fn render(frame: &mut Frame, state: &TuiState) {
    let area = frame.area();
    let theme = &state.theme;

    // Fill the entire terminal background with the active theme's background color.
    frame.render_widget(
        Block::default().style(
            Style::default()
                .bg(theme.bg.to_color())
                .fg(theme.fg.to_color()),
        ),
        area,
    );

    if area.width == 0 || area.height == 0 {
        return;
    }

    if area.height < 5 {
        render_header(frame, Rect::new(area.x, area.y, area.width, 1), state);
        return;
    }

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);

    render_header(frame, root[0], state);
    render_body(frame, root[1], state);
    render_footer(frame, root[2], theme);
}

fn render_header(frame: &mut Frame, area: Rect, state: &TuiState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &state.theme;
    let (status_text, status_color) = format_node_state(&state.state, theme);

    let mut spans = vec![
        Span::styled(
            format!(" {} ", state.node),
            Style::default()
                .fg(theme.title.to_color())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("│ ", Style::default().fg(theme.border.to_color())),
        Span::styled(
            status_text,
            Style::default()
                .fg(status_color)
                .add_modifier(Modifier::BOLD),
        ),
    ];

    if let Some(sample) = &state.latest {
        spans.push(Span::styled(
            " │ ",
            Style::default().fg(theme.border.to_color()),
        ));
        spans.push(Span::styled(
            format!("up {}", format_uptime(sample.uptime_secs)),
            Style::default().fg(theme.fg.to_color()),
        ));
        if let Some(load) = &sample.loadavg {
            spans.push(Span::styled(
                " │ ",
                Style::default().fg(theme.border.to_color()),
            ));
            spans.push(Span::styled(
                format!(
                    "load {:.2} / {:.2} / {:.2}",
                    load.one, load.five, load.fifteen
                ),
                Style::default().fg(theme.fg.to_color()),
            ));
        }
    }

    spans.push(Span::styled(
        " │ ",
        Style::default().fg(theme.border.to_color()),
    ));
    spans.push(Span::styled(
        format!("theme: {}", theme.name),
        Style::default().fg(theme.muted.to_color()),
    ));

    let line = Line::from(spans);
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme.bg.to_color())),
        area,
    );
}

fn render_body(frame: &mut Frame, area: Rect, state: &TuiState) {
    if area.width < 4 || area.height < 3 {
        return;
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(area);

    render_cpu_panel(frame, rows[0], state);

    let bottom = rows[1];
    if bottom.height < 3 {
        return;
    }

    if bottom.width >= 50 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(bottom);
        render_cores_panel(frame, cols[0], state);
        render_memory_panel(frame, cols[1], state);
    } else {
        let sub_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(bottom);
        render_cores_panel(frame, sub_rows[0], state);
        render_memory_panel(frame, sub_rows[1], state);
    }
}

fn render_cpu_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let block = theme.block("CPU");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let summary_line = build_cpu_summary(state.latest.as_ref(), theme);

    if inner.height < 4 || inner.width < 16 {
        frame.render_widget(Paragraph::new(summary_line), inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(2)])
        .split(inner);

    frame.render_widget(Paragraph::new(summary_line), chunks[0]);
    render_cpu_chart(frame, chunks[1], state);
}

fn build_cpu_summary<'a>(sample: Option<&NodeSample>, theme: &'a Theme) -> Line<'a> {
    let Some(cpu) = sample.and_then(|s| s.cpu.as_ref()) else {
        return Line::from(Span::styled(
            "waiting for sample...",
            Style::default().fg(theme.muted.to_color()),
        ));
    };

    Line::from(vec![
        Span::styled("total ", Style::default().fg(theme.muted.to_color())),
        Span::styled(
            format!("{:5.1}%", cpu.total_pct),
            Style::default()
                .fg(theme.gradient(cpu.total_pct))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  user ", Style::default().fg(theme.muted.to_color())),
        Span::styled(
            format!("{:5.1}%", cpu.user_pct),
            Style::default().fg(theme.fg.to_color()),
        ),
        Span::styled("  sys ", Style::default().fg(theme.muted.to_color())),
        Span::styled(
            format!("{:5.1}%", cpu.system_pct),
            Style::default().fg(theme.fg.to_color()),
        ),
        Span::styled("  iowait ", Style::default().fg(theme.muted.to_color())),
        Span::styled(
            format!("{:5.1}%", cpu.iowait_pct),
            Style::default().fg(theme.fg.to_color()),
        ),
    ])
}

#[allow(clippy::cast_precision_loss)]
fn render_cpu_chart(frame: &mut Frame, area: Rect, state: &TuiState) {
    if area.width < 8 || area.height < 2 {
        return;
    }
    let theme = &state.theme;
    let points: Vec<(f64, f64)> = state
        .cpu_history
        .iter()
        .enumerate()
        .map(|(i, &val)| (i as f64, val))
        .collect();
    let max_x = points.len().saturating_sub(1).max(1) as f64;

    let dataset = Dataset::default()
        .marker(symbols::Marker::Braille)
        .graph_type(GraphType::Line)
        .style(Style::default().fg(theme.cpu_line.to_color()))
        .data(&points);

    let y_labels = if area.height >= 3 {
        vec![
            Line::from(Span::styled(
                "0%",
                Style::default().fg(theme.muted.to_color()),
            )),
            Line::from(Span::styled(
                "50%",
                Style::default().fg(theme.muted.to_color()),
            )),
            Line::from(Span::styled(
                "100%",
                Style::default().fg(theme.muted.to_color()),
            )),
        ]
    } else {
        vec![
            Line::from(Span::styled(
                "0%",
                Style::default().fg(theme.muted.to_color()),
            )),
            Line::from(Span::styled(
                "100%",
                Style::default().fg(theme.muted.to_color()),
            )),
        ]
    };

    let chart = Chart::new(vec![dataset])
        .style(Style::default().bg(theme.bg.to_color()))
        .x_axis(
            Axis::default()
                .bounds([0.0, max_x])
                .style(Style::default().fg(theme.border.to_color())),
        )
        .y_axis(
            Axis::default()
                .bounds([0.0, 100.0])
                .labels(y_labels)
                .style(Style::default().fg(theme.border.to_color())),
        );

    frame.render_widget(chart, area);
}

fn render_cores_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let block = theme.block("Cores");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some(cores) = state
        .latest
        .as_ref()
        .and_then(|s| s.cpu.as_ref())
        .map(|c| &c.cores)
    else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "no core data",
                Style::default().fg(theme.muted.to_color()),
            )),
            inner,
        );
        return;
    };

    if cores.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "no cores reported",
                Style::default().fg(theme.muted.to_color()),
            )),
            inner,
        );
        return;
    }

    let num_cols = usize::from(inner.width >= 36).saturating_add(1);
    let col_width = usize::from(inner.width) / num_cols;
    let max_rows = usize::from(inner.height);
    let rows_needed = cores.len().div_ceil(num_cols).min(max_rows);

    let mut lines = Vec::with_capacity(rows_needed);
    for row in 0..rows_needed {
        let mut spans = Vec::new();
        for col in 0..num_cols {
            let idx = row + col * rows_needed;
            if let Some(core) = cores.get(idx) {
                if col > 0 {
                    spans.push(Span::raw(" "));
                }
                append_core_spans(&mut spans, core, col_width.saturating_sub(col), theme);
            }
        }
        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn append_core_spans(
    spans: &mut Vec<Span<'_>>,
    core: &CoreSample,
    avail_width: usize,
    theme: &Theme,
) {
    let pct = if core.total_pct.is_nan() {
        0.0
    } else {
        core.total_pct.clamp(0.0, 100.0)
    };
    let color = theme.gradient(pct);
    let label = format!("C{:<2}", core.id);
    let pct_str = format!("{pct:5.1}%");
    // Reserve space for label + space + space + pct_str
    let fixed = label.len() + 1 + 1 + pct_str.len();

    spans.push(Span::styled(
        label,
        Style::default().fg(theme.muted.to_color()),
    ));

    if avail_width > fixed + 2 {
        let bar_width = avail_width - fixed;
        #[allow(clippy::cast_precision_loss)]
        let filled = ((pct / 100.0) * (bar_width as f64)).round() as usize;
        let filled = filled.min(bar_width);
        let empty = bar_width - filled;

        spans.push(Span::raw(" "));
        spans.push(Span::styled("█".repeat(filled), Style::default().fg(color)));
        spans.push(Span::styled(
            "░".repeat(empty),
            Style::default().fg(theme.muted.to_color()),
        ));
    }

    spans.push(Span::raw(" "));
    spans.push(Span::styled(pct_str, Style::default().fg(color)));
}

fn render_memory_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let block = theme.block("Memory");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some(mem) = state.latest.as_ref().and_then(|s| s.mem.as_ref()) else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "no memory data",
                Style::default().fg(theme.muted.to_color()),
            )),
            inner,
        );
        return;
    };

    if inner.height < 2 {
        let (ratio, pct) = mem_ratio(mem.used_bytes, mem.total_bytes);
        let label = format!(
            "RAM {} / {} ({:.1}%)",
            format_bytes(mem.used_bytes),
            format_bytes(mem.total_bytes),
            pct
        );
        render_gauge(frame, inner, ratio, label, theme.mem_bar.to_color(), theme);
        return;
    }

    let swap_height = u16::from(inner.height >= 4) + 1;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(swap_height.min(inner.height.saturating_sub(2))),
            Constraint::Min(0),
        ])
        .split(inner);

    render_mem_rows(frame, chunks[0], chunks[1], chunks[2], mem, theme);
}

fn render_mem_rows(
    frame: &mut Frame,
    ram_label_area: Rect,
    ram_gauge_area: Rect,
    swap_area: Rect,
    mem: &MemSample,
    theme: &Theme,
) {
    let (ram_ratio, ram_pct) = mem_ratio(mem.used_bytes, mem.total_bytes);
    let ram_text = format!(
        "RAM  {} / {} ({ram_pct:.1}%)",
        format_bytes(mem.used_bytes),
        format_bytes(mem.total_bytes),
    );

    if ram_label_area.height > 0 {
        frame.render_widget(
            Paragraph::new(Span::styled(
                ram_text,
                Style::default().fg(theme.fg.to_color()),
            )),
            ram_label_area,
        );
    }

    if ram_gauge_area.height > 0 {
        render_gauge(
            frame,
            ram_gauge_area,
            ram_ratio,
            format!("{ram_pct:.1}%"),
            theme.mem_bar.to_color(),
            theme,
        );
    }

    if swap_area.height == 0 {
        return;
    }

    if mem.swap_total_bytes == 0 {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "Swap none",
                Style::default().fg(theme.muted.to_color()),
            )),
            swap_area,
        );
        return;
    }

    let (swap_ratio, swap_pct) = mem_ratio(mem.swap_used_bytes, mem.swap_total_bytes);
    let swap_text = format!(
        "Swap {} / {} ({swap_pct:.1}%)",
        format_bytes(mem.swap_used_bytes),
        format_bytes(mem.swap_total_bytes),
    );

    if swap_area.height >= 2 {
        let swap_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Length(1)])
            .split(swap_area);
        frame.render_widget(
            Paragraph::new(Span::styled(
                swap_text,
                Style::default().fg(theme.fg.to_color()),
            )),
            swap_rows[0],
        );
        render_gauge(
            frame,
            swap_rows[1],
            swap_ratio,
            format!("{swap_pct:.1}%"),
            theme.swap_bar.to_color(),
            theme,
        );
    } else {
        render_gauge(
            frame,
            swap_area,
            swap_ratio,
            swap_text,
            theme.swap_bar.to_color(),
            theme,
        );
    }
}

fn render_gauge(
    frame: &mut Frame,
    area: Rect,
    ratio: f64,
    label: String,
    bar_color: Color,
    theme: &Theme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let gauge = Gauge::default()
        .ratio(ratio.clamp(0.0, 1.0))
        .gauge_style(Style::default().fg(bar_color).bg(theme.border.to_color()))
        .style(Style::default().fg(theme.fg.to_color()))
        .label(label);
    frame.render_widget(gauge, area);
}

fn render_footer(frame: &mut Frame, area: Rect, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let line = Line::from(vec![
        Span::styled(
            " q",
            Style::default()
                .fg(theme.title_accent.to_color())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" quit  ", Style::default().fg(theme.muted.to_color())),
        Span::styled(
            "t",
            Style::default()
                .fg(theme.title_accent.to_color())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" cycle theme", Style::default().fg(theme.muted.to_color())),
    ]);
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme.bg.to_color())),
        area,
    );
}

fn format_node_state(state: &NodeState, theme: &Theme) -> (String, Color) {
    match state {
        NodeState::Connecting => ("Connecting".to_owned(), theme.muted.to_color()),
        NodeState::Up { tier } => (
            format!("Up ({})", format_tier(*tier)),
            theme.status_up.to_color(),
        ),
        NodeState::Stale => ("Stale".to_owned(), theme.status_stale.to_color()),
        NodeState::Down { reason, .. } => (
            format!("Down: {}", format_down_reason(reason)),
            theme.status_down.to_color(),
        ),
    }
}

const fn format_tier(tier: Tier) -> &'static str {
    match tier {
        Tier::Tier0 => "Tier0",
        Tier::Tier1 => "Tier1",
        Tier::Tier2 => "Tier2",
    }
}

fn format_down_reason(reason: &DownReason) -> String {
    match reason {
        DownReason::AuthFailed => "auth failed".to_owned(),
        DownReason::HostUnreachable => "unreachable".to_owned(),
        DownReason::ProbeError(msg) | DownReason::Other(msg) => msg.clone(),
        DownReason::Exited(Some(code)) => format!("exit {code}"),
        DownReason::Exited(None) => "exited".to_owned(),
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn format_uptime(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0s".to_owned();
    }
    let total = secs as u64;
    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    let mins = (total % 3_600) / 60;
    let rem_secs = total % 60;

    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m {rem_secs}s")
    } else {
        format!("{rem_secs}s")
    }
}

#[allow(clippy::cast_precision_loss)]
fn mem_ratio(used: u64, total: u64) -> (f64, f64) {
    if total == 0 {
        return (0.0, 0.0);
    }
    let ratio = (used as f64 / total as f64).clamp(0.0, 1.0);
    (ratio, ratio * 100.0)
}

#[allow(clippy::cast_precision_loss)]
fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * KIB;
    const GIB: f64 = 1024.0 * MIB;
    const TIB: f64 = 1024.0 * GIB;

    let b = bytes as f64;
    if b >= TIB {
        format!("{:.1}TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.1}GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1}MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1}KiB", b / KIB)
    } else {
        format!("{bytes}B")
    }
}
