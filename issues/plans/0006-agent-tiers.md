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
- [ ] Client side: tier detection prelude + `CTAGENT` / `CTNEEDPROBE` dispatch.
- [ ] `agent --serve` with socket activation, multi-client.
- [ ] `agent --connect` / `--auto` bridge.
- [ ] systemd units + sysusers in `packaging/systemd/`, documented in README.
- [ ] Tier badge in UI.

## Testing
Protocol round-trip and version-skew tests. Agent tests against the local `/proc`. A systemd unit test in a throwaway VM/container (manual checklist): non-member denied, member allowed, `systemd-analyze security clustertop-agent.service` score recorded.

## Risks / open points
- `CAP_SYS_PTRACE` is powerful. Consider dropping it if `CAP_DAC_READ_SEARCH` plus `ProtectProc=default` suffices for `/proc/<pid>/io` (needs PTRACE_MODE_READ, so probably not). Verify and record in the plan.
- `ProtectSystem=strict` with `ProtectProc`: make sure `/proc/<pid>` of other users stays visible.
