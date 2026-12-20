//! Custom mirrored RX/TX 2×4 braille network throughput graph widget.

use std::collections::VecDeque;

use ct_proto::NodeSample;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

use crate::ui_kit as ui;

use crate::cpu_chart::{braille_bit, braille_char};

/// Fallback time bucket size (ms) when no sample reports a usable interval.
pub(crate) const DEFAULT_BUCKET_MS: u64 = 1000;
/// Lower and upper clamp (ms) for the derived bucket size.
pub(crate) const MIN_BUCKET_MS: u64 = 100;
pub(crate) const MAX_BUCKET_MS: u64 = 10_000;
/// Upper bound on the buckets scanned when computing peaks.
const MAX_AGG_BUCKETS: u64 = 4096;

/// Time bucket size in milliseconds used to align asynchronous node samples.
///
/// Derived from the smallest recent positive `interval_secs` among the nodes so the fastest
/// node keeps its full resolution; slower nodes are sample-and-held (see [`HistoryCursor::sample_at`]).
pub(crate) fn bucket_ms<'a>(histories: impl IntoIterator<Item = &'a VecDeque<NodeSample>>) -> u64 {
    let min_interval = histories
        .into_iter()
        .filter_map(|h| h.back())
        .map(|s| s.interval_secs)
        .filter(|i| i.is_finite() && *i > 0.0)
        .fold(f64::INFINITY, f64::min);
    if !min_interval.is_finite() {
        return DEFAULT_BUCKET_MS;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ms = (min_interval * 1000.0).round() as u64;
    ms.clamp(MIN_BUCKET_MS, MAX_BUCKET_MS)
}

/// Shared time axis for charts: equal-width buckets ending at the newest sample.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TimeGrid {
    pub bucket_ms: u64,
    latest_bucket: u64,
}

impl TimeGrid {
    /// Builds the grid, or `None` when no sample carries a timestamp.
    pub(crate) fn new<'a>(
        histories: impl IntoIterator<Item = &'a VecDeque<NodeSample>> + Clone,
        explicit_bucket_ms: Option<u64>,
    ) -> Option<Self> {
        Self::with_bounds(histories, explicit_bucket_ms).map(|(grid, _)| grid)
    }

    /// Builds the grid together with the oldest positive `timestamp_ms` in a single pass.
    pub(crate) fn with_bounds<'a>(
        histories: impl IntoIterator<Item = &'a VecDeque<NodeSample>> + Clone,
        explicit_bucket_ms: Option<u64>,
    ) -> Option<(Self, u64)> {
        let bucket_ms = explicit_bucket_ms.map_or_else(
            || bucket_ms(histories.clone()),
            |ms| ms.clamp(MIN_BUCKET_MS, MAX_BUCKET_MS),
        );
        let mut oldest = u64::MAX;
        let mut latest = 0u64;
        let mut found = false;
        for h in histories {
            for s in h {
                if s.timestamp_ms > 0 {
                    oldest = oldest.min(s.timestamp_ms);
                    latest = latest.max(s.timestamp_ms);
                    found = true;
                }
            }
        }
        if !found {
            return None;
        }
        let half = bucket_ms / 2;
        Some((
            Self {
                bucket_ms,
                latest_bucket: latest.saturating_add(half) / bucket_ms,
            },
            oldest,
        ))
    }

    /// Inclusive end time (ms) of the bucket `age` buckets before the newest one.
    pub(crate) fn end_ms(&self, age: u64) -> Option<u64> {
        let bucket = self.latest_bucket.checked_sub(age)?;
        let half = self.bucket_ms / 2;
        Some(
            bucket
                .saturating_mul(self.bucket_ms)
                .saturating_add(self.bucket_ms - 1 - half),
        )
    }
}

/// Right-to-left cursor for sample-and-hold queries across monotonically non-increasing `end_ms`.
///
/// Scanning right-to-left with a persistent cursor guarantees `O(H + Q)` total work across `Q`
/// queries instead of `O(Q * H)`, while staying identical to `history.iter().rev().find(...)`
/// even if timestamps are non-monotonic or contain `0`.
pub(crate) struct HistoryCursor<'a> {
    history: &'a VecDeque<NodeSample>,
    pos: usize,
}

impl<'a> HistoryCursor<'a> {
    pub(crate) fn new(history: &'a VecDeque<NodeSample>) -> Self {
        Self {
            history,
            pos: history.len(),
        }
    }

    /// Sample-and-hold lookup for monotonically non-increasing `end_ms`.
    pub(crate) fn sample_at(&mut self, end_ms: u64, bucket_ms: u64) -> Option<&'a NodeSample> {
        self.sample_at_indexed(end_ms, bucket_ms).map(|(_, s)| s)
    }

    /// Like [`Self::sample_at`], also returning the index in `history` for per-sample caching.
    pub(crate) fn sample_at_indexed(
        &mut self,
        end_ms: u64,
        bucket_ms: u64,
    ) -> Option<(usize, &'a NodeSample)> {
        while self.pos > 0 {
            let idx = self.pos - 1;
            let s = &self.history[idx];
            if s.timestamp_ms > 0 && s.timestamp_ms <= end_ms {
                return within_max_age(s, end_ms, bucket_ms).map(|sample| (idx, sample));
            }
            self.pos = idx;
        }
        None
    }
}

fn within_max_age(s: &NodeSample, end_ms: u64, bucket_ms: u64) -> Option<&NodeSample> {
    let own = if s.interval_secs.is_finite() && s.interval_secs > 0.0 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let ms = (s.interval_secs * 1000.0).round() as u64;
        ms
    } else {
        0
    };
    let max_age = (2 * own).max(2 * bucket_ms);
    (end_ms - s.timestamp_ms <= max_age).then_some(s)
}

/// Aggregated current and peak network throughput (bytes/sec) across visible nodes.
#[derive(Debug, Clone, Copy, Default)]
pub struct NetAggregate {
    /// Current total receive rate in bytes/sec.
    pub cur_rx: f64,
    /// Current total transmit rate in bytes/sec.
    pub cur_tx: f64,
    /// Peak total receive rate observed in the ring buffer (bytes/sec).
    pub peak_rx: f64,
    /// Peak total transmit rate observed in the ring buffer (bytes/sec).
    pub peak_tx: f64,
}

