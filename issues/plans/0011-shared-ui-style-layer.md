# Plan 0011: Shared UI style layer and render snapshots
Issue: [0011](../closed/0011-shared-ui-style-layer.md) · ADRs: 0005, 0010

## Goal
One module (`crates/ct-tui/src/ui_kit.rs`) owns all visual primitives; every view uses it; snapshots prove the views agree.

## Scope / non-goals
- In: bars, panel blocks, formatting, state labels, markers, ellipsis, footer/help key table, migration of all views, `insta` snapshots, docs.
- Out: new features, key bindings, protocol or collector changes, theme colours, chart widgets (`cpu_chart`, `net_chart`) internals.

## Design
- Rules: bar `[■■□□]` (width `BAR_MIN..=BAR_MAX`, fits the space left in the row); percent with one decimal; rates always `/s`; truncation ends in `…`; node state labels `UP (Tier0)`, `STALE`, `CONNECTING`, `DOWN: reason`; node marker is a coloured `■ `.
- `ui_kit` API: `Skin` (theme styles), `panel`, `inline_bar`, `bar_width`, `pct`, `bytes`, `rate`, `rate_pair`, `uptime`, `state_label`, `state_color`, `marker`, `ellipsize`, `fit`, `fit_right`, `clip_line`, `lines`, `Hint`, `footer_hints`, `HELP_ROWS`.
- `clip_line` is applied by the single `lines()` renderer so no panel clips silently.
- Footer: one `HINTS` table with a tab/mode mask; `p` shows `dash` while the process view is open.
- Help overlay height is derived from its content.

## Steps
- [x] `ui_kit` module with unit tests; `view.rs` migrated (refactor commit, then the visible fixes as `fix` commits where separable).
- [x] `insta` dev-dependency, fixtures, snapshot tests (test commit); drop pure duplicate render tests.
- [x] Docs: `cargo insta review` workflow.
- [x] Real captures with `scripts/screenshot.sh`, compare with the previous round.

## Testing
Unit tests per formatter; snapshots for 7 views x 1/2 nodes x 2 sizes.

## Risks / open points
- Always-one-decimal percentages make the per-core cells two columns wider, so fewer columns fit.
- Container IO/NET columns widen to hold `/s`.

## Changes
- 2026-11-23: bars use `bar_width(avail)` clamped to 3..=24 everywhere; rate-pair columns are 17 wide; footer drops the theme name when keys fill the row.
