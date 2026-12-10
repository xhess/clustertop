# 0028: Rough edges of the batched probe commands
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-12-10
## Description
Low-severity findings from the review of #0023:
- A cgroup that appears (or changes its first PID) between the two walks has no `N` line; its network can show as `Host` for one tick (from code).
- `proc_probe.sh`: old dash may return 2 instead of 126 on E2BIG, so the fallback would not run (unverified).
- The batched fallback takes seconds per tick beyond tens of thousands of processes (timed with a stub). Resolved for `proc_probe.sh` by #0019 (splits by glob); not timed beyond 9000 processes.
- `cgroup_probe.sh`: a vanished `cgroup.procs` prints a shell error because stderr is redirected after the input.
- `-ge 126` also matches a signal-killed `head` (`grep` before #0019); `-eq 126` is tighter. A `head` killed mid-output followed by another can also append one command line to the previous process (from code).
## Acceptance criteria
- Each point is fixed or documented as accepted.
## Resolution
- `cgroup_probe.sh` two-walk race: accepted and documented in `cgroup_probe.sh`; transient for one tick and resolves on the next tick.
- `proc_probe.sh` E2BIG exit code: check `[ "$ct_rc" -eq 126 ] || [ "$ct_rc" -eq 2 ]` so both POSIX 126 and old dash status 2 trigger the fallback, while signal-killed `head` (`> 128`) does not.
- `proc_probe.sh` batched fallback scaling: accepted; already resolved by #0019's glob splitting.
- `cgroup_probe.sh` vanished `cgroup.procs`: fixed by redirecting `2>/dev/null` before `<"$ct_d/cgroup.procs"` (and similarly for `/proc/uptime`).
- `proc_probe.sh` mid-output kill: fixed by printing a trailing `\n` in `ct_head` (while preserving `$?`) so a subsequent header always starts on a new line.
