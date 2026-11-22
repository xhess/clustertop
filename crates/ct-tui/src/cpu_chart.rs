//! Custom 2×4 braille stacked-area and normalized-per-node CPU chart widget.

use std::collections::VecDeque;

use ct_proto::NodeSample;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

use crate::app::CpuViewMode;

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

/// Custom ratatui [`Widget`] rendering a 2×4 braille CPU chart.
///
/// Supports two modes:
/// - [`CpuViewMode::StackedCores`]: stacks nodes in config order up to `Σ cores`,
///   coloring each 2×4 braille cell by the node covering the most dots in that cell,
///   with a minimum 1-dot height for non-zero series.
/// - [`CpuViewMode::NormalizedPerNode`]: renders one `0..=100%` horizontal stripe per node.
#[derive(Debug, Clone)]
pub struct CpuChartWidget<'a> {
    /// Ordered node series (stacking bottom-to-top in `StackedCores` mode).
    pub series: Vec<CpuSeries<'a>>,
    /// Active chart mode.
    pub mode: CpuViewMode,
    /// Sum of cores across all nodes (Y-axis max in `StackedCores` mode).
    pub total_cores: usize,
    /// Style for Y-axis labels.
    pub axis_style: Style,
    /// Background style applied to empty cells.
    pub bg_style: Style,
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
        let top_label = format!("{total_cores}c");
        let bot_label = "0c";
        let label_w = top_label.len().max(bot_label.len());

        let (plot_area, draw_axis) = split_axis_and_plot(area, label_w, 2);

        if draw_axis {
            draw_right_aligned(buf, area.x, area.y, label_w, &top_label, self.axis_style);
            if area.height >= 3 {
                let mid_label = format!("{}c", total_cores / 2);
                draw_right_aligned(
                    buf,
                    area.x,
                    area.y + area.height / 2,
                    label_w,
                    &mid_label,
                    self.axis_style,
                );
            }
            if area.height >= 2 {
                draw_right_aligned(
                    buf,
                    area.x,
                    area.y + area.height - 1,
                    label_w,
                    bot_label,
                    self.axis_style,
                );
            }
        }

        if plot_area.width == 0 || plot_area.height == 0 {
            return;
        }

        let num_cols = usize::from(plot_area.width) * 2;
        let dot_height = usize::from(plot_area.height) * 4;
        #[allow(clippy::cast_precision_loss)]
        let total_cores_f = total_cores as f64;
        #[allow(clippy::cast_precision_loss)]
        let dot_height_f = dot_height as f64;

        // Per-column owner: `None` = empty dot, `Some(series_idx)` = owned by that node.
        let mut column_owners: Vec<Vec<Option<usize>>> = vec![vec![None; dot_height]; num_cols];

        for (col_idx, col_dots) in column_owners.iter_mut().enumerate() {
            let mut cursor = 0usize;
            for (series_idx, s) in self.series.iter().enumerate() {
                if cursor >= dot_height {
                    break;
                }
                let Some(pct) = sample_pct_at_col(s.history, num_cols, col_idx) else {
                    continue;
                };
                if pct <= 0.0 || s.cores == 0 {
                    continue;
                }
                #[allow(clippy::cast_precision_loss)]
                let used_cores = (pct / 100.0) * (s.cores as f64);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let dots = ((used_cores / total_cores_f) * dot_height_f)
                    .round()
                    .max(1.0) as usize;
                let end = (cursor + dots).min(dot_height);
                for dot in col_dots.iter_mut().take(end).skip(cursor) {
                    *dot = Some(series_idx);
                }
                cursor = end;
            }
        }

        blit_braille_cells(plot_area, buf, &column_owners, &self.series, self.bg_style);
    }

    fn render_normalized(&self, area: Rect, buf: &mut Buffer) {
        let num_stripes = self.series.len().min(usize::from(area.height));
        if num_stripes == 0 {
            return;
        }

        let max_name_len = self.series[..num_stripes]
            .iter()
            .map(|s| s.id.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(1, 10);

        let (plot_area, draw_labels) = split_axis_and_plot(area, max_name_len, 3);

        if plot_area.width == 0 {
            return;
        }

        let total_h = usize::from(area.height);
        let base_h = total_h / num_stripes;
        let rem_h = total_h % num_stripes;
        let mut y_cursor = area.y;

        for (idx, s) in self.series[..num_stripes].iter().enumerate() {
            let stripe_h_usize = base_h + usize::from(idx < rem_h);
            let stripe_h = u16::try_from(stripe_h_usize).unwrap_or(0);
            if stripe_h == 0 {
                continue;
            }

            if draw_labels {
                let label: String = s.id.chars().take(max_name_len).collect();
                draw_left_aligned(
                    buf,
                    area.x,
                    y_cursor,
                    max_name_len,
                    &label,
                    Style::default().fg(s.color),
                );
            }

            let stripe_plot = Rect::new(plot_area.x, y_cursor, plot_area.width, stripe_h);
            let num_cols = usize::from(stripe_plot.width) * 2;
            let dot_height = usize::from(stripe_plot.height) * 4;
            #[allow(clippy::cast_precision_loss)]
            let dot_height_f = dot_height as f64;

            let mut column_owners: Vec<Vec<Option<usize>>> = vec![vec![None; dot_height]; num_cols];
            for (col_idx, col_dots) in column_owners.iter_mut().enumerate() {
                let Some(pct) = sample_pct_at_col(s.history, num_cols, col_idx) else {
                    continue;
                };
                if pct <= 0.0 {
                    continue;
                }
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let dots = ((pct / 100.0) * dot_height_f).round().max(1.0) as usize;
                let end = dots.min(dot_height);
                for dot in col_dots.iter_mut().take(end) {
                    *dot = Some(idx);
                }
            }

            blit_braille_cells(
                stripe_plot,
                buf,
                &column_owners,
                &self.series,
                self.bg_style,
            );

            y_cursor = y_cursor.saturating_add(stripe_h);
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

fn sample_pct_at_col(
    history: &VecDeque<NodeSample>,
    num_cols: usize,
    col_idx: usize,
) -> Option<f64> {
    let len = history.len();
    let sample = if len >= num_cols {
        history.get(len - num_cols + col_idx)?
    } else {
        let offset = num_cols - len;
        if col_idx < offset {
            return None;
        }
        history.get(col_idx - offset)?
    };
    let cpu = sample.cpu.as_ref()?;
    if cpu.total_pct.is_nan() {
        Some(0.0)
    } else {
        Some(cpu.total_pct.clamp(0.0, 100.0))
    }
}

fn blit_braille_cells(
    plot_area: Rect,
    buf: &mut Buffer,
    column_owners: &[Vec<Option<usize>>],
    series: &[CpuSeries<'_>],
    bg_style: Style,
) {
    let dot_height = usize::from(plot_area.height) * 4;
    let mut counts = vec![0u8; series.len()];

    for cell_y in 0..plot_area.height {
        for cell_x in 0..plot_area.width {
            let mut mask = 0u8;
            counts.fill(0);

            for dx in 0..2 {
                let col_idx = usize::from(cell_x) * 2 + dx;
                let Some(col_dots) = column_owners.get(col_idx) else {
                    continue;
                };
                for dy_in_cell in 0..4 {
                    let y_from_top = usize::from(cell_y) * 4 + dy_in_cell;
                    let Some(y_from_bottom) = dot_height.checked_sub(1 + y_from_top) else {
                        continue;
                    };
                    if let Some(Some(owner)) = col_dots.get(y_from_bottom).copied() {
                        mask |= braille_bit(dx, dy_in_cell);
                        if let Some(c) = counts.get_mut(owner) {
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
                    let fg = series.get(winner).map_or(Color::Reset, |s| s.color);
                    cell.set_char(braille_char(mask)).set_style(bg_style.fg(fg));
                }
            }
        }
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

fn draw_right_aligned(buf: &mut Buffer, x: u16, y: u16, width: usize, text: &str, style: Style) {
    let chars: Vec<char> = text.chars().collect();
    let pad = width.saturating_sub(chars.len());
    for (i, ch) in chars.into_iter().take(width).enumerate() {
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
    use super::{braille_bit, braille_char};

    #[test]
    fn braille_dots_map_to_unicode_braille_patterns() {
        assert_eq!(braille_char(0), '\u{2800}');
        assert_eq!(braille_char(braille_bit(0, 0)), '⠁');
        assert_eq!(braille_char(braille_bit(0, 3)), '⡀');
        assert_eq!(braille_char(braille_bit(1, 3)), '⢀');
        assert_eq!(braille_char(0xFF), '⣿');
    }
}
