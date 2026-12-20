//! Custom 2×4 braille stacked-area and normalized-per-node CPU chart widget.

use std::collections::VecDeque;

use ct_proto::{CpuModes, NodeSample};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

use crate::ui_kit as ui;

use crate::app::CpuViewMode;
use crate::net_chart::{HistoryCursor, TimeGrid};
use crate::theme::Theme;

/// One node's time-series input for [`CpuChartWidget`].
#[derive(Debug, Clone)]
pub struct CpuSeries<'a> {
    /// Node identifier (for normalized-mode stripe labels).
    pub id: &'a str,
    /// Per-node foreground color.
    pub color: Color,
    /// Core count for this node (used to scale stacked mode).
    pub cores: usize,
    /// Ring buffer of samples, oldest first.
    pub history: &'a VecDeque<NodeSample>,
}

/// Computed 1-row-per-node layout slice for [`CpuChartWidget`] in
/// [`CpuViewMode::NormalizedPerNode`], its title, and mouse hit-testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NormalizedCpuLayout {
    /// Whether `chart_h < total_nodes` (bottom row reserved for overflow/scroll marker).
    pub overflowing: bool,
    /// Clamped index of the first visible node.
    pub scroll: usize,
    /// Number of nodes rendered in the chart area.
    pub visible: usize,
    /// Maximum valid scroll offset (`0` when all nodes fit or no node rows can be shown).
    pub max_scroll: usize,
    /// Number of hidden nodes above the visible window.
    pub above: usize,
    /// Number of hidden nodes below the visible window.
    pub below: usize,
}

impl NormalizedCpuLayout {
    /// Computes the 1-row-per-node layout for `total_nodes` within `chart_h` rows and `scroll`.
    #[must_use]
    pub fn compute(total_nodes: usize, chart_h: usize, scroll: usize) -> Self {
        if total_nodes == 0 || chart_h == 0 {
            return Self {
                overflowing: chart_h < total_nodes,
                scroll: 0,
                visible: 0,
                max_scroll: 0,
                above: 0,
                below: total_nodes,
            };
        }
        if chart_h >= total_nodes {
            Self {
                overflowing: false,
                scroll: 0,
                visible: total_nodes,
                max_scroll: 0,
                above: 0,
                below: 0,
            }
        } else {
            let visible = chart_h.saturating_sub(1);
            let max_scroll = if visible == 0 {
                0
            } else {
                total_nodes.saturating_sub(visible)
            };
            let clamped = scroll.min(max_scroll);
            let above = clamped;
            let below = total_nodes.saturating_sub(clamped.saturating_add(visible));
            Self {
                overflowing: true,
                scroll: clamped,
                visible,
                max_scroll,
                above,
                below,
            }
        }
    }
}

/// Custom ratatui [`Widget`] rendering a 2×4 braille CPU chart.
///
/// Supports two modes:
/// - [`CpuViewMode::StackedCores`]: sums node utilisation onto a fixed `0..=100%` (`Σ cores`)
///   2×4 braille area colored by vertical height using the theme's 3-stop load gradient
///   (`grad_low` → `grad_mid` → `grad_high`), with a 1-dot visibility floor for non-zero load.
/// - [`CpuViewMode::NormalizedPerNode`]: renders one `0..=100%` horizontal row per node in
///   each node's Okabe-Ito color, with an overflow/scroll marker row when `area.height < N`.
#[derive(Debug, Clone)]
pub struct CpuChartWidget<'a> {
    /// Ordered node series.
    pub series: Vec<CpuSeries<'a>>,
    /// Active chart mode.
    pub mode: CpuViewMode,
    /// Sum of cores across all nodes (Y-axis max in `StackedCores` mode).
    pub total_cores: usize,
    /// Style for Y-axis labels.
    pub axis_style: Style,
    /// Style for the overflow/scroll marker row in `NormalizedPerNode` mode.
    pub marker_style: Style,
    /// Background style applied to empty cells.
    pub bg_style: Style,
    /// Optional explicit time-bucket width (ms), falling back to sample intervals when `None`.
    pub bucket_ms: Option<u64>,
    /// Optional `(theme, truecolor)` for height-gradient coloring in `StackedCores` mode.
    /// Defaults to [`Theme::btop_default`] with `truecolor = true` when `None`.
    pub gradient: Option<(&'a Theme, bool)>,
    /// Requested vertical scroll offset (in nodes) used when `NormalizedPerNode` overflows.
    pub scroll: usize,
}

impl Widget for CpuChartWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 || self.series.is_empty() {
            return;
        }

        match self.mode {
            CpuViewMode::StackedCores => self.render_stacked(area, buf),
            CpuViewMode::NormalizedPerNode => self.render_normalized(area, buf),
        }
    }
}

