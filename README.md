# clustertop (`ct`)

A btop-style terminal UI that shows **several Linux machines at once** instead of just the local one.
Combined CPU/memory/disk/network graphs, a merged process table and a per-container view, all read-only, all over SSH.

> Status: **skeleton / pre-alpha**. Nothing is implemented yet. See [`ADR/`](ADR) for the decisions and [`issues/`](issues) for the work.

## Goals

- Combined view of N nodes; stacked CPU chart (total cores, e.g. 4+4+8 = 16) or normalized per node; selectable.
- Single-node tab: CPU chart stacked by mode (user, nice, sys, iowait, irq, steal); stack height = total + iowait, and agents without a mode breakdown show `n/a` for the modes they cannot split.
- Tabs: *All nodes*, one tab per node, *Containers*, *Config*.
- Container/cgroup grouping for Incus/LXC, Docker, Podman, systemd-nspawn, systemd units. CPU, RAM, IO, net per container.
- Generic: works on any set of common Linux distros, no knowledge of any particular setup.
- Read-only. Live only (history is a non-goal: use Prometheus/Grafana).
- Node list is configurable in the TUI (add/remove/enable/disable); hints from `~/.ssh/config` and `known_hosts`.

## Backend tiers (see ADR 0003)

| Tier | Remote needs | Mechanism |
|---|---|---|
| 0 | `sh`, `/proc`, GNU or busybox tools | embedded probe script streamed via `ssh -T` |
| 1 | `clustertop` in `$PATH` | `ssh node` runs `clustertop agent --auto` (`agent --stdio` serves the same protocol directly) |
| 2 | `clustertop` + systemd units | read-only daemon (user `clustertop`) on a unix socket for group `clustertop` (ADR 0007), bridged by `clustertop agent --connect` |

The TUI auto-detects the best tier per node in one ssh round trip (`CTAGENT <tier> <proto>` or `CTNEEDPROBE`, falling back to Tier 0 on a missing, refusing or incompatible agent). Root SSH users get full visibility already with Tier 1. On Tier 1 and 2, process and container scans run over the same connection and only while their view is visible; Tier 0 nodes use a separate ssh session per scan. When a scan or frame exceeds its budget, the panel title shows how many entries were omitted (protocol 2 agents and Tier 0; protocol 1 agents truncate silently). To bound its memory, an agent keeps previous cgroup values of about 256 KiB per client. With short ids that is several hundred containers with their own network, or roughly 2000 cgroups on the host network; longer ids or more interfaces mean fewer. Cgroups beyond that have no rates: protocol 2 flags them so the TUI shows `—` instead of `0` for CPU, IO and isolated network rates (sorting treats them as `0`); protocol 1 agents and Tier 0 show `0`.

Process and container scan budgets are shared max-min fairly between owners so one user or container cannot displace others. Entries under `user.slice/user-<uid>.slice` count toward that UID, entries under a container cgroup count toward the outermost container, and everything else counts by UID (processes) or the path up to the first non-slice (cgroups). Known limits of this rule: hosts without `systemd-logind` have no user slices and hosts without cgroup v2 have no cgroups to group by, so subordinate UIDs count separately there; subordinate UIDs used outside user slices and containers (for example in a service or batch job without a logind session) also count separately; and anyone allowed to create containers (such as restricted Incus/LXD projects or Kubernetes pods) can create multiple owners without root-equivalent rights.

For a node served by an agent, the TUI and `--once` show the agent release and negotiated protocol (`agent 2026.12.6 p2`, in `--once --json` the `agent` object, `null` otherwise). `≠client` (`differs_from_client`) marks a release or protocol other than the client's. On a single node's view a matching agent is on the CPU panel border; a differing one follows the state in the header.

### Tier 2 setup (optional, per node)

Units live in [`packaging/systemd/`](packaging/systemd). Install `clustertop` as `/usr/bin/clustertop`, then:

```sh
install -m 644 packaging/systemd/sysusers.d/clustertop.conf /usr/lib/sysusers.d/
install -m 644 packaging/systemd/clustertop-agent.socket packaging/systemd/clustertop-agent.service /etc/systemd/system/
systemd-sysusers
systemctl enable --now clustertop-agent.socket
usermod -aG clustertop <ssh-user>      # group membership = may read all process metadata (ADR 0007)
```

After copying newer units, run `systemctl daemon-reload`. Before removing them, run `systemctl disable --now clustertop-agent.socket`, which also stops the daemon and removes the socket file.

The daemon runs as user `clustertop` with only `CAP_SYS_PTRACE` and `CAP_DAC_READ_SEARCH`, serves a closed read-only protocol on `/run/clustertop/agent.sock` (mode 0660, group `clustertop`), has no network listener and exits after 60 s without clients.

The binary is installed as `clustertop`; `ct` is an optional symlink (ADR 0008).

## Language / layout

Rust, static musl binary. Cargo workspace in [`crates/`](crates): `ct-proto`, `ct-collect`, `ct-agent`, `ct-tui`, `clustertop` (binary, in `crates/ct`).

## Project conventions

- Docs: [`AGENTS.md`](AGENTS.md) (contributors and AI agents), [`ADR/`](ADR) (decisions), [`docs/`](docs).
- Issues are plain markdown: `issues/` (open), `issues/closed/`, `issues/plans/`. See [`issues/README.md`](issues/README.md).
- Commits use prefixes `feat|fix|doc|chore|refactor|test|ci|perf|style`, enforced by `.githooks/commit-msg` (run `scripts/install-hooks.sh` once).
- Versions: `vYYYY.MM.major.minor` git tags, see [`docs/versioning.md`](docs/versioning.md). Releases tracked in [`RELEASES.md`](RELEASES.md), cut with `scripts/release.sh`.
- Packaging (musl tarball, .deb, Arch PKGBUILD, [`packaging/`](packaging/README.md)) and Ansible deployment ([`ansible/`](ansible)) live outside the program core (ADR 0008).

## Keys
| Key | Action |
|-----|--------|
| `q` | quit |
| `?` / `h` | help overlay |
| `1`..`9`, `Tab`, arrows | switch tabs |
| `c` | toggle CPU stacked / normalized |
| `t` | cycle theme |
| `p` | toggle merged process table |
| `s` / `r` | cycle / reverse process sort |
| `/` | filter processes (Enter accepts, Esc clears) |
| `T` | toggle per-node process tree |
| `x` | show/hide kernel threads in the process tree (hidden by default) |
| `g`, `↑↓`, `Enter` | Containers tab: group, select, drill down to processes |

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Keep the [NOTICE](NOTICE) file when redistributing. Packages include the licenses of linked third-party code in `THIRD-PARTY-LICENSES`.
