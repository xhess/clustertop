# ADR 0003: Three backend tiers
## Status
Accepted
## Date
2026-11-22
## Context
Must work SSH-only on any node; a static binary may optionally be installed; a privileged read-only daemon gives better insight.
## Decision
Tier 0: embedded POSIX sh probe streamed over `ssh -T` (nothing installed). Tier 1: `ssh node ct agent --stdio` (same binary, versioned compact protocol). Tier 2: `ct agent --serve` daemon on a unix socket with minimal capabilities (CAP_SYS_PTRACE, CAP_DAC_READ_SEARCH), reached via `ct agent --connect` over SSH. Auto-detect best tier per node; overridable in config; versioned handshake with fallback.
## Consequences
Deltas computed client-side for Tier 0. Daemon: read-only, no network port, systemd hardening. Tier badge per node in UI.
