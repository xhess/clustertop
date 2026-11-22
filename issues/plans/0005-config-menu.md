# Plan 0005: Config TUI and node discovery
Issue: [0005](../0005-config-menu.md) · ADRs: 0001, 0005

## Goal
A persistent node list and settings in TOML, editable from a Config tab, with suggestions from `~/.ssh/config` and `known_hosts`.

## Scope / non-goals
- In: config schema + load/save, CLI overrides, Config tab (add/remove/enable/disable/reorder nodes, interval, colors, tier override), ssh_config/known_hosts suggestions.
- Out: editing `~/.ssh/config`; secrets of any kind (auth is ssh's job).

## Design
- **Path**: `$XDG_CONFIG_HOME/clustertop/config.toml`, falling back to `~/.config/clustertop/config.toml`. Missing file = defaults + nodes from CLI.
- **Schema v1**:
  ```toml
  version = 1
  interval = "2s"
  palette = "okabe-ito"          # or "default"
  [[node]]
  name = "node-a"                # display name
  host = "node-a"                # ssh destination (alias from ~/.ssh/config or user@host)
  enabled = true
  interval = "5s"                # optional override
  tier = "auto"                  # auto | 0 | 1 | 2
  color = "#E69F00"              # optional
  ```
- **Precedence**: CLI (`-n`, `--interval`) > config file > defaults. `-n` replaces the node list for that run and is never saved unless the user saves in the Config tab.
- **Saving**: write a temp file, fsync, rename. Preserve unknown keys (`toml_edit`) so hand edits survive.
- **Suggestions**:
  - `~/.ssh/config`: `Host` entries without wildcards/negations. Follow `Include` (relative to `~/.ssh`, with globs), max depth 16, skip `Match` blocks.
  - `known_hosts` (`~/.ssh/known_hosts`, plus `UserKnownHostsFile` if simple): plain entries (`host`, `[host]:port`); hashed `|1|` entries are skipped and counted ("N hashed entries not listable").
  - Hosts already configured are hidden.
- **Config tab**: list + form, keys `a` add (with fuzzy picker from suggestions), `d` delete (confirm), space toggle enabled, `J/K` reorder, `e` edit, `s` save. Changes apply live (sessions start/stop) without restart.

## Steps
- [ ] `config` module: schema, load, defaults, validation, tests.
- [ ] CLI precedence.
- [ ] ssh_config parser (Host/Include) + known_hosts parser, fixture tests.
- [ ] Atomic save with `toml_edit`.
- [ ] Config tab UI.
- [ ] Live apply (session add/remove/restart on interval/tier change).

## Testing
Parser fixtures (Include chains, globs, wildcards, hashed known_hosts). Property: load → save → load yields an identical config.

## Risks / open points
- `ssh -G <host>` could resolve the effective config exactly, but it costs one process per host. Use it only to show the resolved HostName/User in the form (optional).
