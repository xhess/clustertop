//! Pure ratatui rendering functions for the multi-node TUI.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

use ct_proto::{
    CgroupId, CgroupKind, CgroupNet, CgroupSample, CoreSample, DiskSample, DownReason, MemSample,
    NodeId, NodeSample, NodeState, ProcessSample, Tier,
};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;

use crate::app::{CgroupGroup, CgroupSort, CpuViewMode, NodeView, ProcSort, TuiState};
use crate::config_ui::{format_duration_secs, ConfigModal, EditGlobalField, EditNodeField};
use crate::cpu_chart::{CpuChartWidget, CpuSeries};
use crate::net_chart::{aggregate_net_stats, NetChartWidget};
use crate::theme::{Theme, ThemeColor};

#[inline]
fn tc(color: ThemeColor, truecolor: bool) -> Color {
    color.to_terminal_color(truecolor)
}

fn visible_nodes(state: &TuiState) -> Vec<(usize, &NodeId, &NodeView)> {
    if let Some(idx) = state.active_tab.checked_sub(1) {
        if let Some(id) = state.node_order.get(idx) {
            if let Some(view) = state.nodes.get(id) {
                return vec![(idx, id, view)];
            }
        }
        return Vec::new();
    }
    state
        .node_order
        .iter()
        .enumerate()
        .filter_map(|(idx, id)| state.nodes.get(id).map(|v| (idx, id, v)))
        .collect()
}

/// Renders the multi-node TUI into `frame`.
///
/// Degrades gracefully on tiny terminals (down to `20x5` or smaller) without panicking.
pub fn render(frame: &mut Frame, state: &TuiState) {
    let area = frame.area();
    let theme = &state.theme;
    let truecolor = state.truecolor;

    // Fill the entire terminal background with the active theme's background color.
    frame.render_widget(
        Block::default().style(
            Style::default()
                .bg(tc(theme.bg, truecolor))
                .fg(tc(theme.fg, truecolor)),
        ),
        area,
    );

    if area.width == 0 || area.height == 0 {
        return;
    }

    if area.height < 5 {
        render_header(frame, Rect::new(area.x, area.y, area.width, 1), state);
        if state.show_help {
            render_help_overlay(frame, area, state);
        }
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
    render_footer(frame, root[2], state);

    if state.show_help {
        render_help_overlay(frame, area, state);
    }
}

fn render_header(frame: &mut Frame, area: Rect, state: &TuiState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let mut spans = Vec::new();

    append_tab_bar(&mut spans, state);
    spans.push(Span::styled(
        " │ ",
        Style::default().fg(tc(theme.border, truecolor)),
    ));
    if state.node_order.is_empty() {
        spans.push(Span::styled(
            "no nodes",
            Style::default().fg(tc(theme.muted, truecolor)),
        ));
    } else if let Some((_, view)) = state.active_node() {
        append_node_status_spans(&mut spans, view, theme, truecolor);
    } else if state.node_order.len() == 1 {
        if let Some((_, view)) = state.primary_node() {
            append_node_status_spans(&mut spans, view, theme, truecolor);
        }
    } else {
        let up_count = state
            .node_order
            .iter()
            .filter(|id| {
                state
                    .nodes
                    .get(*id)
                    .is_some_and(|v| matches!(v.state, NodeState::Up { .. }))
            })
            .count();
        spans.push(Span::styled(
            format!("{up_count}/{} up", state.node_order.len()),
            Style::default().fg(if up_count == state.node_order.len() {
                tc(theme.status_up, truecolor)
            } else {
                tc(theme.status_stale, truecolor)
            }),
        ));
    }

    let line = Line::from(spans);
    let left_width = line.width();
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(tc(theme.bg, truecolor))),
        area,
    );

    let version_text = format!("clustertop v{} ", env!("CARGO_PKG_VERSION"));
    let ver_width = version_text.len();
    let total_width = usize::from(area.width);
    if total_width >= left_width + ver_width + 2 {
        if let (Ok(offset), Ok(w)) = (
            u16::try_from(total_width - ver_width),
            u16::try_from(ver_width),
        ) {
            let ver_rect = Rect::new(area.x + offset, area.y, w, 1);
            frame.render_widget(
                Paragraph::new(Span::styled(
                    version_text,
                    Style::default().fg(tc(theme.muted, truecolor)),
                ))
                .style(Style::default().bg(tc(theme.bg, truecolor))),
                ver_rect,
            );
        }
    }
}

fn append_tab_bar<'a>(spans: &mut Vec<Span<'a>>, state: &'a TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let all_active = state.active_tab == 0;
    let active_style = Style::default()
        .bg(tc(theme.title_accent, truecolor))
        .fg(tc(theme.bg, truecolor))
        .add_modifier(Modifier::BOLD);
    let inactive_style = Style::default().fg(tc(theme.fg, truecolor));

    spans.push(Span::raw(" "));
    if all_active {
        spans.push(Span::styled("[All]", active_style));
    } else {
        spans.push(Span::styled(
            " All ",
            Style::default().fg(tc(theme.muted, truecolor)),
        ));
    }

    for (idx, node_id) in state.node_order.iter().enumerate() {
        let is_active = state.active_tab == idx + 1;
        let node_color = state.node_color(node_id, idx);
        spans.push(Span::raw(" "));
        if is_active {
            spans.push(Span::styled(format!("[{node_id}]"), active_style));
        } else {
            spans.push(Span::styled("■ ", Style::default().fg(node_color)));
            spans.push(Span::styled(
                node_id.as_str(),
                inactive_style.add_modifier(Modifier::BOLD),
            ));
        }
    }

    spans.push(Span::raw(" "));
    if state.is_containers_tab() {
        spans.push(Span::styled("[Containers]", active_style));
    } else {
        spans.push(Span::styled(
            " Containers ",
            Style::default().fg(tc(theme.muted, truecolor)),
        ));
    }

    spans.push(Span::raw(" "));
    if state.is_config_tab() {
        spans.push(Span::styled("[Config]", active_style));
    } else {
        spans.push(Span::styled(
            " Config ",
            Style::default().fg(tc(theme.muted, truecolor)),
        ));
    }
}

fn append_node_status_spans(
    spans: &mut Vec<Span<'_>>,
    view: &NodeView,
    theme: &Theme,
    truecolor: bool,
) {
    let (status_text, status_color) = format_node_state(&view.state, theme, truecolor);
    spans.push(Span::styled(
        status_text,
        Style::default()
            .fg(status_color)
            .add_modifier(Modifier::BOLD),
    ));

    if let Some(sample) = &view.latest {
        spans.push(Span::styled(
            " │ ",
            Style::default().fg(tc(theme.border, truecolor)),
        ));
        spans.push(Span::styled(
            format!("up {}", format_uptime(sample.uptime_secs)),
            Style::default().fg(tc(theme.fg, truecolor)),
        ));
        if let Some(load) = &sample.loadavg {
            spans.push(Span::styled(
                " │ ",
                Style::default().fg(tc(theme.border, truecolor)),
            ));
            spans.push(Span::styled(
                format!(
                    "load {:.2} / {:.2} / {:.2}",
                    load.one, load.five, load.fifteen
                ),
                Style::default().fg(tc(theme.fg, truecolor)),
            ));
        }
        if let Some(kernel) = &sample.kernel {
            spans.push(Span::styled(
                " │ ",
                Style::default().fg(tc(theme.border, truecolor)),
            ));
            spans.push(Span::styled(
                kernel.clone(),
                Style::default().fg(tc(theme.muted, truecolor)),
            ));
        }
    }
}

fn render_body(frame: &mut Frame, area: Rect, state: &TuiState) {
    if area.width < 4 || area.height < 3 {
        return;
    }

    if state.is_containers_tab() {
        render_containers_panel(frame, area, state);
        return;
    }

    if state.is_config_tab() {
        render_config_tab(frame, area, state);
        return;
    }

    if state.show_processes {
        render_body_with_processes(frame, area, state);
        return;
    }

    let body_area = if state.active_tab == 0 && state.node_order.len() > 1 && area.height >= 14 {
        let desired_h = u16::try_from(state.node_order.len())
            .unwrap_or(u16::MAX)
            .saturating_add(2);
        let max_nodes_h = (area.height / 3).max(4);
        let nodes_h = desired_h.min(max_nodes_h);
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(nodes_h), Constraint::Min(3)])
            .split(area);
        render_nodes_panel(frame, split[0], state);
        split[1]
    } else {
        area
    };

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(body_area);

    render_cpu_panel(frame, rows[0], state);

    let bottom = rows[1];
    if bottom.height < 3 {
        return;
    }

    if bottom.width >= 76 && bottom.height >= 10 {
        let sub_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(bottom);
        let top_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(sub_rows[0]);
        let bot_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(sub_rows[1]);

        render_cores_panel(frame, top_cols[0], state);
        render_memory_panel(frame, top_cols[1], state);
        render_net_panel(frame, bot_cols[0], state);
        render_disk_panel(frame, bot_cols[1], state);
    } else if bottom.width >= 48 && bottom.height >= 4 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(bottom);
        render_cores_panel(frame, cols[0], state);
        render_memory_panel(frame, cols[1], state);
    } else if bottom.height >= 6 {
        let sub_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(bottom);
        render_cores_panel(frame, sub_rows[0], state);
        render_memory_panel(frame, sub_rows[1], state);
    } else {
        render_cores_panel(frame, bottom, state);
    }
}

fn format_node_short_status(
    state: &NodeState,
    theme: &Theme,
    truecolor: bool,
) -> (&'static str, Color) {
    match state {
        NodeState::Up { .. } => ("UP   ", tc(theme.status_up, truecolor)),
        NodeState::Down { .. } => ("DOWN ", tc(theme.status_down, truecolor)),
        NodeState::Stale => ("STALE", tc(theme.status_stale, truecolor)),
        NodeState::Connecting => ("INIT ", tc(theme.muted, truecolor)),
    }
}

fn render_nodes_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let block = theme.block_for("Nodes", truecolor);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 8 || inner.height == 0 {
        return;
    }

    let max_name_w = state
        .node_order
        .iter()
        .map(|id| id.as_str().chars().count())
        .max()
        .unwrap_or(6)
        .clamp(6, 16);

    let max_rows = usize::from(inner.height);
    let mut lines = Vec::with_capacity(max_rows);
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));

    for (idx, node_id) in state.node_order.iter().enumerate().take(max_rows) {
        let Some(view) = state.nodes.get(node_id) else {
            continue;
        };
        let node_color = state.node_color(node_id, idx);
        let (status_str, status_color) = format_node_short_status(&view.state, theme, truecolor);

        let mut spans = vec![
            Span::styled("■ ", Style::default().fg(node_color)),
            Span::styled(
                format!("{} ", truncate_pad(node_id.as_str(), max_name_w)),
                fg_style.add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{status_str} "),
                Style::default()
                    .fg(status_color)
                    .add_modifier(Modifier::BOLD),
            ),
        ];

        if let Some(sample) = &view.latest {
            let up_str = format!("up {:<11}", format_uptime(sample.uptime_secs));
            spans.push(Span::styled(up_str, fg_style));

            if let Some(load) = &sample.loadavg {
                spans.push(Span::styled(
                    format!(" load {:.2} {:.2} {:.2}", load.one, load.five, load.fifteen),
                    fg_style,
                ));
            } else {
                spans.push(Span::styled(" load --", muted_style));
            }

            if let Some(kernel) = &sample.kernel {
                spans.push(Span::styled(format!("  {kernel}"), muted_style));
            }
        } else {
            spans.push(Span::styled("up --", muted_style));
        }

        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_body_with_processes(frame: &mut Frame, area: Rect, state: &TuiState) {
    if area.height >= 14 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(28),
                Constraint::Percentage(32),
                Constraint::Percentage(40),
            ])
            .split(area);

        render_cpu_panel(frame, rows[0], state);

        let mid = rows[1];
        if mid.width >= 76 {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(34),
                    Constraint::Percentage(33),
                    Constraint::Percentage(33),
                ])
                .split(mid);
            render_memory_panel(frame, cols[0], state);
            render_net_panel(frame, cols[1], state);
            render_disk_panel(frame, cols[2], state);
        } else if mid.width >= 48 {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(mid);
            render_memory_panel(frame, cols[0], state);
            render_net_panel(frame, cols[1], state);
        } else {
            render_memory_panel(frame, mid, state);
        }

        render_processes_panel(frame, rows[2], state);
    } else if area.height >= 8 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(area);
        render_cpu_panel(frame, rows[0], state);
        render_processes_panel(frame, rows[1], state);
    } else {
        render_processes_panel(frame, area, state);
    }
}

