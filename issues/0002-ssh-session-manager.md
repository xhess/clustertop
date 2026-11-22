# 0002: SSH session manager (Tier 0 probe)
- Status: open
- Type: feat
- Opened: 2026-11-22
- Plan: [plans/0002-ssh-session-manager.md](plans/0002-ssh-session-manager.md)
## Description
Persistent `ssh -T` per node via system `ssh`, embedded `sh` probe, reconnect with backoff, per-node state (up/down/limited).
## Acceptance criteria
- Works with `~/.ssh/config` (ProxyJump, agent).
- Node shown greyed out when unreachable.
