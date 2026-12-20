# Releases

## v2026.12.0.12 (2026-12-20)

### Features
- feat(tui): step Config interval with Up/Down while editing
- feat(tui): replace Config global popup with inline Global pane
- feat(tui): add overflow marker and scroll to CPU [normalized]
- feat(tui): render one row per node in CPU [normalized]
- feat(tui): stack tx/rx per node and handle overflow in Net [per-node]

## v2026.12.0.11 (2026-12-10)

### Fixes
- fix(collect): improve scan tick truncation fairness and stability
- fix(packaging): allow Debian copyright file to cover stripped rust-src licenses
- fix(collect): classify systemd-nspawn template units as nspawn
- fix(probe): tighten E2BIG fallback and redirections in batched probes

## v2026.12.0.10 (2026-12-07)

### Fixes
- fix(packaging): fetch all locked crates before collecting licenses

## v2026.12.0.9 (2026-12-07)

### Fixes
- fix(session): do not wait for grandchildren of a killed probe
- fix(deps): build with Rust 1.85 again and update serde_json

## v2026.12.0.8 (2026-12-07)

### Fixes
- fix(tui): keep muted text readable on the selected row

## v2026.12.0.7 (2026-12-06)

### Features
- feat(proto): report omitted scan entries with protocol 2

## v2026.12.0.6 (2026-12-06)

### Fixes
- fix(agent): bound and share the cgroup scan

## v2026.12.0.5 (2026-12-06)

### Fixes
- fix(agent): bound the memory of a process scan

## v2026.12.0.4 (2026-12-06)

### Fixes
- fix(agent): share the scan frame limit between users

## v2026.12.0.3 (2026-12-06)

### Fixes
- fix(collect): share Tier 0 scan limits per user slice and container

## v2026.12.0.2 (2026-12-04)

### Features
- feat(tui): add mouse support for tabs, sorting, selection, and scrolling

## v2026.12.0.1 (2026-12-04)

### Features
- feat(tui): height-gradient stacked CPU braille and per-node Net toggle

### Fixes
- fix(tui): move process top-N/node limit hotkey to l so n always toggles Net
- fix(tui): stabilize chart time buckets against tick jitter

## v2026.11.0.27 (2026-11-30)

### Fixes
- fix(agent): bound the cgroup scan baselines

## v2026.11.0.26 (2026-11-30)

### Fixes
- fix(probe): keep whitespace in cgroup names

## v2026.11.0.25 (2026-11-30)

### Fixes
- fix(tui): show a tab as a space

## v2026.11.0.24 (2026-11-30)

### Fixes
- fix(probe): read only the start of each command line

## v2026.11.0.23 (2026-11-30)

### Fixes
- fix(packaging): run the socket tests in long build directories

## v2026.11.0.22 (2026-11-30)

### Fixes
- fix(packaging): remove the agent socket file when the socket stops

## v2026.11.0.21 (2026-11-30)

### Fixes
- fix(ansible): pass check mode with the alias on a fresh host

## v2026.11.0.20 (2026-11-30)

### Features
- feat(tui): show the version of a node's agent

## v2026.11.0.19 (2026-11-28)

### Fixes
- fix(packaging): add the debhelper token to the maintainer scripts

## v2026.11.0.18 (2026-11-28)

### Fixes
- fix(probe): keep probe commands within the argument limit

## v2026.11.0.17 (2026-11-28)

### Fixes
- fix(session): reconnect scans that never complete a tick
- fix(collect): share the cgroup tick budget between subtrees
- fix(tui): show the omitted cgroup count on the Containers tab
- fix(session): truncate over-cap scan ticks instead of reconnecting

## v2026.11.0.16 (2026-11-28)

### Fixes
- fix(agent): build the cgroup tick without a text step
- fix(collect): bound newline floods in the process scan
- fix(collect): keep process bytes out of Tier 0 framing

## v2026.11.0.15 (2026-11-28)

### Fixes
- fix(tui): neutralise control characters before they reach the terminal
- fix(session): replace invalid UTF-8 in probe output

## v2026.11.0.14 (2026-11-28)

### Fixes
- fix(collect): unquote head header paths in the cgroup probe output

## v2026.11.0.13 (2026-11-28)

