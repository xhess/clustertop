---
name: ct-probe-authoring
description: Rules for writing and testing the Tier 0 remote probe (POSIX sh script streamed over `ssh -T`, reading /proc and cgroup v2) and its output format. Use when editing the probe script, its parser in ct-collect, or anything that runs on remote nodes without the agent.
---

# Tier 0 probe

The probe is a POSIX `sh` script embedded in `ct-collect` (`include_str!`) and fed to `ssh -T <node> sh -s` on stdin. Nothing is written to the remote disk (AGENTS.md rule 5).

## Constraints
- POSIX sh only: no bash-isms (`[[ ]]`, arrays, `local` is tolerated by dash/busybox but avoid relying on it), no `$RANDOM`, no `printf %q`.
- Allowed tools: shell builtins, `cat`, `head`, `sleep`, `printf`. Do not rely on fractional `sleep`; probe for it once at startup. Avoid `awk`/`sed`/`grep` in the hot loop; parse client-side.
- Minimise forks per tick: read many files with one `cat` (e.g. `cat /proc/[0-9]*/stat 2>/dev/null`), never a loop forking per PID.
- Process scan only when the client requests it (control line on stdin or restart with a flag).
- Tolerate missing files and permission errors silently (`2>/dev/null`); the client marks data `n/a`.
- Read-only: never write, never `kill`, never touch anything outside `/proc`, `/sys/fs/cgroup`, `/sys/class/net`, `/etc/os-release`.

## Output framing
- Delivery: the whole script is one `{ ...; }` group (parsed fully before running). It is fed to `ssh -T <host> sh -s` (or after `CTNEEDPROBE`, see plan 0006). Remote commands given to ssh must be wrapped in `sh -c '...'`, because the login shell may be fish.
- First line: `CTPROBE <script-version>`.
- Each tick: `@T <contents of /proc/uptime>`, then **one** `head -c 65536 <file> <file> ...` call. It prints every file under a `==> path <==` header in a single fork (always pass ≥2 paths so headers appear). The tick ends with `@E`.
- The client computes all deltas using the node's own uptime, never local receive time.
- Bump the script version when the framing or sections change; the parser must reject unknown versions cleanly.
- On-demand scans (processes, cgroups) run in a separate ssh session that the client kills when the view is hidden.

## Testing
```
sh -n probe.sh && dash -n probe.sh && busybox sh -n probe.sh   # syntax
dash probe.sh </dev/null | head                                  # local run
```
Capture real output to fixtures and add a parser test for each new section. Test as non-root too (permission-denied paths).
