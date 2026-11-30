# 0036: Cgroup baselines can exceed the agent's memory limit
- Status: closed
- Type: bug
- Opened: 2026-11-30
- Closed: 2026-11-30 (fix(agent): bound the cgroup scan baselines)
- Plan: [plans/0024-scan-limits-and-protocol-2.md](../plans/0024-scan-limits-and-protocol-2.md) (first step, independent of 0024)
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

`ct_collect::CgroupBaseline` holds per classified cgroup the id, the CPU and IO counters and the `net/dev` of its first process unless that is in the host network namespace (same rule as the delta; the interfaces are kept as parsed, including the two unread drop counters). It is built once per snapshot, limited to about 256 KiB (heap use is estimated) and shared max-min fairly by `cgroup_owner`. A cgroup whose first process leaves the host namespace between two scans shows zero network rates once.

Known limitation: cgroups left out of the baseline have no rates, but the sample says 0, so their rows look idle and cannot be told apart from idle ones. This is permanent while the node stays as it is, because the same directory order drops the same cgroups on every scan. Protocol 2 has to flag these rows (#0024, plan 0024).

Measured 2026-11-30 (working tree on top of `v2026.11.0.26`): peak RSS (`VmHWM`) of the static musl `agent --serve` over fixture `/proc` and cgroup trees bind-mounted in a private user and mount namespace, 32 clients, cgroup scans only. "Distinct": intervals 30 to 51.7 s, connected 0.5 s apart, 30 s. "Mixed": intervals 1 to 5 s, 7 clients never reading, 7 reading slowly, 45 s.

| Fixture | Distinct before | after | Mixed before | after |
|---|---|---|---|---|
| 400 cgroups on the host network, 250 interfaces | 135 MiB | 17 MiB | 62 MiB | 20 MiB |
| 400 isolated cgroups, 250 interfaces | 138 MiB | 36 MiB | 124 MiB | 41 MiB |
| 8000 isolated cgroups, 2 interfaces | 136 MiB | 23 MiB | 100 MiB | 30 MiB |

The figures are single runs. The measurement harness is not kept in the repository.

Not covered: kernel socket buffers, `MemoryMax` enforcement and the syscall filter (no unit or cgroup was created), process scans. Those belong to the measurement of plan 0024.