/// Computes aggregate network stats and/or per-column `(tx, rx)` rates in a single pass.
pub(crate) fn compute_net(
    histories: &[&VecDeque<NodeSample>],
    want_agg: bool,
    num_cols: usize,
    bucket_ms: Option<u64>,
) -> (NetAggregate, Vec<(f64, f64)>, f64) {
    let mut agg = NetAggregate::default();
    let mut col_rates = vec![(0.0, 0.0); num_cols];
    let mut max_rate = 1.0f64;

    if histories.is_empty() {
        return (agg, col_rates, max_rate);
    }

    if let Some((grid, oldest)) = TimeGrid::with_bounds(histories.iter().copied(), bucket_ms) {
        let span = if want_agg {
            let half = grid.bucket_ms / 2;
            let oldest_bucket = oldest.saturating_add(half) / grid.bucket_ms;
            grid.latest_bucket
                .saturating_sub(oldest_bucket)
                .min(MAX_AGG_BUCKETS)
        } else {
            0
        };
        let max_age = match (want_agg, num_cols.checked_sub(1)) {
            (true, Some(c)) => span.max(c as u64),
            (true, None) => span,
            (false, Some(c)) => c as u64,
            (false, None) => return (agg, col_rates, max_rate),
        };

        let mut cursors: Vec<HistoryCursor<'_>> =
            histories.iter().map(|h| HistoryCursor::new(h)).collect();
        let mut cached: Vec<Option<(usize, (f64, f64))>> = vec![None; histories.len()];

        for age in 0..=max_age {
            let Some(end) = grid.end_ms(age) else {
                break;
            };
            let mut rx_sum = 0.0f64;
            let mut tx_sum = 0.0f64;
            for (cursor, cache) in cursors.iter_mut().zip(cached.iter_mut()) {
                if let Some((idx, sample)) = cursor.sample_at_indexed(end, grid.bucket_ms) {
                    let (rx, tx) = match *cache {
                        Some((cached_idx, vals)) if cached_idx == idx => vals,
                        _ => {
                            let vals = sample_net_totals(sample);
                            *cache = Some((idx, vals));
                            vals
                        }
                    };
                    rx_sum += rx;
                    tx_sum += tx;
                }
            }
            if want_agg && age <= span {
                agg.peak_rx = agg.peak_rx.max(rx_sum);
                agg.peak_tx = agg.peak_tx.max(tx_sum);
                if age == 0 {
                    agg.cur_rx = rx_sum;
                    agg.cur_tx = tx_sum;
                }
            }
            if let Ok(age_usize) = usize::try_from(age) {
                if age_usize < num_cols {
                    let col_idx = num_cols - 1 - age_usize;
                    col_rates[col_idx] = (tx_sum, rx_sum);
                    max_rate = max_rate.max(rx_sum).max(tx_sum);
                }
            }
        }
        return (agg, col_rates, max_rate);
    }

    let max_len = if want_agg {
        histories.iter().map(|h| h.len()).max().unwrap_or(0)
    } else {
        0
    };
    let total_ages = max_len.max(num_cols);
    for age in 0..total_ages {
        let mut rx_sum = 0.0f64;
        let mut tx_sum = 0.0f64;
        for h in histories {
            if let Some(idx) = h.len().checked_sub(1 + age) {
                if let Some(sample) = h.get(idx) {
                    let (rx, tx) = sample_net_totals(sample);
                    rx_sum += rx;
                    tx_sum += tx;
                }
            }
        }
        if want_agg && age < max_len {
            agg.peak_rx = agg.peak_rx.max(rx_sum);
            agg.peak_tx = agg.peak_tx.max(tx_sum);
            if age == 0 {
                agg.cur_rx = rx_sum;
                agg.cur_tx = tx_sum;
            }
        }
        if age < num_cols {
            let col_idx = num_cols - 1 - age;
            col_rates[col_idx] = (tx_sum, rx_sum);
            max_rate = max_rate.max(rx_sum).max(tx_sum);
        }
    }
    (agg, col_rates, max_rate)
}

/// Computes current and peak aggregate RX/TX rates across `histories`.
#[must_use]
pub fn aggregate_net_stats(histories: &[&VecDeque<NodeSample>]) -> NetAggregate {
    compute_net(histories, true, 0, None).0
}

/// Mirrored RX/TX 2×4 braille graph widget.
///
/// Transmit (TX) grows upward in the top half and receive (RX) grows downward
/// in the bottom half from a shared horizontal center baseline.
#[derive(Debug, Clone)]
pub struct NetChartWidget<'a> {
    /// Ring buffers for the visible nodes (oldest first).
    pub histories: Vec<&'a VecDeque<NodeSample>>,
    /// Foreground color for TX-dominant cells.
    pub tx_color: Color,
    /// Foreground color for RX-dominant cells.
    pub rx_color: Color,
    /// Style for the rate axis labels (`Skin::muted`).
    pub axis_style: Style,
    /// Background style for plot cells.
    pub bg_style: Style,
    /// Optional explicit time-bucket width (ms), falling back to `bucket_ms(histories)` when `None`.
    pub bucket_ms: Option<u64>,
}

/// Splits `area` into the plot area and whether the left rate axis is drawn.
pub(crate) fn split_net_plot_area(area: Rect) -> (Rect, bool, usize) {
    let axis_w = ui::rate(0.0).len().max(ui::rate(1023.0 * 1024.0).len());
    if usize::from(area.width) > axis_w + 1 + 10 {
        let off = u16::try_from(axis_w + 1).unwrap_or(0);
        (
            Rect::new(area.x + off, area.y, area.width - off, area.height),
            true,
            axis_w,
        )
    } else {
        (area, false, axis_w)
    }
}

pub(crate) struct PreparedNetChart<'a> {
    pub plot_area: Rect,
    pub draw_axis: bool,
    pub axis_w: usize,
    pub col_rates: &'a [(f64, f64)],
    pub max_rate: f64,
    pub tx_color: Color,
    pub rx_color: Color,
    pub axis_style: Style,
    pub bg_style: Style,
}

