# Plan 0002: SSH session manager (Tier 0 probe)
Issue: [0002](../0002-ssh-session-manager.md) · ADRs: 0002, 0003, 0009

## Goal
For N nodes, keep a live data stream through the system `ssh` binary with nothing installed remotely, survive disconnects, and expose per-node state to the UI.

## Scope / non-goals
- In: `Transport` abstraction, `ssh -T` spawning, Tier 0 probe script v1 (CPU, mem, loadavg, uptime, net, disks), framing parser, reconnect/backoff, node state machine, `--once --json`.
- Out: Tier 1/2 (plan 0006), containers (0004), process scan beyond a stub (0003), config UI (0005).

## Design
- **Transport trait** (`clustertop` crate): `spawn(node) -> (ChildStdin, line stream, exit future)`. Impls: `SshTransport` (`ssh -T -o BatchMode=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=2 -o ConnectTimeout=5 <host> sh -s`) and `LocalShTransport` (`sh -s`) for tests and `localhost`. User ssh options come from `~/.ssh/config`; we add only non-interactive safety options. BatchMode means no password prompts in the TUI; failures show as `auth failed`.
- **Probe delivery**: the script is written to ssh's stdin. The whole script is one `{ ...; }` group so the shell parses it fully before running (stdin buffering can't eat later input). Interval is passed as a variable set on the first line (`CT_INTERVAL=2`).
- **Probe loop**: per tick one `head -c 65536 <file...>` call prints all files with `==> path <==` headers in one fork (GNU verified; busybox to verify), between `@T <uptime>` and `@E`. First line `CTPROBE 1`. Sleep: try `sleep "$CT_INTERVAL"`; fractional values only if `sleep 0.5` worked at startup.
- **On-demand scans** (processes, cgroups): a **second ssh session per node**, started only while the view is visible and killed when hidden. Remote side exits on SIGPIPE/SIGHUP. No control channel needed on stdin.
- **Parser** (`ct-collect`): pure `fn parse_tick(&str) -> Result<RawTick>`, then `fn delta(prev, cur) -> NodeSample` using the node's own uptime. Counter wraps/resets (reboot = uptime decreases) reset the baseline.
- **Node state**: `Connecting -> Up{tier} -> Stale (no tick for 3×interval) -> Down{reason, retry_at}`. Backoff 1, 2, 4 … 60 s with jitter. Reasons: auth, host unreachable, probe error (stderr tail kept, max 4 KiB).
- **Concurrency**: one tokio task per node session, sending `NodeEvent` over an mpsc channel to the app. The UI never blocks on I/O.
- **Headless**: `clustertop --once --json -n a,b` waits for two ticks (needed for deltas), prints one JSON document, exits non-zero if any node failed.

## Steps (each one commit)
- [ ] `ct-proto`: `NodeId`, `NodeState`, `RawTick`, `NodeSample` (CPU per core/total, mem/swap, load, net per iface, disk per device), `PROBE_SCRIPT_VERSION`.
- [ ] `ct-collect`: probe script v1 + `parse_tick` + fixtures (Debian, Arch, Alpine/busybox captures from neutral test VMs).
- [ ] `ct-collect`: delta computation + tests (wraps, reboot, CPU hotplug).
- [ ] `clustertop`: `Transport` trait, `LocalShTransport`, session task with framing + state machine.
- [ ] `SshTransport` + backoff + stderr capture.
- [ ] `--once --json` and `-n host,host` CLI (clap).
- [ ] Docs: README usage section.

## Testing
- Unit: parser/delta with fixtures. Integration: `LocalShTransport` against the real local `/proc`. Probe syntax check with `dash -n`/`busybox sh -n` in a test (skipped if missing).
- Manual: the maintainer's nodes, plus an unreachable host and a host needing ProxyJump.

## Risks / open points
- `head` with multiple files prints headers only for >1 file. Always pass at least 2 paths (e.g. include `/proc/uptime`).
- `hidepid=2` and restricted `/sys`: treat missing data as `n/a`, never as an error.
- Many nodes: N ssh processes plus N on-demand ones. Fine up to ~50; ControlMaster can be enabled by the user in ssh config.
