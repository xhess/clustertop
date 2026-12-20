//! Pure ratatui rendering functions for the multi-node TUI.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

use ct_proto::{
    is_terminal_unsafe, terminal_replacement, CgroupId, CgroupKind, CgroupNet, CgroupSample,
    CoreSample, CpuModes, DiskSample, MemSample, NodeId, NodeSample, NodeState, ProcessSample,
};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;

use crate::app::{
    CgroupGroup, CgroupKey, CgroupKindFilter, CgroupSort, CpuViewMode, HitMap, NetViewMode,
    NodeView, ProcSort, SidePaneMode, TuiState,
};
use crate::config_ui::{format_duration_secs, ConfigFocus, ConfigModal, EditNodeField};
use crate::cpu_chart::{CpuChartWidget, CpuModeChartWidget, CpuSeries, NormalizedCpuLayout};
use crate::net_chart::{
    compute_net, split_net_plot_area, NetSeries, PerNodeNetChartWidget, PerNodeNetLayout,
    PerNodeNetMode, PreparedNetChart,
};
use crate::theme::{Theme, ThemeColor};
use crate::ui_kit::{self as ui, Skin};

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
    render_screen(frame, state);
    // Last step on purpose: every string drawn above, from any source, passes through here.
    sanitize_buffer(frame.buffer_mut());
}

/// Keeps [`is_terminal_unsafe`] characters away from the terminal. Controls take a column:
/// a tab becomes a space, the others U+FFFD. The zero-width bidi characters are dropped.
fn sanitize_buffer(buf: &mut Buffer) {
    for cell in &mut buf.content {
        let symbol = cell.symbol();
        if !symbol.chars().any(is_terminal_unsafe) {
            continue;
        }
        if let Some(control) = symbol.chars().find(|c| c.is_control()) {
            // A control character is a grapheme of its own (only CR LF pairs up).
            cell.set_char(terminal_replacement(control));
        } else {
            let mut kept: String = symbol.chars().filter(|&c| !is_terminal_unsafe(c)).collect();
            if kept.is_empty() {
                kept.push(' ');
            }
            cell.set_symbol(&kept);
        }
    }
}

#[inline]
fn advance_x(x: u16, delta: usize) -> u16 {
    x.saturating_add(u16::try_from(delta).unwrap_or(u16::MAX))
}

fn clipped_row_rect(x: u16, y: u16, width: usize, max_x: u16) -> Option<Rect> {
    if x >= max_x || width == 0 {
        return None;
    }
    let avail = usize::from(max_x - x);
    let clamped = width.min(avail);
    u16::try_from(clamped)
        .ok()
        .filter(|&w| w > 0)
        .map(|w| Rect::new(x, y, w, 1))
}

fn panel_title_rect(area: Rect, title: &str) -> Option<Rect> {
    if area.width < 3 || area.height == 0 {
        return None;
    }
    let max_x = area.x.saturating_add(area.width.saturating_sub(1));
    clipped_row_rect(
        area.x.saturating_add(1),
        area.y,
        ui::display_width(title) + 3,
        max_x,
    )
}

fn record_node_row(hm: &mut HitMap, inner: Rect, row_idx: usize, node_idx: usize) {
    if let Ok(row_offset) = u16::try_from(row_idx) {
        hm.node_rows.push((
            Rect::new(inner.x, inner.y.saturating_add(row_offset), inner.width, 1),
            1 + node_idx,
        ));
    }
}

fn record_fixed_node_stripes(
    hm: &mut HitMap,
    area: Rect,
    visible: &[(usize, &NodeId, &NodeView)],
    start: usize,
    count: usize,
    rows_per_node: u16,
) {
    if area.width == 0 || area.height == 0 || count == 0 || rows_per_node == 0 {
        return;
    }
    let end = start.saturating_add(count).min(visible.len());
    for (slot_idx, &(node_idx, _, _)) in visible[start..end].iter().enumerate() {
        let y_offset = u16::try_from(slot_idx)
            .unwrap_or(u16::MAX)
            .saturating_mul(rows_per_node);
        hm.node_rows.push((
            Rect::new(
                area.x,
                area.y.saturating_add(y_offset),
                area.width,
                rows_per_node,
            ),
            1 + node_idx,
        ));
    }
}

fn render_screen(frame: &mut Frame, state: &TuiState) {
    state.hit_map.borrow_mut().clear();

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
        if state.show_help || !matches!(state.config_ui.modal, ConfigModal::None) {
            state.hit_map.borrow_mut().clear();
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

    if state.show_help || !matches!(state.config_ui.modal, ConfigModal::None) {
        state.hit_map.borrow_mut().clear();
    }
}

fn render_header(frame: &mut Frame, area: Rect, state: &TuiState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let mut spans = Vec::new();

    append_tab_bar(&mut spans, state, area);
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
        append_node_status_spans(&mut spans, view, &state.version, theme, truecolor);
    } else if state.node_order.len() == 1 {
        if let Some((_, view)) = state.primary_node() {
            append_node_status_spans(&mut spans, view, &state.version, theme, truecolor);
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

    let line = ui::clip_line(Line::from(spans), usize::from(area.width));
    let left_width = line.width();
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(tc(theme.bg, truecolor))),
        area,
    );

    let version_text = format!("clustertop v{} ", state.version);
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

fn append_tab_bar<'a>(spans: &mut Vec<Span<'a>>, state: &'a TuiState, area: Rect) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let all_active = state.active_tab == 0;
    let active_style = Style::default()
        .bg(tc(theme.title_accent, truecolor))
        .fg(tc(theme.bg, truecolor))
        .add_modifier(Modifier::BOLD);
    let inactive_style = Style::default().fg(tc(theme.fg, truecolor));

    let max_x = area.x.saturating_add(area.width);
    let y = area.y;
    let mut cur_x = area.x;
    let mut hm = state.hit_map.borrow_mut();

    spans.push(Span::raw(" "));
    cur_x = advance_x(cur_x, 1);
    let all_span = if all_active {
        Span::styled("[All]", active_style)
    } else {
        Span::styled(" All ", Style::default().fg(tc(theme.muted, truecolor)))
    };
    let all_w = all_span.width();
    if let Some(rect) = clipped_row_rect(cur_x, y, all_w, max_x) {
        hm.tabs.push((rect, 0));
    }
    spans.push(all_span);
    cur_x = advance_x(cur_x, all_w);

    for (idx, node_id) in state.node_order.iter().enumerate() {
        let is_active = state.active_tab == idx + 1;
        let node_color = state.node_color(node_id, idx);
        spans.push(Span::raw(" "));
        cur_x = advance_x(cur_x, 1);
        let tab_w = if is_active {
            let span = Span::styled(format!("[{node_id}]"), active_style);
            let w = span.width();
            spans.push(span);
            w
        } else {
            let marker = ui::marker(node_color);
            let name = Span::styled(
                node_id.as_str(),
                inactive_style.add_modifier(Modifier::BOLD),
            );
            let w = marker.width() + name.width();
            spans.push(marker);
            spans.push(name);
            w
        };
        if let Some(rect) = clipped_row_rect(cur_x, y, tab_w, max_x) {
            hm.tabs.push((rect, idx + 1));
        }
        cur_x = advance_x(cur_x, tab_w);
    }

    spans.push(Span::raw(" "));
    cur_x = advance_x(cur_x, 1);
    let containers_span = if state.is_containers_tab() {
        Span::styled("[Containers]", active_style)
    } else {
        Span::styled(
            " Containers ",
            Style::default().fg(tc(theme.muted, truecolor)),
        )
    };
    let containers_w = containers_span.width();
    if let Some(rect) = clipped_row_rect(cur_x, y, containers_w, max_x) {
        hm.tabs.push((rect, state.containers_tab_index()));
    }
    spans.push(containers_span);
    cur_x = advance_x(cur_x, containers_w);

    spans.push(Span::raw(" "));
    cur_x = advance_x(cur_x, 1);
    let config_span = if state.is_config_tab() {
        Span::styled("[Config]", active_style)
    } else {
        Span::styled(" Config ", Style::default().fg(tc(theme.muted, truecolor)))
    };
    let config_w = config_span.width();
    if let Some(rect) = clipped_row_rect(cur_x, y, config_w, max_x) {
        hm.tabs.push((rect, state.config_tab_index()));
    }
    spans.push(config_span);
}

fn append_node_status_spans(
    spans: &mut Vec<Span<'_>>,
    view: &NodeView,
    client_version: &str,
    theme: &Theme,
    truecolor: bool,
) {
    let skin = Skin::new(theme, truecolor);
    spans.push(Span::styled(
        ui::state_label_with_fallback(&view.state, view.tier_fallback.as_ref()),
        Style::default()
            .fg(ui::state_color(&skin, &view.state))
            .add_modifier(Modifier::BOLD),
    ));

    // Only a differing agent may push the other segments; a matching one is on the CPU panel.
    if let Some(agent) = view
        .agent
        .as_ref()
        .filter(|a| a.differs_from(client_version))
    {
        spans.push(Span::styled(
            " │ ",
            Style::default().fg(tc(theme.border, truecolor)),
        ));
        spans.push(Span::styled(
            ui::agent_label(agent, client_version),
            ui::agent_style(&skin, agent, client_version),
        ));
    }

    if let Some(sample) = &view.latest {
        spans.push(Span::styled(
            " │ ",
            Style::default().fg(tc(theme.border, truecolor)),
        ));
        spans.push(Span::styled(
            format!("up {}", ui::uptime(sample.uptime_secs)),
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

    if state.side_pane != SidePaneMode::Off && rows[0].width >= 76 {
        let top_split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[0]);
        render_cpu_panel(frame, top_split[0], state);
        match state.side_pane {
            SidePaneMode::Off => unreachable!(),
            SidePaneMode::Processes => render_side_processes_panel(frame, top_split[1], state),
            SidePaneMode::Containers => render_side_containers_panel(frame, top_split[1], state),
        }
    } else {
        render_cpu_panel(frame, rows[0], state);
    }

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

fn render_nodes_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);
    let block = ui::panel(&skin, "Nodes");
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
    let max_state_w = state
        .node_order
        .iter()
        .filter_map(|id| state.nodes.get(id))
        .map(|v| {
            ui::state_label_with_fallback(&v.state, v.tier_fallback.as_ref())
                .chars()
                .count()
        })
        .max()
        .unwrap_or(0)
        .clamp(5, 28);

    // The agent column only exists when some node has an agent.
    let agent_w = state
        .node_order
        .iter()
        .filter_map(|id| state.nodes.get(id)?.agent.as_ref())
        .map(|agent| ui::display_width(&ui::agent_label(agent, &state.version)))
        .max();

    let max_rows = usize::from(inner.height);
    let mut lines = Vec::with_capacity(max_rows);
    let fg_style = skin.fg();
    let muted_style = skin.muted();

    let mut hm = state.hit_map.borrow_mut();
    for (idx, node_id) in state.node_order.iter().enumerate().take(max_rows) {
        let Some(view) = state.nodes.get(node_id) else {
            continue;
        };
        record_node_row(&mut hm, inner, lines.len(), idx);
        let node_color = state.node_color(node_id, idx);

        let mut spans = vec![
            ui::marker(node_color),
            Span::styled(
                format!("{} ", ui::fit(node_id.as_str(), max_name_w)),
                skin.bold(),
            ),
            Span::styled(
                format!(
                    "{} ",
                    ui::fit(
                        &ui::state_label_with_fallback(&view.state, view.tier_fallback.as_ref()),
                        max_state_w
                    )
                ),
                Style::default()
                    .fg(ui::state_color(&skin, &view.state))
                    .add_modifier(Modifier::BOLD),
            ),
        ];

        if let Some(width) = agent_w {
            let (label, style) = view.agent.as_ref().map_or_else(
                || (String::new(), muted_style),
                |agent| {
                    (
                        ui::agent_label(agent, &state.version),
                        ui::agent_style(&skin, agent, &state.version),
                    )
                },
            );
            spans.push(Span::styled(format!("{} ", ui::fit(&label, width)), style));
        }

        if let Some(sample) = &view.latest {
            let up_str = format!("up {:<11}", ui::uptime(sample.uptime_secs));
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

    ui::render_lines(frame, inner, lines);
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

fn cpu_panel_title(
    visible: &[(usize, &NodeId, &NodeView)],
    state: &TuiState,
    norm_layout: Option<NormalizedCpuLayout>,
) -> String {
    if visible.len() <= 1 {
        return visible
            .first()
            .and_then(|(_, _, view)| view.agent.as_ref())
            .filter(|agent| !agent.differs_from(&state.version))
            .map_or_else(
                || "CPU".to_owned(),
                |agent| format!("CPU · {}", ui::agent_label(agent, &state.version)),
            );
    }
    let Some(layout) = norm_layout.filter(|l| l.overflowing) else {
        return format!("CPU [{}]", state.cpu_mode.label());
    };
    if layout.visible == 0 {
        format!("CPU [{} 0/{}]", state.cpu_mode.label(), visible.len())
    } else {
        let first = layout.scroll + 1;
        let last = layout.scroll + layout.visible;
        format!(
            "CPU [{} {first}–{last}/{}]",
            state.cpu_mode.label(),
            visible.len()
        )
    }
}

fn render_cpu_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let visible = visible_nodes(state);
    let is_normalized = visible.len() > 1 && state.cpu_mode == CpuViewMode::NormalizedPerNode;
    let inner_h = area.height.saturating_sub(2);
    let inner_w = area.width.saturating_sub(2);
    let norm_layout = (is_normalized && inner_h >= 3 && inner_w >= 12).then(|| {
        NormalizedCpuLayout::compute(visible.len(), usize::from(inner_h - 1), state.cpu_scroll)
    });
    // A single node's matching agent goes on the border, where it displaces nothing; a
    // differing one is in the header.
    let title = cpu_panel_title(&visible, state, norm_layout);
    let block = ui::panel(&Skin::new(theme, truecolor), &title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if visible.len() > 1 {
        state.hit_map.borrow_mut().cpu_mode_toggle = panel_title_rect(area, &title);
    }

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

    if state.active_tab == 0 {
        if let Some(layout) = norm_layout.filter(|l| l.overflowing && l.max_scroll > 0) {
            let mut hm = state.hit_map.borrow_mut();
            hm.cpu_area = Some(inner);
            hm.cpu_max_scroll = layout.max_scroll;
        }
    }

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
        if state.active_tab > 0 {
            return build_cpu_mode_legend(view.latest.as_ref(), state);
        }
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
            .map(|c| ui::clamp_pct(c.total_pct));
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
        spans.push(ui::marker(entry.color));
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
                    format!(" {used:.1}c ({})", ui::pct(pct)),
                    Style::default().fg(tc(theme.muted, truecolor)),
                ));
            }
            (CpuViewMode::NormalizedPerNode, Some((pct, _))) => {
                spans.push(Span::styled(
                    format!(" {}", ui::pct(pct)),
                    Style::default().fg(tc(theme.muted, truecolor)),
                ));
            }
        }
    }

    Line::from(spans)
}

