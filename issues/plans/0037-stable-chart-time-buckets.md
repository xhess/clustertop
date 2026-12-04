# Plan 0037: Stabilize CPU and network chart time buckets

## Goal

Make historical columns in the CPU (stacked, single-node mode, normalized) and network charts immutable across ticks when nodes have realistic `/proc/uptime` interval jitter and small clock/arrival skew around wall-clock tick boundaries.

## Scope / non-goals

- In scope:
  - Stable configured `bucket_ms` sourced from `TuiState` and passed into CPU and network chart rendering.
  - Centered `TimeGrid` buckets around `k * bucket_ms` so wall-clock-aligned `ct-agent` ticks sit in the middle of their bucket rather than on the edge.
  - Timestamp-aligned `TimeGrid` rendering for `CpuChartWidget::render_normalized`.
  - Unit and regression tests in `ct-tui`.
- Non-goals:
  - Changing the wire protocol or `ct-agent` scheduling.
  - Adding metric persistence or changing ring-buffer capacity semantics.
  - Altering the auto-scaling Y-axis behavior of the network chart.

## Design

1. **Configured chart bucket width (`TuiState::chart_bucket_ms`)**:
   - In `crates/ct-tui/src/app.rs`, add a helper `chart_bucket_ms(&self, visible_nodes: &[&NodeId]) -> u64` (or over visible node IDs, falling back to all enabled nodes / global interval):
     - If `self.cli_interval_override` is `Some(s)`, use `s`.
     - Otherwise take the minimum configured interval (`n.interval_secs.unwrap_or(global)`) across the matching enabled nodes in `self.config_ui.snapshot` (falling back to `self.config_ui.snapshot.interval_secs`).
     - Convert `(secs * 1000.0).round() as u64` and clamp to `100..=10_000`.
   - Pass `bucket_ms: Option<u64>` into `TimeGrid::new_with_bucket` / `TimeGrid::with_bounds`, `compute_net`, `CpuChartWidget`, `CpuModeChartWidget`, and `NetChartWidget` (defaulting to `None` where widgets are constructed outside `view.rs`, or with builder methods to avoid breaking public struct literals if needed — check all call sites in the workspace).
   - In `view.rs`, always pass `Some(state.chart_bucket_ms(...))` so live rendering never depends on measured `interval_secs` jitter.

2. **Centered `TimeGrid` buckets (`crates/ct-tui/src/net_chart.rs`)**:
   - Let `half = bucket_ms / 2`.
   - Bucket index for timestamp `ts`: `ts.saturating_add(half) / bucket_ms`.
   - Inclusive end timestamp of bucket `b`: `b.saturating_mul(bucket_ms).saturating_add(bucket_ms - 1 - half)`.
   - Verify exact partitioning: bucket `b` covers `[b*B - half, b*B + (B - 1 - half)]`, which has exact width `B` for both even and odd `B`, with zero overlap and zero gaps.
   - `span` in `compute_net`: compute `oldest_bucket = oldest.saturating_add(half) / grid.bucket_ms`, then `grid.latest_bucket.saturating_sub(oldest_bucket).min(MAX_AGG_BUCKETS)`.

3. **Timestamp-aligned `CpuChartWidget::render_normalized` (`crates/ct-tui/src/cpu_chart.rs`)**:
   - Build a shared `TimeGrid` over `self.series[..num_stripes]` and sample each stripe with `HistoryCursor::sample_at`, falling back to `sample_pct_at_col` only when no timestamps are present.

## Steps

- [x] Update `TimeGrid` and `compute_net` in `crates/ct-tui/src/net_chart.rs` to accept an explicit `Option<u64>` bucket width and use centered buckets.
- [x] Update `CpuChartWidget` (stacked + normalized) and `CpuModeChartWidget` in `crates/ct-tui/src/cpu_chart.rs` to accept explicit `bucket_ms` and align normalized stripes with `TimeGrid`.
- [x] Add `TuiState::chart_bucket_ms` in `crates/ct-tui/src/app.rs` and wire it through `crates/ct-tui/src/view.rs`.
- [x] Add regression tests covering `interval_secs` jitter, boundary skew (`k*B ± δ`), and `render_normalized` alignment, and verify all existing tests/snapshots and `./scripts/check.sh`.

## Testing

- `cargo test --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo fmt --all --check`
- `./scripts/check.sh`

## Risks / open points

- Existing `insta` snapshots in `crates/ct-tui/tests/view_snapshots.rs` use synthetic `T0_MS + tick * 2000` timestamps; centered buckets map `T0_MS + tick * 2000` to the same relative column offsets, so snapshots should remain unchanged, but must be verified.
- Keep `bucket_ms` `Option<u64>` fallback working for standalone widget callers and existing unit tests.
