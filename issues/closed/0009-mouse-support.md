# 0009: Mouse support (tabs, column sorting, table scrolling)
- Status: closed
- Type: feat
- Opened: 2026-11-23
- Closed: 2026-12-04
- Plan: [../plans/0009-mouse-support.md](../plans/0009-mouse-support.md)
## Description
Optional mouse interaction in the TUI (`EnableMouseCapture` / `DisableMouseCapture` on terminal enter/exit/panic): clicking tabs in the header bar, clicking column headers in `Processes` and `Containers` to sort (or toggle direction), clicking rows to select, and scrolling tables with the mouse wheel.

## Acceptance criteria
- Clicking a tab in the header switches to that tab (`All`, per-node, `Containers`, `Config`).
- Clicking a sortable column header in `Processes` or `Containers` selects that sort key (and toggles ascending/descending if already active).
- Mouse wheel scrolls/moves selection in `Processes` and `Containers`; clicking a row selects it.
- Terminal mouse capture is reliably disabled on normal exit and panic.

## Notes
- Scheduled for M4 alongside Config tab UI (`0005`).
- Hit-test regions should be stored/computed from the rendered layout `Rect`s in `ct-tui` without duplicating layout math.
