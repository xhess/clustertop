# ADR 0007: Tier 2 socket access via dedicated group
## Status
Accepted (amended by ADR 0011)
## Date
2026-11-22
## Context
ADR 0003 left open who may connect to the Tier 2 daemon socket. A user who logs in as root over SSH already sees everything through Tier 1 (`ct agent --stdio` running as root). Tier 2 therefore only adds value for **non-root** SSH users, who otherwise cannot read other users' `/proc/<pid>/io`, `/proc/<pid>/net/dev` of containers, or processes hidden by `hidepid`. A root-only 0600 socket would make Tier 2 useless.
## Decision
- The daemon runs as a dedicated unprivileged system user `clustertop` with only `CAP_SYS_PTRACE` and `CAP_DAC_READ_SEARCH` (ambient/bounding set via systemd), plus systemd hardening (`NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, `PrivateNetwork`, `RestrictAddressFamilies=AF_UNIX`, `SystemCallFilter=@system-service`, `MemoryMax`, etc.).
- The socket is created by systemd socket activation: `/run/clustertop/agent.sock`, `SocketUser=root`, `SocketGroup=clustertop`, `SocketMode=0660`.
- Access is granted by adding a login user to group `clustertop`. No other authentication on the socket; SSH is the authentication boundary.
- Root users are expected to use Tier 1; the auto-detection may still use Tier 2 if present.
## Consequences
- Packages create the `clustertop` system user/group (sysusers.d) and ship `clustertop-agent.socket` + `.service`.
- Group membership equals "may read all process metadata on this host" (read-only, but includes command lines and per-process IO stats). Must be documented as a privilege.
- The daemon never exposes environment variables or file contents beyond what ADR 0003/0004 list; enforced by the protocol having no generic file-read request.
