# 0016: Newline in argv can forge Tier 0 process-scan framing
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
`proc_probe.sh` prints `cmdline` contents between `head` headers; newlines in argv survive. An unprivileged process with argv0 `x\n==> /proc/1/cmdline <==\n...` changed the command line shown for PID 1 (reproduced). By code reading, `@E`/`@T`/`P` lines could cut a tick or fabricate processes. Agent tiers are not affected. Display integrity only.
## Acceptance criteria
- Process-controlled content cannot create headers or section markers; a test covers it.
## Notes
Replacing newlines in the existing `tr` would also destroy the `head` headers; newlines must be removed per file before framing. Check other probes for process-controlled content too.