impl CpuChartWidget<'_> {
    fn render_stacked(&self, area: Rect, buf: &mut Buffer) {
        let total_cores = self.total_cores.max(1);
        // Axis spans the summed capacity of all nodes: 100% = every core busy.
        let top_label = ui::pct0(100.0);
        let bot_label = ui::pct0(0.0);
        let label_w = top_label.len().max(bot_label.len());

        let (plot_area, draw_axis) = split_axis_and_plot(area, label_w, 2);

        if draw_axis {
            draw_pct_axis(buf, area, label_w, self.axis_style);
        }

        if plot_area.width == 0 || plot_area.height == 0 {
            return;
        }

        let num_cols = usize::from(plot_area.width) * 2;
        let dot_height = usize::from(plot_area.height) * 4;
        #[allow(clippy::cast_precision_loss)]
        let total_cores_f = total_cores as f64;

        let mut col_dots = vec![0usize; num_cols];

        if let Some(time_grid) =
            TimeGrid::new(self.series.iter().map(|s| s.history), self.bucket_ms)
        {
            let mut cursors: Vec<HistoryCursor<'_>> = self
                .series
                .iter()
                .map(|s| HistoryCursor::new(s.history))
                .collect();
            for col_idx in (0..num_cols).rev() {
                let age = (num_cols - 1 - col_idx) as u64;
                let Some(end) = time_grid.end_ms(age) else {
                    break;
                };
                let samples =
                    self.series
                        .iter()
                        .zip(cursors.iter_mut())
                        .filter_map(|(s, h_cursor)| {
                            let pct = h_cursor
                                .sample_at(end, time_grid.bucket_ms)
                                .and_then(cpu_pct)?;
                            Some((s.cores, pct))
                        });
                col_dots[col_idx] = sum_column_dots(samples, total_cores_f, dot_height);
            }
        } else {
            for (col_idx, slot) in col_dots.iter_mut().enumerate() {
                let samples = self.series.iter().filter_map(|s| {
                    let pct = sample_pct_at_col(s.history, num_cols, col_idx)?;
                    Some((s.cores, pct))
                });
                *slot = sum_column_dots(samples, total_cores_f, dot_height);
            }
        }

        let default_theme = Theme::btop_default();
        let (theme, truecolor) = self.gradient.unwrap_or((&default_theme, true));
        blit_gradient_braille_cells(
            plot_area,
            buf,
            &col_dots,
            dot_height,
            theme,
            truecolor,
            self.bg_style,
        );
    }

    fn render_normalized(&self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 || self.series.is_empty() {
            return;
        }

        let layout =
            NormalizedCpuLayout::compute(self.series.len(), usize::from(area.height), self.scroll);
        // Compute label width and time grid across all nodes so scrolling never shifts axes.
        let max_name_len = self
            .series
            .iter()
            .map(|s| s.id.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(1, 10);

        let (plot_area, draw_labels) = split_axis_and_plot(area, max_name_len, 3);
        let end = layout
            .scroll
            .saturating_add(layout.visible)
            .min(self.series.len());
        let visible_series = &self.series[layout.scroll..end];

        if plot_area.width > 0 && layout.visible > 0 {
            let mut col_dots: Vec<usize> = Vec::new();
            let time_grid = TimeGrid::new(self.series.iter().map(|s| s.history), self.bucket_ms);
            let num_cols = usize::from(plot_area.width) * 2;
            let dot_height = 4usize;

            for (idx, s) in visible_series.iter().enumerate() {
                let y = area
                    .y
                    .saturating_add(u16::try_from(idx).unwrap_or(u16::MAX));

                if draw_labels {
                    let label = ui::ellipsize(s.id, max_name_len);
                    draw_left_aligned(
                        buf,
                        area.x,
                        y,
                        max_name_len,
                        &label,
                        Style::default().fg(s.color),
                    );
                }

                fill_normalized_col_dots(s.history, time_grid, num_cols, dot_height, &mut col_dots);
                blit_normalized_row(
                    plot_area.x,
                    y,
                    plot_area.width,
                    buf,
                    &col_dots,
                    s.color,
                    self.bg_style,
                );
            }
        }

        if layout.overflowing {
            let marker_y = area.y.saturating_add(area.height.saturating_sub(1));
            let marker = ui::ellipsize(
                &ui::overflow_marker(layout.above, layout.below),
                usize::from(area.width),
            );
            clear_row(buf, area.x, marker_y, area.width, self.bg_style);
            for (i, ch) in marker.chars().enumerate() {
                let cx = area.x.saturating_add(u16::try_from(i).unwrap_or(0));
                if let Some(cell) = buf.cell_mut((cx, marker_y)) {
                    cell.set_char(ch).set_style(self.marker_style);
                }
            }
            return;
        }

        // Clear any spare rows below the last node stripe so stale contents never linger.
        let spare_start = area
            .y
            .saturating_add(u16::try_from(layout.visible).unwrap_or(area.height));
        for y in spare_start..area.y.saturating_add(area.height) {
            clear_row(buf, area.x, y, area.width, self.bg_style);
        }
    }
}

fn clear_row(buf: &mut Buffer, x0: u16, y: u16, width: u16, style: Style) {
    for x in x0..x0.saturating_add(width) {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_char(' ').set_style(style);
        }
    }
}

fn blit_normalized_row(
    x0: u16,
    y: u16,
    width: u16,
    buf: &mut Buffer,
    col_dots: &[usize],
    color: Color,
    bg_style: Style,
) {
    const DOT_HEIGHT: usize = 4;
    for cell_x in 0..width {
        let mut mask = 0u8;
        for dx in 0..2 {
            let dots = col_dots[usize::from(cell_x) * 2 + dx];
            for dy_in_cell in 0..DOT_HEIGHT {
                if let Some(y_from_bottom) = DOT_HEIGHT.checked_sub(1 + dy_in_cell) {
                    if y_from_bottom < dots {
                        mask |= braille_bit(dx, dy_in_cell);
                    }
                }
            }
        }
        if let Some(cell) = buf.cell_mut((x0 + cell_x, y)) {
            if mask == 0 {
                cell.set_char(' ').set_style(bg_style);
            } else {
                cell.set_char(braille_char(mask))
                    .set_style(bg_style.fg(color));
            }
        }
    }
}

