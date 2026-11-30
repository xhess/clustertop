# 0021: Agent socket file survives package removal
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-30 (fix(packaging): remove the agent socket file when the socket stops)
## Description
After removing the package, `/run/clustertop/agent.sock` remains until reboot: `clustertop-agent.socket` has no `RemoveOnStop=yes`. Observed in a removal test on Debian.
## Acceptance criteria
- The socket file is gone after stop and package removal; `packaging_units.rs` checks the setting.
## Notes
`clustertop-agent.socket` now sets `RemoveOnStop=yes`. A `daemon-reload` applies it to a socket that is already listening, so an upgrade needs no socket restart.

### Verification (2026-11-30)
x86_64 packages of `v2026.11.0.21` and of a temporary test build with the change, on throwaway Debian 13 and Arch systems without network.
- `.deb` and Arch package: with `.21` the socket file stays after removal. With the change it is gone after `systemctl stop` and after removal (daemon running, daemon never started, agent not enabled); `.deb` purge also run.
- Upgrade from `.21` with the socket enabled (daemon running or never started): socket stays enabled and listening, `RemoveOnStop=yes` is in effect, a running daemon is restarted, a client is served at Tier 2, removal or stop deletes the file.
- Ansible role (local container connection): install of `.21`, upgrade with the agent enabled, second run without changes; `systemctl disable --now` then deletes the file.
- Manual units: upgrade from the `.21` units with `daemon-reload`; `systemctl disable --now` deletes the file.

Limits:
- If the socket was already stopped under an older release, the stale file survives upgrade and removal until reboot, unless the new unit is started and stopped once.
- The directory `/run/clustertop` was not part of this issue and its removal is not handled.
