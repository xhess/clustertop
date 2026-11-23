# ADR 0011: No `PrivateNetwork` for the Tier 2 agent unit
## Status
Accepted (amends ADR 0007)
## Date
2026-11-23
## Context
ADR 0007 listed `PrivateNetwork` among the systemd hardening options for `clustertop-agent.service`. On Linux, `PrivateNetwork=yes` places the service in a private network namespace containing only `lo`. Because `/proc/net/dev` is scoped to the current network namespace, a Tier 2 agent running with `PrivateNetwork=yes` reports only `lo` traffic instead of the host's physical and bridge interfaces, breaking host network metrics.
## Decision
- Drop `PrivateNetwork=yes` from `packaging/systemd/clustertop-agent.service` so the Tier 2 agent shares the host network namespace and can read host interface counters from `/proc/net/dev`.
- Retain `RestrictAddressFamilies=AF_UNIX` and `IPAddressDeny=any` so the daemon still cannot open `AF_INET`/`AF_INET6` sockets, bind network ports, or initiate any IP traffic.
## Consequences
- Host network interface rates (`rx`/`tx`) work identically in Tier 2 and Tier 0/1.
- Network isolation continues to hold via `RestrictAddressFamilies=AF_UNIX` and `IPAddressDeny=any` (and the closed, read-only wire protocol).
- `packaging/systemd/clustertop-agent.service` documents why `PrivateNetwork=yes` is omitted, and `crates/ct/tests/packaging_units.rs` keeps checking `RestrictAddressFamilies=AF_UNIX` and `IPAddressDeny=any`.
