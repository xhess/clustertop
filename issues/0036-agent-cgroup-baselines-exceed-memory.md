# 0036: Cgroup baselines can exceed the agent's memory limit
- Status: open
- Type: bug
- Opened: 2026-11-30
- Plan: [plans/0024-scan-limits-and-protocol-2.md](plans/0024-scan-limits-and-protocol-2.md) (first step, independent of 0024)
## Description
Estimated from code, not measured. Each `CgroupScanner` (`crates/ct-agent/src/scan.rs`) keeps the whole previous tick (`Arc<RawCgroupTick>`). Clients that scan together share it, but with different intervals each of the 32 clients can hold its own. A tick is limited by `MAX_CGROUP_TICK_BYTES` (4 MiB read), and parsed `net/dev` data is about as large as its text, so the worst case is about 128 MiB while the daemon runs under `MemoryMax=64M`.
The baseline also keeps more than the next delta needs: `net/dev` of processes in the host network namespace is never used from the previous tick.
## Acceptance criteria
- The baseline holds only what the next delta reads, without `net/dev` of host namespace PIDs.
- The baseline of one client is bounded, whatever the node contains.
- Rates are unchanged for cgroups within the bound.
- The daemon's peak memory with cgroup scans, 32 clients and different intervals is measured.
## Notes
Found in the review of the plan for 0024. The whole daemon's worst case (frames, process scans) is handled by 0024.
