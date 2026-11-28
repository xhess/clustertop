# 0014: Control characters in names reach the terminal
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
Process command lines (any local user) and cgroup names (delegated cgroups) may contain ESC and other control characters. No sanitising was found in `ct-tui` or `ct`; ratatui 0.29 keeps ESC in the buffer. That it is then written raw to the terminal is inferred, not tested.
## Acceptance criteria
- Control characters (and ideally bidi overrides) are replaced for all tiers before rendering.
- A test covers process and cgroup names.
## Notes
Found in the review of 0012.
