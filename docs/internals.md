# Internals: tiers, scan budgets, agent versions

Detail moved out of the README. Decisions are in [`ADR/`](../ADR), especially ADR 0003 (tiers), ADR 0007 (Tier 2 socket access) and ADR 0009 (versioning and protocol version).

## Backend tiers

| Tier | Remote needs | Mechanism |
|---|---|---|
| 0 | `sh`, `/proc`, GNU or busybox tools | embedded probe script streamed via `ssh -T` |
| 1 | `clustertop` in `$PATH` | `ssh node` runs `clustertop agent --auto` (`agent --stdio` serves the same protocol directly) |
| 2 | `clustertop` + systemd units | read-only daemon (user `clustertop`) on a unix socket for group `clustertop` (ADR 0007), bridged by `clustertop agent --connect` |

The TUI auto-detects the best tier per node in one ssh round trip (`CTAGENT <tier> <proto>` or `CTNEEDPROBE`, falling back to Tier 0 on a missing, refusing or incompatible agent). Root SSH users get full visibility already with Tier 1. On Tier 1 and 2, process and container scans run over the same connection and only while their view is visible; Tier 0 nodes use a separate ssh session per scan.

## Scan budgets and omitted entries

When a scan or frame exceeds its budget, the panel title shows how many entries were omitted (protocol 2 agents and Tier 0; protocol 1 agents truncate silently).

To bound its memory, an agent keeps previous cgroup values of about 256 KiB per client. With short ids that is several hundred containers with their own network, or roughly 2000 cgroups on the host network; longer ids or more interfaces mean fewer. Cgroups beyond that have no rates: protocol 2 flags them so the TUI shows `—` instead of `0` for CPU, IO and isolated network rates (sorting treats them as `0`); protocol 1 agents and Tier 0 show `0`.

## Fairness between owners

Process and container scan budgets are shared max-min fairly between owners so one user or container cannot displace others. Entries under `user.slice/user-<uid>.slice` count toward that UID, entries under a container cgroup count toward the outermost container, and everything else counts by UID (processes) or the path up to the first non-slice (cgroups).

Known limits of this rule: hosts without `systemd-logind` have no user slices and hosts without cgroup v2 have no cgroups to group by, so subordinate UIDs count separately there; subordinate UIDs used outside user slices and containers (for example in a service or batch job without a logind session) also count separately; and anyone allowed to create containers (such as restricted Incus/LXD projects or Kubernetes pods) can create multiple owners without root-equivalent rights.

## Agent version display

For a node served by an agent, the TUI and `--once` show the agent release and negotiated protocol (`agent 2026.12.6 p2`, in `--once --json` the `agent` object, `null` otherwise). `≠client` (`differs_from_client`) marks a release or protocol other than the client's. On a single node's view a matching agent is on the CPU panel border; a differing one follows the state in the header.

## Tier 2 daemon details

The daemon runs as user `clustertop` with only `CAP_SYS_PTRACE` and `CAP_DAC_READ_SEARCH`, serves a closed read-only protocol on `/run/clustertop/agent.sock` (mode 0660, group `clustertop`), has no network listener and exits after 60 s without clients. Membership in group `clustertop` means the SSH user may read all process metadata (ADR 0007).

After copying newer units, run `systemctl daemon-reload`. Before removing them, run `systemctl disable --now clustertop-agent.socket`, which also stops the daemon and removes the socket file.
