# 0023: Cgroup probe shows nothing on nodes with thousands of cgroups
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
`cgroup_probe.sh` passes six paths per cgroup to one `head` call. Beyond the kernel's argument limit the call fails with "Argument list too long" (discarded), so the tick holds no cgroup at all. A local `head` run with 6000 paths worked and one with 30000 paths failed (ARG_MAX 2 MiB); the probe itself was not run on such a node. Any delegated user or container can create cgroups.
## Acceptance criteria
- The probe delivers cgroups (all, or the shallow ones first) however many exist; a test covers it.
## Notes
- Found while fixing #0020.
