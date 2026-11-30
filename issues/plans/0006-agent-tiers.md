# Plan 0006: Agent tiers 1 and 2
Issue: [0006](../0006-agent-tiers.md) · ADRs: 0003, 0007, 0009

## Goal
Better data and lower overhead when `clustertop` is installed remotely: Tier 1 `agent --stdio` (as the SSH user), Tier 2 privileged read-only daemon over a group-restricted unix socket. Automatic detection with fallback.

## Scope / non-goals
- In: wire protocol + handshake, `agent --stdio`, `agent --serve` (socket activation), `agent --connect` bridge, auto-detect in one ssh round trip, systemd units + sysusers, tier badge.
- Out: any network listener, any write/kill/exec request, generic file reads.

## Design
- **Wire format** (`ct-proto`): frames `u32 length (LE) + payload`, payload = `postcard`-serialized enum `Msg`. `Hello{proto_min, proto_max, client_version}` -> `Welcome{proto, agent_version, caps}` | `Reject{reason}`. Then the client sends `Subscribe{interval, scans: {processes, cgroups}}` (it can re-send to change scans) and the agent streams `Sample{...}`. The request set is closed: only these messages exist, so the read-only property holds by construction.
- **Collection**: Tier 1/2 reuse the `ct-collect` parsers on local files (same code as Tier 0, without the shell). Deltas are computed agent-side to save bandwidth; samples carry the node uptime.
- **Auto-detect in one round trip**: the ssh remote command is wrapped as `sh -c '<prelude>'`, because ssh runs it through the user's login shell, which may be non-POSIX (fish). Prelude:
  `if command -v clustertop >/dev/null 2>&1; then exec clustertop agent --auto; else echo CTNEEDPROBE; exec sh -s; fi`
  The client waits for the first line. `agent --auto` prints `CTAGENT <tier> <proto>` as its first line before any binary frames. When the binary is missing the shell prints `CTNEEDPROBE` instead; that is the only fallback marker (`CTPROBE 1` is the Tier 0 probe's own stream header, sent after the probe starts, not a dispatch marker). On `CTNEEDPROBE` it writes the Tier 0 probe to stdin; on `CTAGENT <tier> <proto>` it starts the binary handshake. It never sends probe text to an agent.
  `agent --auto`: if `/run/clustertop/agent.sock` is connectable, bridge to it (Tier 2), else serve stdio itself (Tier 1). The tier override from config forces a specific branch.
- **`agent --serve`**: only via systemd socket activation (`LISTEN_FDS`/`LISTEN_PID` parsed manually, no libsystemd). Units:
  - `clustertop-agent.socket`: `ListenStream=/run/clustertop/agent.sock`, `SocketUser=root`, `SocketGroup=clustertop`, `SocketMode=0660`.
  - `clustertop-agent.service`: `User=clustertop`, `AmbientCapabilities=CAP_SYS_PTRACE CAP_DAC_READ_SEARCH`, `CapabilityBoundingSet=` same, `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`, `PrivateNetwork=yes`, `RestrictAddressFamilies=AF_UNIX`, `SystemCallFilter=@system-service`, `SystemCallFilter=~@privileged @resources`, `MemoryMax=64M`, `TasksMax=16`, `ProtectProc=default` (it needs to see all PIDs).
  - `sysusers.d/clustertop.conf`: `g clustertop -` / `u clustertop -:clustertop "clustertop agent" - -`.
  - The daemon serves several clients, each with its own subscription; at most 32 connections; idle exit after 60 s without clients.
- **Version skew**: a newer client talks to an older agent via the protocol range (ADR 0009). If there is no overlap, fall back to Tier 0 and show a badge "agent too old/new".

## Steps
- [x] `ct-proto`: frames, `Msg`, handshake, round-trip tests, `PROTOCOL_VERSION = 1`.
- [x] Local collector in `ct-agent` using `ct-collect` parsers.
- [x] `agent --stdio`.
- [x] Client side: tier detection prelude + `CTAGENT` / `CTNEEDPROBE` dispatch.
- [x] `agent --serve` with socket activation, multi-client.
- [x] `agent --connect` / `--auto` bridge.
- [x] systemd units + sysusers in `packaging/systemd/`, documented in README.
- [x] Tier badge in UI: `UP (TierN)` and "agent too old/new" on fallback.
- [x] Scans over the agent:
  - [x] Slice 1, agent side: the agent collects processes and cgroups itself, follows `Subscribe.scans` (also on re-subscribe) and announces `Welcome.caps.processes/cgroups`.
  - [x] Slice 2, client side: share one agent connection between the sample and scan managers; keep the Tier 0 scan sessions for nodes without the capability.

## Testing
Protocol round-trip and version-skew tests. Agent tests against the local `/proc`. A systemd unit test in a throwaway VM/container (manual checklist): non-member denied, member allowed, `systemd-analyze security clustertop-agent.service` score recorded.

## Risks / open points
- `CAP_SYS_PTRACE` is powerful. Consider dropping it if `CAP_DAC_READ_SEARCH` plus `ProtectProc=default` suffices for `/proc/<pid>/io` (needs PTRACE_MODE_READ, so probably not). Verify and record in the plan.
- `ProtectSystem=strict` with `ProtectProc`: make sure `/proc/<pid>` of other users stays visible.

## Implementation notes (2026-11-23)
Deviations from the design above, all recorded here because the ADRs do not cover them:
- **`PrivateNetwork=` is not set** in `clustertop-agent.service`. `/proc/net/dev` is per network namespace, so a private namespace would make Tier 2 report only `lo`. The same guarantee ("no network port, no outgoing connections") comes from `RestrictAddressFamilies=AF_UNIX` + `IPAddressDeny=any`. Accepted in ADR 0011 (amends ADR 0007).
- **`TasksMax=48`** instead of 16: the daemon uses one thread per client, up to 32 clients, plus the acceptor.
- **Socket activation uses the `listenfd` crate.** `unsafe_code = forbid` rules out adopting fd 3 ourselves; `listenfd` parses `LISTEN_PID`/`LISTEN_FDS` and does not link libsystemd.
- `agent --serve --socket PATH` binds its own socket (temp name, chmod 0660, atomic rename) for use without systemd and in tests; `--connect`/`--auto` take `--socket PATH` too (default `/run/clustertop/agent.sock`).
- `agent --stdio` prints no marker line (pure frames); only `agent --auto` prints `CTAGENT <tier> <proto>`. A forced tier that is unavailable exits non-zero before printing, so the session goes Down instead of silently using another tier. A missing binary always falls back to Tier 0, also when a tier is forced.
- `SessionConfig::new` keeps Tier 0 (existing tests and fakes); the CLI/TUI pass the configured tier (`Auto` by default).
- `systemd-analyze security --offline=yes packaging/systemd/clustertop-agent.service`: exposure 1.5 OK. `systemd-analyze verify` only complains that `/usr/bin/clustertop` is not installed on the build host.
- `systemd-socket-activate -l <path> clustertop agent --serve` was used locally to confirm the `LISTEN_FDS` path (Welcome with `privileged=true`).

## Implementation notes (2026-11-28, scans slice 1)
- No protocol version bump: `Scans`, `Msg::Processes`/`Msg::Cgroups` are already part of version 1. An older agent announces no capability and ignores the flags; an older client never sets them.
- Processes are built through `ct_collect::ProcTickBuilder` (same field rules as the text parser, but no framing a command line could imitate); cgroups are rendered into the Tier 0 tick format for `parse_cgroup_tick`. `CLK_TCK`/page size come from `/proc/self/auxv`.
- `Welcome.caps.cgroups` requires cgroup v2 (`/sys/fs/cgroup/cgroup.controllers`).
- A re-subscribe with an unchanged interval no longer resets the sample baseline. A newly enabled scan answers at once with zero rates; processes follow after 1 s, then both follow the sample grid.
- Clients share a raw snapshot for at most `min(interval / 4, 250 ms)` and keep their own delta baseline; one scan per kind and one delta/encoding run at a time. Encoded lists are capped at 1 MiB (a stalled client keeps its frame; 32 x 4 MiB would exceed `MemoryMax`) and cut to the busiest entries.
- No client waits for another one's scan (a `/proc` read can hang): it retries after 50 ms and keeps sending samples; any snapshot completed since it started waiting serves it. Open: the client that runs a hung scan stays blocked, and no new scan of that kind starts until the read returns.
- Open: baselines are not bounded per daemon. Each client keeps about 100 bytes per process, and cgroup snapshots are only shared by clients that scan together.
- Runtime container names (`docker ps` / `podman ps`) are not resolved by the agent; that stays client-side.
- Checked locally with 32 clients, both scans at 500 ms, in a user unit with the service's syscall filter and `MemoryMax=64M`: all samples delivered, no `SIGSYS`, peak about 12 MiB (about 480 processes, 80 cgroups). Not checked with the real system unit and its capabilities.

## Implementation notes (2026-11-28, scans slice 2)
- `crates/ct/src/scan_route.rs`: each node session publishes what its connection can deliver (`ScanHub`); the Tier 0 scan managers run only for the rest, decided per capability. The node session re-sends `Subscribe` (same interval) when a view is toggled.
- While a node that may get an agent is not connected, neither side scans. Before, Tier 0 scan sessions started at once and retried independently of the sample session; nodes configured as Tier 0 still behave like that.
- Cadence: one interval per node as before, and processes still run a second time after 1 s if the interval is at least 2 s. The agent then follows the wall-clock grid instead of sleeping one interval after each scan.
- Scan frames for a hidden view are dropped by the client. Runtime names are resolved beside the read loop (only the latest cgroup list is kept while `docker ps` runs).
- Staleness still follows `Sample` only. While scans are subscribed, any frame counts as life sign and the agent is dropped only after at least 10 s of silence, because a slow scan delays the samples. This lasts until the first sample after the scans are unsubscribed.
- `--once` is unchanged (no scans).

## Manual remote checklist (not done)
- Real ssh node with `clustertop` installed: `UP (Tier1)`, processes and containers views fill without a second ssh session (except the `docker ps`/`podman ps` name lookup); node without it: `UP (Tier0)`; node with a fish login shell.
- Throwaway VM/container with systemd: install units + sysusers, `systemctl enable --now clustertop-agent.socket`; non-member of `clustertop` is denied and falls back to Tier 1; member gets `UP (Tier2)`; check no `SIGSYS` under `SystemCallFilter` (journal), `/proc/net/dev` shows real NICs, and `/proc/<pid>/io` of other users is readable (decides whether `CAP_SYS_PTRACE` can be dropped, see Risks).
- Record the on-host `systemd-analyze security clustertop-agent.service` score.
- A real older agent (before `v2026.11.0.20` or another release) shows `≠client` in the TUI and the difference in `--once` (#0032 was only checked with tests).