/// Legend of the single-node CPU mode chart: the total, then a colour marker, name and current
/// percentage per mode.
fn build_cpu_mode_legend<'a>(sample: Option<&NodeSample>, state: &'a TuiState) -> Line<'a> {
    let skin = Skin::new(&state.theme, state.truecolor);
    let Some(cpu) = sample.and_then(|s| s.cpu.as_ref()) else {
        return Line::from(Span::styled("waiting for sample...", skin.muted()));
    };
    let mut spans = vec![
        Span::styled("total ", skin.muted()),
        Span::styled(
            ui::pct_w(cpu.total_pct, 5),
            Style::default()
                .fg(skin.gradient(cpu.total_pct))
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let colors = skin.cpu_modes();
    // Older agents send no breakdown: `user`/`sys`/`iowait` come from the coarse fields and the
    // modes folded into them (`nice`, `irq`, `steal`) are unknown.
    let (modes, derived) = cpu.resolved_modes();
    for (idx, ((label, color), value)) in CpuModes::LABELS
        .iter()
        .zip(colors)
        .zip(modes.values())
        .enumerate()
    {
        let known = !derived || matches!(idx, 0 | 2 | 3);
        spans.push(Span::raw("  "));
        spans.push(ui::marker(color));
        spans.push(Span::styled(format!("{label} "), skin.muted()));
        let text = if known {
            ui::pct_w(value, 5)
        } else {
            format!("{:>5}", "n/a")
        };
        spans.push(Span::styled(text, skin.fg()));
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
            ui::pct_w(cpu.total_pct, 6),
            Style::default()
                .fg(theme.gradient_color(cpu.total_pct, truecolor))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  user ", Style::default().fg(tc(theme.muted, truecolor))),
        Span::styled(
            ui::pct_w(cpu.user_pct, 6),
            Style::default().fg(tc(theme.fg, truecolor)),
        ),
        Span::styled("  sys ", Style::default().fg(tc(theme.muted, truecolor))),
        Span::styled(
            ui::pct_w(cpu.system_pct, 6),
            Style::default().fg(tc(theme.fg, truecolor)),
        ),
        Span::styled("  iowait ", Style::default().fg(tc(theme.muted, truecolor))),
        Span::styled(
            ui::pct_w(cpu.iowait_pct, 6),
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
    let visible_ids: Vec<&NodeId> = visible.iter().map(|(_, id, _)| *id).collect();
    let bucket_ms = Some(state.chart_bucket_ms(&visible_ids));
    if visible.len() == 1 && state.active_tab > 0 {
        let skin = Skin::new(theme, truecolor);
        frame.render_widget(
            CpuModeChartWidget {
                history: &visible[0].2.history,
                colors: skin.cpu_modes(),
                axis_style: skin.muted(),
                bg_style: Style::default().bg(tc(theme.bg, truecolor)),
                bucket_ms,
            },
            area,
        );
        return;
    }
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

    if state.active_tab == 0 && mode == CpuViewMode::NormalizedPerNode {
        let layout =
            NormalizedCpuLayout::compute(visible.len(), usize::from(area.height), state.cpu_scroll);
        record_fixed_node_stripes(
            &mut state.hit_map.borrow_mut(),
            area,
            visible,
            layout.scroll,
            layout.visible,
            1,
        );
    }

    let skin = Skin::new(theme, truecolor);
    let widget = CpuChartWidget {
        series,
        mode,
        total_cores: total_cores.max(1),
        axis_style: skin.muted(),
        marker_style: skin.muted(),
        bg_style: Style::default().bg(tc(theme.bg, truecolor)),
        bucket_ms,
        gradient: Some((theme, truecolor)),
        scroll: if mode == CpuViewMode::NormalizedPerNode {
            state.cpu_scroll
        } else {
            0
        },
    };
    frame.render_widget(widget, area);
}

/// Columns of a core cell besides the id and the bar interior: ` [` + `]` + ` 100.0%`.
/// How much of a core cell is drawn: `id [bar] 42.5%`, `id [bar]  42%`, or `id [bar]`.
#[derive(Clone, Copy)]
enum CoreCell {
    Full,
    Whole,
    Bare,
}

impl CoreCell {
    /// Columns of a cell besides the id and the bar interior.
    const fn fixed_w(self) -> usize {
        match self {
            Self::Full => 2 + 1 + 1 + 6,
            Self::Whole => 2 + 1 + 1 + 4,
            Self::Bare => 2 + 1,
        }
    }
}

struct CoreGroup<'a> {
    node_idx: usize,
    label: Option<(String, Color)>,
    cores: &'a [CoreSample],
}

/// Renders the per-core panel: one IO-style bar cell (`id [■■□□] pct%`) per core, wrapped into
/// a grid. With several nodes each node is a labelled group; a single node has no label.
#[allow(clippy::too_many_lines)]
fn render_cores_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);
    let block = ui::panel(&skin, "Cores");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let muted = Style::default().fg(tc(theme.muted, truecolor));
    let visible = visible_nodes(state);
    let multi = visible.len() > 1;
    let label_w = if multi {
        visible
            .iter()
            .map(|(_, id, _)| id.as_str().chars().count())
            .max()
            .unwrap_or(1)
            .min(12)
            + 3
    } else {
        0
    };

    let groups: Vec<CoreGroup<'_>> = visible
        .iter()
        .map(|(idx, id, view)| CoreGroup {
            node_idx: *idx,
            label: multi.then(|| (id.as_str().to_owned(), state.node_color(id, *idx))),
            cores: view
                .latest
                .as_ref()
                .and_then(|s| s.cpu.as_ref())
                .map(|c| c.cores.as_slice())
                .unwrap_or_default(),
        })
        .collect();

    if groups.iter().all(|g| g.cores.is_empty()) {
        frame.render_widget(Paragraph::new(Span::styled("no core data", muted)), inner);
        return;
    }

    let width = usize::from(inner.width);
    let height = usize::from(inner.height);
    let id_w = groups
        .iter()
        .flat_map(|g| g.cores.iter())
        .map(|c| c.id.to_string().len())
        .max()
        .unwrap_or(1)
        .max(2);
    let sep = 2usize;
    let grid_w = width.saturating_sub(label_w).max(1);
    // Cell: `{id} [` + bar + `]` and, depending on the mode, ` {pct}`.
    let cell_w = |mode: CoreCell, bar_w: usize| id_w + mode.fixed_w() + bar_w;
    let cols_for =
        |mode: CoreCell, bar_w: usize| ((grid_w + sep) / (cell_w(mode, bar_w) + sep)).max(1);
    let group_rows = |g: &CoreGroup<'_>, cols: usize| {
        if g.cores.is_empty() {
            1
        } else {
            g.cores.len().div_ceil(cols)
        }
    };
    let rows_for = |mode: CoreCell, bar_w: usize| -> usize {
        let cols = cols_for(mode, bar_w);
        groups.iter().map(|g| group_rows(g, cols)).sum()
    };
    // Roomiest cell that fits everything: full percent, then whole percent, then bar only.
    let fits = |mode: CoreCell, b: usize| cell_w(mode, b) <= grid_w && rows_for(mode, b) <= height;
    let (mode, mut bar_w) = [CoreCell::Full, CoreCell::Whole]
        .into_iter()
        .find_map(|m| {
            [12usize, 10, 8, 6, 4]
                .into_iter()
                .find(|&b| fits(m, b))
                .map(|b| (m, b))
        })
        .or_else(|| {
            [12usize, 10, 8, 6, 4, 3]
                .into_iter()
                .find(|&b| fits(CoreCell::Bare, b))
                .map(|b| (CoreCell::Bare, b))
        })
        .unwrap_or((CoreCell::Bare, 3));
    let cols = cols_for(mode, bar_w);
    // Spread leftover width over the bars so the cells fill the panel.
    let max_cols_used = groups
        .iter()
        .map(|g| g.cores.len().min(cols))
        .max()
        .unwrap_or(1)
        .max(1);
    let fill = (grid_w + sep) / max_cols_used;
    if fill > sep + id_w + mode.fixed_w() {
        bar_w = (fill - sep - id_w - mode.fixed_w()).clamp(bar_w, ui::BAR_MAX);
    }

    // Row budget per node: every node keeps at least one row, the rest is shared round-robin.
    let needed: Vec<usize> = groups.iter().map(|g| group_rows(g, cols)).collect();
    let mut budget = vec![1usize; groups.len()];
    let mut spare = height.saturating_sub(groups.len());
    while spare > 0 {
        let mut gave = false;
        for (b, n) in budget.iter_mut().zip(&needed) {
            if spare > 0 && *b < *n {
                *b += 1;
                spare -= 1;
                gave = true;
            }
        }
        if !gave {
            break;
        }
    }

    let mut lines: Vec<Line<'_>> = Vec::new();
    let mut hm = state.hit_map.borrow_mut();
    for (g, &rows_allowed) in groups.iter().zip(&budget) {
        let start_row = lines.len();
        let prefix = |first: bool| -> Vec<Span<'static>> {
            match (&g.label, first) {
                (Some((text, color)), true) => vec![
                    ui::marker(*color),
                    Span::styled(
                        format!("{} ", ui::fit(text, label_w - 3)),
                        Style::default().fg(*color).add_modifier(Modifier::BOLD),
                    ),
                ],
                _ => vec![Span::raw(" ".repeat(label_w))],
            }
        };
        if g.cores.is_empty() {
            let mut spans = prefix(true);
            spans.push(Span::styled("--", muted));
            lines.push(Line::from(spans));
        } else {
            let truncated = rows_allowed < group_rows(g, cols);
            for (ci, chunk) in g.cores.chunks(cols).take(rows_allowed).enumerate() {
                let last = truncated && ci + 1 == rows_allowed;
                let hidden = g.cores.len() - (ci * cols + chunk.len()).min(g.cores.len());
                // The last visible row gives up one cell (if it has two or more) for `+N more`.
                let drop_cell = last && chunk.len() > 1;
                let shown = if drop_cell {
                    chunk.len() - 1
                } else {
                    chunk.len()
                };
                let n_more = hidden + usize::from(drop_cell);
                let mut spans = prefix(ci == 0);
                for (i, core) in chunk.iter().take(shown).enumerate() {
                    if i > 0 {
                        spans.push(Span::raw(" ".repeat(sep)));
                    }
                    let pct = ui::clamp_pct(core.total_pct);
                    spans.push(Span::styled(format!("{:>id_w$} ", core.id), muted));
                    spans.extend(ui::bar(&skin, pct, bar_w));
                    let color = Style::default().fg(skin.gradient(pct));
                    match mode {
                        CoreCell::Full => {
                            spans.push(Span::styled(format!(" {}", ui::pct_w(pct, 6)), color));
                        }
                        CoreCell::Whole => {
                            spans.push(Span::styled(format!(" {pct:>3.0}%"), color));
                        }
                        CoreCell::Bare => {}
                    }
                }
                if last {
                    spans.push(Span::styled(
                        format!("{}+{n_more} more", " ".repeat(sep)),
                        muted,
                    ));
                }
                lines.push(Line::from(spans));
            }
        }
        if state.active_tab == 0 && multi {
            let end_row = lines.len().min(height);
            if end_row > start_row {
                if let (Ok(y_off), Ok(h)) =
                    (u16::try_from(start_row), u16::try_from(end_row - start_row))
                {
                    hm.node_rows.push((
                        Rect::new(inner.x, inner.y.saturating_add(y_off), inner.width, h),
                        1 + g.node_idx,
                    ));
                }
            }
        }
    }
    drop(hm);
    ui::render_lines(frame, inner, lines);
}

