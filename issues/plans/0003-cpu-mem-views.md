# Plan 0003: Combined CPU/memory views
Issue: [0003](../0003-cpu-mem-views.md) · ADRs: 0005

## Goal
The "All" tab: a btop-like dashboard over N nodes with a stacked CPU chart, normalized mode, a per-core heatmap, mem/swap, disk and net panels, and a merged process table. Plus one tab per node.

## Scope / non-goals
- In: ring buffers, braille stacked-area widget, heatmap, panels, per-node colors, merged process table (sort/filter/tree), tab bar, key bindings, help overlay.
- Out: containers (0004), config editing (0005). No kill or any other action.

## Design
- **App state** (`ct-tui`): `HashMap<NodeId, NodeView>` holding a ring buffer of `NodeSample` per node. Capacity = widest chart width × 2 (braille = 2 samples per cell), resized on terminal resize. No persistence (AGENTS rule 4).
- **Braille stacked-area widget** (resolves HANDOFF open question 6): our own `Widget`. Each cell is 2×4 braille dots. Stack order = node order. Colors: a cell takes the color of the series that covers most of its dots (one fg color per terminal cell). Y axis in cores (stacked mode, max = Σ cores) or percent (normalized mode: one stripe per node, each 0–100 %). Modes cycle with `c`.
- **Heatmap**: one cell per core, background color from a 0–100 % gradient, grouped by node with the node's color in the label.
- **Colors**: fixed per node in config order. Default palette Okabe-Ito (colorblind-safe), configurable later (0005). Truecolor if `COLORTERM` allows, else 256 colors.
- **Process table**: fed by the on-demand scan (plan 0002). Columns: node, pid, user, CPU %, mem, state, command. Sort keys, `/` filter, `t` tree (per node). The scan session runs only while the table is visible (ADR 0005).
- **Layout**: CPU chart on top, then a mem/net/disk row, then processes. It degrades to fewer panels on small terminals (minimum 80×24).

## Steps
- [ ] Ring buffer + app/event loop skeleton (crossterm events + `NodeEvent` channel + tick render at most 10 fps).
- [ ] Braille stacked-area widget with snapshot tests (ratatui `TestBackend`).
- [ ] Normalized mode + mode toggle.
- [ ] Per-core heatmap.
- [ ] Mem/swap, net, disk panels.
- [ ] Tabs (All / per node) + help overlay.
- [ ] Process scan in probe v2 (`/proc/[0-9]*/stat`, `status` uid, `cmdline` via `head -c`) + merged table, sort, filter.
- [ ] Tree view.

## Testing
Snapshot tests of widgets with synthetic samples (3 nodes with 4+4+8 cores). Fuzz-ish test: random samples must never panic on any terminal size from 20×5 up.

## Risks / open points
- Braille colors are per cell, so thin stacked layers can disappear. Mitigation: a minimum 1-dot height per non-zero series, plus a legend with numeric values.
- The process scan over Tier 0 is costly on hosts with thousands of PIDs. Cap by CPU top-N on the remote? Not possible in sh without awk. Measure first; consider `awk` (POSIX) as an allowed tool if needed.
