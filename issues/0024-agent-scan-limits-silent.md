# 0024: Agent scan limits are silent and not shared between users
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
From reading `crates/ct-agent/src/scan.rs`, not run:
- `encode_capped` halves a process or cgroup list until the frame fits 1 MiB, keeping the busiest. The client is not told (Tier 0 shows an "omitted" count since #0020), and one user's busy processes can push out all others.
- `read_cgroup_tick` stops silently at `MAX_CGROUP_TICK_BYTES`.
- `read_proc_tick` has no limit on the number of processes, while the daemon runs under `MemoryMax=64M`.
## Acceptance criteria
- The client can tell that an agent list is incomplete (needs a protocol version change).
- One user cannot push all other users out of the list.
- Memory of a process scan is bounded.