fn render_memory_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);
    let block = ui::panel(&skin, "Memory");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let visible = visible_nodes(state);
    if visible.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("no memory data", skin.muted())),
            inner,
        );
        return;
    }

    if visible.len() == 1 {
        let (_, _, view) = visible[0];
        let Some(mem) = view.latest.as_ref().and_then(|s| s.mem.as_ref()) else {
            frame.render_widget(
                Paragraph::new(Span::styled("no memory data", skin.muted())),
                inner,
            );
            return;
        };
        render_single_node_memory(frame, inner, mem, &skin);
        return;
    }

    render_multi_node_memory(frame, inner, &visible, state);
}

/// One memory row: `{label}[bar] {pct}  {tail}`; `bar_w` is shared by all rows of a panel so the
/// bars line up.
fn memory_row(
    skin: &Skin<'_>,
    mut label: Vec<Span<'static>>,
    used: u64,
    total: u64,
    bar_w: Option<usize>,
    tail: &str,
) -> Line<'static> {
    let (_, pct_value) = ui::ratio(used, total);
    if let Some(bw) = bar_w {
        label.extend(ui::bar(skin, pct_value, bw));
        label.push(Span::raw(" "));
    }
    label.push(Span::styled(
        ui::pct_w(pct_value, 6),
        Style::default().fg(skin.gradient(pct_value)),
    ));
    label.push(Span::styled(format!("  {tail}"), skin.fg()));
    Line::from(label)
}

/// Text after the percentage at a detail `level`: 0 = `used / total` plus `extra`,
/// 1 = `used / total`, 2 = `used` only.
fn memory_tail(used: u64, total: u64, extra: &str, level: u8) -> String {
    match level {
        0 => format!("{} / {}{extra}", ui::bytes(used), ui::bytes(total)),
        1 => format!("{} / {}", ui::bytes(used), ui::bytes(total)),
        _ => ui::bytes(used),
    }
}

/// Bar width common to every row, given the widest tail and the label width; `None` when the
/// bars would be too small.
fn memory_bar_width(width: usize, label_w: usize, tails: &[String]) -> Option<usize> {
    let tail_w = tails.iter().map(|t| t.chars().count()).max().unwrap_or(0);
    // `{label}[bar] {pct:6}  {tail}`
    ui::bar_width(width.saturating_sub(label_w + 1 + 6 + 2 + tail_w))
}

/// Picks the most detailed tail level in which a bar still fits; returns the level and the bar.
fn memory_layout(
    width: usize,
    label_w: usize,
    tails_at: impl Fn(u8) -> Vec<String>,
) -> (u8, Option<usize>) {
    for level in 0..=2 {
        if let Some(bw) = memory_bar_width(width, label_w, &tails_at(level)) {
            return (level, Some(bw));
        }
    }
    (1, None)
}

fn render_single_node_memory(frame: &mut Frame, inner: Rect, mem: &MemSample, skin: &Skin<'_>) {
    let max_rows = usize::from(inner.height);
    let w = usize::from(inner.width);
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(max_rows);

    let has_swap = mem.swap_total_bytes > 0;
    let tails_at = |level: u8| -> Vec<String> {
        let mut t = vec![memory_tail(mem.used_bytes, mem.total_bytes, "", level)];
        if has_swap {
            t.push(memory_tail(
                mem.swap_used_bytes,
                mem.swap_total_bytes,
                "",
                level,
            ));
        }
        t
    };
    let (level, bar_w) = memory_layout(w, 5, tails_at);

    lines.push(memory_row(
        skin,
        vec![Span::styled("RAM  ", skin.bold())],
        mem.used_bytes,
        mem.total_bytes,
        bar_w,
        &memory_tail(mem.used_bytes, mem.total_bytes, "", level),
    ));

    if lines.len() < max_rows {
        if has_swap {
            lines.push(memory_row(
                skin,
                vec![Span::styled("Swap ", skin.bold())],
                mem.swap_used_bytes,
                mem.swap_total_bytes,
                bar_w,
                &memory_tail(mem.swap_used_bytes, mem.swap_total_bytes, "", level),
            ));
        } else {
            lines.push(Line::from(Span::styled("Swap none", skin.muted())));
        }
    }

    ui::render_lines(frame, inner, lines);
}

fn render_multi_node_memory(
    frame: &mut Frame,
    inner: Rect,
    visible: &[(usize, &NodeId, &NodeView)],
    state: &TuiState,
) {
    let skin = Skin::new(&state.theme, state.truecolor);
    let max_rows = usize::from(inner.height);
    let w = usize::from(inner.width);
    let name_w = visible
        .iter()
        .map(|(_, id, _)| id.as_str().chars().count())
        .max()
        .unwrap_or(1)
        .min(12);
    let label_w = 2 + name_w + 1;

    let mems: Vec<Option<&MemSample>> = visible
        .iter()
        .map(|(_, _, v)| v.latest.as_ref().and_then(|s| s.mem.as_ref()))
        .collect();
    let tail_of = |m: &MemSample, level: u8| {
        let extra = if m.swap_total_bytes > 0 {
            format!("  swp {}", ui::bytes(m.swap_used_bytes))
        } else {
            String::new()
        };
        memory_tail(m.used_bytes, m.total_bytes, &extra, level)
    };
    let (level, bar_w) = memory_layout(w, label_w, |level| {
        mems.iter().flatten().map(|m| tail_of(m, level)).collect()
    });

    let mut lines: Vec<Line<'_>> = Vec::with_capacity(max_rows);
    let mut hm = state.hit_map.borrow_mut();
    for (&(idx, node_id, _), mem) in visible.iter().zip(&mems) {
        if lines.len() >= max_rows {
            break;
        }
        if state.active_tab == 0 {
            record_node_row(&mut hm, inner, lines.len(), idx);
        }
        let label = vec![
            ui::marker(state.node_color(node_id, idx)),
            Span::styled(
                format!("{} ", ui::fit(node_id.as_str(), name_w)),
                skin.bold(),
            ),
        ];
        let Some(mem) = mem else {
            let mut spans = label;
            spans.push(Span::styled("--", skin.muted()));
            lines.push(Line::from(spans));
            continue;
        };
        lines.push(memory_row(
            &skin,
            label,
            mem.used_bytes,
            mem.total_bytes,
            bar_w,
            &tail_of(mem, level),
        ));
    }

    ui::render_lines(frame, inner, lines);
}

fn net_summary_line(
    agg: crate::net_chart::NetAggregate,
    tx_color: Color,
    rx_color: Color,
    skin: &Skin<'_>,
    width: u16,
) -> Line<'static> {
    let summary = Line::from(vec![
        Span::styled("▲", Style::default().fg(tx_color)),
        Span::styled(format!(" {} ", ui::rate(agg.cur_tx)), skin.fg()),
        Span::styled("▼", Style::default().fg(rx_color)),
        Span::styled(format!(" {}", ui::rate(agg.cur_rx)), skin.fg()),
        Span::styled(
            format!("  pk ▲{} ▼{}", ui::rate(agg.peak_tx), ui::rate(agg.peak_rx)),
            skin.muted(),
        ),
    ]);
    ui::clip_line(summary, usize::from(width))
}

fn net_panel_title(
    visible_len: usize,
    net_mode: NetViewMode,
    net_layout: Option<PerNodeNetLayout>,
) -> String {
    if visible_len <= 1 {
        return "Net".to_owned();
    }
    let Some(layout) = net_layout else {
        return format!("Net [{}]", net_mode.label());
    };
    match layout.mode {
        PerNodeNetMode::Full => format!("Net [{}]", net_mode.label()),
        PerNodeNetMode::Compact => format!("Net [{} · compact]", net_mode.label()),
        PerNodeNetMode::Overflow if layout.visible == 0 => {
            format!("Net [{} 0/{visible_len}]", net_mode.label())
        }
        PerNodeNetMode::Overflow => {
            let first = layout.scroll + 1;
            let last = layout.scroll + layout.visible;
            format!("Net [{} {first}–{last}/{visible_len}]", net_mode.label())
        }
    }
}

fn render_net_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);
    let visible = visible_nodes(state);
    let is_per_node = visible.len() > 1 && state.net_mode == NetViewMode::PerNode;
    let chart_h = usize::from(area.height.saturating_sub(3));
    let net_layout = (is_per_node && chart_h > 0)
        .then(|| PerNodeNetLayout::compute(visible.len(), chart_h, state.net_scroll));
    let title = net_panel_title(visible.len(), state.net_mode, net_layout);
    let block = ui::panel(&skin, &title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if visible.len() > 1 {
        state.hit_map.borrow_mut().net_mode_toggle = panel_title_rect(area, &title);
    }

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let visible_ids: Vec<&NodeId> = visible.iter().map(|(_, id, _)| *id).collect();
    let bucket_ms = Some(state.chart_bucket_ms(&visible_ids));
    let histories: Vec<&VecDeque<NodeSample>> =
        visible.iter().map(|(_, _, v)| &v.history).collect();
    if histories.is_empty() || histories.iter().all(|h| h.is_empty()) {
        frame.render_widget(
            Paragraph::new(Span::styled("no net data", skin.muted())),
            inner,
        );
        return;
    }

    let tx_color = tc(theme.title_accent, truecolor);
    let rx_color = tc(theme.mem_bar, truecolor);
    let bg_style = Style::default().bg(tc(theme.bg, truecolor));

    if inner.height == 1 {
        let (agg, _, _) = compute_net(&histories, true, 0, bucket_ms);
        let summary = net_summary_line(agg, tx_color, rx_color, &skin, inner.width);
        frame.render_widget(Paragraph::new(summary), inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);

    if is_per_node {
        let layout = net_layout.unwrap_or_else(|| {
            PerNodeNetLayout::compute(
                visible.len(),
                usize::from(chunks[1].height),
                state.net_scroll,
            )
        });
        let (agg, _, _) = compute_net(&histories, true, 0, bucket_ms);
        let summary = net_summary_line(agg, tx_color, rx_color, &skin, inner.width);
        frame.render_widget(Paragraph::new(summary), chunks[0]);
        render_per_node_net(
            frame,
            state,
            inner,
            chunks[1],
            &visible,
            layout,
            (tx_color, rx_color, skin.muted(), bg_style),
            bucket_ms,
        );
        return;
    }

    let (plot_area, draw_axis, axis_w) = split_net_plot_area(chunks[1]);
    let num_cols = usize::from(plot_area.width) * 2;
    let (agg, col_rates, max_rate) = compute_net(&histories, true, num_cols, bucket_ms);
    let summary = net_summary_line(agg, tx_color, rx_color, &skin, inner.width);

    frame.render_widget(Paragraph::new(summary), chunks[0]);
    frame.render_widget(
        PreparedNetChart {
            plot_area,
            draw_axis,
            axis_w,
            col_rates: &col_rates,
            max_rate,
            tx_color,
            rx_color,
            axis_style: skin.muted(),
            bg_style,
        },
        chunks[1],
    );
}

#[allow(clippy::too_many_arguments)]
fn render_per_node_net(
    frame: &mut Frame,
    state: &TuiState,
    inner: Rect,
    chart_area: Rect,
    visible: &[(usize, &NodeId, &NodeView)],
    layout: PerNodeNetLayout,
    styles: (Color, Color, Style, Style),
    bucket_ms: Option<u64>,
) {
    let (tx_color, rx_color, marker_style, bg_style) = styles;
    if state.active_tab == 0 {
        let mut hm = state.hit_map.borrow_mut();
        if layout.mode == PerNodeNetMode::Overflow && layout.max_scroll > 0 {
            hm.net_area = Some(inner);
            hm.net_max_scroll = layout.max_scroll;
        }
        let rows_per_node = u16::try_from(layout.rows_per_node).unwrap_or(1);
        record_fixed_node_stripes(
            &mut hm,
            chart_area,
            visible,
            layout.scroll,
            layout.visible,
            rows_per_node,
        );
    }

    let series: Vec<NetSeries<'_>> = visible
        .iter()
        .map(|&(idx, node_id, view)| NetSeries {
            id: node_id.as_str(),
            color: state.node_color(node_id, idx),
            history: &view.history,
        })
        .collect();
    frame.render_widget(
        PerNodeNetChartWidget {
            series,
            tx_color,
            rx_color,
            marker_style,
            bg_style,
            bucket_ms,
            scroll: layout.scroll,
        },
        chart_area,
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
    let skin = Skin::new(&state.theme, state.truecolor);
    let block = ui::panel(&skin, "Disk");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let visible = visible_nodes(state);
    let lines = build_disk_lines(inner, &visible, state);

    if lines.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("no disk data", skin.muted())),
            inner,
        );
        return;
    }

    ui::render_lines(frame, inner, lines);
}