fn render_cpu_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let visible = visible_nodes(state);
    let title = if visible.len() > 1 {
        format!("CPU [{}]", state.cpu_mode.label())
    } else {
        "CPU".to_owned()
    };
    let block = theme.block_for(&title, truecolor);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let summary_line = build_cpu_legend(state, &visible);

    if inner.height < 3 || inner.width < 12 {
        frame.render_widget(Paragraph::new(summary_line), inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);

    frame.render_widget(Paragraph::new(summary_line), chunks[0]);
    render_cpu_chart(frame, chunks[1], state, &visible);
}

fn node_core_count(view: &NodeView) -> usize {
    if let Some(cpu) = view.latest.as_ref().and_then(|s| s.cpu.as_ref()) {
        if !cpu.cores.is_empty() {
            return cpu.cores.len();
        }
        return 1;
    }
    view.history
        .iter()
        .rev()
        .find_map(|s| s.cpu.as_ref())
        .map_or(0, |c| c.cores.len().max(1))
}

fn clamp_pct(pct: f64) -> f64 {
    if pct.is_nan() {
        0.0
    } else {
        pct.clamp(0.0, 100.0)
    }
}

struct LegendEntry<'a> {
    node_id: &'a NodeId,
    color: Color,
    metrics: Option<(f64, usize)>,
}

fn build_cpu_legend<'a>(
    state: &'a TuiState,
    visible: &[(usize, &'a NodeId, &'a NodeView)],
) -> Line<'a> {
    let theme = &state.theme;
    let truecolor = state.truecolor;

    if visible.is_empty() {
        return Line::from(Span::styled(
            "no nodes configured",
            Style::default().fg(tc(theme.muted, truecolor)),
        ));
    }

    if visible.len() == 1 {
        let (_, _, view) = visible[0];
        return build_single_cpu_summary(view.latest.as_ref(), theme, truecolor);
    }

    let mut total_cores = 0usize;
    let mut total_used_cores = 0.0f64;
    let mut entries = Vec::with_capacity(visible.len());

    for &(idx, node_id, view) in visible {
        let color = state.node_color(node_id, idx);
        let cores = node_core_count(view);
        let pct = view
            .latest
            .as_ref()
            .and_then(|s| s.cpu.as_ref())
            .map(|c| clamp_pct(c.total_pct));
        total_cores += cores;
        let metrics = pct.map(|p| {
            #[allow(clippy::cast_precision_loss)]
            {
                total_used_cores += (p / 100.0) * (cores as f64);
            }
            (p, cores)
        });
        entries.push(LegendEntry {
            node_id,
            color,
            metrics,
        });
    }

    let mut spans = Vec::new();
    if state.cpu_mode == CpuViewMode::StackedCores && total_cores > 0 {
        spans.push(Span::styled(
            "total ",
            Style::default().fg(tc(theme.muted, truecolor)),
        ));
        spans.push(Span::styled(
            format!("{total_used_cores:.1}/{total_cores}c"),
            Style::default()
                .fg(tc(theme.fg, truecolor))
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw("  "));
    }

    for (i, entry) in entries.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled("■ ", Style::default().fg(entry.color)));
        spans.push(Span::styled(
            entry.node_id.as_str(),
            Style::default()
                .fg(tc(theme.fg, truecolor))
                .add_modifier(Modifier::BOLD),
        ));
        match (state.cpu_mode, entry.metrics) {
            (_, None) => {
                spans.push(Span::styled(
                    " --",
                    Style::default().fg(tc(theme.muted, truecolor)),
                ));
            }
            (CpuViewMode::StackedCores, Some((pct, cores))) => {
                #[allow(clippy::cast_precision_loss)]
                let used = (pct / 100.0) * (cores as f64);
                spans.push(Span::styled(
                    format!(" {used:.1}c ({pct:.0}%)"),
                    Style::default().fg(tc(theme.muted, truecolor)),
                ));
            }
            (CpuViewMode::NormalizedPerNode, Some((pct, _))) => {
                spans.push(Span::styled(
                    format!(" {pct:.1}%"),
                    Style::default().fg(tc(theme.muted, truecolor)),
                ));
            }
        }
    }

    Line::from(spans)
}

fn build_single_cpu_summary<'a>(
    sample: Option<&NodeSample>,
    theme: &'a Theme,
    truecolor: bool,
) -> Line<'a> {
    let Some(cpu) = sample.and_then(|s| s.cpu.as_ref()) else {
        return Line::from(Span::styled(
            "waiting for sample...",
            Style::default().fg(tc(theme.muted, truecolor)),
        ));
    };

    Line::from(vec![
        Span::styled("total ", Style::default().fg(tc(theme.muted, truecolor))),
        Span::styled(
            format!("{:5.1}%", cpu.total_pct),
            Style::default()
                .fg(theme.gradient_color(cpu.total_pct, truecolor))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  user ", Style::default().fg(tc(theme.muted, truecolor))),
        Span::styled(
            format!("{:5.1}%", cpu.user_pct),
            Style::default().fg(tc(theme.fg, truecolor)),
        ),
        Span::styled("  sys ", Style::default().fg(tc(theme.muted, truecolor))),
        Span::styled(
            format!("{:5.1}%", cpu.system_pct),
            Style::default().fg(tc(theme.fg, truecolor)),
        ),
        Span::styled("  iowait ", Style::default().fg(tc(theme.muted, truecolor))),
        Span::styled(
            format!("{:5.1}%", cpu.iowait_pct),
            Style::default().fg(tc(theme.fg, truecolor)),
        ),
    ])
}

fn render_cpu_chart(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    visible: &[(usize, &NodeId, &NodeView)],
) {
    if area.width == 0 || area.height == 0 || visible.is_empty() {
        return;
    }
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let mut series = Vec::with_capacity(visible.len());
    let mut total_cores = 0usize;

    for &(idx, node_id, view) in visible {
        let cores = node_core_count(view);
        total_cores += cores;
        let color = if visible.len() == 1 && state.node_order.len() == 1 {
            state
                .node_colors
                .get(node_id)
                .map_or_else(|| tc(theme.cpu_line, truecolor), |c| tc(*c, truecolor))
        } else {
            state.node_color(node_id, idx)
        };
        series.push(CpuSeries {
            id: node_id.as_str(),
            color,
            cores,
            history: &view.history,
        });
    }

    let mode = if visible.len() == 1 {
        CpuViewMode::StackedCores
    } else {
        state.cpu_mode
    };

    let widget = CpuChartWidget {
        series,
        mode,
        total_cores: total_cores.max(1),
        axis_style: Style::default().fg(tc(theme.muted, truecolor)),
        bg_style: Style::default().bg(tc(theme.bg, truecolor)),
    };
    frame.render_widget(widget, area);
}

/// Renders the per-core heatmap panel (one cell per core, gradient background, grouped by node).
fn render_cores_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let block = theme.block_for("Cores", truecolor);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let visible = visible_nodes(state);
    if visible.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "no core data",
                Style::default().fg(tc(theme.muted, truecolor)),
            )),
            inner,
        );
        return;
    }

    if visible.len() == 1 {
        render_single_node_cores_panel(frame, inner, visible[0].2, theme, truecolor);
        return;
    }

    let max_label_len = visible
        .iter()
        .map(|(_, id, _)| id.as_str().chars().count())
        .max()
        .unwrap_or(1)
        .min(12);
    let avail_w = usize::from(inner.width);
    let max_rows = usize::from(inner.height);
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(max_rows);

    for (idx, node_id, view) in visible {
        if lines.len() >= max_rows {
            break;
        }
        let node_color = state.node_color(node_id, idx);
        let label_text: String = node_id.as_str().chars().take(max_label_len).collect();
        let padded_label = format!("{label_text:<max_label_len$} ");

        let cores = view
            .latest
            .as_ref()
            .and_then(|s| s.cpu.as_ref())
            .map(|c| c.cores.as_slice());

        let Some(cores) = cores else {
            lines.push(Line::from(vec![
                Span::styled(
                    padded_label,
                    Style::default().fg(node_color).add_modifier(Modifier::BOLD),
                ),
                Span::styled("--", Style::default().fg(tc(theme.muted, truecolor))),
            ]));
            continue;
        };

        if cores.is_empty() {
            lines.push(Line::from(vec![
                Span::styled(
                    padded_label,
                    Style::default().fg(node_color).add_modifier(Modifier::BOLD),
                ),
                Span::styled("0c", Style::default().fg(tc(theme.muted, truecolor))),
            ]));
            continue;
        }

        let prefix_w = padded_label.chars().count();
        let first_row_cores = avail_w.saturating_sub(prefix_w).max(1);
        let mut cursor = 0usize;

        while cursor < cores.len() && lines.len() < max_rows {
            let mut spans = Vec::new();
            let take = if cursor == 0 {
                spans.push(Span::styled(
                    padded_label.clone(),
                    Style::default().fg(node_color).add_modifier(Modifier::BOLD),
                ));
                first_row_cores
            } else {
                let indent = " ".repeat(prefix_w.min(avail_w.saturating_sub(1)));
                let indent_len = indent.len();
                spans.push(Span::raw(indent));
                avail_w.saturating_sub(indent_len).max(1)
            };

            let end = (cursor + take).min(cores.len());
            for core in &cores[cursor..end] {
                let pct = clamp_pct(core.total_pct);
                let cell_bg = theme.gradient_color(pct, truecolor);
                spans.push(Span::styled(" ", Style::default().bg(cell_bg)));
            }
            lines.push(Line::from(spans));
            cursor = end;
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_single_node_cores_panel(
    frame: &mut Frame,
    inner: Rect,
    view: &NodeView,
    theme: &Theme,
    truecolor: bool,
) {
    let cores = view
        .latest
        .as_ref()
        .and_then(|s| s.cpu.as_ref())
        .map(|c| c.cores.as_slice())
        .unwrap_or_default();
    if cores.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "no core data",
                Style::default().fg(tc(theme.muted, truecolor)),
            )),
            inner,
        );
    } else {
        render_single_node_cores(frame, inner, cores, theme, truecolor);
    }
}

