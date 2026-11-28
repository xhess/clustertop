# 0020: Exceeding the process tick cap reconnects forever
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-28 (commit "fix(session): truncate over-cap scan ticks")
## Description
`MAX_PROC_TICK_BYTES` (2 MiB, `crates/ct/src/session.rs`) ends the scan session when exceeded. With long invalid-UTF-8 command lines (3x after replacement) roughly 1700-2000 processes would exceed it, so the process list never updates. From arithmetic only, not run.
## Acceptance criteria
- Over-cap ticks are truncated or entries skipped instead of ending the session; a test covers it.
## Notes
- Confirmed by a test and with the real probe: 2000 processes with 300-byte invalid-UTF-8 command lines gave about 1.5 MB raw and 2.5 MB after replacement, over the cap. The cgroup scan had the same code and kept whole `memory.stat` and `cgroup.procs` files.
- Fix (`crates/ct-collect/src/tick_buffer.rs`): processes get 4 MiB for stat and cgroup lines and 2 MiB for command lines. Over budget, the user holding the most loses their latest entry; a lost command line shows as `[comm]`. Cgroups keep only the lines the parser reads, then whole trailing cgroups are left out (deepest levels first). Panel titles show how many entries were omitted; shortened command lines are not counted.
- Limits of the sharing: it is per UID, so a user with many subordinate UIDs counts as several; cgroups are not shared per user.
- Left unchanged: the metrics tick cap (seven files of at most 64 KiB each) and the line cap (probe lines are bounded by `head`, `grep` and kernel limits). Agent limits: #0024. Probe argument limit: #0023.