/// One disk row: `■ {name}{tag} R:{rate} W:{rate} {pct} [bar]`; shared by the overview (one row
/// per node, hottest disk) and the node tab (one row per disk).
#[allow(clippy::too_many_arguments)]
fn disk_row(
    skin: &Skin<'_>,
    marker_color: Color,
    name: &str,
    name_w: usize,
    tag: Option<&str>,
    read: f64,
    write: f64,
    util: f64,
    width: usize,
) -> (Line<'static>, bool) {
    let util_color = skin.gradient(util);
    let read_s = ui::rate(read);
    let write_s = ui::rate(write);
    let tag_full = tag
        .map(|t| format!(" {}", ui::fit(t, 7)))
        .unwrap_or_default();
    // Widest first; narrow panels drop padding, then the disk tag, then the rates, so the
    // utilisation always stays visible.
    let candidates = [
        (
            tag_full.clone(),
            format!(" R:{read_s:>10} W:{write_s:>10} "),
            ui::pct_w(util, 6),
        ),
        (tag_full, format!(" R:{read_s} W:{write_s} "), ui::pct(util)),
        (
            String::new(),
            format!(" R:{read_s} W:{write_s} "),
            ui::pct(util),
        ),
        (String::new(), " ".to_owned(), ui::pct(util)),
    ];
    let cost = |c: &(String, String, String)| {
        2 + name_w + c.0.chars().count() + c.1.chars().count() + c.2.chars().count()
    };
    let chosen = candidates
        .iter()
        .find(|c| cost(c) <= width)
        .unwrap_or(&candidates[3])
        .clone();
    let (tag_s, metrics_s, pct_s) = chosen;
    let used =
        2 + name_w + tag_s.chars().count() + metrics_s.chars().count() + pct_s.chars().count();
    let rem = width.saturating_sub(used);

    let mut spans = vec![
        ui::marker(marker_color),
        Span::styled(ui::fit(name, name_w), skin.bold()),
    ];
    if !tag_s.is_empty() {
        spans.push(Span::styled(tag_s, skin.muted()));
    }
    spans.push(Span::styled(metrics_s, skin.fg()));
    spans.push(Span::styled(pct_s, Style::default().fg(util_color)));

    let bar_w = ui::bar_width(rem.saturating_sub(1));
    if let Some(bw) = bar_w {
        spans.push(Span::raw(" "));
        spans.extend(ui::bar(skin, util, bw));
    }
    (Line::from(spans), bar_w.is_some())
}

#[allow(clippy::too_many_lines)]
fn build_disk_lines(
    inner: Rect,
    visible: &[(usize, &NodeId, &NodeView)],
    state: &TuiState,
) -> Vec<Line<'static>> {
    let skin = Skin::new(&state.theme, state.truecolor);
    let max_rows = usize::from(inner.height);
    let w = usize::from(inner.width);
    let multi = visible.len() > 1;
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(max_rows);
    let node_w = visible
        .iter()
        .map(|(_, id, _)| id.as_str().chars().count())
        .max()
        .unwrap_or(1)
        .min(12);

    // Overview: one row per node (hottest disk). Node tab: one row per disk.
    let rows_wanted: usize = if multi {
        visible.len()
    } else {
        visible
            .first()
            .and_then(|(_, _, v)| v.latest.as_ref())
            .map_or(0, |s| select_disks(&s.disks).len())
    };
    let show_bars = max_rows >= rows_wanted * 2;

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

        if !multi {
            for disk in disks {
                if lines.len() >= max_rows {
                    break;
                }
                let util = ui::clamp_pct(disk.util_pct);
                let (line, inline_bar) = disk_row(
                    &skin,
                    node_color,
                    &disk.name,
                    8,
                    None,
                    disk.read_bytes_per_sec,
                    disk.write_bytes_per_sec,
                    util,
                    w,
                );
                lines.push(line);
                push_bar_line_if_needed(
                    &mut lines,
                    &skin,
                    util,
                    w,
                    max_rows,
                    show_bars && !inline_bar,
                );
            }
            continue;
        }

        if disks.is_empty() {
            lines.push(Line::from(vec![
                ui::marker(node_color),
                Span::styled(ui::fit(node_id.as_str(), node_w), skin.bold()),
                Span::styled(" --", skin.muted()),
            ]));
            continue;
        }

        let mut total_read = 0.0f64;
        let mut total_write = 0.0f64;
        let mut hottest = disks[0];
        let mut max_util = ui::clamp_pct(hottest.util_pct);
        for d in &disks {
            if d.read_bytes_per_sec.is_finite() && d.read_bytes_per_sec > 0.0 {
                total_read += d.read_bytes_per_sec;
            }
            if d.write_bytes_per_sec.is_finite() && d.write_bytes_per_sec > 0.0 {
                total_write += d.write_bytes_per_sec;
            }
            let u = ui::clamp_pct(d.util_pct);
            if u > max_util {
                max_util = u;
                hottest = d;
            }
        }
        let (line, inline_bar) = disk_row(
            &skin,
            node_color,
            node_id.as_str(),
            node_w,
            Some(&hottest.name),
            total_read,
            total_write,
            max_util,
            w,
        );
        lines.push(line);
        push_bar_line_if_needed(
            &mut lines,
            &skin,
            max_util,
            w,
            max_rows,
            show_bars && !inline_bar,
        );
    }

    lines
}

/// Full-width fallback bar on its own row when the row itself had no room for an inline bar.
fn push_bar_line_if_needed(
    lines: &mut Vec<Line<'static>>,
    skin: &Skin<'_>,
    util: f64,
    width: usize,
    max_rows: usize,
    wanted: bool,
) {
    if !wanted || lines.len() >= max_rows {
        return;
    }
    if let Some(bw) = ui::bar_width(width) {
        lines.push(Line::from(ui::bar(skin, util, bw)));
    }
}

fn render_footer(frame: &mut Frame, area: Rect, state: &TuiState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);

    let line = if state.cgroup_filter_active {
        ui::filter_line(&skin, &state.cgroup_filter)
    } else if state.proc_filter_active && !state.is_config_tab() && !state.is_containers_tab() {
        ui::filter_line(&skin, &state.proc_filter)
    } else if state.is_overview_or_node_tab()
        && !state.show_processes
        && state.side_pane != SidePaneMode::Off
    {
        side_pane_footer_line(&skin, state, usize::from(area.width))
    } else {
        let mode = if state.is_config_tab() {
            ui::KeyMode::Config
        } else if state.is_containers_tab() {
            ui::KeyMode::Containers
        } else if state.show_processes {
            ui::KeyMode::Processes
        } else {
            ui::KeyMode::Dashboard
        };
        ui::footer_line(
            &skin,
            mode,
            state.proc_cgroup_filter.is_some(),
            &theme.name,
            usize::from(area.width),
        )
    };
    frame.render_widget(
        Paragraph::new(ui::clip_line(line, usize::from(area.width)))
            .style(Style::default().bg(tc(theme.bg, truecolor))),
        area,
    );
}

fn side_pane_footer_line(skin: &Skin<'_>, state: &TuiState, width: usize) -> Line<'static> {
    let mut pairs: Vec<(&'static str, &'static str)> = vec![
        ("q", "quit"),
        ("?", "help"),
        ("Tab/1-9", "tabs"),
        ("c", "cpu"),
        ("n", "net"),
        ("p", "procs"),
        ("v", "view"),
    ];
    match state.side_pane {
        SidePaneMode::Processes => {
            pairs.extend([
                ("s", "sort"),
                ("r", "rev"),
                ("l", "top"),
                ("b", "base"),
                ("/", "filter"),
            ]);
            if state.proc_cgroup_filter.is_some() {
                pairs.push(("Esc", "clear cg"));
            }
        }
        SidePaneMode::Containers => {
            pairs.extend([("f", "kind"), ("s", "sort"), ("r", "rev"), ("/", "filter")]);
        }
        SidePaneMode::Off => {}
    }
    pairs.push(("t", "theme"));

    let mut spans = Vec::with_capacity(pairs.len() * 2 + 2);
    for (i, (key, label)) in pairs.iter().enumerate() {
        let lead = if i == 0 { " " } else { "  " };
        spans.push(Span::styled(format!("{lead}{key}"), skin.key()));
        spans.push(Span::styled(format!(" {label}"), skin.muted()));
    }
    let hints_w: usize = spans.iter().map(Span::width).sum();
    let theme_text = format!("theme: {}", state.theme.name);
    if hints_w + 3 + theme_text.chars().count() <= width {
        spans.push(Span::styled(" │ ", skin.border()));
        spans.push(Span::styled(theme_text, skin.muted()));
    }
    Line::from(spans)
}

fn render_help_overlay(frame: &mut Frame, area: Rect, state: &TuiState) {
    let skin = Skin::new(&state.theme, state.truecolor);
    let popup_w = area.width.min(62);
    let content_h = u16::try_from(ui::help_height()).unwrap_or(u16::MAX);
    let popup_h = area.height.min(content_h.saturating_add(2));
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
    let block = ui::panel(&skin, "Help");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut lines: Vec<Line<'_>> = ui::HELP_ROWS
        .iter()
        .map(|(keys, desc)| {
            Line::from(vec![
                Span::styled(format!("{keys:<w$}", w = ui::HELP_KEY_W), skin.key()),
                Span::styled(*desc, skin.fg()),
            ])
        })
        .collect();
    lines.push(Line::from(Span::styled(ui::HELP_CLOSE, skin.muted())));

    ui::render_lines(frame, inner, lines);
}

struct ProcRow<'a> {
    node_idx: usize,
    node: &'a NodeId,
    proc: &'a ProcessSample,
    prefix: String,
}

#[inline]
const fn decimal_digits(mut n: u32) -> usize {
    if n == 0 {
        return 1;
    }
    let mut d = 0usize;
    while n > 0 {
        n /= 10;
        d += 1;
    }
    d
}

fn shorten_command_basename(cmd: &str) -> Cow<'_, str> {
    if cmd.is_empty() || (cmd.starts_with('[') && cmd.contains(']')) {
        return Cow::Borrowed(cmd);
    }
    let split_at = cmd.find(char::is_whitespace);
    let (exe, rest) = match split_at {
        Some(0) => return Cow::Borrowed(cmd),
        Some(idx) => (&cmd[..idx], &cmd[idx..]),
        None => (cmd, ""),
    };
    let Some((_, base)) = exe.rsplit_once('/') else {
        return Cow::Borrowed(cmd);
    };
    if base.is_empty() {
        return Cow::Borrowed(cmd);
    }
    if rest.is_empty() {
        Cow::Borrowed(base)
    } else {
        Cow::Owned(format!("{base}{rest}"))
    }
}

/// A list count for a panel title, saying when the scan had to leave entries out.
fn list_count(shown: usize, omitted: usize) -> String {
    if omitted == 0 {
        shown.to_string()
    } else {
        format!("{shown}, {omitted} omitted")
    }
}

