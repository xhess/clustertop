# 0019: Process scan cost grows with total argv size
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-30 (commit "fix(probe): read only the start of each command line")
## Description
`grep` and `tr` in `proc_probe.sh` read every cmdline in full (`-m 256` limits lines, not bytes), so unprivileged processes with huge argv raise the CPU cost per tick. Measured: 100 forks with 6 MB argv gave 2.5 s per tick (GNU), 9.5 s (busybox); 6 MB needs a raised stack limit. Output kept flowing.
## Acceptance criteria
- Per-process read cost is bounded, or the limit is accepted and documented; framing stays unforgeable.
## Notes
Related: Tier 0 now needs `grep` with `-a`, `-H`, `-m` (not all POSIX). A grep lacking `-m` fails silently (obsolete since the fix: the process probe no longer uses `grep`); a missing tool leaves an empty view without a message. AGENTS.md rule 5 says "only POSIX sh + /proc". Not tested with dash or mawk (when opened; see below).
- Fix: `proc_probe.sh` reads `head -c 256` of each `cmdline` instead of `grep -a -H -m 256`. The paths carry 256 extra slashes, so each real header is longer than 256 bytes and no content can imitate one. Output to the client is unchanged (probe version 2). The process probe no longer needs `grep`; no new tool.
- The agent was already bounded (`take(256)`): about 6 ms per scan without and 8 ms with 100 processes of 2 or 6 MB argv.
- Measured, one Tier 0 tick, median wall time, 100 processes with that argv (before / after): 2 MB: GNU 0.30 / 0.03 s, busybox 1.04 / 0.02 s. 6.2 MB: GNU 0.93 / 0.02 s, busybox 3.03 / 0.02 s. Without them 0.02 / 0.02 s.
- Many processes (before / after): 3000: GNU 0.13 / 0.14 s, busybox 0.19 / 0.13 s. 9000: GNU 0.31 / 0.42 s, busybox 0.45 / 0.32 s.
- Cost of the long paths: one `head` takes about 7000 processes at a 2 MiB argument limit (before: tens of thousands). Beyond that the probe splits by globs over the last PID digit, then the last two. A call of the second level that still exceeds the limit is not split further: the command lines of its PIDs are dropped without a message (shown as `[comm]`). By arithmetic that needs about 700000 processes at a 2 MiB limit, or 45000 at 128 KiB.
- "busybox" means its `sh`, `awk`, `grep` and `head` (1.36.1) with GNU `tr`.
- Verified in review, in a Debian trixie container, with dash and mawk: slashes kept in glob results, framing and both split levels work, hostile payloads contained.
- Verified with busybox `sh`, `awk` and `head`: no split and the first split level in review; the second level by `proc_probe_splits_command_lines_by_pid` on the development host, added afterwards.
- Not verified: busybox `tr`, a real remote node.
- Still true: a missing tool leaves the view empty without a message. Rule 5 is covered by ADR 0013.
