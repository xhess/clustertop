# clustertop

A btop-style terminal UI that shows **several Linux machines at once**: combined CPU, memory, disk and network graphs, a merged process table and a per-container view. It is read-only, keeps no history and needs nothing on the remote side but SSH, `sh` and `/proc`. An optional agent gives more detail where you choose to install it.

Inspired by [btop](https://github.com/aristocratos/btop). Not affiliated with or endorsed by the btop project.

> **Status: early.** The TUI, the SSH probe (Tier 0) and the agent (Tier 1 and 2) are implemented and covered by tests, but the agent and the systemd setup are not yet tested on real remote nodes. See [`RELEASES.md`](RELEASES.md) and [`issues/`](issues).

## Screenshots

The screenshots show synthetic demo data.

![All nodes](docs/screenshots/overview.png)
*All nodes, default theme*

![Single node](docs/screenshots/node.png)
*Single node tab, nord theme*

![Processes](docs/screenshots/processes.png)
*Merged process table, gruvbox theme*

![Containers](docs/screenshots/containers.png)
*Containers tab, dracula theme*

![All nodes, normalized](docs/screenshots/overview-catppuccin.png)
*All nodes with normalized CPU, catppuccin-mocha theme*

## Features

- **All nodes** tab: CPU stacked by node (e.g. 4+4+8 = 16 cores) or normalized per node, memory, disk and network (summed or per node).
- **One tab per node**: CPU stacked by mode (user, nice, sys, iowait, irq, steal), per-core bars, memory, load.
- **Merged process table** across nodes with sort, filter, top-N per node and a per-node process tree.
- **Containers** tab: cgroup grouping for Incus/LXC, Docker, Podman, systemd-nspawn and systemd units, with CPU, RAM, IO and network per container.
- **Config** tab: add, edit, enable, disable and reorder nodes, with suggestions from `~/.ssh/config` and `known_hosts`.
- Five built-in themes (`btop-default`, `nord`, `gruvbox`, `dracula`, `catppuccin-mocha`) plus custom themes in the config; mouse support.
- Headless mode: `--once` (optionally `--json`) for scripts.
- Linux only, cgroup v2 first. Live only: for history use Prometheus/Grafana.

## Install

[Releases](https://github.com/xhess/clustertop/releases/latest) carry packages for x86_64 Linux. Only the machine you watch from needs clustertop; it uses the system `ssh` client.

| Download | Install |
|---|---|
| `clustertop_<version>_amd64.deb` | `sudo apt install ./clustertop_*_amd64.deb` |
| `clustertop-<version>-x86_64.pkg.tar.zst` (Arch) | `sudo pacman -U clustertop-[0-9]*.pkg.tar.zst` |
| `clustertop-<version>-x86_64-linux.tar.gz` (static binary) | unpack and run `usr/bin/clustertop` |

The `clustertop-ct-alias` packages are optional and add `ct` as a short command. `sha256sum -c SHA256SUMS --ignore-missing` checks a download.

## Quick start

```sh
clustertop -n node-a,node-b,node-c
```

To build from source instead (Rust 1.85 or newer):

```sh
cargo build --release
./target/release/clustertop -n node-a,node-b,node-c
```

Node names are hostnames or aliases from `~/.ssh/config` (ProxyJump and ssh-agent work as usual); `localhost` is read locally without SSH.

| Option | Meaning |
|---|---|
| `-n, --nodes <a,b,...>` | nodes to show (comma-separated or repeated) |
| `-c, --config <NAME_OR_PATH>` | config profile in the config dir, or a path to a file |
| `--interval <SECONDS>` | sampling interval |
| `--theme <NAME>` | color theme |
| `--once [--json]` | collect one sample per node, print it and exit |
| `--clean` | ignore the saved config and do not save |
| `--reset` | ignore the saved config and overwrite it on save |

The config lives in `$XDG_CONFIG_HOME/clustertop/config.toml` (default `~/.config/clustertop/config.toml`) and is edited in the Config tab (`W` saves config and view layout). A man page is in [`packaging/man/clustertop.1`](packaging/man/clustertop.1). The binary is `clustertop`; packages may add `ct` as a short alias.

For a static musl binary, packages (tarball, .deb, Arch PKGBUILD) and an optional Ansible role, see [`packaging/README.md`](packaging/README.md) and [`ansible/README.md`](ansible/README.md).

## How it connects

clustertop picks the best tier per node automatically in one SSH round trip and falls back to Tier 0 if no compatible agent is found.

| Tier | Remote needs | How |
|---|---|---|
| 0 | `sh`, `/proc`, GNU or busybox tools | a probe script streamed over `ssh -T`; nothing is written to the remote disk |
| 1 | `clustertop` in `$PATH` | `ssh` runs `clustertop agent --auto` |
| 2 | `clustertop` + systemd units | a read-only daemon on a unix socket, reached via `clustertop agent --connect` |

Tier 2 lets a non-root SSH user see all processes. Details on tiers, scan budgets, fairness between users and containers, and agent version display: [`docs/internals.md`](docs/internals.md).

## Optional: Tier 2 agent setup (per node)

Install `clustertop` as `/usr/bin/clustertop`, then, with the units from [`packaging/systemd/`](packaging/systemd):

```sh
install -m 644 packaging/systemd/sysusers.d/clustertop.conf /usr/lib/sysusers.d/
install -m 644 packaging/systemd/clustertop-agent.socket packaging/systemd/clustertop-agent.service /etc/systemd/system/
systemd-sysusers
systemctl enable --now clustertop-agent.socket
usermod -aG clustertop <ssh-user>   # may read all process metadata (ADR 0007)
```

The daemon runs as user `clustertop` with only `CAP_SYS_PTRACE` and `CAP_DAC_READ_SEARCH`, has no network listener and exits after 60 s without clients. Updating and removing the units: [`docs/internals.md`](docs/internals.md#tier-2-daemon-details).

## Keys

| Key | Action |
|---|---|
| `q`, `Ctrl-C` | quit |
| `?`, `h` | help overlay |
| `Tab`, `←` `→`, `1`..`9` | switch tabs |
| `c` | CPU stacked / normalized |
| `n` | network summed / per node |
| `v` | cycle side pane (off / processes / containers) |
| `p` | merged process table |
| `s`, `r` | cycle / reverse sort |
| `l`, `b` | processes: top-N per node, basename |
| `/` | filter (Enter applies, Esc clears) |
| `T`, `x` | per-node process tree, kernel threads in it |
| `f`, `g`, `↑` `↓`, `Enter`, `PgUp` `PgDn` | containers: filter by kind, group, select, show processes, page |
| `Space`, `J` `K`, `a` `e` `g` `d` `s` | Config tab: toggle, reorder, add / edit / global / delete / save |
| `t` | cycle theme |
| `W` | save config and view layout |

## Documentation and contributing

- [`AGENTS.md`](AGENTS.md): rules for contributors and AI assistants (generic, read-only, Linux only, no history).
- [`ADR/`](ADR): design decisions. [`docs/`](docs): internals, testing, versioning, roadmap.
- [`issues/`](issues): plain-markdown issue tracker, see [`issues/README.md`](issues/README.md).
- Build and check: `cargo build --workspace`, `cargo test --workspace`, `cargo clippy --workspace`. Commit messages follow `type(scope): subject`; run `scripts/install-hooks.sh` once per clone.
- Versions are `vYYYY.MM.major.minor` tags ([`docs/versioning.md`](docs/versioning.md)), listed in [`RELEASES.md`](RELEASES.md).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Keep the [NOTICE](NOTICE) file when redistributing. Packages include the licenses of linked third-party code in `THIRD-PARTY-LICENSES`.
