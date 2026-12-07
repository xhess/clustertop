# 0037: Stabilize CPU and network chart time buckets

- Status: closed
- Type: bug
- Opened: 2026-12-04
- Closed: 2026-12-04
- Plan: [../plans/0037-stable-chart-time-buckets.md](../plans/0037-stable-chart-time-buckets.md)

## Description

CPU and network braille charts still jump and reshape historical spikes on every update when aggregating multiple nodes (and even on a single node with realistic tick jitter):

1. `bucket_ms()` in `crates/ct-tui/src/net_chart.rs` derives the `TimeGrid` bucket width from the latest measured `NodeSample::interval_secs` (`/proc/uptime` delta). Real ticks jitter by tens of milliseconds (e.g. `1.98s`..`2.02s`), and dividing Unix epoch milliseconds (`~1.79e12`) by a changing `bucket_ms` shifts the bucket phase and stretches/compresses the entire history axis on every redraw. Past samples from different nodes get re-paired differently on each frame.
2. `TimeGrid` places bucket boundaries directly on `k * bucket_ms` (`[k*B, (k+1)*B - 1]`), which is the exact wall-clock target where `ct-agent` fires (`grid_sleep_duration`). A few milliseconds of NTP skew or early wakeup causes a node's tick `k` to arrive locally at `k*B - 5ms` and land in bucket `k - 1`, overwriting its previous sample and duplicating tick `k`.
3. `CpuChartWidget::render_normalized` uses index alignment (`sample_pct_at_col`) instead of `TimeGrid`, leaving per-node stripes unsynchronized in time.

## Acceptance criteria

- Chart `TimeGrid` uses a stable configured bucket width from `TuiState` (respecting CLI override and active/visible node intervals, clamped to `100..=10000 ms`) rather than the jittery measured `interval_secs` of the latest sample.
- `TimeGrid` buckets are centered around `k * bucket_ms` (`[k*B - B/2, k*B + B/2 - 1]`) so samples arriving within `±B/2` of the wall-clock boundary stay in bucket `k` and past buckets remain immutable once settled.
- `CpuChartWidget::render_normalized` aligns stripes via `TimeGrid` (with index fallback only when timestamps are absent).
- Regression tests cover realistic `interval_secs` jitter, `±` boundary timestamp skew across nodes, and normalized-mode timestamp alignment, verifying that past columns stay identical across subsequent ticks.
- `./scripts/check.sh` passes cleanly.

## Notes

- Existing tests used exact synthetic `interval_secs` and exact `k * bucket_ms` timestamps, which masked both the `bucket_ms` jitter and boundary-straddling bugs introduced in `5853afb` / `2b5c975`.