fn process_panel_title(
    state: &TuiState,
    visible: &[(usize, &NodeId, &NodeView)],
    total_rows: usize,
) -> String {
    let dir_arrow = if state.proc_sort_desc { "↓" } else { "↑" };
    let omitted = visible.iter().map(|(_, _, v)| v.processes_omitted).sum();
    let mut title = format!(
        "Processes ({}) [{}{}]",
        list_count(total_rows, omitted),
        state.proc_sort.label(),
        dir_arrow
    );
    if let Some(limit) = state.proc_per_node_limit {
        let _ = write!(title, " [top {limit}/node]");
    }
    if state.proc_basename {
        title.push_str(" [base]");
    }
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
    title
}

fn empty_processes_message(
    state: &TuiState,
    visible: &[(usize, &NodeId, &NodeView)],
) -> &'static str {
    let has_any_procs = visible.iter().any(|(_, _, v)| !v.processes.is_empty());
    if state.proc_filter.is_empty() && state.proc_cgroup_filter.is_none() && !has_any_procs {
        " (waiting for process scan...)"
    } else {
        " (no matching processes)"
    }
}

fn empty_cgroups_message(
    state: &TuiState,
    visible: &[(usize, &NodeId, &NodeView)],
) -> &'static str {
    let has_any_cgroups = visible.iter().any(|(_, _, v)| !v.cgroups.is_empty());
    if state.cgroup_filter.is_empty()
        && state.cgroup_kind_filter == CgroupKindFilter::All
        && !has_any_cgroups
    {
        " (waiting for container scan...)"
    } else {
        " (no matching containers)"
    }
}

fn format_proc_command<'a>(row: &ProcRow<'a>, basename: bool) -> Cow<'a, str> {
    let base: Cow<'a, str> = if basename {
        shorten_command_basename(&row.proc.command)
    } else {
        Cow::Borrowed(row.proc.command.as_str())
    };
    if row.prefix.is_empty() {
        base
    } else {
        Cow::Owned(format!("{}{}", row.prefix, base))
    }
}

fn record_proc_headers(
    hm: &mut HitMap,
    inner: Rect,
    show_node_col: bool,
    node_w: usize,
    pid_w: Option<usize>,
    max_scroll: usize,
) {
    hm.proc_area = Some(inner);
    hm.proc_max_scroll = max_scroll;
    let max_x = inner.x.saturating_add(inner.width);
    let mut hx = inner.x;
    if show_node_col {
        if let Some(r) = clipped_row_rect(hx, inner.y, node_w, max_x) {
            hm.proc_headers.push((r, ProcSort::Node));
        }
        hx = advance_x(hx, node_w + 1);
    }
    if let Some(pw) = pid_w {
        if let Some(r) = clipped_row_rect(hx, inner.y, pw, max_x) {
            hm.proc_headers.push((r, ProcSort::Pid));
        }
        hx = advance_x(hx, pw + 1);
        hx = advance_x(hx, 8 + 1); // USER
    }
    if let Some(r) = clipped_row_rect(hx, inner.y, 6, max_x) {
        hm.proc_headers.push((r, ProcSort::Cpu));
    }
    hx = advance_x(hx, 6 + 1);
    if let Some(r) = clipped_row_rect(hx, inner.y, 9, max_x) {
        hm.proc_headers.push((r, ProcSort::Mem));
    }
    hx = advance_x(hx, 9 + 1);
    if pid_w.is_some() {
        hx = advance_x(hx, 1 + 1); // S
    }
    let cmd_w = usize::from(max_x.saturating_sub(hx));
    if let Some(r) = clipped_row_rect(hx, inner.y, cmd_w, max_x) {
        hm.proc_headers.push((r, ProcSort::Command));
    }
}

fn build_proc_row_line<'a>(
    row: &ProcRow<'a>,
    state: &TuiState,
    skin: &Skin<'_>,
    show_node_col: bool,
    node_w: usize,
    pid_w: Option<usize>,
) -> Line<'a> {
    let p = row.proc;
    let is_selected = state
        .proc_selected
        .as_ref()
        .is_some_and(|(n, pid)| n == row.node && *pid == p.pid);
    let sel_style = skin.selected();
    let row_fg = if is_selected { sel_style } else { skin.fg() };
    let cpu_s = ui::fit_right(&ui::pct_unbounded(p.cpu_pct), 6);
    let mem_s = ui::fit_right(&ui::bytes(p.mem_bytes), 9);
    let cmd_s = format_proc_command(row, state.proc_basename);

    let mut spans = Vec::with_capacity(3);
    if show_node_col {
        let node_color = state.node_color(row.node, row.node_idx);
        let node_style = if is_selected {
            sel_style.fg(node_color)
        } else {
            Style::default().fg(node_color)
        };
        spans.push(Span::styled(
            format!("{} ", ui::fit(row.node.as_str(), node_w)),
            node_style,
        ));
    }
    if let Some(pw) = pid_w {
        let user_s = ui::fit(&p.user, 8);
        spans.push(Span::styled(
            format!("{:>pw$} {} {} {} {} ", p.pid, user_s, cpu_s, mem_s, p.state),
            row_fg,
        ));
    } else {
        spans.push(Span::styled(format!("{cpu_s} {mem_s} "), row_fg));
    }
    spans.push(Span::styled(cmd_s, row_fg));
    Line::from(spans)
}

fn render_processes_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);
    let visible = visible_nodes(state);
    // `ui::panel` uses `Borders::ALL` (2 border rows); 1 more row is the column header.
    let inner_w = area.width.saturating_sub(2);
    let inner_h = area.height.saturating_sub(2);
    let max_rows = if inner_w < 12 || inner_h == 0 {
        0
    } else {
        usize::from(inner_h.saturating_sub(1))
    };
    let (rows, total_rows) = build_process_rows(&visible, state, max_rows);
    let title = process_panel_title(state, &visible, total_rows);

    let block = ui::panel(&skin, &title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 12 || inner.height == 0 {
        return;
    }

    let show_node_col = state.active_tab == 0;
    let node_w = node_col_width(state);
    let pid_w = rows
        .iter()
        .take(max_rows)
        .map(|r| decimal_digits(r.proc.pid))
        .max()
        .unwrap_or(6)
        .max(6);
    let hdr_style = skin.key();
    let muted_style = skin.muted();

    let mut hm = state.hit_map.borrow_mut();
    let max_scroll = if max_rows == 0 {
        0
    } else {
        total_rows.saturating_sub(max_rows)
    };
    record_proc_headers(
        &mut hm,
        inner,
        show_node_col,
        node_w,
        Some(pid_w),
        max_scroll,
    );
    let max_y = inner.y.saturating_add(inner.height);

    let mut lines = Vec::with_capacity(usize::from(inner.height));
    let header = if show_node_col {
        format!(
            "{:<node_w$} {:>pid_w$} {:<8} {:>6} {:>9} {} {}",
            "NODE", "PID", "USER", "CPU%", "MEM", "S", "COMMAND"
        )
    } else {
        format!(
            "{:>pid_w$} {:<8} {:>6} {:>9} {} {}",
            "PID", "USER", "CPU%", "MEM", "S", "COMMAND"
        )
    };
    lines.push(Line::from(Span::styled(header, hdr_style)));

    if total_rows == 0 && max_rows > 0 {
        let msg = empty_processes_message(state, &visible);
        lines.push(Line::from(Span::styled(msg, muted_style)));
    } else {
        for (row_idx, row) in rows.into_iter().take(max_rows).enumerate() {
            let row_y = inner
                .y
                .saturating_add(1)
                .saturating_add(u16::try_from(row_idx).unwrap_or(u16::MAX));
            if row_y < max_y {
                hm.proc_rows.push((
                    Rect::new(inner.x, row_y, inner.width, 1),
                    row.node.clone(),
                    row.proc.pid,
                ));
            }
            lines.push(build_proc_row_line(
                &row,
                state,
                &skin,
                show_node_col,
                node_w,
                Some(pid_w),
            ));
        }
    }
    drop(hm);

    ui::render_lines(frame, inner, lines);
}

fn render_side_processes_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);
    let visible = visible_nodes(state);
    let inner_w = area.width.saturating_sub(2);
    let inner_h = area.height.saturating_sub(2);
    let max_rows = if inner_w < 12 || inner_h == 0 {
        0
    } else {
        usize::from(inner_h.saturating_sub(1))
    };
    let (rows, total_rows) = build_process_rows(&visible, state, max_rows);
    let title = process_panel_title(state, &visible, total_rows);

    let block = ui::panel(&skin, &title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 12 || inner.height == 0 {
        return;
    }

    let show_node_col = state.active_tab == 0;
    let node_w = node_col_width(state).min(10);
    let hdr_style = skin.key();
    let muted_style = skin.muted();

    let mut hm = state.hit_map.borrow_mut();
    let max_scroll = if max_rows == 0 {
        0
    } else {
        total_rows.saturating_sub(max_rows)
    };
    record_proc_headers(&mut hm, inner, show_node_col, node_w, None, max_scroll);
    let max_y = inner.y.saturating_add(inner.height);

    let mut lines = Vec::with_capacity(usize::from(inner.height));
    let header = if show_node_col {
        format!(
            "{:<node_w$} {:>6} {:>9} {}",
            "NODE", "CPU%", "MEM", "COMMAND"
        )
    } else {
        format!("{:>6} {:>9} {}", "CPU%", "MEM", "COMMAND")
    };
    lines.push(Line::from(Span::styled(header, hdr_style)));

    if total_rows == 0 && max_rows > 0 {
        let msg = empty_processes_message(state, &visible);
        lines.push(Line::from(Span::styled(msg, muted_style)));
    } else {
        for (row_idx, row) in rows.into_iter().take(max_rows).enumerate() {
            let row_y = inner
                .y
                .saturating_add(1)
                .saturating_add(u16::try_from(row_idx).unwrap_or(u16::MAX));
            if row_y < max_y {
                hm.proc_rows.push((
                    Rect::new(inner.x, row_y, inner.width, 1),
                    row.node.clone(),
                    row.proc.pid,
                ));
            }
            lines.push(build_proc_row_line(
                &row,
                state,
                &skin,
                show_node_col,
                node_w,
                None,
            ));
        }
    }
    drop(hm);

    ui::render_lines(frame, inner, lines);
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

#[inline]
fn cmp_ascii_ignore_case(a: &str, b: &str) -> Ordering {
    a.bytes()
        .map(|x| x.to_ascii_lowercase())
        .cmp(b.bytes().map(|x| x.to_ascii_lowercase()))
}

#[inline]
fn contains_ascii_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let needle = needle_lower.as_bytes();
    if haystack.len() < needle.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

#[inline]
fn pid_contains(pid: u32, needle: &str) -> bool {
    if needle.len() > 10 || !needle.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    let mut n = pid;
    loop {
        i -= 1;
        #[allow(clippy::cast_possible_truncation)]
        {
            buf[i] = b'0' + (n % 10) as u8;
        }
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let digits = &buf[i..];
    digits.windows(needle.len()).any(|w| w == needle.as_bytes())
}

fn matches_proc_filter_fields(proc: &ProcessSample, filter_lower: &str) -> bool {
    contains_ascii_ignore_case(&proc.command, filter_lower)
        || contains_ascii_ignore_case(&proc.user, filter_lower)
        || pid_contains(proc.pid, filter_lower)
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
    max_rows: usize,
) -> (Vec<ProcRow<'a>>, usize) {
    let filter_trimmed = state.proc_filter.trim();
    let filter_lower = if filter_trimmed.is_empty() {
        String::new()
    } else {
        filter_trimmed.to_ascii_lowercase()
    };
    let cg_filter = state.proc_cgroup_filter.as_ref();

    if state.proc_tree {
        build_tree_process_rows(visible, state, &filter_lower, cg_filter, max_rows)
    } else {
        build_flat_process_rows(visible, state, &filter_lower, cg_filter, max_rows)
    }
}

fn build_flat_process_rows<'a>(
    visible: &[(usize, &'a NodeId, &'a NodeView)],
    state: &TuiState,
    filter_lower: &str,
    cg_filter: Option<&(NodeId, CgroupId)>,
    max_rows: usize,
) -> (Vec<ProcRow<'a>>, usize) {
    let mut rows = Vec::new();
    for &(node_idx, node, view) in visible {
        let node_matches =
            !filter_lower.is_empty() && contains_ascii_ignore_case(node.as_str(), filter_lower);
        let start = rows.len();
        for proc in &view.processes {
            if matches_proc_cgroup(node, proc, cg_filter)
                && (filter_lower.is_empty()
                    || node_matches
                    || matches_proc_filter_fields(proc, filter_lower))
            {
                rows.push(ProcRow {
                    node_idx,
                    node,
                    proc,
                    prefix: String::new(),
                });
            }
        }
        if let Some(limit) = state.proc_per_node_limit {
            let node_slice = &mut rows[start..];
            if limit == 0 {
                rows.truncate(start);
            } else if node_slice.len() > limit {
                node_slice.select_nth_unstable_by(limit - 1, |a, b| {
                    cmp_proc_row(a, b, state.proc_sort, state.proc_sort_desc)
                });
                rows.truncate(start + limit);
            }
        }
    }
    let total = rows.len();
    let max_scroll = total.saturating_sub(max_rows);
    let scroll = state.proc_scroll.min(max_scroll);
    let needed = scroll.saturating_add(max_rows);
    if max_rows == 0 {
        rows.clear();
    } else if total > needed {
        rows.select_nth_unstable_by(needed - 1, |a, b| {
            cmp_proc_row(a, b, state.proc_sort, state.proc_sort_desc)
        });
        rows.truncate(needed);
        rows.sort_by(|a, b| cmp_proc_row(a, b, state.proc_sort, state.proc_sort_desc));
    } else {
        rows.sort_by(|a, b| cmp_proc_row(a, b, state.proc_sort, state.proc_sort_desc));
    }
    if scroll > 0 {
        rows.drain(..scroll.min(rows.len()));
    }
    (rows, total)
}

fn build_tree_process_rows<'a>(
    visible: &[(usize, &'a NodeId, &'a NodeView)],
    state: &TuiState,
    filter_lower: &str,
    cg_filter: Option<&(NodeId, CgroupId)>,
    max_rows: usize,
) -> (Vec<ProcRow<'a>>, usize) {
    let needed = if max_rows == 0 {
        0
    } else {
        state.proc_scroll.saturating_add(max_rows)
    };
    let mut rows = Vec::with_capacity(needed.min(1024));
    let mut total = 0usize;
    for &(node_idx, node, view) in visible {
        let node_matches =
            !filter_lower.is_empty() && contains_ascii_ignore_case(node.as_str(), filter_lower);
        let mut filtered: Vec<&ProcessSample> = view
            .processes
            .iter()
            .filter(|p| {
                (state.proc_show_kthreads || !is_kernel_thread(p))
                    && matches_proc_cgroup(node, p, cg_filter)
                    && (filter_lower.is_empty()
                        || node_matches
                        || matches_proc_filter_fields(p, filter_lower))
            })
            .collect();
        if let Some(limit) = state.proc_per_node_limit {
            if limit == 0 {
                filtered.clear();
            } else if filtered.len() > limit {
                filtered.select_nth_unstable_by(limit - 1, |a, b| {
                    cmp_proc_sample(a, b, state.proc_sort, state.proc_sort_desc)
                });
                filtered.truncate(limit);
            }
        }
        let pid_set: HashSet<u32> = filtered.iter().map(|p| p.pid).collect();
        total += pid_set.len();
        if rows.len() >= needed {
            continue;
        }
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
            if rows.len() >= needed {
                break;
            }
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
                needed,
            );
        }

        if rows.len() < needed {
            // Processes in a ppid cycle have no root; surface them as extra roots.
            let mut leftover: Vec<&ProcessSample> = filtered
                .iter()
                .copied()
                .filter(|p| !visited.contains(&p.pid))
                .collect();
            leftover.sort_by(|a, b| cmp_proc_sample(a, b, state.proc_sort, state.proc_sort_desc));
            for proc in leftover {
                if rows.len() >= needed {
                    break;
                }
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
                    needed,
                );
            }
        }
    }
    let max_scroll = total.saturating_sub(max_rows);
    let scroll = state.proc_scroll.min(max_scroll);
    if scroll > 0 {
        rows.drain(..scroll.min(rows.len()));
    }
    rows.truncate(max_rows);
    (rows, total)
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
    max_rows: usize,
) {
    if out.len() >= max_rows || !visited.insert(proc.pid) {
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

    if out.len() >= max_rows {
        return;
    }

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
            if out.len() >= max_rows {
                break;
            }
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
                max_rows,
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
        ProcSort::Command => {
            cmp_ascii_ignore_case(&a.command, &b.command).then_with(|| a.pid.cmp(&b.pid))
        }
    };
    if desc {
        ord.reverse()
    } else {
        ord
    }
}

