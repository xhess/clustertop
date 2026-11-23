//! Custom mirrored RX/TX 2×4 braille network throughput graph widget.

use std::collections::VecDeque;

use ct_proto::NodeSample;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

use crate::cpu_chart::{braille_bit, braille_char};

/// Fallback time bucket size (ms) when no sample reports a usable interval.
const DEFAULT_BUCKET_MS: u64 = 1000;
/// Lower and upper clamp (ms) for the derived bucket size.
const MIN_BUCKET_MS: u64 = 100;
const MAX_BUCKET_MS: u64 = 10_000;

/// Time bucket size in milliseconds used to align asynchronous node samples.
///
/// Derived from the largest recent `interval_secs` so one sample maps to about
/// one chart column regardless of the configured refresh interval.
pub(crate) fn bucket_ms<'a>(histories: impl IntoIterator<Item = &'a VecDeque<NodeSample>>) -> u64 {
    let max_interval = histories
        .into_iter()
        .filter_map(|h| h.back())
        .map(|s| s.interval_secs)
        .filter(|i| i.is_finite() && *i > 0.0)
        .fold(0.0f64, f64::max);
    if max_interval <= 0.0 {
        return DEFAULT_BUCKET_MS;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ms = (max_interval * 1000.0).round() as u64;
    ms.clamp(MIN_BUCKET_MS, MAX_BUCKET_MS)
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

fn has_timestamps(histories: &[&VecDeque<NodeSample>]) -> bool {
    histories
        .iter()
        .any(|h| h.iter().any(|s| s.timestamp_ms > 0))
}

pub(crate) fn latest_in_bucket(
    history: &VecDeque<NodeSample>,
    bucket: u64,
    bucket_ms: u64,
) -> Option<&NodeSample> {
    history
        .iter()
        .rev()
        .find(|s| s.timestamp_ms > 0 && s.timestamp_ms / bucket_ms == bucket)
}

/// Computes current and peak aggregate RX/TX rates across `histories`.
#[must_use]
pub fn aggregate_net_stats(histories: &[&VecDeque<NodeSample>]) -> NetAggregate {
    let mut agg = NetAggregate::default();
    if has_timestamps(histories) {
        let bms = bucket_ms(histories.iter().copied());
        let mut buckets: Vec<u64> = histories
            .iter()
            .flat_map(|h| h.iter())
            .filter(|s| s.timestamp_ms > 0)
            .map(|s| s.timestamp_ms / bms)
            .collect();
        if buckets.is_empty() {
            return agg;
        }
        buckets.sort_unstable();
        buckets.dedup();
        let last_idx = buckets.len() - 1;
        for (idx, &bucket) in buckets.iter().enumerate() {
            let mut rx_sum = 0.0f64;
            let mut tx_sum = 0.0f64;
            for h in histories {
                if let Some(sample) = latest_in_bucket(h, bucket, bms) {
                    let (rx, tx) = sample_net_totals(sample);
                    rx_sum += rx;
                    tx_sum += tx;
                }
            }
            agg.peak_rx = agg.peak_rx.max(rx_sum);
            agg.peak_tx = agg.peak_tx.max(tx_sum);
            if idx == last_idx {
                agg.cur_rx = rx_sum;
                agg.cur_tx = tx_sum;
            }
        }
        return agg;
    }

    let max_len = histories.iter().map(|h| h.len()).max().unwrap_or(0);
    if max_len == 0 {
        return agg;
    }

    for offset in 0..max_len {
        let mut rx_sum = 0.0f64;
        let mut tx_sum = 0.0f64;
        for h in histories {
            let Some(idx) = h.len().checked_sub(max_len - offset) else {
                continue;
            };
            if let Some(sample) = h.get(idx) {
                let (rx, tx) = sample_net_totals(sample);
                rx_sum += rx;
                tx_sum += tx;
            }
        }
        agg.peak_rx = agg.peak_rx.max(rx_sum);
        agg.peak_tx = agg.peak_tx.max(tx_sum);
        if offset + 1 == max_len {
            agg.cur_rx = rx_sum;
            agg.cur_tx = tx_sum;
        }
    }
    agg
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
    /// Background style for plot cells.
    pub bg_style: Style,
}

fn compute_col_rates(
    histories: &[&VecDeque<NodeSample>],
    num_cols: usize,
) -> (Vec<(f64, f64)>, f64) {
    let mut col_rates: Vec<(f64, f64)> = Vec::with_capacity(num_cols);
    let mut max_rate = 1.0f64;

    if has_timestamps(histories) {
        let bms = bucket_ms(histories.iter().copied());
        let Some(latest_bucket) = histories
            .iter()
            .flat_map(|h| h.iter())
            .filter(|s| s.timestamp_ms > 0)
            .map(|s| s.timestamp_ms / bms)
            .max()
        else {
            return (col_rates, max_rate);
        };

        for col_idx in 0..num_cols {
            let age = (num_cols - 1 - col_idx) as u64;
            let mut tx_sum = 0.0f64;
            let mut rx_sum = 0.0f64;
            if let Some(target_bucket) = latest_bucket.checked_sub(age) {
                for h in histories {
                    if let Some(s) = latest_in_bucket(h, target_bucket, bms) {
                        let (rx, tx) = sample_net_totals(s);
                        rx_sum += rx;
                        tx_sum += tx;
                    }
                }
            }
            max_rate = max_rate.max(rx_sum).max(tx_sum);
            col_rates.push((tx_sum, rx_sum));
        }
    } else {
        for col_idx in 0..num_cols {
            let mut tx_sum = 0.0f64;
            let mut rx_sum = 0.0f64;
            for h in histories {
                let len = h.len();
                let sample = if len >= num_cols {
                    h.get(len - num_cols + col_idx)
                } else {
                    let offset = num_cols - len;
                    col_idx.checked_sub(offset).and_then(|i| h.get(i))
                };
                if let Some(s) = sample {
                    let (rx, tx) = sample_net_totals(s);
                    rx_sum += rx;
                    tx_sum += tx;
                }
            }
            max_rate = max_rate.max(rx_sum).max(tx_sum);
            col_rates.push((tx_sum, rx_sum));
        }
    }

    (col_rates, max_rate)
}

impl Widget for NetChartWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 || self.histories.is_empty() {
            return;
        }

        let num_cols = usize::from(area.width) * 2;
        let dot_height = usize::from(area.height) * 4;
        let mid_dot = dot_height / 2;
        let tx_max_dots = mid_dot;
        let rx_max_dots = dot_height.saturating_sub(mid_dot);

        let (col_rates, max_rate) = compute_col_rates(&self.histories, num_cols);
        if col_rates.is_empty() {
            return;
        }

        for cell_y in 0..area.height {
            for cell_x in 0..area.width {
                let mut mask = 0u8;
                let mut tx_dots_in_cell = 0u8;
                let mut rx_dots_in_cell = 0u8;

                for dx in 0..2 {
                    let col_idx = usize::from(cell_x) * 2 + dx;
                    let Some(&(tx, rx)) = col_rates.get(col_idx) else {
                        continue;
                    };
                    let tx_h = scaled_dots(tx, max_rate, tx_max_dots);
                    let rx_h = scaled_dots(rx, max_rate, rx_max_dots);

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

                let bx = area.x + cell_x;
                let by = area.y + cell_y;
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
