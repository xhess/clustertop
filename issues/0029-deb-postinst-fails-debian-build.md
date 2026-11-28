# 0029: .deb built on Debian fails in postinst
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
A `.deb` of `v2026.11.0.18` built on Debian fails to configure on install:
`clustertop.postinst: 17: n#: not found` (exit status 127).
The user and group are created before the failure. `packaging/deb/scripts/postinst` has 16 lines and no such text, so the line is added or altered while the package is built. A package built on Arch (`v2026.11.0.16`, same script) carries the script unchanged.
Cause: a build recipe outside this repository reuses the maintainer scripts under debhelper and appends a malformed `#DEBHELPER#` line (`printf` without quoting loses the backslashes). `prerm` and `postrm` are affected too. `scripts/package.sh` is not involved.
Related: with debhelper, `dh_installsystemd` enables and starts the agent units by default, which contradicts the opt-in design; such builds need `--no-enable --no-start --no-stop-on-upgrade` (without the last one, an upgrade stops an enabled agent and leaves it stopped).
## Acceptance criteria
- A `.deb` built with debhelper installs, upgrades and removes cleanly and leaves the agent disabled.
- Decide whether the repository documents debhelper-based builds or its scripts carry the `#DEBHELPER#` token.
