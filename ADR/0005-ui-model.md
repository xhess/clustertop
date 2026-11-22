# ADR 0005: UI model
## Status
Accepted
## Date
2026-11-22
## Context
btop-like layout over multiple nodes with unequal core counts.
## Decision
Tabs: All, one per node, Containers, Config. CPU chart modes (selectable): stacked-by-node in total cores; normalized per node; plus per-core heatmap. Fixed per-node colors (configurable, colorblind-safe palette option). Merged process table with node column, filter, sort, tree; no kill. Default interval 2 s, configurable globally and per node. Per-process IO needs Tier 2 (or root).
## Consequences
Process scans only when the process view is visible, to limit remote load.
