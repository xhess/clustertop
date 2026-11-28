# 0018: Agent renders cgroup names unescaped into the tick text
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
`render_cgroup_tick` (`crates/ct-agent/src/scan.rs`) builds `==> path <==` headers from raw directory names and `cgroup_parser.rs` parses them back. On a fake tree on an ordinary filesystem, a name with newlines forged `@E` and hid later cgroups. On real cgroupfs `mkdir` with a newline fails with `EINVAL`, so this is hardening (defence in depth), low priority. Busybox `head` in Tier 0 prints names raw and relies on the same kernel rule.
## Acceptance criteria
- Names containing control characters cannot create framing, in the agent and the parser; a test covers it.
## Notes
Found in the review of v2026.11.0.15. Building `RawCgroupTick` directly instead of going through text would remove the class.