/// Renders one text bar per core for a single node, in a column-major grid that uses as many
/// columns as fit. Chooses the roomiest cell layout in which every core is visible; if none
/// fits, shows as many as possible and a `+N more` marker.
fn render_single_node_cores(
    frame: &mut Frame,
    inner: Rect,
    cores: &[CoreSample],
    theme: &Theme,
    truecolor: bool,
) {
    let width = usize::from(inner.width);
    let height = usize::from(inner.height);
    let id_w = cores
        .iter()
        .map(|c| c.id.to_string().len())
        .max()
        .unwrap_or(1)
        .max(2);

    // (bar width, show percentage)
    let layouts: [(usize, bool); 4] = [(10, true), (6, true), (6, false), (3, false)];
    let cell_w = |(bar_w, show_pct): (usize, bool)| id_w + 1 + bar_w + if show_pct { 5 } else { 0 };
    let sep = 2usize;
    let cols_for = |lay: (usize, bool)| ((width + sep) / (cell_w(lay) + sep)).max(1);

    let fits = |lay: (usize, bool)| cores.len().div_ceil(cols_for(lay)) <= height;
    let lay = layouts
        .iter()
        .copied()
        .find(|&l| cell_w(l) <= width && fits(l))
        .unwrap_or_else(|| {
            layouts
                .iter()
                .copied()
                .rfind(|&l| cell_w(l) <= width)
                .unwrap_or((3, false))
        });
    let cols = cols_for(lay);
    let full_rows = cores.len().div_ceil(cols);
    let truncated = full_rows > height;
    // When truncated, the last line is reserved for a `+N more` marker.
    let rows = if truncated {
        height.saturating_sub(1)
    } else {
        full_rows
    };
    let shown_rows = rows;
    let (bar_w, show_pct) = lay;

    let mut lines: Vec<Line<'_>> = Vec::with_capacity(shown_rows);
    for r in 0..shown_rows {
        let mut spans: Vec<Span<'_>> = Vec::new();
        for c in 0..cols {
            let Some(core) = cores.get(c * rows + r) else {
                continue;
            };
            if c > 0 {
                spans.push(Span::raw(" ".repeat(sep)));
            }
            let pct = clamp_pct(core.total_pct);
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let filled = (((pct / 100.0) * bar_w as f64).round() as usize).min(bar_w);
            spans.push(Span::styled(
                format!("{:>id_w$} ", core.id),
                Style::default().fg(tc(theme.muted, truecolor)),
            ));
            spans.push(Span::styled(
                "█".repeat(filled),
                Style::default().fg(theme.gradient_color(pct, truecolor)),
            ));
            spans.push(Span::styled(
                "░".repeat(bar_w - filled),
                Style::default().fg(tc(theme.border, truecolor)),
            ));
            if show_pct {
                spans.push(Span::styled(
                    format!("{pct:>4.0}%"),
                    Style::default().fg(tc(theme.fg, truecolor)),
                ));
            }
        }
        lines.push(Line::from(spans));
    }
    if truncated && height > 0 {
        let hidden = cores.len().saturating_sub(shown_rows * cols);
        lines.push(Line::from(Span::styled(
            format!("+{hidden} more cores (enlarge terminal)"),
            Style::default().fg(tc(theme.muted, truecolor)),
        )));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_memory_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let block = theme.block_for("Memory", truecolor);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let visible = visible_nodes(state);
    if visible.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "no memory data",
                Style::default().fg(tc(theme.muted, truecolor)),
            )),
            inner,
        );
        return;
    }

    if visible.len() == 1 {
        let (_, _, view) = visible[0];
        let Some(mem) = view.latest.as_ref().and_then(|s| s.mem.as_ref()) else {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "no memory data",
                    Style::default().fg(tc(theme.muted, truecolor)),
                )),
                inner,
            );
            return;
        };
        render_single_node_memory(frame, inner, mem, theme, truecolor);
        return;
    }

    render_multi_node_memory(frame, inner, &visible, state);
}

fn render_single_node_memory(
    frame: &mut Frame,
    inner: Rect,
    mem: &MemSample,
    theme: &Theme,
    truecolor: bool,
) {
    let max_rows = usize::from(inner.height);
    let bar_w = usize::from(inner.width);
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(max_rows);

    let (ram_ratio, ram_pct) = mem_ratio(mem.used_bytes, mem.total_bytes);
    lines.push(Line::from(Span::styled(
        format!(
            "RAM  {} / {} ({ram_pct:.1}%)",
            format_bytes(mem.used_bytes),
            format_bytes(mem.total_bytes),
        ),
        Style::default().fg(tc(theme.fg, truecolor)),
    )));

    if lines.len() < max_rows {
        lines.push(dense_bar_line(
            ram_ratio,
            bar_w,
            tc(theme.mem_bar, truecolor),
            tc(theme.border, truecolor),
        ));
    }

    if lines.len() < max_rows {
        if mem.swap_total_bytes == 0 {
            lines.push(Line::from(Span::styled(
                "Swap none",
                Style::default().fg(tc(theme.muted, truecolor)),
            )));
        } else {
            let (swap_ratio, swap_pct) = mem_ratio(mem.swap_used_bytes, mem.swap_total_bytes);
            lines.push(Line::from(Span::styled(
                format!(
                    "Swap {} / {} ({swap_pct:.1}%)",
                    format_bytes(mem.swap_used_bytes),
                    format_bytes(mem.swap_total_bytes),
                ),
                Style::default().fg(tc(theme.fg, truecolor)),
            )));
            if lines.len() < max_rows {
                lines.push(dense_bar_line(
                    swap_ratio,
                    bar_w,
                    tc(theme.swap_bar, truecolor),
                    tc(theme.border, truecolor),
                ));
            }
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_multi_node_memory(
    frame: &mut Frame,
    inner: Rect,
    visible: &[(usize, &NodeId, &NodeView)],
    state: &TuiState,
) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let max_rows = usize::from(inner.height);
    let w = usize::from(inner.width);
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(max_rows);
    let show_bars = max_rows >= visible.len() * 2;

    for &(idx, node_id, view) in visible {
        if lines.len() >= max_rows {
            break;
        }
        let node_color = state.node_color(node_id, idx);
        let Some(mem) = view.latest.as_ref().and_then(|s| s.mem.as_ref()) else {
            lines.push(Line::from(vec![
                Span::styled("■ ", Style::default().fg(node_color)),
                Span::styled(
                    node_id.as_str(),
                    Style::default()
                        .fg(tc(theme.fg, truecolor))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" --", Style::default().fg(tc(theme.muted, truecolor))),
            ]));
            continue;
        };

        let (ram_ratio, ram_pct) = mem_ratio(mem.used_bytes, mem.total_bytes);
        let mut row = vec![
            Span::styled("■ ", Style::default().fg(node_color)),
            Span::styled(
                node_id.as_str(),
                Style::default()
                    .fg(tc(theme.fg, truecolor))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    " {} / {} ({ram_pct:.0}%)",
                    format_bytes(mem.used_bytes),
                    format_bytes(mem.total_bytes)
                ),
                Style::default().fg(tc(theme.fg, truecolor)),
            ),
        ];
        if mem.swap_total_bytes > 0 {
            row.push(Span::styled(
                format!(" swp {}", format_bytes(mem.swap_used_bytes)),
                Style::default().fg(tc(theme.muted, truecolor)),
            ));
        }
        lines.push(Line::from(row));

        if show_bars && lines.len() < max_rows {
            lines.push(dense_bar_line(
                ram_ratio,
                w,
                tc(theme.mem_bar, truecolor),
                tc(theme.border, truecolor),
            ));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn bar_counts(ratio: f64, width: usize) -> (usize, usize) {
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = ((clamped * (width as f64)).round() as usize).min(width);
    (filled, width - filled)
}

fn dense_bar_line(
    ratio: f64,
    width: usize,
    fill_color: Color,
    empty_color: Color,
) -> Line<'static> {
    if width == 0 {
        return Line::default();
    }
    let (filled, empty) = bar_counts(ratio, width);
    Line::from(vec![
        Span::styled("■".repeat(filled), Style::default().fg(fill_color)),
        Span::styled("□".repeat(empty), Style::default().fg(empty_color)),
    ])
}

fn inline_bar_spans(
    ratio: f64,
    width: usize,
    fill_color: Color,
    empty_color: Color,
    bracket_color: Color,
) -> Vec<Span<'static>> {
    let (filled, empty) = bar_counts(ratio, width);
    vec![
        Span::styled(" [", Style::default().fg(bracket_color)),
        Span::styled("■".repeat(filled), Style::default().fg(fill_color)),
        Span::styled("□".repeat(empty), Style::default().fg(empty_color)),
        Span::styled("]", Style::default().fg(bracket_color)),
    ]
}

fn render_net_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let block = theme.block_for("Net", truecolor);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let visible = visible_nodes(state);
    let histories: Vec<&VecDeque<NodeSample>> =
        visible.iter().map(|(_, _, v)| &v.history).collect();
    if histories.is_empty() || histories.iter().all(|h| h.is_empty()) {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "no net data",
                Style::default().fg(tc(theme.muted, truecolor)),
            )),
            inner,
        );
        return;
    }

    let agg = aggregate_net_stats(&histories);
    let tx_color = tc(theme.title_accent, truecolor);
    let rx_color = tc(theme.mem_bar, truecolor);

    let summary = Line::from(vec![
        Span::styled("▲", Style::default().fg(tx_color)),
        Span::styled(
            format!(" {}/s ", format_bytes_rate(agg.cur_tx)),
            Style::default().fg(tc(theme.fg, truecolor)),
        ),
        Span::styled("▼", Style::default().fg(rx_color)),
        Span::styled(
            format!(" {}/s", format_bytes_rate(agg.cur_rx)),
            Style::default().fg(tc(theme.fg, truecolor)),
        ),
        Span::styled(
            format!(
                "  pk ▲{} ▼{}",
                format_bytes_rate(agg.peak_tx),
                format_bytes_rate(agg.peak_rx)
            ),
            Style::default().fg(tc(theme.muted, truecolor)),
        ),
    ]);

    if inner.height == 1 {
        frame.render_widget(Paragraph::new(summary), inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);

    frame.render_widget(Paragraph::new(summary), chunks[0]);
    frame.render_widget(
        NetChartWidget {
            histories,
            tx_color,
            rx_color,
            bg_style: Style::default().bg(tc(theme.bg, truecolor)),
        },
        chunks[1],
    );
}

/// Returns `true` if `name` is a whole block device rather than a partition or virtual loop/ram disk.
#[must_use]
pub fn is_whole_disk(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with("loop")
        || name.starts_with("ram")
        || name.starts_with("zram")
    {
        return false;
    }

    for prefix in ["xvd", "sd", "vd", "hd"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase());
        }
    }

    if let Some(rest) = name.strip_prefix("nvme") {
        if let Some((ctrl, ns)) = rest.split_once('n') {
            return !ctrl.is_empty()
                && ctrl.bytes().all(|b| b.is_ascii_digit())
                && !ns.is_empty()
                && ns.bytes().all(|b| b.is_ascii_digit());
        }
        return false;
    }

    if let Some(rest) = name.strip_prefix("mmcblk") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }

    true
}

fn select_disks(disks: &[DiskSample]) -> Vec<&DiskSample> {
    let whole: Vec<&DiskSample> = disks.iter().filter(|d| is_whole_disk(&d.name)).collect();
    if whole.is_empty() {
        disks.iter().collect()
    } else {
        whole
    }
}