### Features
- feat(session): run process and cgroup scans over the agent connection
- feat(agent): collect processes and cgroups in the agent

### Fixes
- fix(session): keep the scan stall grace until the next sample
- fix(agent): bound scan memory and never wait for another scan

## v2026.11.0.12 (2026-11-24)

### Features
- feat(tui): add overview side pane, filters, synchronized cadence, and XDG view persistence

### Fixes
- fix(tui): use cumulative rounding in stacked CPU chart and optimize chart rendering

### Performance
- perf(collect): optimize parsers, probe loops, agent phase alignment, and dev profile

## v2026.11.0.11 (2026-11-23)

### Fixes
- fix(agent): harden Tier 2 agent, fix auto Tier 0 fallback, and add version badge

## v2026.11.0.10 (2026-11-23)

### Features
- feat(packaging): systemd units and sysusers for the Tier 2 agent
- feat(agent): `agent --serve` unix-socket daemon, `--connect` bridge and `--auto` Tier 2
- feat(session): tier dispatch prelude with CTAGENT/CTNEEDPROBE and Tier 0 fallback
- feat(agent): local collector and `clustertop agent --stdio` (Tier 1)
- feat(proto): versioned agent wire protocol with handshake and tier fallback

## v2026.11.0.9 (2026-11-23)

### Fixes
- fix(tui): derive CPU modes for older agents and round the stack exactly
- fix(theme): derive missing CPU mode colors from the custom theme's own slots

## v2026.11.0.8 (2026-11-23)

### Features
- feat(tui): stack the single-node CPU chart by mode
- feat(theme): CPU mode colour slots for every built-in theme
- feat(proto): per-mode CPU percentages in CpuSample

## v2026.11.0.7 (2026-11-23)

### Features
- feat(tui): IO-style bars for every core in the overview Cores panel
- feat(tui): per-core bars in Cores panel for a single node

### Fixes
- fix(tui): fit the Cores panel at small sizes, theme key on Config, chart axes via ui_kit
- fix(tui): keep the PIDS column on narrow Containers tables
- fix(tui): keep bars aligned and utilisation visible in narrow panels
- fix(tui): unify footer hints, memory percent and narrow disk rows
- fix(tui): size chart bucket to fastest node with sample-and-hold
- fix(tui): derive chart time bucket from sample interval
- fix(tui): tree-branch glyphs for containers, node column sizing, hide kernel threads
- fix(collect): emit second process tick after 1s so CPU% is available immediately
- fix(scripts): harden screenshot.sh and add key sequence option
- fix(tui): stable container selection, timestamp-aligned CPU chart, tree cycles, theme save
- fix(config): keep file nodes and interval when saving under CLI overrides

## v2026.11.0.6 (2026-11-23)

### Features
- feat(config): add Config tab UI, atomic save, SSH discovery, and live apply

## v2026.11.0.5 (2026-11-23)

### Features
- feat(tui): show per-node kernel, uptime, load, version, and PgUp/PgDn
- feat(tui): add Containers tab with sparklines, grouping, and drill-down
- feat(ct): add cgroup scan manager, lazy runtime names, and process cgroup
- feat(collect): add cgroup v2 model, classifier, and Tier 0 probe

### Fixes
- fix(tui): align Containers table columns and widen NAME

## v2026.11.0.4 (2026-11-22)

### Features
- feat(ct): add TOML config loader, CLI precedence, and custom themes

## v2026.11.0.3 (2026-11-22)

### Features
- feat(tui): add on-demand process scan and merged process table
- feat(tui): add heatmap, mem/net/disk panels, tabs, and help overlay

## v2026.11.0.2 (2026-11-22)

### Features
- feat(tui): add multi-node state and 2x4 braille CPU chart

## v2026.11.0.1 (2026-11-22)

### Features
- feat(ct): add SSH/local session manager, --once --json, and TUI wiring
- feat(tui): add minimal M1 single-node TUI and theming engine
- feat(collect): add Tier 0 probe v1, parser, delta engine, and fixtures
- feat(proto): add v1 data model, node state, and events

## v2026.11.0.0 (2026-11-22)
Initial skeleton: ADRs, issue tracking layout, Cargo workspace stubs. No functionality.