const SPARK_CHARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

#[derive(Clone, Copy)]
struct CgroupRow<'a> {
    node_idx: usize,
    node: &'a NodeId,
    cg: &'a CgroupSample,
    indent: &'static str,
}

enum CgroupHeader<'a> {
    Node(&'a NodeId, usize),
    Kind(CgroupKind, usize),
}

enum ContainerDisplayItem<'a> {
    Header(CgroupHeader<'a>),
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

fn format_cgroup_net(kind: CgroupKind, net: &CgroupNet, no_rate: bool) -> String {
    match net {
        CgroupNet::Host => "host".to_owned(),
        // Only container rows are expected to have a network namespace of their own.
        CgroupNet::Unreadable if is_container_kind(kind) => "n/a".to_owned(),
        CgroupNet::Unreadable => "-".to_owned(),
        CgroupNet::Isolated { .. } if no_rate => ui::NO_RATE.to_owned(),
        CgroupNet::Isolated {
            rx_bytes_per_sec,
            tx_bytes_per_sec,
            ..
        } => ui::rate_pair(*rx_bytes_per_sec, *tx_bytes_per_sec),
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

fn matches_cgroup_filter_fields(cg: &CgroupSample, filter_lower: &str) -> bool {
    contains_ascii_ignore_case(&cg.name, filter_lower)
        || contains_ascii_ignore_case(cg.id.as_str(), filter_lower)
        || contains_ascii_ignore_case(cgroup_kind_label(cg.kind), filter_lower)
        || cg
            .runtime_id
            .as_ref()
            .is_some_and(|rid| contains_ascii_ignore_case(rid, filter_lower))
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
        CgroupSort::Name => cmp_ascii_ignore_case(&a.2.name, &b.2.name).then_with(|| a.1.cmp(b.1)),
        CgroupSort::Kind => cgroup_kind_label(a.2.kind)
            .cmp(cgroup_kind_label(b.2.kind))
            .then_with(|| b.2.cpu_pct.total_cmp(&a.2.cpu_pct))
            .then_with(|| cmp_ascii_ignore_case(&a.2.name, &b.2.name)),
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
    mut items: Option<&mut Vec<ContainerDisplayItem<'a>>>,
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
        emit_cgroup_subtree(
            root,
            0,
            true,
            &children,
            &mut visited,
            items.as_deref_mut(),
            selectable,
        );
    }
}

fn emit_cgroup_subtree<'a>(
    entry: CgroupEntry<'a>,
    depth: usize,
    is_last: bool,
    children: &CgroupChildMap<'a>,
    visited: &mut HashSet<(&'a NodeId, &'a CgroupId)>,
    mut items: Option<&mut Vec<ContainerDisplayItem<'a>>>,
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
    selectable.push(row);
    if let Some(ref mut list) = items {
        list.push(ContainerDisplayItem::Row { select_idx, row });
    }

    if let Some(kids) = children.get(&(node, &cg.id)) {
        for (i, &kid) in kids.iter().enumerate() {
            let kid_last = i + 1 == kids.len();
            emit_cgroup_subtree(
                kid,
                depth + 1,
                kid_last,
                children,
                visited,
                items.as_deref_mut(),
                selectable,
            );
        }
    }
}

fn collect_filtered_cgroups<'a>(
    state: &'a TuiState,
    nodes: &[(usize, &'a NodeId, &'a NodeView)],
    apply_group: bool,
) -> Vec<CgroupEntry<'a>> {
    let filter_trimmed = state.cgroup_filter.trim();
    let filter_lower = if filter_trimmed.is_empty() {
        String::new()
    } else {
        filter_trimmed.to_ascii_lowercase()
    };
    let user_cgroups: HashSet<(&NodeId, &CgroupId)> =
        if apply_group && state.cgroup_group == CgroupGroup::User {
            let mut set = HashSet::new();
            for &(_, id, view) in nodes {
                for cg in &view.cgroups {
                    if cg.kind == CgroupKind::SystemdUser {
                        set.insert((id, &cg.id));
                    }
                }
            }
            set
        } else {
            HashSet::new()
        };

    let mut entries = Vec::new();
    for &(node_idx, node_id, view) in nodes {
        let node_matches =
            !filter_lower.is_empty() && contains_ascii_ignore_case(node_id.as_str(), &filter_lower);
        for cg in &view.cgroups {
            let group_match = if apply_group {
                match state.cgroup_group {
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
                }
            } else {
                true
            };
            if group_match
                && state.cgroup_kind_filter.matches(cg.kind)
                && (filter_lower.is_empty()
                    || node_matches
                    || matches_cgroup_filter_fields(cg, &filter_lower))
            {
                entries.push((node_idx, node_id, cg));
            }
        }
    }
    entries
}

fn all_nodes_ordered(state: &TuiState) -> Vec<(usize, &NodeId, &NodeView)> {
    state
        .node_order
        .iter()
        .enumerate()
        .filter_map(|(idx, id)| state.nodes.get(id).map(|v| (idx, id, v)))
        .collect()
}

fn build_cgroup_rows(
    state: &TuiState,
    with_items: bool,
) -> (Vec<ContainerDisplayItem<'_>>, Vec<CgroupRow<'_>>) {
    let all_nodes = all_nodes_ordered(state);
    let entries = collect_filtered_cgroups(state, &all_nodes, true);
    let mut items = Vec::new();
    let mut selectable = Vec::new();

    match state.cgroup_group {
        CgroupGroup::None | CgroupGroup::Unit | CgroupGroup::User => {
            append_nested_cgroup_rows(
                &entries,
                state.cgroup_sort,
                state.cgroup_sort_desc,
                with_items.then_some(&mut items),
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
                if with_items {
                    items.push(ContainerDisplayItem::Header(CgroupHeader::Node(
                        node_id,
                        node_entries.len(),
                    )));
                }
                append_nested_cgroup_rows(
                    &node_entries,
                    state.cgroup_sort,
                    state.cgroup_sort_desc,
                    with_items.then_some(&mut items),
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
                if with_items {
                    items.push(ContainerDisplayItem::Header(CgroupHeader::Kind(
                        kind,
                        kind_entries.len(),
                    )));
                }
                append_nested_cgroup_rows(
                    &kind_entries,
                    state.cgroup_sort,
                    state.cgroup_sort_desc,
                    with_items.then_some(&mut items),
                    &mut selectable,
                );
            }
        }
    }

    (items, selectable)
}

fn build_cgroup_display_items(
    state: &TuiState,
) -> (Vec<ContainerDisplayItem<'_>>, Vec<CgroupRow<'_>>) {
    build_cgroup_rows(state, true)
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
        let (_, selectable) = build_cgroup_rows(state, false);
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
    let (_, selectable) = build_cgroup_rows(state, false);
    if selectable.is_empty() {
        return None;
    }
    let idx = resolve_cgroup_selected(state, &selectable);
    let row = &selectable[idx];
    Some((row.node.clone(), row.cg.id.clone()))
}

fn containers_panel_title(
    state: &TuiState,
    visible: &[(usize, &NodeId, &NodeView)],
    count: usize,
) -> String {
    let dir_arrow = if state.cgroup_sort_desc { "↓" } else { "↑" };
    let omitted = visible.iter().map(|(_, _, v)| v.cgroups_omitted).sum();
    let mut title = format!(
        "Containers ({}) [grp:{}] [{}{dir_arrow}]",
        list_count(count, omitted),
        state.cgroup_group.label(),
        state.cgroup_sort.label(),
    );
    if state.cgroup_kind_filter != CgroupKindFilter::All {
        let _ = write!(title, " [kind:{}]", state.cgroup_kind_filter.label());
    }
    if state.cgroup_filter_active {
        let _ = write!(title, " [/{}_]", state.cgroup_filter);
    } else if !state.cgroup_filter.is_empty() {
        let _ = write!(title, " [/{}]", state.cgroup_filter);
    }
    title
}

/// Width of the `read/write/s` and `rx/tx/s` columns.
const RATE_PAIR_W: usize = 17;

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

    let cg = row.cg;
    let no_rate = state
        .nodes
        .get(row.node)
        .is_some_and(|v| v.cgroups_no_rates.contains(&cg.id));
    let cpu_pct = if cg.cpu_pct.is_finite() {
        cg.cpu_pct.clamp(0.0, 9999.9)
    } else {
        0.0
    };
    let cpu_s = if no_rate {
        ui::fit_right(ui::NO_RATE, 6)
    } else {
        ui::fit_right(&ui::pct_unbounded(cg.cpu_pct), 6)
    };
    let key: (&NodeId, &CgroupId) = (row.node, &cg.id);
    let spark_s = format_sparkline(state.cgroup_history.get(&key as &dyn CgroupKey), spark_w);
    let mem_s = ui::fit_right(&ui::bytes(cg.mem_bytes), 9);
    let io_s = if no_rate {
        ui::fit_right(ui::NO_RATE, RATE_PAIR_W)
    } else {
        ui::fit_right(
            &ui::rate_pair(cg.io_read_bytes_per_sec, cg.io_write_bytes_per_sec),
            RATE_PAIR_W,
        )
    };
    let net_s = ui::fit_right(&format_cgroup_net(cg.kind, &cg.net, no_rate), RATE_PAIR_W);
    let pids_s = format!("{:>5}", cg.pids);
    let display_name: Cow<'_, str> = if row.indent.is_empty() {
        Cow::Borrowed(cg.name.as_str())
    } else {
        Cow::Owned(format!("{}{}", row.indent, cg.name))
    };
    let name_s = ui::fit(&display_name, name_w);
    let kind_s = format!("{:<6}", cgroup_kind_label(cg.kind));

    let node_color = state.node_color(row.node, row.node_idx);
    let cpu_style = if no_rate {
        muted_style
    } else {
        Style::default().fg(theme.gradient_color(cpu_pct.min(100.0), truecolor))
    };
    let io_style = if no_rate { muted_style } else { fg_style };
    let net_style = if no_rate && matches!(cg.net, CgroupNet::Isolated { .. }) {
        muted_style
    } else {
        fg_style
    };

    let apply_sel = |style: Style| {
        if is_selected {
            Skin::new(theme, truecolor).on_selected(style)
        } else {
            style
        }
    };

    Line::from(vec![
        Span::styled(
            format!("{} ", ui::fit(row.node.as_str(), node_w)),
            apply_sel(Style::default().fg(node_color)),
        ),
        Span::styled(format!("{kind_s} "), apply_sel(muted_style)),
        Span::styled(format!("{name_s} "), apply_sel(fg_style)),
        Span::styled(format!("{cpu_s} "), apply_sel(cpu_style)),
        Span::styled(
            format!("{spark_s} "),
            apply_sel(Style::default().fg(tc(theme.cpu_line, truecolor))),
        ),
        Span::styled(format!("{mem_s} "), apply_sel(fg_style)),
        Span::styled(format!("{io_s} "), apply_sel(io_style)),
        Span::styled(format!("{net_s} "), apply_sel(net_style)),
        Span::styled(pids_s, apply_sel(fg_style)),
    ])
}