fn render_disk_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let block = theme.block_for("Disk", truecolor);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let visible = visible_nodes(state);
    let lines = if visible.len() > 1 {
        build_multi_node_disk_lines(inner, &visible, state)
    } else if let Some((_, _, view)) = visible.first() {
        build_single_node_disk_lines(inner, view, theme, truecolor)
    } else {
        Vec::new()
    };

    if lines.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "no disk data",
                Style::default().fg(tc(theme.muted, truecolor)),
            )),
            inner,
        );
        return;
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn build_multi_node_disk_lines<'a>(
    inner: Rect,
    visible: &[(usize, &'a NodeId, &'a NodeView)],
    state: &TuiState,
) -> Vec<Line<'a>> {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let max_rows = usize::from(inner.height);
    let w = usize::from(inner.width);
    let show_bars = max_rows >= visible.len() * 2;
    let node_w = visible
        .iter()
        .map(|(_, id, _)| id.as_str().len())
        .max()
        .unwrap_or(1)
        .min(12);
    let mut lines: Vec<Line<'a>> = Vec::with_capacity(max_rows);

    for &(idx, node_id, view) in visible {
        if lines.len() >= max_rows {
            break;
        }
        let node_color = state.node_color(node_id, idx);
        let disks = view
            .latest
            .as_ref()
            .map(|s| select_disks(&s.disks))
            .unwrap_or_default();
        if disks.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("■ ", Style::default().fg(node_color)),
                Span::styled(
                    format!("{:<node_w$}", node_id.as_str()),
                    Style::default()
                        .fg(tc(theme.fg, truecolor))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" --", Style::default().fg(tc(theme.muted, truecolor))),
            ]));
            continue;
        }

        let mut total_read = 0.0f64;
        let mut total_write = 0.0f64;
        let mut hottest = disks[0];
        let mut max_util = clamp_pct(hottest.util_pct);
        for d in &disks {
            if d.read_bytes_per_sec.is_finite() && d.read_bytes_per_sec > 0.0 {
                total_read += d.read_bytes_per_sec;
            }
            if d.write_bytes_per_sec.is_finite() && d.write_bytes_per_sec > 0.0 {
                total_write += d.write_bytes_per_sec;
            }
            let u = clamp_pct(d.util_pct);
            if u > max_util {
                max_util = u;
                hottest = d;
            }
        }

        let util_color = theme.gradient_color(max_util, truecolor);
        let read_s = format_bytes_rate(total_read);
        let write_s = format_bytes_rate(total_write);
        let disk_tag = format!(" {:<7}", hottest.name);
        let metrics_s = format!(" R:{read_s:>8}/s W:{write_s:>8}/s ");
        let pct_s = format!("{max_util:4.1}%");

        let used =
            2 + node_w.max(node_id.as_str().len()) + disk_tag.len() + metrics_s.len() + pct_s.len();
        let rem = w.saturating_sub(used);

        let mut spans = vec![
            Span::styled("■ ", Style::default().fg(node_color)),
            Span::styled(
                format!("{:<node_w$}", node_id.as_str()),
                Style::default()
                    .fg(tc(theme.fg, truecolor))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(disk_tag, Style::default().fg(tc(theme.muted, truecolor))),
            Span::styled(metrics_s, Style::default().fg(tc(theme.fg, truecolor))),
            Span::styled(pct_s, Style::default().fg(util_color)),
        ];

        let mut inline_bar = false;
        if rem >= 4 {
            let bar_w = (rem - 3).min(12);
            spans.extend(inline_bar_spans(
                max_util / 100.0,
                bar_w,
                util_color,
                tc(theme.border, truecolor),
                tc(theme.muted, truecolor),
            ));
            inline_bar = true;
        }
        lines.push(Line::from(spans));

        if !inline_bar && show_bars && lines.len() < max_rows {
            lines.push(dense_bar_line(
                max_util / 100.0,
                w,
                util_color,
                tc(theme.border, truecolor),
            ));
        }
    }

    lines
}

fn build_single_node_disk_lines(
    inner: Rect,
    view: &NodeView,
    theme: &Theme,
    truecolor: bool,
) -> Vec<Line<'static>> {
    let max_rows = usize::from(inner.height);
    let w = usize::from(inner.width);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(max_rows);

    let Some(sample) = &view.latest else {
        return lines;
    };
    let disks = select_disks(&sample.disks);
    let show_bars = max_rows >= disks.len() * 2;

    for disk in disks {
        if lines.len() >= max_rows {
            break;
        }
        let util = clamp_pct(disk.util_pct);
        let util_color = theme.gradient_color(util, truecolor);
        let read_s = format_bytes_rate(disk.read_bytes_per_sec);
        let write_s = format_bytes_rate(disk.write_bytes_per_sec);
        let name_s = format!("{:<8}", disk.name);
        let metrics_s = format!(" R:{read_s:>8}/s W:{write_s:>8}/s ");
        let pct_s = format!("{util:4.1}%");

        let used = name_s.len() + metrics_s.len() + pct_s.len();
        let rem = w.saturating_sub(used);

        let mut spans = vec![
            Span::styled(
                name_s,
                Style::default()
                    .fg(tc(theme.fg, truecolor))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(metrics_s, Style::default().fg(tc(theme.fg, truecolor))),
            Span::styled(pct_s, Style::default().fg(util_color)),
        ];

        let mut inline_bar = false;
        if rem >= 4 {
            let bar_w = (rem - 3).min(16);
            spans.extend(inline_bar_spans(
                util / 100.0,
                bar_w,
                util_color,
                tc(theme.border, truecolor),
                tc(theme.muted, truecolor),
            ));
            inline_bar = true;
        }
        lines.push(Line::from(spans));

        if !inline_bar && show_bars && lines.len() < max_rows {
            lines.push(dense_bar_line(
                util / 100.0,
                w,
                util_color,
                tc(theme.border, truecolor),
            ));
        }
    }

    lines
}

fn footer_hints<'a>(
    pairs: &[(&'a str, &'a str)],
    key_style: Style,
    label_style: Style,
) -> Line<'a> {
    let mut spans = Vec::with_capacity(pairs.len() * 2);
    for &(key, label) in pairs {
        spans.push(Span::styled(key, key_style));
        spans.push(Span::styled(label, label_style));
    }
    Line::from(spans)
}

fn footer_filter_line<'a>(
    filter: &str,
    key_style: Style,
    label_style: Style,
    fg_style: Style,
) -> Line<'a> {
    Line::from(vec![
        Span::styled(" /", key_style),
        Span::styled(format!("{filter}_  "), fg_style),
        Span::styled("Enter", key_style),
        Span::styled(" apply  ", label_style),
        Span::styled("Esc", key_style),
        Span::styled(" clear", label_style),
    ])
}

fn render_footer(frame: &mut Frame, area: Rect, state: &TuiState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(tc(theme.muted, truecolor));
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));

    let line = if state.cgroup_filter_active {
        footer_filter_line(&state.cgroup_filter, key_style, label_style, fg_style)
    } else if state.is_config_tab() {
        footer_hints(
            &[
                (" q", " quit  "),
                ("j/k", " sel  "),
                ("Space", " toggle  "),
                ("J/K", " move  "),
                ("a", " add  "),
                ("e", " edit  "),
                ("g", " global  "),
                ("d", " del  "),
                ("s", " save"),
            ],
            key_style,
            label_style,
        )
    } else if state.is_containers_tab() {
        footer_hints(
            &[
                (" q", " quit  "),
                ("g", " grp  "),
                ("s", " sort  "),
                ("r", " rev  "),
                ("/", " filter  "),
                ("↑↓/PgUpDn", " sel  "),
                ("Enter", " procs  "),
                ("?", " help"),
            ],
            key_style,
            label_style,
        )
    } else if state.proc_filter_active {
        footer_filter_line(&state.proc_filter, key_style, label_style, fg_style)
    } else if state.show_processes {
        let mut line = footer_hints(
            &[
                (" q", " quit  "),
                ("p", " procs  "),
                ("s", " sort  "),
                ("r", " rev  "),
                ("/", " filter  "),
                ("T", " tree  "),
                ("x", " kthreads  "),
            ],
            key_style,
            label_style,
        );
        if state.proc_cgroup_filter.is_some() {
            line.spans.push(Span::styled("Esc", key_style));
            line.spans.push(Span::styled(" clear cg  ", label_style));
        }
        line.spans.push(Span::styled("t", key_style));
        line.spans.push(Span::styled(" theme  ", label_style));
        line.spans.push(Span::styled("?", key_style));
        line.spans.push(Span::styled(" help", label_style));
        line
    } else {
        let mut line = footer_hints(
            &[
                (" q", " quit  "),
                ("Tab/1-9", " tabs  "),
                ("c", " cpu  "),
                ("p", " procs  "),
                ("t", " theme  "),
                ("?", " help"),
            ],
            key_style,
            label_style,
        );
        line.spans.push(Span::styled(
            " │ ",
            Style::default().fg(tc(theme.border, truecolor)),
        ));
        line.spans
            .push(Span::styled(format!("theme: {}", theme.name), label_style));
        line
    };
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(tc(theme.bg, truecolor))),
        area,
    );
}

fn render_help_overlay(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let popup_w = area.width.min(62);
    let popup_h = area.height.min(22);
    if popup_w < 6 || popup_h < 4 {
        return;
    }
    let popup = Rect::new(
        area.x + (area.width - popup_w) / 2,
        area.y + (area.height - popup_h) / 2,
        popup_w,
        popup_h,
    );

    frame.render_widget(Clear, popup);
    let block = theme.block_for("Help", truecolor);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let desc_style = Style::default().fg(tc(theme.fg, truecolor));
    let hint_style = Style::default().fg(tc(theme.muted, truecolor));

    let lines = vec![
        Line::from(vec![
            Span::styled("Tab / →      ", key_style),
            Span::styled("Next tab (All / node)", desc_style),
        ]),
        Line::from(vec![
            Span::styled("BackTab / ←  ", key_style),
            Span::styled("Previous tab", desc_style),
        ]),
        Line::from(vec![
            Span::styled("1..9         ", key_style),
            Span::styled("Jump to tab 1..9", desc_style),
        ]),
        Line::from(vec![
            Span::styled("c            ", key_style),
            Span::styled("Toggle CPU stacked / normalized", desc_style),
        ]),
        Line::from(vec![
            Span::styled("p            ", key_style),
            Span::styled("Toggle merged process table", desc_style),
        ]),
        Line::from(vec![
            Span::styled("s / r        ", key_style),
            Span::styled("Cycle / reverse process sort", desc_style),
        ]),
        Line::from(vec![
            Span::styled("/            ", key_style),
            Span::styled("Filter processes (Enter/Esc)", desc_style),
        ]),
        Line::from(vec![
            Span::styled("T            ", key_style),
            Span::styled("Toggle per-node process tree", desc_style),
        ]),
        Line::from(vec![
            Span::styled("x            ", key_style),
            Span::styled("Show/hide kernel threads in tree (T)", desc_style),
        ]),
        Line::from(vec![
            Span::styled("g / ↑↓ / ⏎   ", key_style),
            Span::styled("Containers: group / select / procs", desc_style),
        ]),
        Line::from(vec![
            Span::styled("PgUp / PgDn  ", key_style),
            Span::styled("Containers: page up / down (10 rows)", desc_style),
        ]),
        Line::from(vec![
            Span::styled("Space / J/K  ", key_style),
            Span::styled("Config: toggle / reorder node", desc_style),
        ]),
        Line::from(vec![
            Span::styled("a/e/g/d/s    ", key_style),
            Span::styled("Config: add/edit/global/del/save", desc_style),
        ]),
        Line::from(vec![
            Span::styled("t            ", key_style),
            Span::styled("Cycle color theme", desc_style),
        ]),
        Line::from(vec![
            Span::styled("? / h        ", key_style),
            Span::styled("Toggle this help overlay", desc_style),
        ]),
        Line::from(vec![
            Span::styled("Esc          ", key_style),
            Span::styled("Close help overlay", desc_style),
        ]),
        Line::from(vec![
            Span::styled("q / Ctrl-C   ", key_style),
            Span::styled("Quit clustertop", desc_style),
        ]),
        Line::from(Span::styled("Press Esc or ? to close", hint_style)),
    ];

    frame.render_widget(Paragraph::new(lines), inner);
}

