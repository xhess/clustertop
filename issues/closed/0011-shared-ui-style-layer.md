# 0011: Shared UI style layer and render snapshots
- Status: closed
- Type: chore
- Opened: 2026-11-23
- Closed: 2026-11-23 (commits 4165791 refactor, 66d2173 and the PIDS-column fix, 0b8542f snapshots)
- Plan: [plans/0011-shared-ui-style-layer.md](../plans/0011-shared-ui-style-layer.md)
- ADR: [0010](../../ADR/0010-shared-ui-style-layer.md)
## Description
Views render the same facts differently (bars, percent decimals, node state text, rate units, truncation, footer hints). Introduce one style module in `ct-tui` that all views use, and lock the result in with `insta` snapshot tests of fixed fixture data.
## Acceptance criteria
- `ct-tui` has a `ui_kit` module with bars, panel blocks, percent/byte/rate formatting, node state labels, node markers, ellipsis truncation and per-tab footer hints; duplicated helpers in `view.rs` are gone.
- Known inconsistencies fixed: Memory bars unbracketed; percent decimals 0/1 mixed; `UP` vs `Up (Tier0)`; Container IO without `/s`; disk bar width 12 vs 16 and missing `■` on the node tab; clipping without ellipsis; blank rows in the help overlay; `p procs` shown while `p` returns to the dashboard; no `t theme` hint on Containers.
- `insta` snapshots for overview, node tab, processes, tree, containers, config and help with one and two nodes at 190x43 and 100x30.
- The `cargo insta review` workflow is documented.
- `cargo build`, `test`, `clippy --all-targets` and `fmt --check` are clean.
## Notes
Behaviour other than the listed visual fixes must not change.
## Progress
- Plan, issue and ADR 0010 written.
- `ui_kit` module added and every view migrated; all listed inconsistencies fixed.
- 32 `insta` snapshots (7 views x 1/2 nodes x 2 sizes, plus node-state labels); workflow in `docs/testing.md`.
- Left as is: the Config tab footer has no `t theme` (the key is not handled there); `cpu_chart`/`net_chart` axis labels (`16c`, `8c`) are chart-internal.
