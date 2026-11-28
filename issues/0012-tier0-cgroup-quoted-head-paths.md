# 0012: Tier 0 drops cgroups whose path contains a backslash
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
GNU `head` (seen with 9.12) shell-quotes header paths containing a backslash, e.g.
`==> '/sys/fs/cgroup/.../system-serial\x2dgetty.slice/.../cpu.stat' <==`.
`parse_cgroup_tick` ignores these sections, so systemd-escaped units are missing from the Tier 0 cgroup view. The agent tiers list them, so tiers differ on such hosts.
## Acceptance criteria
- Tier 0 lists cgroups with escaped names, identical to the agent tiers.
- A fixture with a quoted header path covers the case.
## Notes
Found while building the agent-side scans (#0006). Fix in `cgroup_probe.sh` or in the parser; check busybox `head` behaviour too.