fn format_node_state(state: &NodeState, theme: &Theme, truecolor: bool) -> (String, Color) {
    match state {
        NodeState::Connecting => ("Connecting".to_owned(), tc(theme.muted, truecolor)),
        NodeState::Up { tier } => (
            format!("Up ({})", format_tier(*tier)),
            tc(theme.status_up, truecolor),
        ),
        NodeState::Stale => ("Stale".to_owned(), tc(theme.status_stale, truecolor)),
        NodeState::Down { reason, .. } => (
            format!("Down: {}", format_down_reason(reason)),
            tc(theme.status_down, truecolor),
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

fn format_bytes_rate(bytes_per_sec: f64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * KIB;
    const GIB: f64 = 1024.0 * MIB;

    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "0B".to_owned();
    }

    if bytes_per_sec >= GIB {
        format!("{:.1}GiB", bytes_per_sec / GIB)
    } else if bytes_per_sec >= MIB {
        format!("{:.1}MiB", bytes_per_sec / MIB)
    } else if bytes_per_sec >= KIB {
        format!("{:.1}KiB", bytes_per_sec / KIB)
    } else {
        format!("{bytes_per_sec:.0}B")
    }
}

struct ProcRow<'a> {
    node_idx: usize,
    node: &'a NodeId,
    proc: &'a ProcessSample,
    prefix: String,
}

fn render_processes_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let visible = visible_nodes(state);
    let rows = build_process_rows(&visible, state);

    let dir_arrow = if state.proc_sort_desc { "↓" } else { "↑" };
    let mut title = format!(
        "Processes ({}) [{}{}]",
        rows.len(),
        state.proc_sort.label(),
        dir_arrow
    );
    if state.proc_tree {
        title.push_str(if state.proc_show_kthreads {
            " [tree +kthreads]"
        } else {
            " [tree]"
        });
    }
    if let Some((ref cg_node, ref cg_id)) = state.proc_cgroup_filter {
        let _ = write!(title, " [cg:{cg_node}:{cg_id}]");
    }
    if state.proc_filter_active {
        let _ = write!(title, " [/{}_]", state.proc_filter);
    } else if !state.proc_filter.is_empty() {
        let _ = write!(title, " [/{}]", state.proc_filter);
    }

    let block = theme.block_for(&title, truecolor);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 12 || inner.height == 0 {
        return;
    }

    let show_node_col = state.active_tab == 0;
    let node_w = node_col_width(state);
    let hdr_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));

    let mut lines = Vec::with_capacity(usize::from(inner.height));
    let header = if show_node_col {
        format!(
            "{:<node_w$} {:>6} {:<8} {:>6} {:>7} {} {}",
            "NODE", "PID", "USER", "CPU%", "MEM", "S", "COMMAND"
        )
    } else {
        format!(
            "{:>6} {:<8} {:>6} {:>7} {} {}",
            "PID", "USER", "CPU%", "MEM", "S", "COMMAND"
        )
    };
    lines.push(Line::from(Span::styled(header, hdr_style)));

    let max_rows = usize::from(inner.height.saturating_sub(1));
    if rows.is_empty() && max_rows > 0 {
        let msg = if state.proc_filter.is_empty() && state.proc_cgroup_filter.is_none() {
            " (waiting for process scan...)"
        } else {
            " (no matching processes)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style)));
    } else {
        for row in rows.into_iter().take(max_rows) {
            let p = row.proc;
            let cpu_pct = if p.cpu_pct.is_finite() {
                p.cpu_pct.clamp(0.0, 9999.9)
            } else {
                0.0
            };
            let cpu_s = format!("{cpu_pct:>5.1}%");
            let mem_s = format!("{:>7}", format_bytes(p.mem_bytes));
            let user_s = truncate_pad(&p.user, 8);
            let cmd_s = format!("{}{}", row.prefix, p.command);

            let mut spans = Vec::with_capacity(6);
            if show_node_col {
                let node_color = state.node_color(row.node, row.node_idx);
                spans.push(Span::styled(
                    format!("{} ", truncate_pad(row.node.as_str(), node_w)),
                    Style::default().fg(node_color),
                ));
            }
            spans.push(Span::styled(
                format!("{:>6} {} {} {} {} ", p.pid, user_s, cpu_s, mem_s, p.state),
                fg_style,
            ));
            spans.push(Span::styled(cmd_s, fg_style));
            lines.push(Line::from(spans));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

/// Width of the `NODE` column: the longest node name, clamped to `4..=16`.
fn node_col_width(state: &TuiState) -> usize {
    state
        .node_order
        .iter()
        .map(|id| id.as_str().chars().count())
        .max()
        .unwrap_or(4)
        .clamp(4, 16)
}

fn truncate_pad(s: &str, width: usize) -> String {
    let char_count = s.chars().count();
    if char_count <= width {
        format!("{s:<width$}")
    } else if width > 1 {
        let mut out: String = s.chars().take(width - 1).collect();
        out.push('~');
        out
    } else {
        s.chars().take(width).collect()
    }
}

fn matches_proc_filter(node: &NodeId, proc: &ProcessSample, filter_lower: &str) -> bool {
    if filter_lower.is_empty() {
        return true;
    }
    proc.command.to_ascii_lowercase().contains(filter_lower)
        || proc.user.to_ascii_lowercase().contains(filter_lower)
        || node.as_str().to_ascii_lowercase().contains(filter_lower)
        || proc.pid.to_string().contains(filter_lower)
}

fn matches_proc_cgroup(
    node: &NodeId,
    proc: &ProcessSample,
    filter: Option<&(NodeId, CgroupId)>,
) -> bool {
    match filter {
        None => true,
        Some((target_node, target_cg)) => {
            node == target_node
                && proc.cgroup.as_ref().is_some_and(|cg| {
                    let p = cg.as_str();
                    let t = target_cg.as_str();
                    t == "/"
                        || p == t
                        || p.strip_prefix(t).is_some_and(|rest| rest.starts_with('/'))
                })
        }
    }
}

/// Heuristic kernel-thread detection from `/proc/PID/stat` data: `kthreadd` (pid 2),
/// its children, or a bracketed `[comm]` name (empty cmdline) with no resident memory.
fn is_kernel_thread(p: &ProcessSample) -> bool {
    p.pid == 2
        || p.ppid == 2
        || (p.pid != 1
            && p.mem_bytes == 0
            && p.state != 'Z'
            && p.command.starts_with('[')
            && p.command.ends_with(']'))
}

fn build_process_rows<'a>(
    visible: &[(usize, &'a NodeId, &'a NodeView)],
    state: &TuiState,
) -> Vec<ProcRow<'a>> {
    let filter_lower = state.proc_filter.trim().to_ascii_lowercase();
    let cg_filter = state.proc_cgroup_filter.as_ref();

    if !state.proc_tree {
        let mut rows = Vec::new();
        for &(node_idx, node, view) in visible {
            for proc in &view.processes {
                if matches_proc_cgroup(node, proc, cg_filter)
                    && matches_proc_filter(node, proc, &filter_lower)
                {
                    rows.push(ProcRow {
                        node_idx,
                        node,
                        proc,
                        prefix: String::new(),
                    });
                }
            }
        }
        rows.sort_by(|a, b| cmp_proc_row(a, b, state.proc_sort, state.proc_sort_desc));
        return rows;
    }

    let mut rows = Vec::new();
    for &(node_idx, node, view) in visible {
        let filtered: Vec<&ProcessSample> = view
            .processes
            .iter()
            .filter(|p| {
                (state.proc_show_kthreads || !is_kernel_thread(p))
                    && matches_proc_cgroup(node, p, cg_filter)
                    && matches_proc_filter(node, p, &filter_lower)
            })
            .collect();
        let pid_set: HashSet<u32> = filtered.iter().map(|p| p.pid).collect();
        let mut children: HashMap<u32, Vec<&ProcessSample>> = HashMap::new();
        let mut roots: Vec<&ProcessSample> = Vec::new();

        for p in &filtered {
            if p.ppid == 0 || p.ppid == p.pid || !pid_set.contains(&p.ppid) {
                roots.push(p);
            } else {
                children.entry(p.ppid).or_default().push(p);
            }
        }

        roots.sort_by(|a, b| cmp_proc_sample(a, b, state.proc_sort, state.proc_sort_desc));
        for list in children.values_mut() {
            list.sort_by(|a, b| cmp_proc_sample(a, b, state.proc_sort, state.proc_sort_desc));
        }

        let mut visited: HashSet<u32> = HashSet::with_capacity(filtered.len());
        for root in roots {
            append_tree_rows(
                node_idx,
                node,
                root,
                "",
                true,
                true,
                &children,
                &mut visited,
                &mut rows,
            );
        }

        // Processes in a ppid cycle have no root; surface them as extra roots.
        let mut leftover: Vec<&ProcessSample> = filtered
            .iter()
            .copied()
            .filter(|p| !visited.contains(&p.pid))
            .collect();
        leftover.sort_by(|a, b| cmp_proc_sample(a, b, state.proc_sort, state.proc_sort_desc));
        for proc in leftover {
            append_tree_rows(
                node_idx,
                node,
                proc,
                "",
                true,
                true,
                &children,
                &mut visited,
                &mut rows,
            );
        }
    }
    rows
}

#[allow(clippy::too_many_arguments)]
fn append_tree_rows<'a>(
    node_idx: usize,
    node: &'a NodeId,
    proc: &'a ProcessSample,
    ancestor_prefix: &str,
    is_root: bool,
    is_last: bool,
    children: &HashMap<u32, Vec<&'a ProcessSample>>,
    visited: &mut HashSet<u32>,
    out: &mut Vec<ProcRow<'a>>,
) {
    if !visited.insert(proc.pid) {
        return;
    }
    let prefix = if is_root {
        String::new()
    } else if is_last {
        format!("{ancestor_prefix}└─ ")
    } else {
        format!("{ancestor_prefix}├─ ")
    };
    out.push(ProcRow {
        node_idx,
        node,
        proc,
        prefix,
    });

    if let Some(kids) = children.get(&proc.pid) {
        let next_ancestor = if is_root {
            String::new()
        } else if is_last {
            format!("{ancestor_prefix}   ")
        } else {
            format!("{ancestor_prefix}│  ")
        };
        let last_idx = kids.len().saturating_sub(1);
        for (i, kid) in kids.iter().enumerate() {
            append_tree_rows(
                node_idx,
                node,
                kid,
                &next_ancestor,
                false,
                i == last_idx,
                children,
                visited,
                out,
            );
        }
    }
}