impl Widget for PreparedNetChart<'_> {
    fn render(self, full_area: Rect, buf: &mut Buffer) {
        if self.col_rates.is_empty() || self.plot_area.width == 0 || self.plot_area.height == 0 {
            return;
        }

        let dot_height = usize::from(self.plot_area.height) * 4;
        let mid_dot = dot_height / 2;
        let tx_max_dots = mid_dot;
        let rx_max_dots = dot_height.saturating_sub(mid_dot);

        if self.draw_axis {
            let peak = ui::rate(self.max_rate);
            let zero = ui::rate(0.0);
            let rows = [
                (full_area.y, peak.as_str()),
                (full_area.y + full_area.height / 2, zero.as_str()),
                (full_area.y + full_area.height - 1, peak.as_str()),
            ];
            let last = if full_area.height >= 3 {
                3
            } else {
                full_area.height.min(2) as usize
            };
            for &(y, text) in rows.iter().take(last) {
                let pad = self.axis_w.saturating_sub(text.chars().count());
                for (i, ch) in text.chars().take(self.axis_w).enumerate() {
                    let cx = full_area.x + u16::try_from(pad + i).unwrap_or(0);
                    if let Some(cell) = buf.cell_mut((cx, y)) {
                        cell.set_char(ch).set_style(self.axis_style);
                    }
                }
            }
        }

        // Precompute scaled dot heights once per column rather than per (cell_y, col).
        let col_dots: Vec<(usize, usize)> = self
            .col_rates
            .iter()
            .map(|&(tx, rx)| {
                (
                    scaled_dots(tx, self.max_rate, tx_max_dots),
                    scaled_dots(rx, self.max_rate, rx_max_dots),
                )
            })
            .collect();

        for cell_y in 0..self.plot_area.height {
            for cell_x in 0..self.plot_area.width {
                let mut mask = 0u8;
                let mut tx_dots_in_cell = 0u8;
                let mut rx_dots_in_cell = 0u8;

                for dx in 0..2 {
                    let col_idx = usize::from(cell_x) * 2 + dx;
                    let Some(&(tx_h, rx_h)) = col_dots.get(col_idx) else {
                        continue;
                    };

                    for dy_in_cell in 0..4 {
                        let y_from_top = usize::from(cell_y) * 4 + dy_in_cell;
                        let is_tx = y_from_top < mid_dot && (mid_dot - y_from_top) <= tx_h;
                        let is_rx =
                            y_from_top >= mid_dot && (y_from_top - mid_dot) < rx_h && rx_h > 0;
                        if is_tx {
                            mask |= braille_bit(dx, dy_in_cell);
                            tx_dots_in_cell = tx_dots_in_cell.saturating_add(1);
                        } else if is_rx {
                            mask |= braille_bit(dx, dy_in_cell);
                            rx_dots_in_cell = rx_dots_in_cell.saturating_add(1);
                        }
                    }
                }

                let bx = self.plot_area.x + cell_x;
                let by = self.plot_area.y + cell_y;
                if let Some(cell) = buf.cell_mut((bx, by)) {
                    if mask == 0 {
                        cell.set_char(' ').set_style(self.bg_style);
                    } else {
                        let fg = if tx_dots_in_cell >= rx_dots_in_cell {
                            self.tx_color
                        } else {
                            self.rx_color
                        };
                        cell.set_char(braille_char(mask))
                            .set_style(self.bg_style.fg(fg));
                    }
                }
            }
        }
    }
}

impl Widget for NetChartWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 || self.histories.is_empty() {
            return;
        }

        let (plot_area, draw_axis, axis_w) = split_net_plot_area(area);
        let num_cols = usize::from(plot_area.width) * 2;
        let (_, col_rates, max_rate) =
            compute_net(&self.histories, false, num_cols, self.bucket_ms);
        PreparedNetChart {
            plot_area,
            draw_axis,
            axis_w,
            col_rates: &col_rates,
            max_rate,
            tx_color: self.tx_color,
            rx_color: self.rx_color,
            axis_style: self.axis_style,
            bg_style: self.bg_style,
        }
        .render(area, buf);
    }
}

/// One node's time-series input for [`PerNodeNetChartWidget`].
#[derive(Debug, Clone)]
pub struct NetSeries<'a> {
    /// Node identifier (for per-node stripe labels).
    pub id: &'a str,
    /// Per-node foreground color.
    pub color: Color,
    /// Ring buffer of samples, oldest first.
    pub history: &'a VecDeque<NodeSample>,
}

/// Resolved vertical layout mode for [`PerNodeNetChartWidget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerNodeNetMode {
    /// Two rows per node: upper TX (`▲`), lower RX (`▼`).
    Full,
    /// One combined (`rx + tx`) row per node because `N <= chart_h < 2 * N`.
    Compact,
    /// One combined row per visible node plus one overflow/scroll marker row (`chart_h < N`).
    Overflow,
}

/// Computed layout slice for [`PerNodeNetChartWidget`], its title, and mouse hit-testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PerNodeNetLayout {
    /// Active vertical density mode.
    pub mode: PerNodeNetMode,
    /// Rows occupied by each visible node (`2` for [`PerNodeNetMode::Full`], `1` otherwise).
    pub rows_per_node: usize,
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

impl PerNodeNetLayout {
    /// Computes the layout for `total_nodes` within `chart_h` rows and a requested `scroll`.
    #[must_use]
    pub fn compute(total_nodes: usize, chart_h: usize, scroll: usize) -> Self {
        if total_nodes == 0 || chart_h == 0 {
            return Self {
                mode: if chart_h < total_nodes {
                    PerNodeNetMode::Overflow
                } else {
                    PerNodeNetMode::Full
                },
                rows_per_node: 1,
                scroll: 0,
                visible: 0,
                max_scroll: 0,
                above: 0,
                below: total_nodes,
            };
        }
        if chart_h >= total_nodes.saturating_mul(2) {
            Self {
                mode: PerNodeNetMode::Full,
                rows_per_node: 2,
                scroll: 0,
                visible: total_nodes,
                max_scroll: 0,
                above: 0,
                below: 0,
            }
        } else if chart_h >= total_nodes {
            Self {
                mode: PerNodeNetMode::Compact,
                rows_per_node: 1,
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
                mode: PerNodeNetMode::Overflow,
                rows_per_node: 1,
                scroll: clamped,
                visible,
                max_scroll,
                above,
                below,
            }
        }
    }
}

