# 0012: Tier 0 drops cgroups whose path contains a backslash
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-28 (commit "fix(collect): unquote head header paths in the cgroup probe output")
## Description
GNU `head` (seen with 9.12) shell-quotes header paths containing a backslash, e.g.
`==> '/sys/fs/cgroup/.../system-serial\x2dgetty.slice/.../cpu.stat' <==`.
`parse_cgroup_tick` ignores these sections, so systemd-escaped units are missing from the Tier 0 cgroup view. The agent tiers list them, so tiers differ on such hosts.
## Acceptance criteria
- Tier 0 lists cgroups with escaped names, identical to the agent tiers.
- A fixture with a quoted header path covers the case.
## Notes
Found while building the agent-side scans (#0006). Fix in `cgroup_probe.sh` or in the parser; check busybox `head` behaviour too.
Resolution: fixed in the parser (`parse_cgroup_tick`), which decodes the shell-quoted forms; the probe is unchanged because avoiding `head` quoting would cost a fork per file. busybox `head` 1.36.1 prints paths unquoted. Tests: `crates/ct-collect/tests/cgroup_quoted_paths.rs`.
