# ADR 0013: Tier 0 may use common GNU/busybox tools
## Status
Accepted (amends ADR 0003)
## Date
2026-11-28
## Context
Project rule 5 said Tier 0 needs only POSIX `sh` and `/proc`. The probes also use external tools, and keeping process-controlled bytes out of the framing (issue 0016) needs `grep` with `-a`, `-H` and `-m`, which POSIX does not all define. Pure `sh` would fork per process.
## Decision
- Tier 0 requires POSIX `sh`, `/proc` and the common tools as provided by GNU or busybox: currently `awk`, `grep`, `head`, `sleep`, `tr`, and optionally `getconf` and `readlink`.
- Non-POSIX options are allowed only if both GNU and busybox support them.
- Scripts stay POSIX `sh`. No tool is installed and no file is uploaded to a remote node.
- A new tool or option is added to the list in the probe authoring skill.
## Consequences
- Hosts with other toolsets are not supported by Tier 0.
- A missing tool or option can leave a view empty without a clear message (issue 0019 notes).
