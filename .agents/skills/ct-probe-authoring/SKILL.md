---
name: ct-probe-authoring
description: Rules for writing and testing the Tier 0 remote probe (POSIX sh script streamed over `ssh -T`, reading /proc and cgroup v2) and its output format. Use when editing the probe script, its parser in ct-collect, or anything that runs on remote nodes without the agent.
---

# Tier 0 probe

There are three probe scripts (`probe.sh` for the system, `proc_probe.sh` for processes, `cgroup_probe.sh` for cgroups). Each is a POSIX `sh` script embedded in `ct-collect` (`include_str!`) and fed to `ssh -T <node> sh -s` on stdin. Nothing is written to the remote disk (AGENTS.md rule 5).

## Constraints
- POSIX sh only: no bash-isms (`[[ ]]`, arrays, `local` is tolerated by dash/busybox but avoid relying on it), no `$RANDOM`, no `printf %q`.
- Allowed tools: shell builtins, `head`, `sleep`, `printf`; `readlink` (cgroup probe, optional); `awk`, `tr` and `getconf` (process probe; `getconf` optional). Anything else needs a reason in the commit body. Check for required tools at startup. Do not rely on fractional `sleep`; probe for it once at startup. Parse client-side; use `awk`/`tr` only where framing needs it.
- Must work with GNU and busybox tools; `awk` implementations differ on NUL bytes, so translate them before `awk` sees them.
- Minimise forks per tick: read many files with one `cat` (e.g. `cat /proc/[0-9]*/stat 2>/dev/null`), never a loop forking per PID.
- No external command may get a file list that grows with the node: the kernel limits the arguments of one `exec` (at least 128 KiB). `printf` and `for` expand globs inside the shell and are safe. The cgroup probe gives `head` batches by size; the process probe splits its single `head` by globs over the last PID digits when it cannot be executed. Mind that growing `"$@"` item by item is slow in some shells, so keep batches small (#0023).
- Process scan only when the client requests it (control line on stdin or restart with a flag).
- Tolerate missing files and permission errors silently (`2>/dev/null`); the client marks data `n/a`.
- Read-only: never write, never `kill`, never touch anything outside `/proc`, `/sys/fs/cgroup`, `/sys/class/net`, `/etc/os-release`, `/etc/passwd`.

## Output framing
- Delivery: the whole script is one `{ ...; }` group (parsed fully before running). It is fed to `ssh -T <host> sh -s` (or after `CTNEEDPROBE`, see plan 0006). Remote commands given to ssh must be wrapped in `sh -c '...'`, because the login shell may be fish.
- First line: `CTPROBE <script-version>`.
- Each tick: `@T <contents of /proc/uptime>`, then **one** `head -c 65536 <file> <file> ...` call. It prints every file under a `==> path <==` header in a single fork (always pass ≥2 paths so headers appear). The tick ends with `@E`.
- The client computes all deltas using the node's own uptime, never local receive time.
- Bump the script version when the framing or sections change; the parser must reject unknown versions cleanly.
- On-demand scans (processes, cgroups) run in a separate ssh session that the client kills when the view is hidden.

## Process-controlled bytes
Any local user chooses `cmdline` and `comm`; delegated users and containers choose cgroup and interface names. Such bytes must never be able to start a line, or they forge headers, ticks and entries (issues #0016, #0018).
- Every line carrying process-controlled content starts with a fixed prefix added by the probe (`C <pid>\t...`). `grep -H` paths serve the same purpose. Never pass such files on raw between `==> path <==` headers: they can imitate a header.
- The one exception inside the node: the process probe feeds `head -c 256` output to its own `awk`, with paths spelled so (256 extra slashes) that every real header is longer than any content (#0019). `awk` treats only such lines as headers.
- A file that may contain newlines (`comm` in `stat`, `cmdline`) is read whole and joined into one line. Newlines and NULs become spaces; the agent applies the same rule.
- Bound the cost at the source: read no more than needed (`head -c`), so that no tool works through a whole command line (#0019). A line limit (`grep -m`) does not bound bytes.
- Names that become `head` headers must not contain newlines: skip them.
- Agent code builds the parsed structures directly (`ProcTickBuilder`, `CgroupTickBuilder`), never text to be parsed.
- Test with hostile values against the real probe (`tests/proc_probe_forgery.rs`, `tests/cgroup_quoted_paths.rs`).

## Testing
```
sh -n probe.sh && dash -n probe.sh && busybox sh -n probe.sh   # syntax
dash probe.sh </dev/null | head                                  # local run
```
Capture real output to fixtures and add a parser test for each new section. Test as non-root too (permission-denied paths).