fn record_cgroup_headers(
    hm: &mut HitMap,
    inner: Rect,
    show_node_col: bool,
    node_w: usize,
    name_w: usize,
    spark_w: Option<usize>,
) {
    let max_x = inner.x.saturating_add(inner.width);
    let mut hx = inner.x;
    if show_node_col {
        if let Some(r) = clipped_row_rect(hx, inner.y, node_w, max_x) {
            hm.cgroup_headers.push((r, CgroupSort::Node));
        }
        hx = advance_x(hx, node_w + 1);
    }
    if let Some(r) = clipped_row_rect(hx, inner.y, 6, max_x) {
        hm.cgroup_headers.push((r, CgroupSort::Kind));
    }
    hx = advance_x(hx, 6 + 1);
    if let Some(r) = clipped_row_rect(hx, inner.y, name_w, max_x) {
        hm.cgroup_headers.push((r, CgroupSort::Name));
    }
    hx = advance_x(hx, name_w + 1);
    if let Some(r) = clipped_row_rect(hx, inner.y, 6, max_x) {
        hm.cgroup_headers.push((r, CgroupSort::Cpu));
    }
    hx = advance_x(hx, 6 + 1);
    if let Some(sw) = spark_w {
        hx = advance_x(hx, sw + 1); // HIST
    }
    if let Some(r) = clipped_row_rect(hx, inner.y, 9, max_x) {
        hm.cgroup_headers.push((r, CgroupSort::Mem));
    }
    if spark_w.is_some() {
        hx = advance_x(hx, 9 + 1);
        if let Some(r) = clipped_row_rect(hx, inner.y, RATE_PAIR_W, max_x) {
            hm.cgroup_headers.push((r, CgroupSort::Io));
        }
        hx = advance_x(hx, RATE_PAIR_W + 1);
        if let Some(r) = clipped_row_rect(hx, inner.y, RATE_PAIR_W, max_x) {
            hm.cgroup_headers.push((r, CgroupSort::Net));
        }
        hx = advance_x(hx, RATE_PAIR_W + 1);
        if let Some(r) = clipped_row_rect(hx, inner.y, 5, max_x) {
            hm.cgroup_headers.push((r, CgroupSort::Pids));
        }
    }
}

fn render_containers_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let (items, selectable) = build_cgroup_display_items(state);
    // The nodes the rows come from: `visible_nodes` is empty on this tab.
    let all_nodes = all_nodes_ordered(state);
    let title = containers_panel_title(state, &all_nodes, selectable.len());

    let block = ui::panel(&Skin::new(theme, truecolor), &title);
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
        "{:<node_w$} {:<6} {:<name_w$} {:>6} {:<spark_w$} {:>9} {:>rw$} {:>rw$} {:>5}",
        "NODE",
        "KIND",
        "NAME",
        "CPU%",
        "HIST",
        "MEM",
        "IO R/W",
        "NET RX/TX",
        "PIDS",
        rw = RATE_PAIR_W,
    );
    lines.push(Line::from(Span::styled(header, hdr_style)));

    let mut hm = state.hit_map.borrow_mut();
    hm.cgroup_area = Some(inner);
    record_cgroup_headers(&mut hm, inner, true, node_w, name_w, Some(spark_w));
    let max_y = inner.y.saturating_add(inner.height);

    let max_rows = usize::from(inner.height.saturating_sub(1));
    if items.is_empty() && max_rows > 0 {
        drop(hm);
        let msg = empty_cgroups_message(state, &all_nodes);
        lines.push(Line::from(Span::styled(msg, muted_style)));
        ui::render_lines(frame, inner, lines);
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

    for (vis_idx, item) in items.into_iter().skip(scroll).take(max_rows).enumerate() {
        match item {
            ContainerDisplayItem::Header(header) => {
                let text = match header {
                    CgroupHeader::Node(node_id, count) => format!("── {node_id} ({count}) ──"),
                    CgroupHeader::Kind(kind, count) => {
                        format!("── {} ({count}) ──", cgroup_kind_header(kind))
                    }
                };
                lines.push(Line::from(Span::styled(text, hdr_style)));
            }
            ContainerDisplayItem::Row { select_idx, row } => {
                let row_y = inner
                    .y
                    .saturating_add(1)
                    .saturating_add(u16::try_from(vis_idx).unwrap_or(u16::MAX));
                if row_y < max_y {
                    hm.cgroup_rows.push((
                        Rect::new(inner.x, row_y, inner.width, 1),
                        select_idx,
                        row.node.clone(),
                        row.cg.id.clone(),
                    ));
                }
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
    drop(hm);

    ui::render_lines(frame, inner, lines);
}

fn render_side_container_row_line<'a>(
    row: &CgroupRow<'a>,
    show_node_col: bool,
    node_w: usize,
    name_w: usize,
    state: &TuiState,
    skin: &Skin<'_>,
) -> Line<'a> {
    let cg = row.cg;
    let no_rate = state
        .nodes
        .get(row.node)
        .is_some_and(|v| v.cgroups_no_rates.contains(&cg.id));
    let cpu_pct = if cg.cpu_pct.is_finite() {
        cg.cpu_pct.clamp(0.0, 9999.9)
    } else {
        0.0
    };
    let cpu_s = if no_rate {
        ui::fit_right(ui::NO_RATE, 6)
    } else {
        ui::fit_right(&ui::pct_unbounded(cg.cpu_pct), 6)
    };
    let mem_s = ui::fit_right(&ui::bytes(cg.mem_bytes), 9);
    let display_name: Cow<'_, str> = if row.indent.is_empty() {
        Cow::Borrowed(cg.name.as_str())
    } else {
        Cow::Owned(format!("{}{}", row.indent, cg.name))
    };
    let name_s = ui::fit(&display_name, name_w);
    let kind_s = format!("{:<6}", cgroup_kind_label(cg.kind));
    let cpu_style = if no_rate {
        skin.muted()
    } else {
        Style::default().fg(state
            .theme
            .gradient_color(cpu_pct.min(100.0), state.truecolor))
    };

    let mut spans = Vec::with_capacity(5);
    if show_node_col {
        let node_color = state.node_color(row.node, row.node_idx);
        spans.push(Span::styled(
            format!("{} ", ui::fit(row.node.as_str(), node_w)),
            Style::default().fg(node_color),
        ));
    }
    spans.push(Span::styled(format!("{kind_s} "), skin.muted()));
    spans.push(Span::styled(format!("{name_s} "), skin.fg()));
    spans.push(Span::styled(format!("{cpu_s} "), cpu_style));
    spans.push(Span::styled(mem_s, skin.fg()));
    Line::from(spans)
}

fn render_side_containers_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let skin = Skin::new(&state.theme, state.truecolor);
    let visible = visible_nodes(state);
    let entries = collect_filtered_cgroups(state, &visible, false);
    let mut rows = Vec::new();
    append_nested_cgroup_rows(
        &entries,
        state.cgroup_sort,
        state.cgroup_sort_desc,
        None,
        &mut rows,
    );

    let dir_arrow = if state.cgroup_sort_desc { "↓" } else { "↑" };
    let omitted = visible.iter().map(|(_, _, v)| v.cgroups_omitted).sum();
    let mut title = format!(
        "Containers ({}) [{}{dir_arrow}]",
        list_count(rows.len(), omitted),
        state.cgroup_sort.label(),
    );
    if state.cgroup_kind_filter != CgroupKindFilter::All {
        let _ = write!(title, " [kind:{}]", state.cgroup_kind_filter.label());
    }
    if state.cgroup_filter_active {
        let _ = write!(title, " [/{}_]", state.cgroup_filter);
    } else if !state.cgroup_filter.is_empty() {
        let _ = write!(title, " [/{}]", state.cgroup_filter);
    }

    let block = ui::panel(&skin, &title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 12 || inner.height == 0 {
        return;
    }

    let show_node_col = state.active_tab == 0;
    let node_w = node_col_width(state).min(10);
    // Columns: [NODE ] KIND(6) NAME(name_w) CPU%(6) MEM(9)
    let fixed_w = if show_node_col { node_w + 1 } else { 0 } + 6 + 1 + 1 + 6 + 1 + 9;
    let name_w = usize::from(inner.width)
        .saturating_sub(fixed_w)
        .clamp(6, 48);

    let mut lines = Vec::with_capacity(usize::from(inner.height));
    let header = if show_node_col {
        format!(
            "{:<node_w$} {:<6} {:<name_w$} {:>6} {:>9}",
            "NODE", "KIND", "NAME", "CPU%", "MEM"
        )
    } else {
        format!(
            "{:<6} {:<name_w$} {:>6} {:>9}",
            "KIND", "NAME", "CPU%", "MEM"
        )
    };
    lines.push(Line::from(Span::styled(header, skin.key())));

    record_cgroup_headers(
        &mut state.hit_map.borrow_mut(),
        inner,
        show_node_col,
        node_w,
        name_w,
        None,
    );

    let max_rows = usize::from(inner.height.saturating_sub(1));
    if rows.is_empty() && max_rows > 0 {
        let msg = empty_cgroups_message(state, &visible);
        lines.push(Line::from(Span::styled(msg, skin.muted())));
    } else {
        for row in rows.into_iter().take(max_rows) {
            lines.push(render_side_container_row_line(
                &row,
                show_node_col,
                node_w,
                name_w,
                state,
                &skin,
            ));
        }
    }

    ui::render_lines(frame, inner, lines);
}