/// Per-node 2×4 braille network chart with progressive vertical degradation.
///
/// - [`PerNodeNetMode::Full`] (`chart_h >= 2 * N`): two rows per node — upper TX (`▲`) growing
///   upward, lower RX (`▼`) growing downward from the shared baseline between them, both scaled
///   to the node's visible peak `max(tx, rx)`.
/// - [`PerNodeNetMode::Compact`] (`N <= chart_h < 2 * N`): one combined (`rx + tx`) row per node
///   scaled to its visible peak total.
/// - [`PerNodeNetMode::Overflow`] (`chart_h < N`): one combined row per visible node starting at
///   `scroll` plus an overflow/scroll status marker on the bottom row.
///
/// All nodes share one [`TimeGrid`] so they stay aligned in time across modes and scrolling.
#[derive(Debug, Clone)]
pub struct PerNodeNetChartWidget<'a> {
    /// Ordered node series, rendered top-to-bottom.
    pub series: Vec<NetSeries<'a>>,
    /// Foreground color for TX (`▲`) direction indicators.
    pub tx_color: Color,
    /// Foreground color for RX (`▼`) direction indicators.
    pub rx_color: Color,
    /// Style for the overflow/scroll marker row.
    pub marker_style: Style,
    /// Background style applied to empty cells.
    pub bg_style: Style,
    /// Optional explicit time-bucket width (ms), falling back to sample intervals when `None`.
    pub bucket_ms: Option<u64>,
    /// Requested vertical scroll offset (in nodes) used in [`PerNodeNetMode::Overflow`].
    pub scroll: usize,
}

impl PerNodeNetChartWidget<'_> {
    fn render_full(
        &self,
        area: Rect,
        buf: &mut Buffer,
        visible_series: &[NetSeries<'_>],
        max_name_len: usize,
        time_grid: Option<TimeGrid>,
    ) {
        // Full margin: "<name> ▲ " / "<pad>  ▼ " (max_name_len + 3 cols).
        // Narrow margin: "▲ " / "▼ " (2 cols).
        let (plot_area, draw_labels, arrow_col) = if usize::from(area.width) > max_name_len + 6 {
            let label_w = u16::try_from(max_name_len + 3).unwrap_or(area.width);
            (
                Rect::new(
                    area.x + label_w,
                    area.y,
                    area.width.saturating_sub(label_w),
                    area.height,
                ),
                true,
                Some(
                    area.x
                        .saturating_add(u16::try_from(max_name_len + 1).unwrap_or(0)),
                ),
            )
        } else if usize::from(area.width) > 5 {
            (
                Rect::new(
                    area.x + 2,
                    area.y,
                    area.width.saturating_sub(2),
                    area.height,
                ),
                false,
                Some(area.x),
            )
        } else {
            (area, false, None)
        };

        if plot_area.width == 0 {
            return;
        }

        let num_cols = usize::from(plot_area.width) * 2;
        let mut tx_rates: Vec<f64> = Vec::new();
        let mut rx_rates: Vec<f64> = Vec::new();

        for (idx, s) in visible_series.iter().enumerate() {
            let y_tx = area
                .y
                .saturating_add(u16::try_from(idx * 2).unwrap_or(u16::MAX));
            let y_rx = y_tx.saturating_add(1);

            if draw_labels {
                draw_label(buf, area.x, y_tx, s.id, max_name_len, s.color);
            }
            if let Some(ax) = arrow_col {
                if let Some(cell) = buf.cell_mut((ax, y_tx)) {
                    cell.set_char('▲')
                        .set_style(Style::default().fg(self.tx_color));
                }
                if let Some(cell) = buf.cell_mut((ax, y_rx)) {
                    cell.set_char('▼')
                        .set_style(Style::default().fg(self.rx_color));
                }
            }

            let max_rate =
                fill_node_tx_rx_rates(&mut tx_rates, &mut rx_rates, s.history, num_cols, time_grid);
            blit_net_stripe(
                Rect::new(plot_area.x, y_tx, plot_area.width, 1),
                buf,
                &tx_rates,
                max_rate,
                4,
                s.color,
                self.bg_style,
                false,
            );
            blit_net_stripe(
                Rect::new(plot_area.x, y_rx, plot_area.width, 1),
                buf,
                &rx_rates,
                max_rate,
                4,
                s.color,
                self.bg_style,
                true,
            );
        }
    }

    fn render_compact(
        &self,
        area: Rect,
        buf: &mut Buffer,
        visible_series: &[NetSeries<'_>],
        max_name_len: usize,
        time_grid: Option<TimeGrid>,
        layout: PerNodeNetLayout,
    ) {
        let (plot_area, draw_labels) = if usize::from(area.width) > max_name_len + 3 {
            let label_w = u16::try_from(max_name_len + 1).unwrap_or(area.width);
            (
                Rect::new(
                    area.x + label_w,
                    area.y,
                    area.width.saturating_sub(label_w),
                    area.height,
                ),
                true,
            )
        } else {
            (area, false)
        };

        if plot_area.width > 0 {
            let num_cols = usize::from(plot_area.width) * 2;
            let mut col_rates: Vec<f64> = Vec::new();
            for (idx, s) in visible_series.iter().enumerate() {
                let y = area
                    .y
                    .saturating_add(u16::try_from(idx).unwrap_or(u16::MAX));
                if draw_labels {
                    draw_label(buf, area.x, y, s.id, max_name_len, s.color);
                }
                let max_rate =
                    fill_node_total_rates(&mut col_rates, s.history, num_cols, time_grid);
                blit_net_stripe(
                    Rect::new(plot_area.x, y, plot_area.width, 1),
                    buf,
                    &col_rates,
                    max_rate,
                    4,
                    s.color,
                    self.bg_style,
                    false,
                );
            }
        }

        if layout.mode == PerNodeNetMode::Overflow {
            let marker_y = area.y.saturating_add(area.height.saturating_sub(1));
            let marker = ui::ellipsize(
                &ui::overflow_marker(layout.above, layout.below),
                usize::from(area.width),
            );
            for (i, ch) in marker.chars().enumerate() {
                let cx = area.x.saturating_add(u16::try_from(i).unwrap_or(0));
                if let Some(cell) = buf.cell_mut((cx, marker_y)) {
                    cell.set_char(ch).set_style(self.marker_style);
                }
            }
        }
    }
}

fn draw_label(buf: &mut Buffer, x: u16, y: u16, id: &str, max_name_len: usize, color: Color) {
    let label = ui::ellipsize(id, max_name_len);
    for (i, ch) in label.chars().enumerate() {
        let cx = x.saturating_add(u16::try_from(i).unwrap_or(0));
        if let Some(cell) = buf.cell_mut((cx, y)) {
            cell.set_char(ch).set_style(Style::default().fg(color));
        }
    }
}

impl Widget for PerNodeNetChartWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 || self.series.is_empty() {
            return;
        }

        let layout =
            PerNodeNetLayout::compute(self.series.len(), usize::from(area.height), self.scroll);
        let max_name_len = self
            .series
            .iter()
            .map(|s| s.id.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(1, 10);

        let end = layout
            .scroll
            .saturating_add(layout.visible)
            .min(self.series.len());
        let visible_series = &self.series[layout.scroll..end];

        let time_grid = if layout.visible > 0 {
            TimeGrid::new(self.series.iter().map(|s| s.history), self.bucket_ms)
        } else {
            None
        };

        if layout.mode == PerNodeNetMode::Full {
            self.render_full(area, buf, visible_series, max_name_len, time_grid);
        } else {
            self.render_compact(area, buf, visible_series, max_name_len, time_grid, layout);
        }
    }
}

