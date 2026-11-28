# 0029: .deb built on Debian fails in postinst
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
A `.deb` of `v2026.11.0.18` built on Debian fails to configure on install:
`clustertop.postinst: 17: n#: not found` (exit status 127).
The user and group are created before the failure. `packaging/deb/scripts/postinst` has 16 lines and no such text, so the line is added or altered while the package is built. A package built on Arch (`v2026.11.0.16`, same script) carries the script unchanged.
Cause unknown. To check: the packaged postinst and the `cargo-deb` version of the failing build.
## Acceptance criteria
- A `.deb` built on Debian installs, upgrades and removes cleanly.
- `scripts/package.sh` fails if a packaged maintainer script differs unexpectedly from its source.
