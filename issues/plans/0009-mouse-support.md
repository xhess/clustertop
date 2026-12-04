# Plan 0009: Mouse support (tabs, column sorting, table scrolling)

Issue: [0009](../0009-mouse-support.md)

## Goal

Add optional, non-intrusive mouse interaction to `clustertop`: clicking header tabs, clicking sortable column headers in `Processes` and `Containers`, clicking rows to select, and scrolling tables with the mouse wheel, with reliable mouse-capture teardown on normal exit and panic.

## Scope / non-goals

- In:
  - `EnableMouseCapture` / `DisableMouseCapture` in `TerminalGuard::enter`, `Err` cleanup, `Drop`, and a chained panic hook.
  - Forwarding only actionable mouse events (`Down(Left)`, `ScrollUp`, `ScrollDown`) in `"ct-tui-input"` so pointer movement never triggers redraws.
  - `HitMap` stored in `RefCell<HitMap>` on `TuiState` (preserving `pub fn render(frame: &mut Frame, state: &TuiState)`), populated directly from rendered `Rect`s in `view.rs`.
  - Clickable header tabs (`All`, per-node, `Containers`, `Config`).
  - Clickable sortable column headers in `Processes` (full & side pane) and `Containers` (tab & side pane).
  - Row selection and wheel scrolling in `Processes` (`proc_selected: Option<(NodeId, u32)>`, `proc_scroll: usize`) and `Containers` (`cgroup_selected` / `cgroup_selected_key`).
  - Overlay gating: ignore background hit regions while Help or Config modals are open.
  - Unit & integration tests in `crates/ct-tui`.
- Non-goals:
  - Changing any keyboard shortcuts or default visual layout (all existing `insta` snapshots remain unchanged).
  - Dragging, right-click menus, or Config-tab mouse editing.

## Design

1. **Terminal capture & panic safety (`crates/ct-tui/src/app.rs`)**:
   - Install a one-time chained panic hook (`std::sync::Once` + `std::panic::take_hook`/`set_hook`) that disables raw mode, disables mouse capture, leaves the alternate screen, and shows the cursor before delegating to the previous hook.
   - `TerminalGuard::enter()` executes `EnterAlternateScreen, EnableMouseCapture`; its error path and `Drop` execute `DisableMouseCapture, LeaveAlternateScreen`.
   - `InputEvent::Mouse(MouseEvent)`: forwarded from `"ct-tui-input"` only for `MouseEventKind::Down(MouseButton::Left) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown`.
   - `TuiState::handle_mouse(&mut self, mouse: MouseEvent) -> bool` returns whether state changed so no-op clicks/scrolls do not force unnecessary redraws.

2. **Hit-testing (`HitMap` in `crates/ct-tui/src/app.rs`, populated in `view.rs`)**:
   - `TuiState` holds `pub(crate) hit_map: RefCell<HitMap>` (implements `Debug`, `Clone`, `Send`).
   - Cleared at the start of `render_screen`.
   - When `state.show_help` is true or a Config modal is open (`!matches!(state.config_ui.modal, ConfigModal::None)`), body/header hit regions are left empty (clicking while help is open closes help).
   - `append_tab_bar` records `(Rect::new(x, area.y, w, 1), tab_idx)` for each tab, clipped to `area.x + area.width`.
   - `render_processes_panel` and `render_side_processes_panel` record clickable column header `Rect`s (`NODE`, `PID`, `CPU%`, `MEM`, `COMMAND` -> `ProcSort`), `proc_area`, and each rendered row's `(Rect, (NodeId, u32))`.
   - `render_containers_panel` and `render_side_containers_panel` record clickable column header `Rect`s (`NODE`, `NAME`, `CPU%`, `MEM`, `IO R/W`, `NET RX/TX`, `PIDS` -> `CgroupSort`), `cgroup_area`, and (on the Containers tab) each rendered `ContainerDisplayItem::Row`'s `(Rect, select_idx, NodeId, CgroupId)`.

3. **Processes scroll & selection**:
   - `proc_selected: Option<(NodeId, u32)>` (defaults to `None`) and `proc_scroll: usize` (defaults to `0`).
   - `build_process_rows` supports skipping `proc_scroll` rows (clamped to valid range so scrolling never overshoots past the end) and returns the visible slice; when `proc_selected` matches a row, render it with `skin.selected()`.
   - When `proc_scroll == 0` and `proc_selected.is_none()`, output is byte-for-byte identical to before.
   - Wheel over `proc_area` scrolls `proc_scroll` by `±3`; wheel over `cgroup_area` calls `move_cgroup_selection(self, ±1)`.

## Steps

- [x] Add `HitMap`, `InputEvent::Mouse`, `TerminalGuard` mouse capture + chained panic hook, `proc_selected`/`proc_scroll`, and `TuiState::handle_mouse` in `crates/ct-tui/src/app.rs`.
- [x] Populate `HitMap` during rendering in `crates/ct-tui/src/view.rs` (header tabs, Processes full/side headers/rows/area, Containers tab/side headers/rows/area, overlay gating) and render `proc_selected` / `proc_scroll`.
- [x] Add comprehensive tests in `crates/ct-tui/tests/render_snapshot.rs` covering tab clicks, column sort clicks + direction toggle, row selection clicks, wheel scrolling, and overlay gating, and verify `./scripts/check.sh`.

## Changes
- 2026-12-04: Added `CgroupSort::Kind` (clickable `KIND` header + `s` cycling + config persistence), clickable `CPU [...]` / `Net [...]` panel mode-toggle titles, and clickable node rows/stripes on Overview (`Nodes`, `Cores`, `Memory`, `CPU [normalized]`, `Net [per-node]`).

## Testing

- `cargo test --workspace` (all existing `insta` snapshots unchanged)
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo fmt --all --check`
- `./scripts/check.sh`

## Risks / open points

- Must ensure `RefCell::borrow_mut()` in `render_screen` and `RefCell::borrow()` in `handle_mouse` never overlap (they run sequentially on the main loop thread; clone hit data out before mutating `self` in `handle_mouse`).
