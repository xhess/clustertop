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

/// Per-node 2×4 braille network chart rendering one horizontal stripe per node.
///
/// All stripes share one [`TimeGrid`] so nodes stay aligned in time. Each stripe scales
/// to its own visible peak total throughput (`rx + tx`) so both quiet and busy nodes remain
/// readable.
#[derive(Debug, Clone)]
pub struct PerNodeNetChartWidget<'a> {
    /// Ordered node series, rendered top-to-bottom.
    pub series: Vec<NetSeries<'a>>,
    /// Background style applied to empty cells.
    pub bg_style: Style,
    /// Optional explicit time-bucket width (ms), falling back to sample intervals when `None`.
    pub bucket_ms: Option<u64>,
}

impl Widget for PerNodeNetChartWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let num_stripes = self.series.len().min(usize::from(area.height));
        if area.width == 0 || area.height == 0 || num_stripes == 0 {
            return;
        }

        let max_name_len = self.series[..num_stripes]
            .iter()
            .map(|s| s.id.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(1, 10);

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

        if plot_area.width == 0 {
            return;
        }

        let time_grid = TimeGrid::new(
            self.series[..num_stripes].iter().map(|s| s.history),
            self.bucket_ms,
        );
        let total_h = usize::from(area.height);
        let base_h = total_h / num_stripes;
        let rem_h = total_h % num_stripes;
        let mut y_cursor = area.y;
        let mut col_rates: Vec<f64> = Vec::new();

        for (idx, s) in self.series[..num_stripes].iter().enumerate() {
            let stripe_h_usize = base_h + usize::from(idx < rem_h);
            let stripe_h = u16::try_from(stripe_h_usize).unwrap_or(0);
            if stripe_h == 0 {
                continue;
            }

            if draw_labels {
                for (i, ch) in s.id.chars().take(max_name_len).enumerate() {
                    let cx = area.x.saturating_add(u16::try_from(i).unwrap_or(0));
                    if let Some(cell) = buf.cell_mut((cx, y_cursor)) {
                        cell.set_char(ch).set_style(Style::default().fg(s.color));
                    }
                }
            }

            let stripe_plot = Rect::new(plot_area.x, y_cursor, plot_area.width, stripe_h);
            let num_cols = usize::from(stripe_plot.width) * 2;
            let dot_height = usize::from(stripe_plot.height) * 4;

            let max_rate = fill_node_net_rates(&mut col_rates, s.history, num_cols, time_grid);
            blit_net_stripe(
                stripe_plot,
                buf,
                &col_rates,
                max_rate,
                dot_height,
                s.color,
                self.bg_style,
            );

            y_cursor = y_cursor.saturating_add(stripe_h);
        }
    }
}

fn fill_node_net_rates(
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

fn blit_net_stripe(
    stripe_plot: Rect,
    buf: &mut Buffer,
    col_rates: &[f64],
    max_rate: f64,
    dot_height: usize,
    color: Color,
    bg_style: Style,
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
                    if let Some(y_from_bottom) = dot_height.checked_sub(1 + y_from_top) {
                        if y_from_bottom < dots {
                            mask |= braille_bit(dx, dy_in_cell);
                        }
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
    fn per_node_net_chart_renders_time_aligned_stripes_per_node() {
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

        let area = Rect::new(0, 0, 16, 2);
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
            bg_style: Style::default(),
            bucket_ms: Some(2_000),
        }
        .render(area, &mut buf);

        // Labels appear on left edge in each node's color.
        assert_eq!(buf[(0, 0)].symbol(), "n");
        assert_eq!(buf[(0, 0)].fg, Color::Red);
        assert_eq!(buf[(0, 1)].symbol(), "n");
        assert_eq!(buf[(0, 1)].fg, Color::Blue);
        // Rightmost cell: node-a is active in Red, node-b is stale/empty.
        assert_ne!(buf[(area.width - 1, 0)].symbol(), " ");
        assert_eq!(buf[(area.width - 1, 0)].fg, Color::Red);
        assert_eq!(buf[(area.width - 1, 1)].symbol(), " ");
    }
}
