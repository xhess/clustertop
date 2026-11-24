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
const DEFAULT_BUCKET_MS: u64 = 1000;
/// Lower and upper clamp (ms) for the derived bucket size.
const MIN_BUCKET_MS: u64 = 100;
const MAX_BUCKET_MS: u64 = 10_000;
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
    ) -> Option<Self> {
        Self::with_bounds(histories).map(|(grid, _)| grid)
    }

    /// Builds the grid together with the oldest positive `timestamp_ms` in a single pass.
    pub(crate) fn with_bounds<'a>(
        histories: impl IntoIterator<Item = &'a VecDeque<NodeSample>> + Clone,
    ) -> Option<(Self, u64)> {
        let bucket_ms = bucket_ms(histories.clone());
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
        Some((
            Self {
                bucket_ms,
                latest_bucket: latest / bucket_ms,
            },
            oldest,
        ))
    }

    /// Inclusive end time (ms) of the bucket `age` buckets before the newest one.
    pub(crate) fn end_ms(&self, age: u64) -> Option<u64> {
        let bucket = self.latest_bucket.checked_sub(age)?;
        Some((bucket + 1) * self.bucket_ms - 1)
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
) -> (NetAggregate, Vec<(f64, f64)>, f64) {
    let mut agg = NetAggregate::default();
    let mut col_rates = vec![(0.0, 0.0); num_cols];
    let mut max_rate = 1.0f64;

    if histories.is_empty() {
        return (agg, col_rates, max_rate);
    }

    if let Some((grid, oldest)) = TimeGrid::with_bounds(histories.iter().copied()) {
        let span = if want_agg {
            grid.end_ms(0).map_or(0, |end| {
                (end.saturating_sub(oldest) / grid.bucket_ms).min(MAX_AGG_BUCKETS)
            })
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
    compute_net(histories, true, 0).0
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
        let (_, col_rates, max_rate) = compute_net(&self.histories, false, num_cols);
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
}
