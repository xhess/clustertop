# clustertop (`ct`)

A btop-style terminal UI that shows **several Linux machines at once** instead of just the local one.
Combined CPU/memory/disk/network graphs, a merged process table and a per-container view, all read-only, all over SSH.

> Status: **skeleton / pre-alpha**. Nothing is implemented yet. See [`ADR/`](ADR) for the decisions and [`issues/`](issues) for the work.

## Goals

- Combined view of N nodes; stacked CPU chart (total cores, e.g. 4+4+8 = 16) or normalized per node; selectable.
- Tabs: *All nodes*, one tab per node, *Containers*, *Config*.
- Container/cgroup grouping for Incus/LXC, Docker, Podman, systemd-nspawn, systemd units. CPU, RAM, IO, net per container.
- Generic: works on any set of common Linux distros, no knowledge of any particular setup.
- Read-only. Live only (history is a non-goal: use Prometheus/Grafana).
- Node list is configurable in the TUI (add/remove/enable/disable); hints from `~/.ssh/config` and `known_hosts`.

## Backend tiers (see ADR 0003)

| Tier | Remote needs | Mechanism |
|---|---|---|
| 0 | `sh` + `/proc` | embedded probe script streamed via `ssh -T` |
| 1 | `ct` in `$PATH` | `ssh node ct agent --stdio` |
| 2 | `ct` + systemd unit | read-only daemon on a unix socket, bridged by `ct agent --connect` |

The TUI auto-detects the best tier per node.

## Language / layout

Rust, static musl binary. Cargo workspace in [`crates/`](crates): `ct-proto`, `ct-collect`, `ct-agent`, `ct-tui`, `ct` (binary).

## Project conventions

- Docs: [`AGENTS.md`](AGENTS.md) (contributors and AI agents), [`ADR/`](ADR) (decisions), [`docs/`](docs).
- Issues are plain markdown: `issues/` (open), `issues/closed/`, `issues/plans/`. See [`issues/README.md`](issues/README.md).
- Commits use prefixes `feat|fix|bug|doc|chore|refactor|test|ci|perf|style`.
- Versions: `vYYYY.MM.major.minor` git tags, see [`docs/versioning.md`](docs/versioning.md). Releases tracked in [`RELEASES.md`](RELEASES.md).
- Packaging for distros (deb/pkg) and Ansible deployment live outside the program core; see [`ansible/`](ansible).

## License

Not yet chosen (see issue 0001).
