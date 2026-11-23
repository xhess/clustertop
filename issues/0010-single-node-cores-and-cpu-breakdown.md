# 0010: Single-node tab: show all CPU cores and CPU mode breakdown in chart
- Status: open
- Type: feat
- Opened: 2026-11-23
## Description
Two UX improvements in the single-node detail tab (`1..=N`):
1. **All CPU cores in the `Cores` panel:** When viewing a single node tab (where only one node's details are shown), render all CPU cores in the `Cores` panel (multi-column layout / scrollable if taller than the viewport, instead of truncating or capping like the `All` overview).
2. **CPU usage mode breakdown in the CPU chart:** Color-stack the CPU chart in the single-node view by CPU execution mode (`user`, `nice`, `system`/`kernel`, `iowait`, `irq`/`softirq`, `steal`) with a legend, using the jiffies already collected in `CpuJiffies` from `/proc/stat`.

## Acceptance criteria
- In any single-node tab, all logical CPU cores of that node are visible/accessible in the `Cores` panel (e.g. multi-column grid when space allows, without dropping cores silently).
- In the single-node CPU chart, CPU usage is broken down by mode (`user`, `nice`, `system`, `iowait`, `irq`, `steal` — or grouped cleanly) using distinct theme/palette colors and a clear legend.
- `ct-proto` / `ct-collect` expose the per-mode CPU percentage delta from `CpuJiffies` without changing the Tier 0 probe script (all fields are already in `/proc/stat`).
- `All` view remains untouched (per-node colors in stacked/normalized mode).

## Notes
- `CpuJiffies` in `crates/ct-proto/src/lib.rs` already captures `user`, `nice`, `system`, `idle`, `iowait`, `irq`, `softirq`, `steal`.
- Only `NodeSample` + `ct_collect::delta` need to surface the per-mode percentages (with `#[serde(default)]` if needed for compatibility), and `ct-tui` renders them in the single-node tab.

## Progress
- Part 1 done: a single-node `Cores` panel renders one text bar per core in a column-major grid (compact layouts and a `+N more cores` marker when the terminal is too small).
- Part 2 (CPU mode breakdown in the chart, per-mode percentages in `NodeSample`) is still open.
