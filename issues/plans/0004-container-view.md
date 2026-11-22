# Plan 0004: Container/cgroup view
Issue: [0004](../0004-container-view.md) · ADRs: 0004, 0007

## Goal
A `docker stats`-like table across all nodes: CPU, memory, IO and net per container/unit, with sparklines and drill-down to processes.

## Scope / non-goals
- In: cgroup v2 discovery and classification, metrics, net via netns, grouping/sorting, lazy names for Docker/Podman, drill-down.
- Out: cgroup v1 (deferred, ADR 0004); talking to runtime APIs/sockets; k8s pod names beyond what the cgroup path gives.

## Design
- **Discovery**: the on-demand scan lists cgroup dirs under `/sys/fs/cgroup` to depth 4 (`/sys/fs/cgroup/*/ */*/ ...` globs, no `find` dependency).
- **Classification** (`ct-collect`, pure, table-driven, unit-tested):
  | Pattern | Kind | Name |
  |---|---|---|
  | `lxc.payload.<name>` | Incus/LXC | `<name>` |
  | `docker-<id>.scope`, `/docker/<id>` | Docker | short id -> lazy name |
  | `libpod-<id>.scope`, `libpod-conmon-*` (ignored) | Podman | short id -> lazy name |
  | `machine-<name>.scope` | nspawn/VM | `<name>` |
  | `kubepods*/pod<uid>/<cid>` | k8s | pod uid / container id |
  | `*.service`, `user@<uid>.service` | systemd unit / user | unit name / uid |
- **Metrics** per cgroup with one `head` call over many files: `cpu.stat` (usage_usec), `memory.current`, `memory.stat` (anon/file), `io.stat` (rbytes/wbytes summed over devices), `pids.current`. CPU % = Δusage_usec / Δuptime.
- **Net**: first PID from `cgroup.procs` -> `/proc/<pid>/net/dev`. If it equals the host's netns (same inode as `/proc/1/ns/net`, readable only with privileges; otherwise compare the interface sets), show `host`. Unreadable shows `n/a`.
- **Names**: Docker/Podman IDs resolved via `docker ps --format` / `podman ps --format` only on Tier 1/2, or Tier 0 if the CLI exists and is callable. Cached per node, refreshed every 30 s. Otherwise show the 12-char short id.
- **Grouping**: none / container / unit / user / node, toggled with `g`. Sort keys like the process table.
- **Drill-down**: Enter on a row filters the process table by cgroup path (needs `/proc/<pid>/cgroup` in the process scan).

## Steps
- [ ] `ct-proto`: `CgroupId`, `CgroupKind`, `CgroupSample`.
- [ ] Classifier + table tests (paths from Debian/Incus, Docker, Podman rootless, nspawn, k3s; neutral names).
- [ ] Probe: cgroup scan section.
- [ ] Net via netns + host detection.
- [ ] Container tab table + sparklines + grouping.
- [ ] Lazy name resolution (Tier 1/2 first).
- [ ] Drill-down.

## Testing
Classifier and metrics parsing with fixtures. A manual matrix: Incus host, Docker host, rootless Podman user session.

## Risks / open points
- To verify: can a non-root user read `/proc/<pid>/net/dev` of a process in another user namespace (unprivileged Incus)? If not, net needs Tier 2 (ADR 0007).
- Rootless Podman cgroups live under `user@<uid>.service/...`. Classify by the innermost matching pattern.
- Nested containers (Docker inside Incus) appear twice. Show the inner one indented under its parent.