fn fill_normalized_col_dots(
    history: &VecDeque<NodeSample>,
    time_grid: Option<TimeGrid>,
    num_cols: usize,
    dot_height: usize,
    col_dots: &mut Vec<usize>,
) {
    #[allow(clippy::cast_precision_loss)]
    let dot_height_f = dot_height as f64;
    let pct_to_dots = |pct: f64| -> usize {
        if pct <= 0.0 {
            return 0;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let dots = ((pct / 100.0) * dot_height_f).round().max(1.0) as usize;
        dots.min(dot_height)
    };

    col_dots.clear();
    col_dots.resize(num_cols, 0);
    if let Some(grid) = time_grid {
        let mut h_cursor = HistoryCursor::new(history);
        for col_idx in (0..num_cols).rev() {
            let age = (num_cols - 1 - col_idx) as u64;
            let Some(end) = grid.end_ms(age) else {
                break;
            };
            if let Some(pct) = h_cursor.sample_at(end, grid.bucket_ms).and_then(cpu_pct) {
                col_dots[col_idx] = pct_to_dots(pct);
            }
        }
    } else {
        for (col_idx, slot) in col_dots.iter_mut().enumerate() {
            if let Some(pct) = sample_pct_at_col(history, num_cols, col_idx) {
                *slot = pct_to_dots(pct);
            }
        }
    }
}

/// Sums node CPU utilisation in one column into a dot height in `0..=dot_height`, with a
/// 1-dot visibility floor for any non-zero load.
fn sum_column_dots(
    samples: impl IntoIterator<Item = (usize, f64)>,
    total_cores_f: f64,
    dot_height: usize,
) -> usize {
    if dot_height == 0 || total_cores_f <= 0.0 {
        return 0;
    }
    let mut used_cores = 0.0f64;
    for (cores, pct) in samples {
        if pct > 0.0 && cores > 0 {
            #[allow(clippy::cast_precision_loss)]
            let c = cores as f64;
            used_cores += (pct / 100.0) * c;
        }
    }
    if used_cores <= 0.0 {
        return 0;
    }
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let dots = ((used_cores / total_cores_f) * (dot_height as f64))
        .round()
        .max(1.0) as usize;
    dots.min(dot_height)
}

/// Blits a single-series column dot-height vector as 2×4 braille cells colored by row height
/// using the theme's 3-stop load gradient (`0%` at bottom row → `100%` at top row).
fn blit_gradient_braille_cells(
    plot_area: Rect,
    buf: &mut Buffer,
    col_dots: &[usize],
    dot_height: usize,
    theme: &Theme,
    truecolor: bool,
    bg_style: Style,
) {
    for cell_y in 0..plot_area.height {
        let row_pct = if plot_area.height <= 1 {
            0.0
        } else {
            let from_bottom = f64::from(plot_area.height - 1 - cell_y);
            let denom = f64::from(plot_area.height - 1);
            (from_bottom / denom) * 100.0
        };
        let row_fg = theme.gradient_color(row_pct, truecolor);

        for cell_x in 0..plot_area.width {
            let mut mask = 0u8;
            for dx in 0..2 {
                let dots = col_dots
                    .get(usize::from(cell_x) * 2 + dx)
                    .copied()
                    .unwrap_or(0);
                for dy_in_cell in 0..4 {
                    let y_from_top = usize::from(cell_y) * 4 + dy_in_cell;
                    if let Some(y_from_bottom) = dot_height.checked_sub(1 + y_from_top) {
                        if y_from_bottom < dots {
                            mask |= braille_bit(dx, dy_in_cell);
                        }
                    }
                }
            }
            let bx = plot_area.x + cell_x;
            let by = plot_area.y + cell_y;
            if let Some(cell) = buf.cell_mut((bx, by)) {
                if mask == 0 {
                    cell.set_char(' ').set_style(bg_style);
                } else {
                    cell.set_char(braille_char(mask))
                        .set_style(bg_style.fg(row_fg));
                }
            }
        }
    }
}

/// Computes the widest possible braille plot width (in terminal cells) for a given `terminal_width`.
///
/// Used so `TuiState` ring-buffer capacity tracks `chart_width * 2` on resize.
#[must_use]
pub fn estimate_chart_width(terminal_width: u16) -> u16 {
    // Outer CPU block has 2 border cells; reserving the full inner width ensures
    // samples are never truncated even when the Y-axis is narrow or hidden.
    terminal_width.saturating_sub(2).max(1)
}

fn split_axis_and_plot(area: Rect, label_w: usize, min_plot_w: usize) -> (Rect, bool) {
    if usize::from(area.width) > label_w + min_plot_w {
        let axis_w = u16::try_from(label_w + 1).unwrap_or(area.width);
        (
            Rect::new(
                area.x + axis_w,
                area.y,
                area.width.saturating_sub(axis_w),
                area.height,
            ),
            true,
        )
    } else {
        (area, false)
    }
}

fn cpu_pct(sample: &NodeSample) -> Option<f64> {
    let cpu = sample.cpu.as_ref()?;
    if cpu.total_pct.is_nan() {
        Some(0.0)
    } else {
        Some(cpu.total_pct.clamp(0.0, 100.0))
    }
}

/// Builds `[series][column]` CPU percentages for the stacked chart.
///
/// When samples carry timestamps, columns are equal time buckets shared by all nodes
/// (newest at the right edge). Each node uses sample-and-hold, and is empty where its
/// newest sample is stale. Without timestamps it falls back to index alignment.
#[cfg_attr(not(test), allow(dead_code))]
fn aligned_pct_columns(
    series: &[CpuSeries<'_>],
    num_cols: usize,
    bucket_ms: Option<u64>,
) -> Vec<Vec<Option<f64>>> {
    let Some(grid) = TimeGrid::new(series.iter().map(|s| s.history), bucket_ms) else {
        return series
            .iter()
            .map(|s| {
                (0..num_cols)
                    .map(|c| sample_pct_at_col(s.history, num_cols, c))
                    .collect()
            })
            .collect();
    };
    let mut out = vec![vec![None; num_cols]; series.len()];
    let mut cursors: Vec<HistoryCursor<'_>> = series
        .iter()
        .map(|s| HistoryCursor::new(s.history))
        .collect();
    for col in (0..num_cols).rev() {
        let age = (num_cols - 1 - col) as u64;
        let Some(end) = grid.end_ms(age) else {
            break;
        };
        for (row, h_cursor) in out.iter_mut().zip(cursors.iter_mut()) {
            row[col] = h_cursor.sample_at(end, grid.bucket_ms).and_then(cpu_pct);
        }
    }
    out
}

/// Index-aligned sample for column `col_idx` (newest at the right edge), for histories
/// without timestamps.
fn sample_at_col(
    history: &VecDeque<NodeSample>,
    num_cols: usize,
    col_idx: usize,
) -> Option<&NodeSample> {
    let len = history.len();
    if len >= num_cols {
        history.get(len - num_cols + col_idx)
    } else {
        let offset = num_cols - len;
        if col_idx < offset {
            return None;
        }
        history.get(col_idx - offset)
    }
}

fn sample_pct_at_col(
    history: &VecDeque<NodeSample>,
    num_cols: usize,
    col_idx: usize,
) -> Option<f64> {
    sample_at_col(history, num_cols, col_idx).and_then(cpu_pct)
}

fn blit_braille_cells(
    plot_area: Rect,
    buf: &mut Buffer,
    grid: &[Option<u16>],
    dot_height: usize,
    colors: &[Color],
    bg_style: Style,
) {
    let mut counts = vec![0u8; colors.len()];

    for cell_y in 0..plot_area.height {
        for cell_x in 0..plot_area.width {
            let mut mask = 0u8;
            counts.fill(0);

            for dx in 0..2 {
                let col_idx = usize::from(cell_x) * 2 + dx;
                let start = col_idx * dot_height;
                let Some(col_dots) = grid.get(start..start + dot_height) else {
                    continue;
                };
                for dy_in_cell in 0..4 {
                    let y_from_top = usize::from(cell_y) * 4 + dy_in_cell;
                    let Some(y_from_bottom) = dot_height.checked_sub(1 + y_from_top) else {
                        continue;
                    };
                    if let Some(Some(owner)) = col_dots.get(y_from_bottom).copied() {
                        mask |= braille_bit(dx, dy_in_cell);
                        if let Some(c) = counts.get_mut(usize::from(owner)) {
                            *c = c.saturating_add(1);
                        }
                    }
                }
            }

            let bx = plot_area.x + cell_x;
            let by = plot_area.y + cell_y;
            if let Some(cell) = buf.cell_mut((bx, by)) {
                if mask == 0 {
                    cell.set_char(' ').set_style(bg_style);
                } else {
                    let winner = counts
                        .iter()
                        .enumerate()
                        .max_by_key(|&(_, count)| *count)
                        .map_or(0, |(idx, _)| idx);
                    let fg = colors.get(winner).copied().unwrap_or(Color::Reset);
                    cell.set_char(braille_char(mask)).set_style(bg_style.fg(fg));
                }
            }
        }
    }
}

/// Per-mode share of one chart column, in `0.0..=100.0` per mode (see [`CpuModes::values`]).
type ModeColumn = Option<[f64; CpuModes::COUNT]>;

/// Builds one [`ModeColumn`] per chart column for a single node.
///
/// With timestamps the columns are the same equal time buckets as the stacked chart
/// ([`TimeGrid`]) with sample-and-hold; without them it aligns by index.
fn mode_columns(
    history: &VecDeque<NodeSample>,
    num_cols: usize,
    bucket_ms: Option<u64>,
) -> Vec<ModeColumn> {
    let modes_of = |s: &NodeSample| {
        s.cpu.as_ref().map(|c| {
            c.resolved_modes().0.values().map(|v| {
                if v.is_finite() {
                    v.clamp(0.0, 100.0)
                } else {
                    0.0
                }
            })
        })
    };
    let Some(grid) = TimeGrid::new([history], bucket_ms) else {
        return (0..num_cols)
            .map(|c| sample_at_col(history, num_cols, c).and_then(modes_of))
            .collect();
    };
    let mut out = vec![None; num_cols];
    let mut cursor = HistoryCursor::new(history);
    for col in (0..num_cols).rev() {
        let age = (num_cols - 1 - col) as u64;
        let Some(end) = grid.end_ms(age) else {
            break;
        };
        out[col] = cursor.sample_at(end, grid.bucket_ms).and_then(modes_of);
    }
    out
}

/// Dots per mode for one column of `height` dots, in stacking order.
///
/// The cumulative boundaries (not the single modes) are rounded to whole dots, so the stack is
/// exactly `round(sum / 100 * height)` dots tall and a tiny mode gets a dot only when it moves a
/// boundary across a dot edge.
fn stack_dots(modes: &[f64; CpuModes::COUNT], height: usize) -> [usize; CpuModes::COUNT] {
    #[allow(clippy::cast_precision_loss)]
    let height_f = height as f64;
    let mut dots = [0usize; CpuModes::COUNT];
    let (mut cum, mut prev) = (0.0f64, 0usize);
    for (slot, pct) in dots.iter_mut().zip(modes) {
        cum = (cum + pct).min(100.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let edge = ((cum / 100.0 * height_f).round() as usize).min(height);
        *slot = edge.saturating_sub(prev);
        prev = prev.max(edge);
    }
    dots
}

/// 2x4 braille chart of one node's CPU time, stacked by mode from the bottom up
/// (`user`, `nice`, `system`, `iowait`, `irq`, `steal`) on a `0..=100%` axis.
///
/// Stack height = total + iowait: `total_pct` excludes `iowait`, so the stack covers everything
/// that is not idle. Samples from older agents without a mode breakdown are derived from
/// `user_pct`, `system_pct` and `iowait_pct` ([`ct_proto::CpuSample::resolved_modes`]).
#[derive(Debug, Clone)]
pub struct CpuModeChartWidget<'a> {
    /// Ring buffer of the node's samples, oldest first.
    pub history: &'a VecDeque<NodeSample>,
    /// One color per mode, in [`CpuModes::values`] order.
    pub colors: [Color; CpuModes::COUNT],
    /// Style for Y-axis labels.
    pub axis_style: Style,
    /// Background style applied to empty cells.
    pub bg_style: Style,
    /// Optional explicit time-bucket width (ms), falling back to sample intervals when `None`.
    pub bucket_ms: Option<u64>,
}

impl Widget for CpuModeChartWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let top_label = ui::pct0(100.0);
        let bot_label = ui::pct0(0.0);
        let label_w = top_label.len().max(bot_label.len());
        let (plot_area, draw_axis) = split_axis_and_plot(area, label_w, 2);
        if draw_axis {
            draw_pct_axis(buf, area, label_w, self.axis_style);
        }
        if plot_area.width == 0 || plot_area.height == 0 {
            return;
        }

        let num_cols = usize::from(plot_area.width) * 2;
        let dot_height = usize::from(plot_area.height) * 4;
        let mut grid: Vec<Option<u16>> = vec![None; num_cols * dot_height];
        for (col_idx, modes) in mode_columns(self.history, num_cols, self.bucket_ms)
            .into_iter()
            .enumerate()
        {
            let Some(modes) = modes else { continue };
            let col_dots = &mut grid[col_idx * dot_height..(col_idx + 1) * dot_height];
            let mut cursor = 0usize;
            for (mode_idx, dots) in stack_dots(&modes, dot_height).into_iter().enumerate() {
                if let Ok(owner) = u16::try_from(mode_idx) {
                    let end = (cursor + dots).min(dot_height);
                    col_dots[cursor..end].fill(Some(owner));
                }
                cursor += dots;
            }
        }
        blit_braille_cells(
            plot_area,
            buf,
            &grid,
            dot_height,
            &self.colors,
            self.bg_style,
        );
    }
}