fn cmp_proc_row(a: &ProcRow<'_>, b: &ProcRow<'_>, sort: ProcSort, desc: bool) -> Ordering {
    match sort {
        ProcSort::Node => {
            let node_ord = if desc {
                b.node.cmp(a.node)
            } else {
                a.node.cmp(b.node)
            };
            node_ord
                .then_with(|| b.proc.cpu_pct.total_cmp(&a.proc.cpu_pct))
                .then_with(|| a.proc.pid.cmp(&b.proc.pid))
        }
        other => {
            let ord =
                cmp_proc_sample(a.proc, b.proc, other, false).then_with(|| a.node.cmp(b.node));
            if desc {
                ord.reverse()
            } else {
                ord
            }
        }
    }
}

fn cmp_proc_sample(a: &ProcessSample, b: &ProcessSample, sort: ProcSort, desc: bool) -> Ordering {
    let ord = match sort {
        ProcSort::Cpu => a
            .cpu_pct
            .total_cmp(&b.cpu_pct)
            .then_with(|| a.pid.cmp(&b.pid)),
        ProcSort::Mem => a
            .mem_bytes
            .cmp(&b.mem_bytes)
            .then_with(|| a.pid.cmp(&b.pid)),
        ProcSort::Pid => a.pid.cmp(&b.pid),
        ProcSort::Node => a
            .cpu_pct
            .total_cmp(&b.cpu_pct)
            .then_with(|| a.pid.cmp(&b.pid)),
        ProcSort::Command => a
            .command
            .to_ascii_lowercase()
            .cmp(&b.command.to_ascii_lowercase())
            .then_with(|| a.pid.cmp(&b.pid)),
    };
    if desc {
        ord.reverse()
    } else {
        ord
    }
}

const SPARK_CHARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

#[derive(Clone)]
struct CgroupRow<'a> {
    node_idx: usize,
    node: &'a NodeId,
    cg: &'a CgroupSample,
    indent: &'static str,
}

enum ContainerDisplayItem<'a> {
    Header(String),
    Row {
        select_idx: usize,
        row: CgroupRow<'a>,
    },
}

const fn cgroup_kind_label(kind: CgroupKind) -> &'static str {
    match kind {
        CgroupKind::IncusLxc => "incus",
        CgroupKind::Docker => "docker",
        CgroupKind::Podman => "podman",
        CgroupKind::Nspawn => "nspawn",
        CgroupKind::Kubernetes => "k8s",
        CgroupKind::SystemdUnit => "unit",
        CgroupKind::SystemdUser => "user",
    }
}

const fn cgroup_kind_header(kind: CgroupKind) -> &'static str {
    match kind {
        CgroupKind::IncusLxc => "Incus / LXC",
        CgroupKind::Docker => "Docker",
        CgroupKind::Podman => "Podman",
        CgroupKind::Nspawn => "systemd-nspawn",
        CgroupKind::Kubernetes => "Kubernetes",
        CgroupKind::SystemdUnit => "Systemd Units",
        CgroupKind::SystemdUser => "Systemd Users",
    }
}

const fn is_container_kind(kind: CgroupKind) -> bool {
    matches!(
        kind,
        CgroupKind::IncusLxc
            | CgroupKind::Docker
            | CgroupKind::Podman
            | CgroupKind::Nspawn
            | CgroupKind::Kubernetes
    )
}

fn cgroup_net_total(net: &CgroupNet) -> f64 {
    match net {
        CgroupNet::Host | CgroupNet::Unreadable => -1.0,
        CgroupNet::Isolated {
            rx_bytes_per_sec,
            tx_bytes_per_sec,
            ..
        } => {
            let rx = if rx_bytes_per_sec.is_finite() {
                *rx_bytes_per_sec
            } else {
                0.0
            };
            let tx = if tx_bytes_per_sec.is_finite() {
                *tx_bytes_per_sec
            } else {
                0.0
            };
            rx + tx
        }
    }
}

fn cgroup_io_total(cg: &CgroupSample) -> f64 {
    let r = if cg.io_read_bytes_per_sec.is_finite() {
        cg.io_read_bytes_per_sec
    } else {
        0.0
    };
    let w = if cg.io_write_bytes_per_sec.is_finite() {
        cg.io_write_bytes_per_sec
    } else {
        0.0
    };
    r + w
}

fn format_cgroup_net(kind: CgroupKind, net: &CgroupNet) -> String {
    match net {
        CgroupNet::Host => "host".to_owned(),
        // Only container rows are expected to have a network namespace of their own.
        CgroupNet::Unreadable if is_container_kind(kind) => "n/a".to_owned(),
        CgroupNet::Unreadable => "-".to_owned(),
        CgroupNet::Isolated {
            rx_bytes_per_sec,
            tx_bytes_per_sec,
            ..
        } => format!(
            "{}/{}",
            format_bytes_rate(*rx_bytes_per_sec),
            format_bytes_rate(*tx_bytes_per_sec)
        ),
    }
}

fn format_sparkline(hist: Option<&VecDeque<f64>>, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let Some(hist) = hist else {
        return " ".repeat(width);
    };
    if hist.is_empty() {
        return " ".repeat(width);
    }
    let max_val = hist
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .fold(0.0_f64, f64::max)
        .max(1.0);
    let skip = hist.len().saturating_sub(width);
    let pad = width.saturating_sub(hist.len());
    let mut out = " ".repeat(pad);
    for &v in hist.iter().skip(skip) {
        let clean = if v.is_finite() && v >= 0.0 { v } else { 0.0 };
        let ratio = (clean / max_val).clamp(0.0, 1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let idx = ((ratio * 7.0).round() as usize).min(7);
        out.push(SPARK_CHARS[idx]);
    }
    out
}

fn matches_cgroup_filter(node: &NodeId, cg: &CgroupSample, filter_lower: &str) -> bool {
    if filter_lower.is_empty() {
        return true;
    }
    cg.name.to_ascii_lowercase().contains(filter_lower)
        || cg.id.as_str().to_ascii_lowercase().contains(filter_lower)
        || node.as_str().to_ascii_lowercase().contains(filter_lower)
        || cgroup_kind_label(cg.kind).contains(filter_lower)
        || cg
            .runtime_id
            .as_ref()
            .is_some_and(|rid| rid.to_ascii_lowercase().contains(filter_lower))
}

fn cmp_cgroup_entry(
    a: &(usize, &NodeId, &CgroupSample),
    b: &(usize, &NodeId, &CgroupSample),
    sort: CgroupSort,
    desc: bool,
) -> Ordering {
    let ord = match sort {
        CgroupSort::Cpu => {
            a.2.cpu_pct
                .total_cmp(&b.2.cpu_pct)
                .then_with(|| a.2.name.cmp(&b.2.name))
        }
        CgroupSort::Mem => {
            a.2.mem_bytes
                .cmp(&b.2.mem_bytes)
                .then_with(|| a.2.name.cmp(&b.2.name))
        }
        CgroupSort::Io => cgroup_io_total(a.2)
            .total_cmp(&cgroup_io_total(b.2))
            .then_with(|| a.2.name.cmp(&b.2.name)),
        CgroupSort::Net => cgroup_net_total(&a.2.net)
            .total_cmp(&cgroup_net_total(&b.2.net))
            .then_with(|| a.2.name.cmp(&b.2.name)),
        CgroupSort::Pids => {
            a.2.pids
                .cmp(&b.2.pids)
                .then_with(|| a.2.name.cmp(&b.2.name))
        }
        CgroupSort::Name => {
            a.2.name
                .to_ascii_lowercase()
                .cmp(&b.2.name.to_ascii_lowercase())
                .then_with(|| a.1.cmp(b.1))
        }
        CgroupSort::Node => {
            a.1.cmp(b.1)
                .then_with(|| b.2.cpu_pct.total_cmp(&a.2.cpu_pct))
                .then_with(|| a.2.name.cmp(&b.2.name))
        }
    };
    let ord = ord
        .then_with(|| a.1.cmp(b.1))
        .then_with(|| a.2.id.cmp(&b.2.id));
    if desc && sort != CgroupSort::Node {
        ord.reverse()
    } else if desc && sort == CgroupSort::Node {
        b.1.cmp(a.1)
            .then_with(|| b.2.cpu_pct.total_cmp(&a.2.cpu_pct))
            .then_with(|| a.2.name.cmp(&b.2.name))
            .then_with(|| a.2.id.cmp(&b.2.id))
    } else {
        ord
    }
}

type CgroupEntry<'a> = (usize, &'a NodeId, &'a CgroupSample);
type CgroupChildMap<'a> = HashMap<(&'a NodeId, &'a CgroupId), Vec<CgroupEntry<'a>>>;

fn append_nested_cgroup_rows<'a>(
    entries: &[CgroupEntry<'a>],
    sort: CgroupSort,
    desc: bool,
    items: &mut Vec<ContainerDisplayItem<'a>>,
    selectable: &mut Vec<CgroupRow<'a>>,
) {
    let present: HashSet<(&NodeId, &CgroupId)> =
        entries.iter().map(|&(_, n, cg)| (n, &cg.id)).collect();
    let mut children: CgroupChildMap<'a> = HashMap::new();
    let mut roots: Vec<CgroupEntry<'a>> = Vec::new();

    for &(node_idx, node, cg) in entries {
        if let Some(parent_id) = &cg.parent {
            if present.contains(&(node, parent_id)) && parent_id != &cg.id {
                children
                    .entry((node, parent_id))
                    .or_default()
                    .push((node_idx, node, cg));
                continue;
            }
        }
        roots.push((node_idx, node, cg));
    }

    roots.sort_by(|a, b| cmp_cgroup_entry(a, b, sort, desc));
    for list in children.values_mut() {
        list.sort_by(|a, b| cmp_cgroup_entry(a, b, sort, desc));
    }

    let mut visited: HashSet<(&NodeId, &CgroupId)> = HashSet::with_capacity(entries.len());
    for root in roots {
        emit_cgroup_subtree(root, 0, true, &children, &mut visited, items, selectable);
    }
}

fn emit_cgroup_subtree<'a>(
    entry: CgroupEntry<'a>,
    depth: usize,
    is_last: bool,
    children: &CgroupChildMap<'a>,
    visited: &mut HashSet<(&'a NodeId, &'a CgroupId)>,
    items: &mut Vec<ContainerDisplayItem<'a>>,
    selectable: &mut Vec<CgroupRow<'a>>,
) {
    let (node_idx, node, cg) = entry;
    if !visited.insert((node, &cg.id)) {
        return;
    }
    let indent = match (depth, is_last) {
        (0, _) => "",
        (1, true) => "└─ ",
        (1, false) => "├─ ",
        (_, true) => "  └─ ",
        (_, false) => "  ├─ ",
    };
    let row = CgroupRow {
        node_idx,
        node,
        cg,
        indent,
    };
    let select_idx = selectable.len();
    selectable.push(row.clone());
    items.push(ContainerDisplayItem::Row { select_idx, row });

    if let Some(kids) = children.get(&(node, &cg.id)) {
        for (i, &kid) in kids.iter().enumerate() {
            let kid_last = i + 1 == kids.len();
            emit_cgroup_subtree(
                kid,
                depth + 1,
                kid_last,
                children,
                visited,
                items,
                selectable,
            );
        }
    }
}

