# 0019: Process scan cost grows with total argv size
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
`grep` and `tr` in `proc_probe.sh` read every cmdline in full (`-m 256` limits lines, not bytes), so unprivileged processes with huge argv raise the CPU cost per tick. Measured: 100 forks with 6 MB argv gave 2.5 s per tick (GNU), 9.5 s (busybox); 6 MB needs a raised stack limit. Output kept flowing.
## Acceptance criteria
- Per-process read cost is bounded, or the limit is accepted and documented; framing stays unforgeable.
## Notes
Related: Tier 0 now needs `grep` with `-a`, `-H`, `-m` (not all POSIX). A grep lacking `-m` fails silently; a missing tool leaves an empty view without a message. AGENTS.md rule 5 says "only POSIX sh + /proc". Not tested with dash or mawk.