pub(crate) const fn braille_bit(dx: usize, dy_from_top: usize) -> u8 {
    match (dx, dy_from_top) {
        (0, 0) => 0x01,
        (0, 1) => 0x02,
        (0, 2) => 0x04,
        (0, 3) => 0x40,
        (1, 0) => 0x08,
        (1, 1) => 0x10,
        (1, 2) => 0x20,
        (1, 3) => 0x80,
        _ => 0,
    }
}

pub(crate) fn braille_char(mask: u8) -> char {
    char::from_u32(0x2800 + u32::from(mask)).unwrap_or(' ')
}

/// Draws the `100%` / `50%` / `0%` labels down the left edge of `area`.
fn draw_pct_axis(buf: &mut Buffer, area: Rect, label_w: usize, style: Style) {
    draw_right_aligned(buf, area.x, area.y, label_w, &ui::pct0(100.0), style);
    if area.height >= 3 {
        let y = area.y + area.height / 2;
        draw_right_aligned(buf, area.x, y, label_w, &ui::pct0(50.0), style);
    }
    if area.height >= 2 {
        let y = area.y + area.height - 1;
        draw_right_aligned(buf, area.x, y, label_w, &ui::pct0(0.0), style);
    }
}

fn draw_right_aligned(buf: &mut Buffer, x: u16, y: u16, width: usize, text: &str, style: Style) {
    let char_count = text.chars().count();
    let pad = width.saturating_sub(char_count);
    for (i, ch) in text.chars().take(width).enumerate() {
        let cx = x.saturating_add(u16::try_from(pad + i).unwrap_or(0));
        if let Some(cell) = buf.cell_mut((cx, y)) {
            cell.set_char(ch).set_style(style);
        }
    }
}