fn collect_filtered_cgroups(state: &TuiState) -> Vec<CgroupEntry<'_>> {
    let filter_lower = state.cgroup_filter.trim().to_ascii_lowercase();
    let mut user_cgroups: HashSet<(&NodeId, &CgroupId)> = HashSet::new();
    for id in &state.node_order {
        if let Some(view) = state.nodes.get(id) {
            for cg in &view.cgroups {
                if cg.kind == CgroupKind::SystemdUser {
                    user_cgroups.insert((id, &cg.id));
                }
            }
        }
    }

    let mut entries = Vec::new();
    for (node_idx, node_id) in state.node_order.iter().enumerate() {
        let Some(view) = state.nodes.get(node_id) else {
            continue;
        };
        for cg in &view.cgroups {
            let group_match = match state.cgroup_group {
                CgroupGroup::None | CgroupGroup::Node => true,
                CgroupGroup::Container => is_container_kind(cg.kind),
                CgroupGroup::Unit => cg.kind == CgroupKind::SystemdUnit,
                CgroupGroup::User => {
                    cg.kind == CgroupKind::SystemdUser
                        || cg
                            .parent
                            .as_ref()
                            .is_some_and(|p| user_cgroups.contains(&(node_id, p)))
                }
            };
            if group_match && matches_cgroup_filter(node_id, cg, &filter_lower) {
                entries.push((node_idx, node_id, cg));
            }
        }
    }
    entries
}

fn build_cgroup_display_items(
    state: &TuiState,
) -> (Vec<ContainerDisplayItem<'_>>, Vec<CgroupRow<'_>>) {
    let entries = collect_filtered_cgroups(state);
    let mut items = Vec::new();
    let mut selectable = Vec::new();

    match state.cgroup_group {
        CgroupGroup::None | CgroupGroup::Unit | CgroupGroup::User => {
            append_nested_cgroup_rows(
                &entries,
                state.cgroup_sort,
                state.cgroup_sort_desc,
                &mut items,
                &mut selectable,
            );
        }
        CgroupGroup::Node => {
            for (node_idx, node_id) in state.node_order.iter().enumerate() {
                let node_entries: Vec<_> = entries
                    .iter()
                    .copied()
                    .filter(|&(idx, _, _)| idx == node_idx)
                    .collect();
                if node_entries.is_empty() {
                    continue;
                }
                items.push(ContainerDisplayItem::Header(format!(
                    "── {node_id} ({}) ──",
                    node_entries.len()
                )));
                append_nested_cgroup_rows(
                    &node_entries,
                    state.cgroup_sort,
                    state.cgroup_sort_desc,
                    &mut items,
                    &mut selectable,
                );
            }
        }
        CgroupGroup::Container => {
            for kind in [
                CgroupKind::IncusLxc,
                CgroupKind::Docker,
                CgroupKind::Podman,
                CgroupKind::Nspawn,
                CgroupKind::Kubernetes,
            ] {
                let kind_entries: Vec<_> = entries
                    .iter()
                    .copied()
                    .filter(|&(_, _, cg)| cg.kind == kind)
                    .collect();
                if kind_entries.is_empty() {
                    continue;
                }
                items.push(ContainerDisplayItem::Header(format!(
                    "── {} ({}) ──",
                    cgroup_kind_header(kind),
                    kind_entries.len()
                )));
                append_nested_cgroup_rows(
                    &kind_entries,
                    state.cgroup_sort,
                    state.cgroup_sort_desc,
                    &mut items,
                    &mut selectable,
                );
            }
        }
    }

    (items, selectable)
}

/// Resolves the selected row index from the stored container identity,
/// falling back to the clamped index when it is unset or no longer visible.
fn resolve_cgroup_selected(state: &TuiState, selectable: &[CgroupRow<'_>]) -> usize {
    if selectable.is_empty() {
        return 0;
    }
    if let Some((node, id)) = &state.cgroup_selected_key {
        if let Some(pos) = selectable
            .iter()
            .position(|r| *r.node == *node && r.cg.id == *id)
        {
            return pos;
        }
    }
    state.cgroup_selected.min(selectable.len() - 1)
}

/// Moves the Containers selection by `delta` rows and records its identity.
pub(crate) fn move_cgroup_selection(state: &mut TuiState, delta: isize) {
    let (new_idx, key) = {
        let (_, selectable) = build_cgroup_display_items(state);
        if selectable.is_empty() {
            return;
        }
        let cur = resolve_cgroup_selected(state, &selectable);
        let new_idx = cur.saturating_add_signed(delta).min(selectable.len() - 1);
        let row = &selectable[new_idx];
        (new_idx, (row.node.clone(), row.cg.id.clone()))
    };
    state.cgroup_selected = new_idx;
    state.cgroup_selected_key = Some(key);
}

pub(crate) fn selected_cgroup_target(state: &TuiState) -> Option<(NodeId, CgroupId)> {
    let (_, selectable) = build_cgroup_display_items(state);
    if selectable.is_empty() {
        return None;
    }
    let idx = resolve_cgroup_selected(state, &selectable);
    let row = &selectable[idx];
    Some((row.node.clone(), row.cg.id.clone()))
}

fn containers_panel_title(state: &TuiState, count: usize) -> String {
    let dir_arrow = if state.cgroup_sort_desc { "↓" } else { "↑" };
    let mut title = format!(
        "Containers ({count}) [grp:{}] [{}{dir_arrow}]",
        state.cgroup_group.label(),
        state.cgroup_sort.label(),
    );
    if state.cgroup_filter_active {
        let _ = write!(title, " [/{}_]", state.cgroup_filter);
    } else if !state.cgroup_filter.is_empty() {
        let _ = write!(title, " [/{}]", state.cgroup_filter);
    }
    title
}

fn render_container_row_line<'a>(
    row: &CgroupRow<'a>,
    is_selected: bool,
    name_w: usize,
    spark_w: usize,
    node_w: usize,
    state: &TuiState,
) -> Line<'a> {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let sel_bg = tc(theme.border, truecolor);

    let cg = row.cg;
    let cpu_pct = if cg.cpu_pct.is_finite() {
        cg.cpu_pct.clamp(0.0, 9999.9)
    } else {
        0.0
    };
    let cpu_s = format!("{cpu_pct:>5.1}%");
    let spark_s = format_sparkline(
        state.cgroup_history.get(&(row.node.clone(), cg.id.clone())),
        spark_w,
    );
    let mem_s = format!("{:>9}", format_bytes(cg.mem_bytes));
    let io_s = format!(
        "{:>17}",
        format!(
            "{}/{}",
            format_bytes_rate(cg.io_read_bytes_per_sec),
            format_bytes_rate(cg.io_write_bytes_per_sec)
        )
    );
    let net_s = format!("{:>17}", format_cgroup_net(cg.kind, &cg.net));
    let pids_s = format!("{:>5}", cg.pids);
    let display_name = format!("{}{}", row.indent, cg.name);
    let name_s = truncate_pad(&display_name, name_w);
    let kind_s = format!("{:<6}", cgroup_kind_label(cg.kind));

    let node_color = state.node_color(row.node, row.node_idx);
    let cpu_color = theme.gradient_color(cpu_pct.min(100.0), truecolor);

    let apply_sel = |style: Style| {
        if is_selected {
            style.bg(sel_bg).add_modifier(Modifier::BOLD)
        } else {
            style
        }
    };

    Line::from(vec![
        Span::styled(
            format!("{} ", truncate_pad(row.node.as_str(), node_w)),
            apply_sel(Style::default().fg(node_color)),
        ),
        Span::styled(format!("{kind_s} "), apply_sel(muted_style)),
        Span::styled(format!("{name_s} "), apply_sel(fg_style)),
        Span::styled(
            format!("{cpu_s} "),
            apply_sel(Style::default().fg(cpu_color)),
        ),
        Span::styled(
            format!("{spark_s} "),
            apply_sel(Style::default().fg(tc(theme.cpu_line, truecolor))),
        ),
        Span::styled(
            format!("{mem_s} {io_s} {net_s} {pids_s}"),
            apply_sel(fg_style),
        ),
    ])
}

fn render_containers_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let (items, selectable) = build_cgroup_display_items(state);
    let title = containers_panel_title(state, selectable.len());

    let block = theme.block_for(&title, truecolor);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 12 || inner.height == 0 {
        return;
    }

    let hdr_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));

    let spark_w = 8usize;
    let node_w = node_col_width(state);
    let name_w = usize::from(inner.width)
        .saturating_sub(76 + node_w)
        .clamp(12, 64);

    let mut lines = Vec::with_capacity(usize::from(inner.height));
    let header = format!(
        "{:<node_w$} {:<6} {:<name_w$} {:>6} {:<spark_w$} {:>9} {:>17} {:>17} {:>5}",
        "NODE", "KIND", "NAME", "CPU%", "HIST", "MEM", "IO R/W", "NET", "PIDS"
    );
    lines.push(Line::from(Span::styled(header, hdr_style)));

    let max_rows = usize::from(inner.height.saturating_sub(1));
    if items.is_empty() && max_rows > 0 {
        let msg = if state.cgroup_filter.is_empty() {
            " (waiting for container scan...)"
        } else {
            " (no matching containers)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style)));
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }

    let selected = resolve_cgroup_selected(state, &selectable);
    let selected_item_pos = items
        .iter()
        .position(|item| matches!(item, ContainerDisplayItem::Row { select_idx, .. } if *select_idx == selected))
        .unwrap_or(0);
    let scroll = if max_rows > 0 && selected_item_pos >= max_rows {
        selected_item_pos + 1 - max_rows
    } else {
        0
    };

    for item in items.into_iter().skip(scroll).take(max_rows) {
        match item {
            ContainerDisplayItem::Header(text) => {
                lines.push(Line::from(Span::styled(text, hdr_style)));
            }
            ContainerDisplayItem::Row { select_idx, row } => {
                lines.push(render_container_row_line(
                    &row,
                    select_idx == selected,
                    name_w,
                    spark_w,
                    node_w,
                    state,
                ));
            }
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_config_tab(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let block = theme.block_for("Config", truecolor);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 6 || inner.height < 2 {
        return;
    }

    let cfg = &state.config_ui;
    let has_status = cfg.status_message.is_some() && inner.height >= 5;
    let header_h: u16 = if inner.height >= 6 { 3 } else { 1 };
    let status_h: u16 = u16::from(has_status);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h),
            Constraint::Min(1),
            Constraint::Length(status_h),
        ])
        .split(inner);

    render_config_header(frame, chunks[0], state);
    render_config_node_list(frame, chunks[1], state);

    if has_status {
        if let Some((msg, is_err)) = &cfg.status_message {
            let style = Style::default().fg(if *is_err {
                tc(theme.status_down, truecolor)
            } else {
                tc(theme.status_up, truecolor)
            });
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(msg.as_str(), style))),
                chunks[2],
            );
        }
    }

    match &cfg.modal {
        ConfigModal::None => {}
        ConfigModal::AddNode(modal) => render_add_node_modal(frame, area, state, modal),
        ConfigModal::EditNode(form) => render_edit_node_modal(frame, area, state, form),
        ConfigModal::EditGlobal(form) => render_edit_global_modal(frame, area, state, form),
        ConfigModal::ConfirmDelete { name, host, .. } => {
            render_confirm_delete_modal(frame, area, state, name, host);
        }
    }
}