fn fill_node_total_rates(
    col_rates: &mut Vec<f64>,
    history: &VecDeque<NodeSample>,
    num_cols: usize,
    time_grid: Option<TimeGrid>,
) -> f64 {
    col_rates.clear();
    col_rates.resize(num_cols, 0.0);
    let mut max_rate = 1.0f64;

    if let Some(grid) = time_grid {
        let mut cursor = HistoryCursor::new(history);
        let mut cached: Option<(usize, f64)> = None;
        for col_idx in (0..num_cols).rev() {
            let age = (num_cols - 1 - col_idx) as u64;
            let Some(end) = grid.end_ms(age) else {
                break;
            };
            if let Some((idx, sample)) = cursor.sample_at_indexed(end, grid.bucket_ms) {
                let total = match cached {
                    Some((cached_idx, val)) if cached_idx == idx => val,
                    _ => {
                        let (rx, tx) = sample_net_totals(sample);
                        let val = rx + tx;
                        cached = Some((idx, val));
                        val
                    }
                };
                col_rates[col_idx] = total;
                max_rate = max_rate.max(total);
            }
        }
    } else {
        let len = history.len();
        for (col_idx, slot) in col_rates.iter_mut().enumerate() {
            let sample = if len >= num_cols {
                history.get(len - num_cols + col_idx)
            } else {
                let offset = num_cols - len;
                col_idx.checked_sub(offset).and_then(|i| history.get(i))
            };
            if let Some(s) = sample {
                let (rx, tx) = sample_net_totals(s);
                let total = rx + tx;
                *slot = total;
                max_rate = max_rate.max(total);
            }
        }
    }

    max_rate
}

fn fill_node_tx_rx_rates(
    tx_rates: &mut Vec<f64>,
    rx_rates: &mut Vec<f64>,
    history: &VecDeque<NodeSample>,
    num_cols: usize,
    time_grid: Option<TimeGrid>,
) -> f64 {
    tx_rates.clear();
    tx_rates.resize(num_cols, 0.0);
    rx_rates.clear();
    rx_rates.resize(num_cols, 0.0);
    let mut max_rate = 1.0f64;

    if let Some(grid) = time_grid {
        let mut cursor = HistoryCursor::new(history);
        let mut cached: Option<(usize, (f64, f64))> = None;
        for col_idx in (0..num_cols).rev() {
            let age = (num_cols - 1 - col_idx) as u64;
            let Some(end) = grid.end_ms(age) else {
                break;
            };
            if let Some((idx, sample)) = cursor.sample_at_indexed(end, grid.bucket_ms) {
                let (rx, tx) = match cached {
                    Some((cached_idx, vals)) if cached_idx == idx => vals,
                    _ => {
                        let vals = sample_net_totals(sample);
                        cached = Some((idx, vals));
                        vals
                    }
                };
                tx_rates[col_idx] = tx;
                rx_rates[col_idx] = rx;
                max_rate = max_rate.max(rx).max(tx);
            }
        }
    } else {
        let len = history.len();
        for col_idx in 0..num_cols {
            let sample = if len >= num_cols {
                history.get(len - num_cols + col_idx)
            } else {
                let offset = num_cols - len;
                col_idx.checked_sub(offset).and_then(|i| history.get(i))
            };
            if let Some(s) = sample {
                let (rx, tx) = sample_net_totals(s);
                tx_rates[col_idx] = tx;
                rx_rates[col_idx] = rx;
                max_rate = max_rate.max(rx).max(tx);
            }
        }
    }

    max_rate
}

#[allow(clippy::too_many_arguments)]
fn blit_net_stripe(
    stripe_plot: Rect,
    buf: &mut Buffer,
    col_rates: &[f64],
    max_rate: f64,
    dot_height: usize,
    color: Color,
    bg_style: Style,
    grow_down: bool,
) {
    for cell_y in 0..stripe_plot.height {
        for cell_x in 0..stripe_plot.width {
            let mut mask = 0u8;
            for dx in 0..2 {
                let rate = col_rates
                    .get(usize::from(cell_x) * 2 + dx)
                    .copied()
                    .unwrap_or(0.0);
                let dots = scaled_dots(rate, max_rate, dot_height);
                for dy_in_cell in 0..4 {
                    let y_from_top = usize::from(cell_y) * 4 + dy_in_cell;
                    let lit = if grow_down {
                        y_from_top < dots
                    } else {
                        dot_height
                            .checked_sub(1 + y_from_top)
                            .is_some_and(|y_from_bottom| y_from_bottom < dots)
                    };
                    if lit {
                        mask |= braille_bit(dx, dy_in_cell);
                    }
                }
            }
            let bx = stripe_plot.x + cell_x;
            let by = stripe_plot.y + cell_y;
            if let Some(cell) = buf.cell_mut((bx, by)) {
                if mask == 0 {
                    cell.set_char(' ').set_style(bg_style);
                } else {
                    cell.set_char(braille_char(mask))
                        .set_style(bg_style.fg(color));
                }
            }
        }
    }
}