fn draw_left_aligned(buf: &mut Buffer, x: u16, y: u16, width: usize, text: &str, style: Style) {
    for (i, ch) in text.chars().take(width).enumerate() {
        let cx = x.saturating_add(u16::try_from(i).unwrap_or(0));
        if let Some(cell) = buf.cell_mut((cx, y)) {
            cell.set_char(ch).set_style(style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        aligned_pct_columns, braille_bit, braille_char, mode_columns, CpuModeChartWidget, CpuSeries,
    };
    use ct_proto::{CpuModes, CpuSample, NodeSample};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Style};
    use ratatui::widgets::Widget;
    use std::collections::VecDeque;

    fn sample(ts: u64, pct: f64) -> NodeSample {
        NodeSample {
            timestamp_ms: ts,
            uptime_secs: 1.0,
            interval_secs: 2.0,
            rebooted: false,
            cpu: Some(CpuSample {
                total_pct: pct,
                user_pct: pct,
                system_pct: 0.0,
                iowait_pct: 0.0,
                modes: CpuModes::default(),
                cores: Vec::new(),
            }),
            mem: None,
            loadavg: None,
            net: Vec::new(),
            disks: Vec::new(),
            kernel: None,
        }
    }

    #[test]
    fn stacked_columns_align_by_timestamp_not_index() {
        // node-a has samples at t=0,2,4s buckets; node-b only at t=4s bucket.
        let a: VecDeque<_> = [
            sample(2_000, 10.0),
            sample(4_000, 20.0),
            sample(6_000, 30.0),
        ]
        .into();
        let b: VecDeque<_> = [sample(6_000, 90.0)].into();
        let series = [
            CpuSeries {
                id: "node-a",
                color: Color::Red,
                cores: 1,
                history: &a,
            },
            CpuSeries {
                id: "node-b",
                color: Color::Blue,
                cores: 1,
                history: &b,
            },
        ];
        let cols = aligned_pct_columns(&series, 4, None);
        assert_eq!(cols[0], vec![None, Some(10.0), Some(20.0), Some(30.0)]);
        assert_eq!(cols[1], vec![None, None, None, Some(90.0)]);
    }

    fn mode_sample(ts: u64, modes: CpuModes) -> NodeSample {
        let mut s = sample(ts, 0.0);
        s.cpu.as_mut().expect("cpu").modes = modes;
        s
    }

    #[test]
    fn mode_columns_use_time_buckets_and_hold_samples() {
        let m = |user| CpuModes {
            user,
            ..CpuModes::default()
        };
        // Interval 2 s: 2 s buckets, a sample is held for up to two buckets, none before it.
        let h: VecDeque<_> = [mode_sample(2_000, m(10.0)), mode_sample(6_000, m(30.0))].into();
        let cols = mode_columns(&h, 4, None);
        let user: Vec<Option<f64>> = cols.iter().map(|c| c.map(|v| v[0])).collect();
        assert_eq!(user, vec![None, Some(10.0), Some(10.0), Some(30.0)]);
    }

    #[test]
    fn mode_columns_without_timestamps_align_by_index() {
        let h: VecDeque<_> = [
            mode_sample(
                0,
                CpuModes {
                    user: 5.0,
                    ..CpuModes::default()
                },
            ),
            mode_sample(
                0,
                CpuModes {
                    user: 7.0,
                    ..CpuModes::default()
                },
            ),
        ]
        .into();
        let cols = mode_columns(&h, 3, None);
        assert_eq!(cols[0], None);
        assert_eq!(cols[1].map(|v| v[0]), Some(5.0));
        assert_eq!(cols[2].map(|v| v[0]), Some(7.0));
    }

    #[test]
    fn mode_chart_stacks_modes_bottom_up_in_order() {
        let modes = CpuModes {
            user: 25.0,
            system: 25.0,
            iowait: 25.0,
            ..CpuModes::default()
        };
        let h: VecDeque<_> = [mode_sample(0, modes)].into();
        let colors = [
            Color::Red,
            Color::Green,
            Color::Blue,
            Color::Yellow,
            Color::Magenta,
            Color::Cyan,
        ];
        // 4 rows (16 dots), no axis (width <= label + 2): 25% is 4 dots = one row per mode.
        let area = Rect::new(0, 0, 4, 4);
        let mut buf = Buffer::empty(area);
        CpuModeChartWidget {
            history: &h,
            colors,
            axis_style: Style::default(),
            bg_style: Style::default(),
            bucket_ms: None,
        }
        .render(area, &mut buf);
        let fg = |y| buf[(3, y)].fg;
        assert_eq!(fg(3), Color::Red); // bottom: user
        assert_eq!(fg(2), Color::Blue); // nice is 0 so system follows user
        assert_eq!(fg(1), Color::Yellow); // then iowait
        assert_eq!(buf[(3, 0)].symbol(), " "); // idle remainder stays empty
    }

    #[test]
    fn stack_height_is_exact_and_tiny_modes_need_a_dot_boundary() {
        use super::stack_dots;
        // 16 dots: six 16.6% modes sum to 99.6% -> exactly 16 dots (naive per-mode rounding
        // gives 3 each = 18).
        let even = [16.6; CpuModes::COUNT];
        assert_eq!(stack_dots(&even, 16).iter().sum::<usize>(), 16);
        // A 0.1% mode on an empty stack does not reach a dot edge.
        let tiny = [0.0, 0.1, 50.0, 0.0, 0.0, 0.0];
        let d = stack_dots(&tiny, 16);
        assert_eq!(d[1], 0);
        assert_eq!(d.iter().sum::<usize>(), 8);
        // 0.496 + 0.016 dots crosses the 0.5 rounding edge, so the tiny mode gets the dot.
        let edge = [3.1, 0.1, 0.0, 0.0, 0.0, 0.0];
        assert_eq!(stack_dots(&edge, 16), [0, 1, 0, 0, 0, 0]);
        // Never taller than the plot.
        let over = [60.0, 0.0, 60.0, 0.0, 0.0, 0.0];
        assert_eq!(stack_dots(&over, 16).iter().sum::<usize>(), 16);
    }

    #[test]
    fn legacy_samples_without_modes_still_fill_the_chart() {
        // `sample()` has total_pct = user_pct = 40 and all-zero modes, like an older agent.
        let h: VecDeque<_> = [sample(0, 40.0)].into();
        let cols = mode_columns(&h, 1, None);
        let user = cols[0].expect("column")[0];
        assert!((user - 40.0).abs() < 1e-9, "{user}");
    }

    #[test]
    fn braille_dots_map_to_unicode_braille_patterns() {
        assert_eq!(braille_char(0), '\u{2800}');
        assert_eq!(braille_char(braille_bit(0, 0)), '⠁');
        assert_eq!(braille_char(braille_bit(0, 3)), '⡀');
        assert_eq!(braille_char(braille_bit(1, 3)), '⢀');
        assert_eq!(braille_char(0xFF), '⣿');
    }

    fn history(step_ms: u64, n: u64, interval: f64) -> VecDeque<NodeSample> {
        (0..n)
            .map(|i| {
                let mut s = sample(1_700_000_000_000 + i * step_ms, 50.0);
                s.interval_secs = interval;
                s
            })
            .collect()
    }

    #[test]
    fn one_column_per_sample_for_realistic_intervals() {
        for (step_ms, interval) in [(500, 0.5), (1_000, 1.0), (2_000, 2.0), (5_000, 5.0)] {
            let h = history(step_ms, 20, interval);
            let series = [CpuSeries {
                id: "node-a",
                color: Color::Red,
                cores: 1,
                history: &h,
            }];
            let cols = aligned_pct_columns(&series, 100, None);
            let filled = cols[0].iter().filter(|c| c.is_some()).count();
            assert_eq!(filled, 20, "step {step_ms}ms");
            assert!(cols[0][99].is_some());
        }
    }

    fn mixed_series<'a>(
        a: &'a VecDeque<NodeSample>,
        b: &'a VecDeque<NodeSample>,
    ) -> [CpuSeries<'a>; 2] {
        [
            CpuSeries {
                id: "node-a",
                color: Color::Red,
                cores: 1,
                history: a,
            },
            CpuSeries {
                id: "node-b",
                color: Color::Blue,
                cores: 1,
                history: b,
            },
        ]
    }

    fn timed(ts: u64, pct: f64, interval: f64) -> NodeSample {
        let mut s = sample(ts, pct);
        s.interval_secs = interval;
        s
    }

    const T0: u64 = 1_700_000_000_000;

    #[test]
    fn mixed_intervals_have_no_gaps_and_fast_node_keeps_resolution() {
        // node-a every 0.5s (value changes each sample), node-b every 5s with phase jitter.
        let a: VecDeque<_> = (0..60u32)
            .map(|i| timed(T0 + u64::from(i) * 500, f64::from(i), 0.5))
            .collect();
        let b: VecDeque<_> = (0..6u32)
            .map(|i| timed(T0 + 123 + u64::from(i) * 5_000, 40.0 + f64::from(i), 5.0))
            .collect();
        let cols = aligned_pct_columns(&mixed_series(&a, &b), 40, None);
        // Skip the leading columns before node-b's first sample.
        let first_b = cols[1].iter().position(Option::is_some).unwrap();
        assert!(first_b < 10);
        for c in first_b..40 {
            assert!(cols[0][c].is_some(), "node-a gap at {c}");
            assert!(cols[1][c].is_some(), "node-b gap at {c}");
        }
        // node-a changes at every column (0.5s resolution).
        for c in 1..40 {
            assert_ne!(cols[0][c], cols[0][c - 1], "node-a flat at {c}");
        }
    }

    #[test]
    fn node_that_stopped_reporting_drops_out_after_twice_its_interval() {
        // node-b (5s) stops at T0+10s; node-a (0.5s) continues for 30s.
        let a: VecDeque<_> = (0..60).map(|i| timed(T0 + i * 500, 10.0, 0.5)).collect();
        let b: VecDeque<_> = (0..3).map(|i| timed(T0 + i * 5_000, 50.0, 5.0)).collect();
        let cols = aligned_pct_columns(&mixed_series(&a, &b), 60, None);
        let last_a = T0 + 59 * 500;
        // Column for age k ends around last_a - 500*k + (bucket slack).
        let held: Vec<usize> = (0..60).filter(|&c| cols[1][c].is_some()).collect();
        let newest_held = *held.last().unwrap();
        let age_ms = (59 - newest_held) as u64 * 500;
        let last_b = T0 + 10_000;
        // Held up to 2x interval (10s) after its last sample, not beyond.
        assert!(last_a - age_ms <= last_b + 10_000 + 500);
        assert!(last_a - age_ms + 500 > last_b + 10_000 - 500);
        assert!(
            cols[1][59].is_none(),
            "stale node must be empty at the right edge"
        );
        assert!(cols[0][59].is_some());
    }

    #[test]
    fn widget_renders_braille_for_subsecond_samples() {
        use crate::app::CpuViewMode;
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::Style;
        use ratatui::widgets::Widget;
        let h = history(500, 40, 0.5);
        let series = vec![CpuSeries {
            id: "node-a",
            color: Color::Red,
            cores: 1,
            history: &h,
        }];
        let w = super::CpuChartWidget {
            series,
            mode: CpuViewMode::StackedCores,
            total_cores: 1,
            axis_style: Style::default(),
            marker_style: Style::default(),
            bg_style: Style::default(),
            bucket_ms: None,
            gradient: None,
            scroll: 0,
        };
        let area = Rect::new(0, 0, 60, 6);
        let mut buf = Buffer::empty(area);
        w.render(area, &mut buf);
        let nonempty = (0..area.width)
            .filter(|&x| {
                (0..area.height).any(|y| {
                    buf[(x, y)]
                        .symbol()
                        .chars()
                        .any(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
                })
            })
            .count();
        assert!(nonempty >= 18, "only {nonempty} non-empty columns");
    }

    #[test]
    fn stacked_cores_uses_height_gradient_and_stack_floor() {
        use super::{sum_column_dots, CpuChartWidget};
        use crate::app::CpuViewMode;
        use crate::theme::Theme;

        // 7 idle nodes at 1% CPU on a 10-row (40-dot) chart must not inflate to 7 dots:
        // sum = 0.32 / 32 * 40 = 0.4 -> rounds to 0, visibility floor gives 1 dot.
        let idle_samples = [
            (4, 1.0),
            (4, 1.0),
            (8, 1.0),
            (4, 1.0),
            (4, 1.0),
            (4, 1.0),
            (4, 1.0),
        ];
        assert_eq!(sum_column_dots(idle_samples, 32.0, 40), 1);

        // Multiple nodes summing to 50% of total cores fill exactly round(0.5 * 40) = 20 dots.
        let half_samples = [(4, 50.0), (4, 50.0), (4, 50.0), (4, 50.0)];
        assert_eq!(sum_column_dots(half_samples, 16.0, 40), 20);

        // End-to-end widget rendering: bottom row uses theme's low gradient stop (0%)
        // and top row uses theme's high gradient stop (100%) when at 100% load.
        let theme = Theme::btop_default();
        let h_full: VecDeque<NodeSample> = [sample(2_000, 100.0), sample(4_000, 100.0)].into();
        let series = vec![CpuSeries {
            id: "node-a",
            color: Color::Red,
            cores: 4,
            history: &h_full,
        }];
        let area = Rect::new(0, 0, 12, 6);
        let mut buf = Buffer::empty(area);
        CpuChartWidget {
            series,
            mode: CpuViewMode::StackedCores,
            total_cores: 4,
            axis_style: Style::default(),
            marker_style: Style::default(),
            bg_style: Style::default(),
            bucket_ms: Some(2_000),
            gradient: Some((&theme, true)),
            scroll: 0,
        }
        .render(area, &mut buf);
        assert_eq!(buf[(11, 5)].fg, theme.gradient_color(0.0, true));
        assert_eq!(buf[(11, 0)].fg, theme.gradient_color(100.0, true));
        assert_ne!(buf[(11, 5)].fg, buf[(11, 0)].fg);
    }

    #[test]
    fn cpu_past_columns_immutable_under_interval_jitter_and_boundary_skew() {
        let jitters = [1.97, 1.99, 2.01, 2.03];
        let mut a = VecDeque::new();
        let mut b = VecDeque::new();
        for k in 1..=8u16 {
            let k_idx = usize::from(k);
            let k_ms = u64::from(k) * 2_000;
            let j_a = jitters[k_idx % jitters.len()];
            let j_b = jitters[(k_idx + 1) % jitters.len()];
            a.push_back(timed(T0 + k_ms - 15, f64::from(k * 5), j_a));
            b.push_back(timed(T0 + k_ms + 25, f64::from(k * 7), j_b));
        }

        let prev = aligned_pct_columns(&mixed_series(&a, &b), 10, Some(2_000));
        // Both nodes' tick 1..=8 land in the same buckets without overwriting k - 1.
        assert_eq!(prev[0][2], Some(5.0));
        assert_eq!(prev[1][2], Some(7.0));
        assert_eq!(prev[0][3], Some(10.0));
        assert_eq!(prev[1][3], Some(14.0));

        // Append tick 9 with jitter; every past column must remain strictly identical.
        a.push_back(timed(T0 + 9 * 2_000 - 11, 45.0, 2.03));
        b.push_back(timed(T0 + 9 * 2_000 + 19, 63.0, 1.97));
        let next = aligned_pct_columns(&mixed_series(&a, &b), 10, Some(2_000));

        assert_eq!(prev[0][1..], next[0][..9]);
        assert_eq!(prev[1][1..], next[1][..9]);
    }

    #[test]
    fn render_normalized_aligns_stripes_by_timestamp_not_index() {
        use super::CpuChartWidget;
        use crate::app::CpuViewMode;
        use ratatui::style::Style;
        use ratatui::widgets::Widget;

        // node-a reports through T0+8000; node-b only reported at T0+2000 (stale at both sub-columns of rightmost cell).
        let a: VecDeque<_> = [
            timed(T0 + 2_000, 50.0, 2.0),
            timed(T0 + 4_000, 50.0, 2.0),
            timed(T0 + 6_000, 50.0, 2.0),
            timed(T0 + 8_000, 50.0, 2.0),
        ]
        .into();
        let b: VecDeque<_> = [timed(T0 + 2_000, 50.0, 2.0)].into();

        let area = Rect::new(0, 0, 14, 2);
        let mut buf = Buffer::empty(area);
        CpuChartWidget {
            series: mixed_series(&a, &b).to_vec(),
            mode: CpuViewMode::NormalizedPerNode,
            total_cores: 2,
            axis_style: Style::default(),
            marker_style: Style::default(),
            bg_style: Style::default(),
            bucket_ms: Some(2_000),
            gradient: None,
            scroll: 0,
        }
        .render(area, &mut buf);

        // Rightmost cell: row 0 (node-a) is active, row 1 (node-b) is stale/empty.
        assert_ne!(buf[(area.width - 1, 0)].symbol(), " ");
        assert_eq!(buf[(area.width - 1, 1)].symbol(), " ");
    }

    #[test]
    fn render_normalized_uses_one_row_per_node_and_clears_spare_rows() {
        use super::{CpuChartWidget, CpuSeries};
        use crate::app::CpuViewMode;
        use ratatui::style::{Color, Style};
        use ratatui::widgets::Widget;

        let make_hist = |pct: f64| -> VecDeque<_> { [timed(T0 + 2_000, pct, 2.0)].into() };
        let h_a = make_hist(80.0);
        let h_b = make_hist(60.0);
        let h_c = make_hist(40.0);
        let series = vec![
            CpuSeries {
                id: "node-a",
                color: Color::Red,
                cores: 4,
                history: &h_a,
            },
            CpuSeries {
                id: "node-b",
                color: Color::Green,
                cores: 4,
                history: &h_b,
            },
            CpuSeries {
                id: "node-c",
                color: Color::Blue,
                cores: 4,
                history: &h_c,
            },
        ];
        let bg_style = Style::default().bg(Color::Black);
        let row_str = |buf: &Buffer, y: u16, w: u16| -> String {
            (0..w).map(|x| buf[(x, y)].symbol()).collect()
        };
        let render_norm = |buf: &mut Buffer, area: Rect, scroll: usize| {
            CpuChartWidget {
                series: series.clone(),
                mode: CpuViewMode::NormalizedPerNode,
                total_cores: 12,
                axis_style: Style::default(),
                marker_style: Style::default().fg(Color::DarkGray),
                bg_style,
                bucket_ms: Some(2_000),
                gradient: None,
                scroll,
            }
            .render(area, buf);
        };

        // 1. area.height > series.len() (5 rows for 3 nodes): exactly 1 row each, spare rows cleared.
        let taller = Rect::new(0, 0, 16, 5);
        let mut buf = Buffer::empty(taller);
        for y in 0..taller.height {
            for x in 0..taller.width {
                buf[(x, y)].set_char('X').set_style(Style::default());
            }
        }
        render_norm(&mut buf, taller, 9);
        assert!(row_str(&buf, 0, taller.width).starts_with("node-a"));
        assert!(row_str(&buf, 1, taller.width).starts_with("node-b"));
        assert!(row_str(&buf, 2, taller.width).starts_with("node-c"));
        for y in 3..5 {
            for x in 0..taller.width {
                assert_eq!(buf[(x, y)].symbol(), " ");
                assert_eq!(buf[(x, y)].bg, Color::Black);
            }
        }

        // 2. area.height == series.len() (3 rows for 3 nodes).
        let exact = Rect::new(0, 0, 16, 3);
        let mut buf = Buffer::empty(exact);
        render_norm(&mut buf, exact, 0);
        assert!(row_str(&buf, 0, exact.width).starts_with("node-a"));
        assert!(row_str(&buf, 1, exact.width).starts_with("node-b"));
        assert!(row_str(&buf, 2, exact.width).starts_with("node-c"));

        // 3. area.height < series.len() (2 rows for 3 nodes): 1 visible node + overflow marker row.
        let shorter = Rect::new(0, 0, 24, 2);
        let mut buf = Buffer::empty(shorter);
        render_norm(&mut buf, shorter, 0);
        assert!(row_str(&buf, 0, shorter.width).starts_with("node-a"));
        assert!(row_str(&buf, 1, shorter.width).starts_with("… +2 more"));

        // 4. Zero and narrow dimensions must not panic; height 1 shows marker only.
        for (w, h) in [(0, 0), (0, 3), (3, 0), (4, 3), (16, 1)] {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            render_norm(&mut buf, area, 0);
            if (w, h) == (16, 1) {
                assert!(row_str(&buf, 0, w).starts_with("… +3 more"));
            }
        }
    }

    #[test]
    fn normalized_cpu_layout_modes_and_clamping() {
        use super::NormalizedCpuLayout;

        let fit = NormalizedCpuLayout::compute(3, 5, 9);
        assert!(!fit.overflowing);
        assert_eq!((fit.scroll, fit.visible, fit.max_scroll), (0, 3, 0));

        let exact = NormalizedCpuLayout::compute(3, 3, 2);
        assert!(!exact.overflowing);
        assert_eq!((exact.scroll, exact.visible, exact.max_scroll), (0, 3, 0));

        let top = NormalizedCpuLayout::compute(5, 4, 0);
        assert!(top.overflowing);
        assert_eq!(
            (
                top.scroll,
                top.visible,
                top.max_scroll,
                top.above,
                top.below
            ),
            (0, 3, 2, 0, 2)
        );
        let mid = NormalizedCpuLayout::compute(5, 4, 1);
        assert_eq!((mid.scroll, mid.above, mid.below), (1, 1, 1));
        let bot = NormalizedCpuLayout::compute(5, 4, 99);
        assert_eq!((bot.scroll, bot.above, bot.below), (2, 2, 0));

        for h in [0, 1] {
            let l = NormalizedCpuLayout::compute(5, h, 3);
            assert_eq!(
                (
                    l.overflowing,
                    l.scroll,
                    l.visible,
                    l.max_scroll,
                    l.above,
                    l.below
                ),
                (true, 0, 0, 0, 0, 5)
            );
        }
    }

    #[test]
    fn normalized_cpu_scroll_keeps_axes_stable() {
        use super::{CpuChartWidget, CpuSeries};
        use crate::app::CpuViewMode;
        use ratatui::style::{Color, Style};
        use ratatui::widgets::Widget;

        let h_long: VecDeque<_> = [timed(T0 + 8_000, 50.0, 2.0)].into();
        let h_old: VecDeque<_> = [timed(T0 + 2_000, 50.0, 2.0)].into();
        let series = vec![
            CpuSeries {
                id: "node-long",
                color: Color::Red,
                cores: 1,
                history: &h_long,
            },
            CpuSeries {
                id: "n2",
                color: Color::Green,
                cores: 1,
                history: &h_old,
            },
            CpuSeries {
                id: "n3",
                color: Color::Blue,
                cores: 1,
                history: &h_old,
            },
            CpuSeries {
                id: "n4",
                color: Color::Yellow,
                cores: 1,
                history: &h_old,
            },
        ];
        let row_str = |buf: &Buffer, y: u16, w: u16| -> String {
            (0..w).map(|x| buf[(x, y)].symbol()).collect()
        };
        let render_at = |scroll: usize| {
            let area = Rect::new(0, 0, 24, 3);
            let mut buf = Buffer::empty(area);
            CpuChartWidget {
                series: series.clone(),
                mode: CpuViewMode::NormalizedPerNode,
                total_cores: 4,
                axis_style: Style::default(),
                marker_style: Style::default().fg(Color::DarkGray),
                bg_style: Style::default(),
                bucket_ms: Some(2_000),
                gradient: None,
                scroll,
            }
            .render(area, &mut buf);
            buf
        };
        let b0 = render_at(0);
        let b1 = render_at(1);
        assert_eq!(row_str(&b0, 1, 24), row_str(&b1, 0, 24));
        assert_eq!(b1[(23, 0)].symbol(), " ");
        assert!(row_str(&b0, 2, 24).starts_with("… +2 more"));
        assert!(row_str(&b1, 2, 24).starts_with("… ↑1 above · +1 more"));
    }
}
