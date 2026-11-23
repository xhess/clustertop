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
- [ ] Tier badge in UI. `UP (TierN)` already shows the active tier; still open: the "agent too old/new" badge on fallback (`connect_node` returns the `FallbackReason`, nothing surfaces it in the UI yet).
- [ ] Scans over the agent: `Subscribe.scans` and `Msg::Processes`/`Msg::Cgroups` exist in the protocol, but `Welcome.caps` announces `processes=false, cgroups=false` and the client keeps the separate Tier 0 scan sessions. Needs the agent-side process/cgroup collectors and sharing one agent connection between the sample and scan managers.

## Testing
Protocol round-trip and version-skew tests. Agent tests against the local `/proc`. A systemd unit test in a throwaway VM/container (manual checklist): non-member denied, member allowed, `systemd-analyze security clustertop-agent.service` score recorded.

## Risks / open points
- `CAP_SYS_PTRACE` is powerful. Consider dropping it if `CAP_DAC_READ_SEARCH` plus `ProtectProc=default` suffices for `/proc/<pid>/io` (needs PTRACE_MODE_READ, so probably not). Verify and record in the plan.
- `ProtectSystem=strict` with `ProtectProc`: make sure `/proc/<pid>` of other users stays visible.

## Implementation notes (2026-11-23)
Deviations from the design above, all recorded here because the ADRs do not cover them:
- **`PrivateNetwork=` is not set** in `clustertop-agent.service`. `/proc/net/dev` is per network namespace, so a private namespace would make Tier 2 report only `lo`. The same guarantee ("no network port, no outgoing connections") comes from `RestrictAddressFamilies=AF_UNIX` + `IPAddressDeny=any`. Needs maintainer confirmation (ADR 0007 lists `PrivateNetwork`).
- **`TasksMax=48`** instead of 16: the daemon uses one thread per client, up to 32 clients, plus the acceptor.
- **Socket activation uses the `listenfd` crate.** `unsafe_code = forbid` rules out adopting fd 3 ourselves; `listenfd` parses `LISTEN_PID`/`LISTEN_FDS` and does not link libsystemd.
- `agent --serve --socket PATH` binds its own socket (temp name, chmod 0660, atomic rename) for use without systemd and in tests; `--connect`/`--auto` take `--socket PATH` too (default `/run/clustertop/agent.sock`).
- `agent --stdio` prints no marker line (pure frames); only `agent --auto` prints `CTAGENT <tier> <proto>`. A forced tier that is unavailable exits non-zero before printing, so the session goes Down instead of silently using another tier. A missing binary always falls back to Tier 0, also when a tier is forced.
- `SessionConfig::new` keeps Tier 0 (existing tests and fakes); the CLI/TUI pass the configured tier (`Auto` by default).
- `systemd-analyze security --offline=yes packaging/systemd/clustertop-agent.service`: exposure 1.5 OK. `systemd-analyze verify` only complains that `/usr/bin/clustertop` is not installed on the build host.
- `systemd-socket-activate -l <path> clustertop agent --serve` was used locally to confirm the `LISTEN_FDS` path (Welcome with `privileged=true`).

## Manual remote checklist (not done)
- Real ssh node with `clustertop` installed: `UP (Tier1)`; node without it: `UP (Tier0)`; node with a fish login shell.
- Throwaway VM/container with systemd: install units + sysusers, `systemctl enable --now clustertop-agent.socket`; non-member of `clustertop` is denied and falls back to Tier 1; member gets `UP (Tier2)`; check no `SIGSYS` under `SystemCallFilter` (journal), `/proc/net/dev` shows real NICs, and `/proc/<pid>/io` of other users is readable (decides whether `CAP_SYS_PTRACE` can be dropped, see Risks).
- Record the on-host `systemd-analyze security clustertop-agent.service` score.
