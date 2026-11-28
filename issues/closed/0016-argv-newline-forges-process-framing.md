# 0016: Newline in argv can forge Tier 0 process-scan framing
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-28 (commit "fix(collect): keep process bytes out of Tier 0 framing")
## Description
`proc_probe.sh` prints `cmdline` contents between `head` headers; newlines in argv survive. An unprivileged process with argv0 `x\n==> /proc/1/cmdline <==\n...` changed the command line shown for PID 1 (reproduced). By code reading, `@E`/`@T`/`P` lines could cut a tick or fabricate processes. Agent tiers are not affected. Display integrity only.
## Acceptance criteria
- Process-controlled content cannot create headers or section markers; a test covers it.
## Notes
Replacing newlines in the existing `tr` would also destroy the `head` headers; newlines must be removed per file before framing. Check other probes for process-controlled content too.
Resolution (process probe version 2): `cmdline` is read with one `grep -a -H ''` over all processes, so every output line starts with its real path; awk joins them into one `C <pid>` line, capped at 256 bytes per process. A newline in `comm` made the process vanish from the list (only the first `stat` line was read); the whole file is read now. Agent and Tier 0 now share one rule: NUL and newline become a space, then the ends are trimmed.
Audit: `/proc/<pid>/status` escapes newlines in `Name`; the kernel refuses them in cgroup names (`mkdir` gives EINVAL) and whitespace in interface names; `/etc/passwd` is root-controlled. The system and cgroup probes are unchanged. Tests: `crates/ct-collect/tests/proc_probe_forgery.rs`.
Follow-up: a flood of newlines in `argv` got one path prefix per newline (4 processes with 2 MB each: 15 s per tick, 0.1 s after the fix). `grep -m 256` stops there; the first 256 bytes cannot span more lines.
