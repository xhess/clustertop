# 0006: Agent tiers 1 and 2
- Status: open
- Type: feat
- Opened: 2026-11-22
- Plan: [plans/0006-agent-tiers.md](plans/0006-agent-tiers.md)
## Description
`ct agent --stdio`, `ct agent --serve` (unix socket, read-only, capabilities CAP_SYS_PTRACE + CAP_DAC_READ_SEARCH), `ct agent --connect` bridge, versioned handshake with tier fallback, systemd unit with hardening.

## Progress (2026-11-23)
Done: wire protocol + handshake + fallback matrix (`ct-proto`), `agent --stdio`, client dispatch (`CTAGENT`/`CTNEEDPROBE`, Tier 0 fallback), `agent --serve`/`--connect`/`--auto` (Tier 2), systemd units + sysusers in `packaging/systemd/`, README setup, "agent too old/new" badge, `PrivateNetwork` deviation accepted (ADR 0011).

Process and cgroup scans over the agent connection (2026-11-28): samples and scans share one connection per node; Tier 0 scan sessions remain for Tier 0 nodes and for capabilities an agent does not announce.

Remaining before this can close (see the plan for details):
- Manual remote and systemd VM tests (checklist in the plan), including the `CAP_SYS_PTRACE` necessity check.
