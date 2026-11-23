# ADR 0010: Shared UI style layer
## Status
Accepted (amends ADR 0005)
## Date
2026-11-23
## Context
ADR 0005 fixed the tabs and panels but not how they are drawn. Each view grew its own helpers, so the same thing looks different from view to view: Memory draws full-width bars without brackets while other panels draw `[■■□□]`; percentages have 0 or 1 decimals; a node is `UP` in the overview and `Up (Tier0)` on its tab; Container IO has no `/s`; the same disk bar is 12 wide in one place and 16 in another; long text is clipped without a marker; the footer advertises keys that no longer do what it says.
## Decision
- `ct-tui` has one module, `ui_kit`, that owns every visual primitive: inline bars, panel blocks and titles, percent / byte / rate / uptime formatting, node state labels and colours, node markers, ellipsis truncation and the footer and help key table.
- Every view (overview, node tab, processes, tree, containers, config, help, and the cores, memory, net, disk and CPU legend panels) renders through `ui_kit`. A view must not format a number, build a bar, or truncate a string itself.
- Rules fixed by the module:
  - bar: `[■■□□]`, filled `■` with the theme gradient, empty `□`, one width range everywhere;
  - percent: always one decimal (`42.5%`, `100.0%`);
  - rates: always end in `/s`; byte sizes never do;
  - truncated text always ends in `…`;
  - one node state label text per state, on every tab;
  - the footer is built from a single key table filtered by tab and mode.
- Rendering is covered by `insta` text snapshots of `ratatui` `TestBackend` buffers built from fixed fixture data (no `/proc`, no clock). A visual change must show up as a reviewed snapshot diff.
## Consequences
- New views and panels use `ui_kit`; a divergent look needs a new ADR.
- Snapshot files live in `crates/ct-tui/tests/snapshots/` and are reviewed with `cargo insta review` (see `docs/testing.md`).
- `insta` is a dev-dependency only.
