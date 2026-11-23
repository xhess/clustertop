# 0004: Container/cgroup view
- Status: closed
- Type: feat
- Opened: 2026-11-22
- Plan: [plans/0004-container-view.md](plans/0004-container-view.md)
## Description
Detect runtime from cgroup v2 paths (Incus/LXC, Docker, Podman, nspawn, systemd). CPU, mem, io.stat, net via /proc/<pid>/net/dev of container init. Group/sort setting.
