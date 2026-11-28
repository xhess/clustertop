# 0014: Control characters in names reach the terminal
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-28 (commit "fix(tui): neutralise control characters before they reach the terminal")
## Description
Process command lines (any local user) and cgroup names (delegated cgroups) may contain ESC and other control characters. No sanitising was found in `ct-tui` or `ct`; ratatui 0.29 keeps ESC in the buffer. That it is then written raw to the terminal is inferred, not tested.
## Acceptance criteria
- Control characters (and ideally bidi overrides) are replaced for all tiers before rendering.
- A test covers process and cgroup names.
## Notes
Found in the review of 0012.
Resolution: `render` ends with one pass over the screen buffer, so every view, tier and future field is covered while the data model (ids, filters, selection, config) keeps the original strings. Controls become U+FFFD, bidi formatting characters are dropped (`ct_proto::is_terminal_unsafe`). `--once --json` additionally writes DEL, C1 and bidi characters as `\uXXXX` (`serde_json` escapes only C0), so decoded values are unchanged; the `--once` text output already escapes through `Debug`. Node names and hosts come from the user's own CLI, config and ssh files; in the TUI they pass the same buffer pass. Tests: `crates/ct-tui/tests/control_characters.rs`, `crates/ct/src/headless.rs`.