fn render_config_header(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let snap = &state.config_ui.snapshot;
    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));

    let theme_label = snap.theme.as_deref().unwrap_or("(default)");
    let mut lines = vec![Line::from(vec![
        Span::styled("Global: ", key_style),
        Span::styled("interval=", muted_style),
        Span::styled(format_duration_secs(snap.interval_secs), fg_style),
        Span::styled("  theme=", muted_style),
        Span::styled(theme_label, fg_style),
        Span::styled("  palette=", muted_style),
        Span::styled(snap.palette.as_str(), fg_style),
        Span::styled("  (press ", muted_style),
        Span::styled("g", key_style),
        Span::styled(" to edit)", muted_style),
    ])];
    if area.height >= 3 {
        lines.push(Line::from(Span::styled(
            "─".repeat(usize::from(area.width)),
            Style::default().fg(tc(theme.border, truecolor)),
        )));
        lines.push(Line::from(vec![
            Span::styled("  ON   ", muted_style),
            Span::styled(format!("{:<14} ", "NAME"), muted_style),
            Span::styled(format!("{:<20} ", "HOST"), muted_style),
            Span::styled(format!("{:<8} ", "INT"), muted_style),
            Span::styled(format!("{:<5} ", "TIER"), muted_style),
            Span::styled("COLOR", muted_style),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_config_node_list(frame: &mut Frame, area: Rect, state: &TuiState) {
    let max_rows = usize::from(area.height);
    if max_rows == 0 {
        return;
    }
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let cfg = &state.config_ui;
    let snap = &cfg.snapshot;
    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));

    let mut lines = Vec::with_capacity(max_rows);
    if snap.nodes.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("No nodes configured. Press ", muted_style),
            Span::styled("a", key_style),
            Span::styled(" to add a node.", muted_style),
        ]));
    } else {
        let selected = cfg.selected.min(snap.nodes.len() - 1);
        let scroll = if selected >= max_rows {
            selected + 1 - max_rows
        } else {
            0
        };
        let sel_bg = tc(theme.border, truecolor);
        for (idx, node) in snap.nodes.iter().enumerate().skip(scroll).take(max_rows) {
            let is_sel = idx == selected;
            let apply_sel = |s: Style| {
                if is_sel {
                    s.bg(sel_bg).add_modifier(Modifier::BOLD)
                } else {
                    s
                }
            };
            let enabled_s = if node.enabled { "[x]" } else { "[ ]" };
            let enabled_style = if node.enabled {
                apply_sel(Style::default().fg(tc(theme.status_up, truecolor)))
            } else {
                apply_sel(muted_style)
            };
            let int_s = node
                .interval_secs
                .map_or_else(|| "default".to_owned(), format_duration_secs);
            let swatch_color = node
                .color
                .map_or_else(|| tc(theme.muted, truecolor), |c| tc(c, truecolor));
            let color_label = node
                .color
                .map_or_else(|| "auto".to_owned(), |c| c.to_string());

            lines.push(Line::from(vec![
                Span::styled(if is_sel { "> " } else { "  " }, apply_sel(key_style)),
                Span::styled(format!("{enabled_s}  "), enabled_style),
                Span::styled(
                    format!("{} ", truncate_pad(&node.name, 14)),
                    apply_sel(fg_style),
                ),
                Span::styled(
                    format!("{} ", truncate_pad(&node.host, 20)),
                    apply_sel(fg_style),
                ),
                Span::styled(format!("{int_s:<8} "), apply_sel(muted_style)),
                Span::styled(
                    format!("{:<5} ", node.tier.as_str()),
                    apply_sel(muted_style),
                ),
                Span::styled("■ ", apply_sel(Style::default().fg(swatch_color))),
                Span::styled(color_label, apply_sel(fg_style)),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn centered_popup(area: Rect, max_w: u16, max_h: u16) -> Option<Rect> {
    let w = area.width.min(max_w);
    let h = area.height.min(max_h);
    if w < 10 || h < 4 {
        return None;
    }
    Some(Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    ))
}

fn render_add_node_modal(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    modal: &crate::config_ui::AddNodeModalState,
) {
    let Some(popup) = centered_popup(area, 64, 18) else {
        return;
    };
    let theme = &state.theme;
    let truecolor = state.truecolor;
    frame.render_widget(Clear, popup);
    let block = theme.block_for("Add Node (SSH Suggestions)", truecolor);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.width < 4 || inner.height < 2 {
        return;
    }

    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));
    let sel_bg = tc(theme.border, truecolor);

    let filtered = state.config_ui.filtered_suggestions(&modal.filter);
    let total_rows = filtered.len() + 1;
    let selected = modal.selected.min(total_rows.saturating_sub(1));

    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::styled("Filter: ", key_style),
        Span::styled(format!("{}_", modal.filter), fg_style),
    ]));

    let list_budget = usize::from(inner.height).saturating_sub(3);
    if list_budget > 0 {
        let scroll = if selected >= list_budget {
            selected + 1 - list_budget
        } else {
            0
        };
        for row_idx in scroll..(scroll + list_budget).min(total_rows) {
            let is_sel = row_idx == selected;
            let apply_sel = |s: Style| {
                if is_sel {
                    s.bg(sel_bg).add_modifier(Modifier::BOLD)
                } else {
                    s
                }
            };
            if let Some(item) = filtered.get(row_idx) {
                lines.push(Line::from(vec![
                    Span::styled(if is_sel { "> " } else { "  " }, apply_sel(key_style)),
                    Span::styled(
                        format!("{} ", truncate_pad(&item.host, 28)),
                        apply_sel(fg_style),
                    ),
                    Span::styled(format!("({})", item.source_label), apply_sel(muted_style)),
                ]));
            } else {
                let custom_label = if modal.filter.trim().is_empty() {
                    "[+ Custom host...]".to_owned()
                } else {
                    format!("[+ Custom host: '{}'...]", modal.filter.trim())
                };
                lines.push(Line::from(vec![
                    Span::styled(if is_sel { "> " } else { "  " }, apply_sel(key_style)),
                    Span::styled(custom_label, apply_sel(key_style)),
                ]));
            }
        }
    }

    if let Some(err) = &modal.error {
        let err_style = Style::default().fg(tc(theme.status_down, truecolor));
        lines.push(Line::from(Span::styled(err.as_str(), err_style)));
    }
    if inner.height >= 3 && state.config_ui.hashed_known_hosts_count > 0 {
        lines.push(Line::from(Span::styled(
            format!(
                "{} hashed entries not listable",
                state.config_ui.hashed_known_hosts_count
            ),
            muted_style,
        )));
    }
    if inner.height >= 4 {
        lines.push(Line::from(vec![
            Span::styled("Enter", key_style),
            Span::styled(" add  ", muted_style),
            Span::styled("Tab", key_style),
            Span::styled(" custom  ", muted_style),
            Span::styled("Esc", key_style),
            Span::styled(" cancel", muted_style),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_edit_node_modal(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    form: &crate::config_ui::EditNodeFormState,
) {
    let Some(popup) = centered_popup(area, 56, 13) else {
        return;
    };
    let theme = &state.theme;
    let truecolor = state.truecolor;
    frame.render_widget(Clear, popup);
    let title = if form.edit_index.is_some() {
        "Edit Node"
    } else {
        "Add Custom Node"
    };
    let block = theme.block_for(title, truecolor);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.width < 4 || inner.height < 2 {
        return;
    }

    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));
    let err_style = Style::default().fg(tc(theme.status_down, truecolor));

    let fields = [
        (EditNodeField::Name, "Name    ", form.name.as_str(), true),
        (EditNodeField::Host, "Host    ", form.host.as_str(), true),
        (
            EditNodeField::Interval,
            "Interval",
            if form.interval.is_empty() && form.field != EditNodeField::Interval {
                "(default)"
            } else {
                form.interval.as_str()
            },
            true,
        ),
        (EditNodeField::Tier, "Tier    ", form.tier.as_str(), false),
        (
            EditNodeField::Color,
            "Color   ",
            if form.color.is_empty() && form.field != EditNodeField::Color {
                "(auto)"
            } else {
                form.color.as_str()
            },
            true,
        ),
        (
            EditNodeField::Enabled,
            "Enabled ",
            if form.enabled { "[x] yes" } else { "[ ] no" },
            false,
        ),
    ];

    let mut lines = Vec::new();
    for (field, label, val, is_text) in fields {
        let active = form.field == field;
        let marker = if active { "> " } else { "  " };
        let display_val = if active && is_text {
            format!("{val}_")
        } else {
            val.to_owned()
        };
        lines.push(Line::from(vec![
            Span::styled(marker, if active { key_style } else { muted_style }),
            Span::styled(
                format!("{label}: "),
                if active { key_style } else { muted_style },
            ),
            Span::styled(
                display_val,
                if active {
                    fg_style.add_modifier(Modifier::BOLD)
                } else {
                    fg_style
                },
            ),
        ]));
    }

    if let Some(err) = &form.error {
        lines.push(Line::from(Span::styled(err.as_str(), err_style)));
    }
    lines.push(Line::from(vec![
        Span::styled("↑↓/Tab", key_style),
        Span::styled(" field  ", muted_style),
        Span::styled("Space", key_style),
        Span::styled(" toggle  ", muted_style),
        Span::styled("Enter", key_style),
        Span::styled(" apply  ", muted_style),
        Span::styled("Esc", key_style),
        Span::styled(" cancel", muted_style),
    ]));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_edit_global_modal(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    form: &crate::config_ui::EditGlobalFormState,
) {
    let Some(popup) = centered_popup(area, 54, 9) else {
        return;
    };
    let theme = &state.theme;
    let truecolor = state.truecolor;
    frame.render_widget(Clear, popup);
    let block = theme.block_for("Global Settings", truecolor);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.width < 4 || inner.height < 2 {
        return;
    }

    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));
    let err_style = Style::default().fg(tc(theme.status_down, truecolor));

    let int_active = form.field == EditGlobalField::Interval;
    let theme_active = form.field == EditGlobalField::Theme;
    let theme_name = form
        .selected_theme_name(state.available_themes())
        .unwrap_or_else(|| "(default)".to_owned());

    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                if int_active { "> " } else { "  " },
                if int_active { key_style } else { muted_style },
            ),
            Span::styled(
                "Interval: ",
                if int_active { key_style } else { muted_style },
            ),
            Span::styled(
                if int_active {
                    format!("{}_", form.interval)
                } else {
                    form.interval.clone()
                },
                fg_style,
            ),
        ]),
        Line::from(vec![
            Span::styled(
                if theme_active { "> " } else { "  " },
                if theme_active { key_style } else { muted_style },
            ),
            Span::styled(
                "Theme   : ",
                if theme_active { key_style } else { muted_style },
            ),
            Span::styled(format!("< {theme_name} >"), fg_style),
        ]),
    ];
    if let Some(err) = &form.error {
        lines.push(Line::from(Span::styled(err.as_str(), err_style)));
    }
    lines.push(Line::from(vec![
        Span::styled("←→/Space", key_style),
        Span::styled(" cycle theme  ", muted_style),
        Span::styled("Enter", key_style),
        Span::styled(" apply  ", muted_style),
        Span::styled("Esc", key_style),
        Span::styled(" cancel", muted_style),
    ]));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_confirm_delete_modal(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    name: &str,
    host: &str,
) {
    let Some(popup) = centered_popup(area, 52, 6) else {
        return;
    };
    let theme = &state.theme;
    let truecolor = state.truecolor;
    frame.render_widget(Clear, popup);
    let block = theme.block_for("Delete Node", truecolor);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.width < 4 || inner.height < 2 {
        return;
    }

    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));

    let lines = vec![
        Line::from(Span::styled(
            format!("Delete node '{name}' ({host})?"),
            fg_style,
        )),
        Line::from(vec![
            Span::styled("y/Enter", key_style),
            Span::styled(" confirm  ", muted_style),
            Span::styled("n/Esc", key_style),
            Span::styled(" cancel", muted_style),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}
