# 0040: `CPU [normalized]`: always render exactly 1 row per node
- Status: closed
- Type: feat
- Opened: 2026-12-20

## Description
In `CpuChartWidget::render_normalized` (`crates/ct-tui/src/cpu_chart.rs:143-226`), available vertical space is divided across visible nodes with `base_h = total_h / num_stripes` and `rem_h = total_h % num_stripes` (lines 162–164, 173–174). When `area.height` is not a multiple of `series.len()` (or is larger than `series.len()`), the first nodes get taller stripes than later nodes (for example with 3 nodes and 5 rows, `node-a` and `node-b` get 2 rows while `node-c` gets 1). This makes nodes visually unequal and harder to compare at a glance.

`CPU [normalized]` should always allocate exactly 1 row per node (`stripe_h = 1`), matching the fixed-height-per-node rule used by `Net [per-node]`.

## Acceptance criteria
- `CpuChartWidget::render_normalized` (`crates/ct-tui/src/cpu_chart.rs:143-226`) renders every visible node stripe with `stripe_h = 1` (no `base_h` / `rem_h` stretching across earlier nodes).
- When `area.height > series.len()`, each node occupies exactly 1 row from the top (`node-a`, `node-b`, …) and remaining spare rows below the last node stay empty with `bg_style` (no stale buffer contents).
- Mouse click hit-testing in `render_cpu_chart` (`crates/ct-tui/src/view.rs:1010-1012`) matches the 1-row stripes (replace the `base_h`/`rem_h` loop in `record_node_stripes` at `view.rs:123-143` with fixed 1-row hitboxes, or share a small fixed-height helper with `record_net_stripes` at `view.rs:145`).
- Clicking a spare row below the last node does not jump to any node tab.
- Small/tight heights (`area.height == 0` or `area.width == 0`) and narrow widths (labels hidden) render cleanly without panicking.
- Unit tests in `crates/ct-tui/src/cpu_chart.rs` cover:
  - `area.height > series.len()` (equal 1-row stripes, spare rows blank),
  - `area.height == series.len()`,
  - `area.height < series.len()` (safe truncation/bound behavior).
- `mouse_overview_panel_title_toggles_and_node_clicks` (`crates/ct-tui/tests/render_snapshot.rs:3543-3575`) continues to pass (verify clicking each 1-row stripe and non-hit on spare rows if applicable).

## Notes
- Currently `record_node_stripes` (`crates/ct-tui/src/view.rs:123-143`) is only called by `render_cpu_chart`; `Net [per-node]` uses `record_net_stripes` (`view.rs:145`) for fixed-height rows.
- **Open question / follow-up (overflow when `area.height < series.len()`):** Today `render_normalized` drops nodes beyond `area.height` silently (`series.len().min(usize::from(area.height))`, `cpu_chart.rs:144`). Decide whether to align overflow handling with the `Net [per-node]` pattern (show `chart_h - 1` nodes plus a `ui_kit` `+N more` / scroll indicator on the last row and optional mouse-wheel scroll) in this change or as a follow-up issue.
- Panel-height shrinking / dynamic layout rebalancing when `area.height > series.len()` is out of scope for this issue.
