# ADR 0004: Container grouping via cgroups
## Status
Accepted
## Date
2026-11-22
## Context
Containers should be visible without per-runtime clients; many runtimes exist.
## Decision
Group by cgroup v2 path patterns (Incus/LXC `lxc.payload.*`, Docker, Podman `libpod-*`, nspawn `machine-*`, systemd units, k8s). CPU/mem/io from cgroup files. Net via `/proc/<init-pid>/net/dev` (netns); host-network containers show n/a. Names resolved lazily via runtime CLI when present. Group/sort selectable: none, container, systemd unit, user, node.
## Consequences
cgroup v1 deferred. Names for Docker/Podman may fall back to short IDs.
