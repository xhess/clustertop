# 0020: Exceeding the process tick cap reconnects forever
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
`MAX_PROC_TICK_BYTES` (2 MiB, `crates/ct/src/session.rs`) ends the scan session when exceeded. With long invalid-UTF-8 command lines (3x after replacement) roughly 1700-2000 processes would exceed it, so the process list never updates. From arithmetic only, not run.
## Acceptance criteria
- Over-cap ticks are truncated or entries skipped instead of ending the session; a test covers it.