fn render_config_tab(frame: &mut Frame, area: Rect, state: &TuiState) {
    let cfg = &state.config_ui;
    if area.width >= 6 && area.height >= 7 {
        let panes = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(4), Constraint::Min(3)])
            .split(area);
        render_config_global_pane(frame, panes[0], state);
        render_config_nodes_pane(frame, panes[1], state);
    } else if area.width >= 6 && area.height > 0 {
        render_config_compact(frame, area, state);
    }

    match &cfg.modal {
        ConfigModal::None => {}
        ConfigModal::AddNode(modal) => render_add_node_modal(frame, area, state, modal),
        ConfigModal::EditNode(form) => render_edit_node_modal(frame, area, state, form),
        ConfigModal::ConfirmDelete { name, host, .. } => {
            render_confirm_delete_modal(frame, area, state, name, host);
        }
    }
}

fn config_global_interval_line(state: &TuiState, skin: &Skin<'_>) -> Line<'static> {
    let cfg = &state.config_ui;
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let focused = cfg.focus == ConfigFocus::GlobalInterval;
    let editing = cfg.global_interval_input.is_some();
    let apply_sel = |s: Style| if focused { skin.on_selected(s) } else { s };

    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));

    let value_text = match &cfg.global_interval_input {
        Some(buf) => format!("{buf}_"),
        None => format_duration_secs(cfg.snapshot.interval_secs),
    };
    let value_style = if focused || editing {
        apply_sel(fg_style.add_modifier(Modifier::BOLD))
    } else {
        fg_style
    };

    let mut spans = vec![
        Span::styled(
            if focused { "> " } else { "  " },
            apply_sel(if focused { key_style } else { muted_style }),
        ),
        Span::styled(
            "Interval: ",
            apply_sel(if focused { key_style } else { muted_style }),
        ),
        Span::styled(value_text, value_style),
    ];
    if let Some(err) = &cfg.global_error {
        let err_style = apply_sel(Style::default().fg(tc(theme.status_down, truecolor)));
        spans.push(Span::styled("  ", apply_sel(muted_style)));
        spans.push(Span::styled(err.clone(), err_style));
    }
    Line::from(spans)
}

fn config_global_theme_line(state: &TuiState, skin: &Skin<'_>) -> Line<'static> {
    let cfg = &state.config_ui;
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let focused = cfg.focus == ConfigFocus::GlobalTheme;
    let apply_sel = |s: Style| if focused { skin.on_selected(s) } else { s };

    let key_style = Style::default()
        .fg(tc(theme.title_accent, truecolor))
        .add_modifier(Modifier::BOLD);
    let fg_style = Style::default().fg(tc(theme.fg, truecolor));
    let muted_style = Style::default().fg(tc(theme.muted, truecolor));

    let theme_label = cfg.snapshot.theme.as_deref().unwrap_or("(default)");
    let value_style = if focused {
        apply_sel(fg_style.add_modifier(Modifier::BOLD))
    } else {
        fg_style
    };

    Line::from(vec![
        Span::styled(
            if focused { "> " } else { "  " },
            apply_sel(if focused { key_style } else { muted_style }),
        ),
        Span::styled(
            "Theme   : ",
            apply_sel(if focused { key_style } else { muted_style }),
        ),
        Span::styled(format!("< {theme_label} >"), value_style),
        Span::styled("   palette: ", apply_sel(muted_style)),
        Span::styled(cfg.snapshot.palette.clone(), apply_sel(fg_style)),
    ])
}

fn render_config_global_pane(frame: &mut Frame, area: Rect, state: &TuiState) {
    let skin = Skin::new(&state.theme, state.truecolor);
    let block = ui::panel(&skin, "Global");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 4 || inner.height == 0 {
        return;
    }

    let mut hm = state.hit_map.borrow_mut();
    let row0 = Rect::new(inner.x, inner.y, inner.width, 1);
    hm.config_global_interval = Some(row0);
    let mut lines = vec![config_global_interval_line(state, &skin)];

    if inner.height >= 2 {
        let row1 = Rect::new(inner.x, inner.y + 1, inner.width, 1);
        hm.config_global_theme = Some(row1);
        lines.push(config_global_theme_line(state, &skin));
    }
    drop(hm);

    ui::render_lines(frame, inner, lines);
}

fn render_config_nodes_pane(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);
    let block = ui::panel(&skin, "Nodes");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 6 || inner.height == 0 {
        return;
    }

    let cfg = &state.config_ui;
    let has_status = cfg.status_message.is_some() && inner.height >= 2;
    let show_header = inner.height >= 3 || (inner.height == 2 && !has_status);
    let header_h = u16::from(show_header);
    let status_h = u16::from(has_status);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h),
            Constraint::Min(1),
            Constraint::Length(status_h),
        ])
        .split(inner);

    if show_header {
        let muted_style = Style::default().fg(tc(theme.muted, truecolor));
        let header_line = Line::from(vec![
            Span::styled("  ON   ", muted_style),
            Span::styled(format!("{:<14} ", "NAME"), muted_style),
            Span::styled(format!("{:<20} ", "HOST"), muted_style),
            Span::styled(format!("{:<8} ", "INT"), muted_style),
            Span::styled(format!("{:<5} ", "TIER"), muted_style),
            Span::styled("COLOR", muted_style),
        ]);
        ui::render_lines(frame, chunks[0], vec![header_line]);
    }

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
}

fn render_config_compact(frame: &mut Frame, area: Rect, state: &TuiState) {
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);
    let cfg = &state.config_ui;
    let mut lines = Vec::with_capacity(usize::from(area.height));

    let mut hm = state.hit_map.borrow_mut();
    hm.config_global_interval = Some(Rect::new(area.x, area.y, area.width, 1));
    lines.push(config_global_interval_line(state, &skin));

    if area.height >= 2 {
        hm.config_global_theme = Some(Rect::new(area.x, area.y + 1, area.width, 1));
        lines.push(config_global_theme_line(state, &skin));
    }

    if area.height >= 3 {
        let row2 = Rect::new(area.x, area.y + 2, area.width, 1);
        if let Some((msg, is_err)) = &cfg.status_message {
            let style = Style::default().fg(if *is_err {
                tc(theme.status_down, truecolor)
            } else {
                tc(theme.status_up, truecolor)
            });
            lines.push(Line::from(Span::styled(msg.as_str(), style)));
        } else if let Some(node) = cfg
            .snapshot
            .nodes
            .get(cfg.selected.min(cfg.snapshot.nodes.len().saturating_sub(1)))
        {
            let idx = cfg.selected.min(cfg.snapshot.nodes.len() - 1);
            let is_sel = cfg.focus == ConfigFocus::Nodes;
            let apply_sel = |s: Style| if is_sel { skin.on_selected(s) } else { s };
            let enabled_s = if node.enabled { "[x]" } else { "[ ]" };
            let key_style = Style::default()
                .fg(tc(theme.title_accent, truecolor))
                .add_modifier(Modifier::BOLD);
            let fg_style = Style::default().fg(tc(theme.fg, truecolor));
            let muted_style = Style::default().fg(tc(theme.muted, truecolor));
            hm.config_node_rows.push((row2, idx));
            lines.push(Line::from(vec![
                Span::styled(if is_sel { "> " } else { "  " }, apply_sel(key_style)),
                Span::styled(
                    format!("{enabled_s} "),
                    apply_sel(if node.enabled {
                        Style::default().fg(tc(theme.status_up, truecolor))
                    } else {
                        muted_style
                    }),
                ),
                Span::styled(node.name.clone(), apply_sel(fg_style)),
            ]));
        } else {
            let muted_style = Style::default().fg(tc(theme.muted, truecolor));
            lines.push(Line::from(Span::styled(
                "No nodes configured.",
                muted_style,
            )));
        }
    }
    drop(hm);

    ui::render_lines(frame, area, lines);
}

fn render_config_node_list(frame: &mut Frame, area: Rect, state: &TuiState) {
    let max_rows = usize::from(area.height);
    if max_rows == 0 {
        return;
    }
    let theme = &state.theme;
    let truecolor = state.truecolor;
    let skin = Skin::new(theme, truecolor);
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
        let mut hm = state.hit_map.borrow_mut();
        for (row_offset, (idx, node)) in snap
            .nodes
            .iter()
            .enumerate()
            .skip(scroll)
            .take(max_rows)
            .enumerate()
        {
            let row_rect = Rect::new(
                area.x,
                area.y + u16::try_from(row_offset).unwrap_or(0),
                area.width,
                1,
            );
            hm.config_node_rows.push((row_rect, idx));

            let is_sel = cfg.focus == ConfigFocus::Nodes && idx == selected;
            let apply_sel = |s: Style| {
                if is_sel {
                    skin.on_selected(s)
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
                Span::styled(format!("{} ", ui::fit(&node.name, 14)), apply_sel(fg_style)),
                Span::styled(format!("{} ", ui::fit(&node.host, 20)), apply_sel(fg_style)),
                Span::styled(format!("{int_s:<8} "), apply_sel(muted_style)),
                Span::styled(
                    format!("{:<5} ", node.tier.as_str()),
                    apply_sel(muted_style),
                ),
                Span::styled("■ ", apply_sel(Style::default().fg(swatch_color))),
                Span::styled(color_label, apply_sel(fg_style)),
            ]));
        }
        drop(hm);
    }
    ui::render_lines(frame, area, lines);
}

fn render_add_node_modal(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    modal: &crate::config_ui::AddNodeModalState,
) {
    let Some(popup) = ui::centered_popup(area, 64, 18) else {
        return;
    };
    let theme = &state.theme;
    let truecolor = state.truecolor;
    frame.render_widget(Clear, popup);
    let block = ui::panel(&Skin::new(theme, truecolor), "Add Node (SSH Suggestions)");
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
                    Skin::new(theme, truecolor).on_selected(s)
                } else {
                    s
                }
            };
            if let Some(item) = filtered.get(row_idx) {
                lines.push(Line::from(vec![
                    Span::styled(if is_sel { "> " } else { "  " }, apply_sel(key_style)),
                    Span::styled(format!("{} ", ui::fit(&item.host, 28)), apply_sel(fg_style)),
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

    ui::render_lines(frame, inner, lines);
}

fn render_edit_node_modal(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    form: &crate::config_ui::EditNodeFormState,
) {
    let Some(popup) = ui::centered_popup(area, 56, 13) else {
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
    let block = ui::panel(&Skin::new(theme, truecolor), title);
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

    ui::render_lines(frame, inner, lines);
}

fn render_confirm_delete_modal(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    name: &str,
    host: &str,
) {
    let Some(popup) = ui::centered_popup(area, 52, 6) else {
        return;
    };
    let theme = &state.theme;
    let truecolor = state.truecolor;
    frame.render_widget(Clear, popup);
    let block = ui::panel(&Skin::new(theme, truecolor), "Delete Node");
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
    ui::render_lines(frame, inner, lines);
}

#[cfg(test)]
mod tests {
    use super::{
        cmp_ascii_ignore_case, contains_ascii_ignore_case, decimal_digits, pid_contains,
        shorten_command_basename,
    };

    #[test]
    fn ascii_case_helpers_match_to_ascii_lowercase_semantics() {
        for (a, b) in [
            ("Nginx", "nginx"),
            ("Alpha", "beta"),
            ("Zebra", "apple"),
            ("foo_1", "FOO_2"),
            ("café", "CAFÉ"),
        ] {
            assert_eq!(
                cmp_ascii_ignore_case(a, b),
                a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())
            );
        }
        assert!(contains_ascii_ignore_case("systemd-Journald", "journal"));
        assert!(!contains_ascii_ignore_case("abc", "abcd"));
        assert!(contains_ascii_ignore_case("anything", ""));
        assert!(pid_contains(12345, "234"));
        assert!(!pid_contains(12345, "99"));
        assert!(!pid_contains(12345, "12a"));
    }

    #[test]
    fn decimal_digits_and_basename_helpers_handle_edge_cases() {
        assert_eq!(decimal_digits(0), 1);
        assert_eq!(decimal_digits(1), 1);
        assert_eq!(decimal_digits(999_999), 6);
        assert_eq!(decimal_digits(3_859_490), 7);

        assert_eq!(
            shorten_command_basename(
                "/usr/lib/jvm/java-25-openjdk-amd64/bin/java -Xmx8192M -jar server.jar"
            ),
            "java -Xmx8192M -jar server.jar"
        );
        assert_eq!(
            shorten_command_basename("/usr/bin/ceph-osd -n osd.0"),
            "ceph-osd -n osd.0"
        );
        assert_eq!(
            shorten_command_basename("/usr/lib/systemd/systemd-journald"),
            "systemd-journald"
        );
        assert_eq!(shorten_command_basename("[kworker/0:1]"), "[kworker/0:1]");
        assert_eq!(
            shorten_command_basename("python3 /srv/app/worker.py"),
            "python3 /srv/app/worker.py"
        );
        assert_eq!(shorten_command_basename(""), "");
    }
}
