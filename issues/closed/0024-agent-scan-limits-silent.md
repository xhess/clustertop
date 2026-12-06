# 0024: Agent scan limits are silent and not shared between users
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-12-06 (v2026.12.0.3..v2026.12.0.7, `feat(proto): report omitted scan entries with protocol 2`)
- Plan: [plans/0024-scan-limits-and-protocol-2.md](../plans/0024-scan-limits-and-protocol-2.md)
## Description
From reading `crates/ct-agent/src/scan.rs`, not run:
- `encode_capped` halves a process or cgroup list until the frame fits 1 MiB, keeping the busiest. The client is not told (Tier 0 shows an "omitted" count since #0020), and one user's busy processes can push out all others.
- `read_cgroup_tick` stops silently at `MAX_CGROUP_TICK_BYTES`.
- `read_proc_tick` has no limit on the number of processes, while the daemon runs under `MemoryMax=64M`.
## Acceptance criteria
- The client can tell that an agent list is incomplete (needs a protocol version change).
- One user cannot push all other users out of the list.
- Memory of a process scan is bounded.
- A cgroup row without rates (left out of the agent's baseline, #0036) is flagged as "no rate" over the wire (protocol 2), and the client shows it differently from an idle one.
## Notes
- Decided by the maintainer (2026-11-30): the limits are shared per owner (systemd user slice, else container, else UID); 512 KiB scan frames and a 1 MiB process budget, keeping `MemoryMax=64M` and 32 clients, to be measured; protocol 1 is kept as ADR 0009 says.
- Limits of the owner rule (accepted, to be documented): see the plan, "Who shares the limits".
- The cgroup baseline memory overrun is a separate bug, [0036](0036-agent-cgroup-baselines-exceed-memory.md), fixed first.
