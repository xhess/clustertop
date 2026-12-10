# Roadmap

Milestones group issues; each milestone ends with a release tag. Status: **M0–M4 completed and published as of 2026-12-10** (latest release: `v2026.12.0.11`; original proposal 2026-11-22).

```mermaid
flowchart LR
  M0["M0 dev baseline<br/>0008"] --> M1["M1 one node, end to end<br/>0002 core + 0003 minimal"]
  M1 --> M2["M2 multi-node dashboard<br/>0003 + 0005 basic"]
  M2 --> M3["M3 containers<br/>0004"]
  M3 --> M4["M4 agent tiers + packaging<br/>0006 + 0007 + 0005/0009"]
```

## Open issues (as of 2026-12-10)
- **Bug / follow-up**: `#0038` (nspawn template units shown as unit).
- **Publishing follow-up**: `#0034` (open points before publishing).
- **Low priority**: `#0027` (aarch64 build), `#0035` (cgroup names invalid UTF-8 merge).
- **Manual tests by the maintainer**: `#0002` (SSH session manager), `#0006` (agent tiers).

## M0: dev baseline (0008)
MSRV/edition, lints, `scripts/check.sh`, musl target. No feature code. Small; can be one commit.

## M1: one node, end to end
Thin vertical slice through every layer. The architecture is N-capable from day one; only the UI is single-node.

1. **`ct-proto` data model v1**: `NodeId`, `NodeState`, `RawTick`, `NodeSample` (CPU per core + total, mem/swap, loadavg, uptime, net per iface, disk per device), `PROBE_SCRIPT_VERSION`. Serde derives (JSON output). No wire protocol yet (that is M4).
2. **Tier 0 probe v1** (`ct-collect`): POSIX sh script, `CTPROBE 1` framing, one `head` per tick; parser + delta functions with fixtures.
3. **Session manager core** (`clustertop`): `Transport` trait, `LocalShTransport` + `SshTransport`, state machine, reconnect/backoff. It already runs N sessions concurrently.
4. **Headless mode**: `clustertop --once --json -n <host>[,<host>]`. Testable without a terminal and useful for scripting.
5. **Minimal TUI** (`ct-tui`): one node, CPU total line chart (ratatui built-in is fine here), per-core bars, mem/swap gauge, load, node state line, `q` to quit. No braille stacking yet.

**Done when**: `clustertop -n localhost` and `clustertop -n <remote>` show live CPU/mem at 2 s, survive a pulled network cable (state goes Down then Up again), `--once --json` works for 2+ hosts, and `cargo test` covers parser and delta with fixtures from at least Debian and Arch.

**Excluded on purpose**: config file (CLI `-n` only), processes, containers, agent tiers, custom braille widget.

## M2: multi-node dashboard
Braille stacked/normalized CPU chart, heatmap, panels, tabs, process table (0003). Config file load + CLI precedence (first half of 0005).

## M3: containers (0004)
## M4: agent tiers (0006) + packaging (0007); Config tab UI (rest of 0005) + mouse support (0009)

## Review of the original suggestion
"ct-proto data model + Tier 0 sh probe + minimal TUI for one node" is the right first slice. Additions above, and why:
- **Headless `--once --json`**: decouples testing from the TUI; gives a scriptable artifact early.
- **N sessions in the core, 1 node in the UI**: multi-node concurrency is the project's core risk; validate it in M1 and not in M2.
- **Fixtures first**: parser bugs across distros are the most likely regression source.
- **Keep the wire protocol out of M1**: Tier 0 needs only the in-memory model; designing postcard framing now would be premature.
