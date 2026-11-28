# 0028: Rough edges of the batched probe commands
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
Low-severity findings from the review of #0023:
- A cgroup that appears (or changes its first PID) between the two walks has no `N` line; its network can show as `Host` for one tick (from code).
- `proc_probe.sh`: old dash may return 2 instead of 126 on E2BIG, so the fallback would not run (unverified).
- The batched fallback takes seconds per tick beyond tens of thousands of processes (timed with a stub).
- `cgroup_probe.sh`: a vanished `cgroup.procs` prints a shell error because stderr is redirected after the input.
- `-ge 126` also matches a signal-killed `grep`; `-eq 126` is tighter (harmless duplicates today).
## Acceptance criteria
- Each point is fixed or documented as accepted.
