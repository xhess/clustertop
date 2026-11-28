# 0021: Agent socket file survives package removal
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
After removing the package, `/run/clustertop/agent.sock` remains until reboot: `clustertop-agent.socket` has no `RemoveOnStop=yes`. Observed in a removal test on Debian.
## Acceptance criteria
- The socket file is gone after stop and package removal; `packaging_units.rs` checks the setting.