fn sample_net_totals(sample: &NodeSample) -> (f64, f64) {
    let mut rx = 0.0f64;
    let mut tx = 0.0f64;
    for iface in &sample.net {
        if iface.rx_bytes_per_sec.is_finite() && iface.rx_bytes_per_sec > 0.0 {
            rx += iface.rx_bytes_per_sec;
        }
        if iface.tx_bytes_per_sec.is_finite() && iface.tx_bytes_per_sec > 0.0 {
            tx += iface.tx_bytes_per_sec;
        }
    }
    (rx, tx)
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn scaled_dots(val: f64, max_rate: f64, max_dots: usize) -> usize {
    if val <= 0.0 || max_dots == 0 || max_rate <= 0.0 {
        return 0;
    }
    let dots = ((val / max_rate) * (max_dots as f64)).round().max(1.0) as usize;
    dots.min(max_dots)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_sample(ts: u64, interval: f64) -> NodeSample {
        NodeSample {
            timestamp_ms: ts,
            uptime_secs: 1.0,
            interval_secs: interval,
            rebooted: false,
            cpu: None,
            mem: None,
            loadavg: None,
            net: Vec::new(),
            disks: Vec::new(),
            kernel: None,
        }
    }

    fn naive_sample_at(history: &VecDeque<NodeSample>, end_ms: u64, bucket_ms: u64) -> Option<u64> {
        let s = history
            .iter()
            .rev()
            .find(|s| s.timestamp_ms > 0 && s.timestamp_ms <= end_ms)?;
        within_max_age(s, end_ms, bucket_ms).map(|x| x.timestamp_ms)
    }

    #[test]
    fn history_cursor_matches_linear_reverse_scan() {
        let history: VecDeque<NodeSample> = [
            mk_sample(1_000, 1.0),
            mk_sample(0, 1.0),
            mk_sample(3_000, 1.0),
            mk_sample(2_500, 1.0),
            mk_sample(8_000, 2.0),
        ]
        .into();
        let mut cursor = HistoryCursor::new(&history);
        for end_ms in (1..=30u64).rev().map(|i| i * 500) {
            assert_eq!(
                cursor.sample_at(end_ms, 1_000).map(|s| s.timestamp_ms),
                naive_sample_at(&history, end_ms, 1_000),
                "mismatch at end_ms={end_ms}"
            );
        }
    }

    fn mk_net_sample(ts: u64, interval: f64, rx: f64, tx: f64) -> NodeSample {
        let mut s = mk_sample(ts, interval);
        s.net.push(ct_proto::NetIfaceSample {
            name: "eth0".to_owned(),
            rx_bytes_per_sec: rx,
            tx_bytes_per_sec: tx,
            rx_packets_per_sec: 0.0,
            tx_packets_per_sec: 0.0,
            rx_errs_per_sec: 0.0,
            tx_errs_per_sec: 0.0,
        });
        s
    }

    #[test]
    fn centered_time_grid_keeps_boundary_skew_in_same_bucket() {
        const T0: u64 = 1_700_000_000_000;
        let a: VecDeque<NodeSample> = [
            mk_net_sample(T0 + 2_000 - 15, 2.0, 100.0, 10.0),
            mk_net_sample(T0 + 4_000 - 15, 2.0, 300.0, 30.0),
        ]
        .into();
        let b: VecDeque<NodeSample> = [
            mk_net_sample(T0 + 2_000 + 25, 2.0, 200.0, 20.0),
            mk_net_sample(T0 + 4_000 + 25, 2.0, 400.0, 40.0),
        ]
        .into();

        let (agg, cols, _) = compute_net(&[&a, &b], true, 2, Some(2_000));
        assert_eq!(cols, vec![(30.0, 300.0), (70.0, 700.0)]);
        assert!((agg.cur_rx - 700.0).abs() < f64::EPSILON);
        assert!((agg.cur_tx - 70.0).abs() < f64::EPSILON);
    }

    #[test]
    fn compute_net_past_columns_immutable_under_interval_jitter() {
        const T0: u64 = 1_700_000_000_000;
        let jitters = [1.97, 1.99, 2.01, 2.03];
        let mut a = VecDeque::new();
        let mut b = VecDeque::new();
        for k in 1..=8u16 {
            let k_idx = usize::from(k);
            let k_ms = u64::from(k) * 2_000;
            let j_a = jitters[k_idx % jitters.len()];
            let j_b = jitters[(k_idx + 2) % jitters.len()];
            a.push_back(mk_net_sample(
                T0 + k_ms - 15,
                j_a,
                f64::from(k * 100),
                f64::from(k * 10),
            ));
            b.push_back(mk_net_sample(
                T0 + k_ms + 25,
                j_b,
                f64::from(k * 50),
                f64::from(k * 5),
            ));
        }

        let (_, prev_cols, _) = compute_net(&[&a, &b], false, 10, Some(2_000));

        // Append tick 9 with different jittered intervals; every past column must stay identical.
        a.push_back(mk_net_sample(T0 + 9 * 2_000 - 12, 2.04, 900.0, 90.0));
        b.push_back(mk_net_sample(T0 + 9 * 2_000 + 18, 1.96, 450.0, 45.0));
        let (_, next_cols, _) = compute_net(&[&a, &b], false, 10, Some(2_000));

        assert_eq!(prev_cols[1..], next_cols[..9]);
    }

    #[test]
    fn per_node_net_chart_renders_two_time_aligned_tx_rx_rows_per_node() {
        const T0: u64 = 1_700_000_000_000;
        let a: VecDeque<NodeSample> = [
            mk_net_sample(T0 + 2_000, 2.0, 500.0, 100.0),
            mk_net_sample(T0 + 4_000, 2.0, 500.0, 100.0),
            mk_net_sample(T0 + 6_000, 2.0, 500.0, 100.0),
            mk_net_sample(T0 + 8_000, 2.0, 500.0, 100.0),
        ]
        .into();
        // node-b only reported at T0+2000 (stale at T0+6000 and T0+8000).
        let b: VecDeque<NodeSample> = [mk_net_sample(T0 + 2_000, 2.0, 400.0, 50.0)].into();

        let area = Rect::new(0, 0, 16, 4);
        let mut buf = Buffer::empty(area);
        PerNodeNetChartWidget {
            series: vec![
                NetSeries {
                    id: "node-a",
                    color: Color::Red,
                    history: &a,
                },
                NetSeries {
                    id: "node-b",
                    color: Color::Blue,
                    history: &b,
                },
            ],
            tx_color: Color::Yellow,
            rx_color: Color::Green,
            marker_style: Style::default().fg(Color::DarkGray),
            bg_style: Style::default(),
            bucket_ms: Some(2_000),
            scroll: 0,
        }
        .render(area, &mut buf);

        // node-a occupies rows 0 (TX) and 1 (RX); node-b occupies rows 2 (TX) and 3 (RX).
        assert_eq!(buf[(0, 0)].symbol(), "n");
        assert_eq!(buf[(0, 0)].fg, Color::Red);
        assert_eq!(buf[(7, 0)].symbol(), "▲");
        assert_eq!(buf[(7, 0)].fg, Color::Yellow);
        assert_eq!(buf[(0, 1)].symbol(), " ");
        assert_eq!(buf[(7, 1)].symbol(), "▼");
        assert_eq!(buf[(7, 1)].fg, Color::Green);

        assert_eq!(buf[(0, 2)].symbol(), "n");
        assert_eq!(buf[(0, 2)].fg, Color::Blue);
        assert_eq!(buf[(7, 2)].symbol(), "▲");
        assert_eq!(buf[(7, 2)].fg, Color::Yellow);
        assert_eq!(buf[(0, 3)].symbol(), " ");
        assert_eq!(buf[(7, 3)].symbol(), "▼");
        assert_eq!(buf[(7, 3)].fg, Color::Green);

        // Rightmost cell: node-a is active on both TX and RX rows in Red; node-b is stale/empty.
        assert_ne!(buf[(area.width - 1, 0)].symbol(), " ");
        assert_eq!(buf[(area.width - 1, 0)].fg, Color::Red);
        assert_ne!(buf[(area.width - 1, 1)].symbol(), " ");
        assert_eq!(buf[(area.width - 1, 1)].fg, Color::Red);
        assert_eq!(buf[(area.width - 1, 2)].symbol(), " ");
        assert_eq!(buf[(area.width - 1, 3)].symbol(), " ");
    }

    #[test]
    fn per_node_net_chart_separates_tx_and_rx_rows_and_mirror_direction() {
        const T0: u64 = 1_700_000_000_000;
        // node-a: TX-only at 1/4 peak (after peak TX=400), verifies upper row grows upward.
        let a: VecDeque<NodeSample> = [
            mk_net_sample(T0 + 2_000, 2.0, 0.0, 400.0),
            mk_net_sample(T0 + 4_000, 2.0, 0.0, 100.0),
        ]
        .into();
        // node-b: RX-only at 1/4 peak (after peak RX=400), verifies lower row grows downward.
        let b: VecDeque<NodeSample> = [
            mk_net_sample(T0 + 2_000, 2.0, 400.0, 0.0),
            mk_net_sample(T0 + 4_000, 2.0, 100.0, 0.0),
        ]
        .into();

        // Extra height (6 rows for 2 nodes) leaves rows 4..6 empty.
        let area = Rect::new(0, 0, 16, 6);
        let mut buf = Buffer::empty(area);
        PerNodeNetChartWidget {
            series: vec![
                NetSeries {
                    id: "node-a",
                    color: Color::Red,
                    history: &a,
                },
                NetSeries {
                    id: "node-b",
                    color: Color::Blue,
                    history: &b,
                },
            ],
            tx_color: Color::Yellow,
            rx_color: Color::Green,
            marker_style: Style::default().fg(Color::DarkGray),
            bg_style: Style::default(),
            bucket_ms: Some(2_000),
            scroll: 0,
        }
        .render(area, &mut buf);

        // node-a TX-only: rightmost cell has dx=0 peak (all 4 dots) and dx=1 1/4 peak (bottom dot only).
        let tx_expected = String::from(braille_char(0x01 | 0x02 | 0x04 | 0x40 | 0x80));
        assert_eq!(
            buf[(area.width - 1, 0)].symbol(),
            tx_expected,
            "expected full left column + 1-dot bottom right column for TX"
        );
        assert_eq!(buf[(area.width - 1, 1)].symbol(), " ");

        // node-b RX-only: upper row empty, rightmost cell lower row has dx=0 peak (all 4 dots) and dx=1 1/4 peak (top dot only).
        assert_eq!(buf[(area.width - 1, 2)].symbol(), " ");
        let rx_expected = String::from(braille_char(0x01 | 0x02 | 0x04 | 0x40 | 0x08));
        assert_eq!(
            buf[(area.width - 1, 3)].symbol(),
            rx_expected,
            "expected full left column + 1-dot top right column for RX"
        );

        // Spare rows beyond 2 * num_nodes remain blank.
        for x in 0..area.width {
            assert_eq!(buf[(x, 4)].symbol(), " ");
            assert_eq!(buf[(x, 5)].symbol(), " ");
        }
    }

    fn row_text(buf: &Buffer, y: u16, w: u16) -> String {
        (0..w).map(|x| buf[(x, y)].symbol()).collect()
    }

    #[test]
    fn per_node_net_layout_modes_and_clamping() {
        // Full (chart_h >= 2 * N).
        let full = PerNodeNetLayout::compute(2, 5, 9);
        assert_eq!(full.mode, PerNodeNetMode::Full);
        assert_eq!((full.rows_per_node, full.scroll, full.visible), (2, 0, 2));
        assert_eq!((full.max_scroll, full.above, full.below), (0, 0, 0));

        // Compact (N <= chart_h < 2 * N).
        let compact = PerNodeNetLayout::compute(4, 5, 9);
        assert_eq!(compact.mode, PerNodeNetMode::Compact);
        assert_eq!(
            (compact.rows_per_node, compact.scroll, compact.visible),
            (1, 0, 4)
        );
        assert_eq!(
            (compact.max_scroll, compact.above, compact.below),
            (0, 0, 0)
        );

        // Overflow (chart_h < N): top, middle, bottom, and out-of-range clamp.
        let top = PerNodeNetLayout::compute(6, 5, 0);
        assert_eq!(top.mode, PerNodeNetMode::Overflow);
        assert_eq!(
            (
                top.scroll,
                top.visible,
                top.max_scroll,
                top.above,
                top.below
            ),
            (0, 4, 2, 0, 2)
        );

        let mid = PerNodeNetLayout::compute(6, 5, 1);
        assert_eq!((mid.scroll, mid.above, mid.below), (1, 1, 1));

        let bot = PerNodeNetLayout::compute(6, 5, 99);
        assert_eq!((bot.scroll, bot.above, bot.below), (2, 2, 0));

        // chart_h == 1 and chart_h == 0 stay non-scrollable and report hidden count.
        let one = PerNodeNetLayout::compute(6, 1, 5);
        assert_eq!(one.mode, PerNodeNetMode::Overflow);
        assert_eq!(
            (
                one.scroll,
                one.visible,
                one.max_scroll,
                one.above,
                one.below
            ),
            (0, 0, 0, 0, 6)
        );

        let zero = PerNodeNetLayout::compute(6, 0, 5);
        assert_eq!(
            (
                zero.scroll,
                zero.visible,
                zero.max_scroll,
                zero.above,
                zero.below
            ),
            (0, 0, 0, 0, 6)
        );
    }

    #[test]
    fn per_node_net_chart_compact_and_overflow_scroll_states() {
        const T0: u64 = 1_700_000_000_000;
        let ids = ["node-a", "node-b", "node-c", "node-d", "node-e", "node-f"];
        let histories: Vec<VecDeque<NodeSample>> = (0..ids.len())
            .map(|i| {
                let step = u32::try_from(i).unwrap_or(0);
                [mk_net_sample(
                    T0 + 2_000,
                    2.0,
                    200.0 + f64::from(step) * 50.0,
                    100.0,
                )]
                .into()
            })
            .collect();
        let make_series = |count: usize| -> Vec<NetSeries<'_>> {
            (0..count)
                .map(|i| NetSeries {
                    id: ids[i],
                    color: Color::Cyan,
                    history: &histories[i],
                })
                .collect()
        };

        // Compact: 4 nodes in 5 rows -> 1 row per node, no arrows, row 4 blank.
        let compact_area = Rect::new(0, 0, 24, 5);
        let mut compact_buf = Buffer::empty(compact_area);
        PerNodeNetChartWidget {
            series: make_series(4),
            tx_color: Color::Yellow,
            rx_color: Color::Green,
            marker_style: Style::default().fg(Color::DarkGray),
            bg_style: Style::default(),
            bucket_ms: Some(2_000),
            scroll: 0,
        }
        .render(compact_area, &mut compact_buf);
        for (y, id) in ids[..4].iter().enumerate() {
            let line = row_text(
                &compact_buf,
                u16::try_from(y).unwrap_or(0),
                compact_area.width,
            );
            assert!(line.starts_with(id), "expected {id} on row {y}: {line:?}");
            assert!(!line.contains('▲') && !line.contains('▼'));
        }
        assert_eq!(row_text(&compact_buf, 4, compact_area.width).trim(), "");

        // Overflow: 6 nodes in 5 rows across top (0), middle (1), bottom (2), clamped (9).
        let cases = [
            (0, "node-a", "node-d", "… +2 more"),
            (1, "node-b", "node-e", "… ↑1 above · +1 more"),
            (2, "node-c", "node-f", "… ↑2 above"),
            (9, "node-c", "node-f", "… ↑2 above"),
        ];
        for (scroll, first_id, last_id, marker) in cases {
            let area = Rect::new(0, 0, 28, 5);
            let mut buf = Buffer::empty(area);
            PerNodeNetChartWidget {
                series: make_series(6),
                tx_color: Color::Yellow,
                rx_color: Color::Green,
                marker_style: Style::default().fg(Color::DarkGray),
                bg_style: Style::default(),
                bucket_ms: Some(2_000),
                scroll,
            }
            .render(area, &mut buf);
            assert!(row_text(&buf, 0, area.width).starts_with(first_id));
            assert!(row_text(&buf, 3, area.width).starts_with(last_id));
            assert!(
                row_text(&buf, 4, area.width).starts_with(marker),
                "scroll={scroll}: expected marker {marker:?}, got {:?}",
                row_text(&buf, 4, area.width)
            );
        }
    }

    #[test]
    fn per_node_net_chart_handles_tight_heights_and_widths_safely() {
        const T0: u64 = 1_700_000_000_000;
        let a: VecDeque<NodeSample> = [mk_net_sample(T0 + 2_000, 2.0, 200.0, 100.0)].into();
        let b: VecDeque<NodeSample> = [mk_net_sample(T0 + 2_000, 2.0, 300.0, 150.0)].into();

        // Height 0, 1, 2, 3 and narrow widths must never panic.
        for (w, h) in [(0, 0), (1, 1), (4, 2), (8, 4), (16, 1), (16, 3)] {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            PerNodeNetChartWidget {
                series: vec![
                    NetSeries {
                        id: "node-a",
                        color: Color::Red,
                        history: &a,
                    },
                    NetSeries {
                        id: "node-b",
                        color: Color::Blue,
                        history: &b,
                    },
                ],
                tx_color: Color::Yellow,
                rx_color: Color::Green,
                marker_style: Style::default().fg(Color::DarkGray),
                bg_style: Style::default(),
                bucket_ms: Some(2_000),
                scroll: 0,
            }
            .render(area, &mut buf);

            if (w, h) == (16, 3) {
                // 2 nodes in 3 rows -> Compact mode: 1 row per node, spare row blank.
                assert_eq!(buf[(0, 0)].symbol(), "n");
                assert_eq!(buf[(0, 0)].fg, Color::Red);
                assert_eq!(buf[(0, 1)].symbol(), "n");
                assert_eq!(buf[(0, 1)].fg, Color::Blue);
                assert_eq!(row_text(&buf, 2, w).trim(), "");
            } else if (w, h) == (16, 1) {
                // 2 nodes in 1 row -> Overflow mode with marker only.
                assert!(row_text(&buf, 0, w).starts_with("… +2 more"));
            }
        }
    }
}
