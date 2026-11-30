# 0017: Tabs in command lines show as U+FFFD
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-30 (commit "fix(tui): show a tab as a space")
## Description
The terminal sanitiser replaces tabs like other control characters; `sh -c` and awk command lines often contain tabs.
## Acceptance criteria
- A tab renders as a space.
## Notes
Resolution: `ct_proto::terminal_replacement` maps a tab to a space and every other `is_terminal_unsafe` character to U+FFFD; it is used by the screen buffer pass (bidi characters are still dropped there) and by `AgentRelease::printable_version` (TUI and `--once` text). The data model and `--once --json` keep the tab (JSON escapes it); the `--once` text of a node that is not up still escapes it as `\t` through `Debug`. The process filter and sort work on the original string. Tests: `crates/ct-tui/tests/control_characters.rs` (every view renders a tab exactly like a space), `ct-proto` unit tests.
