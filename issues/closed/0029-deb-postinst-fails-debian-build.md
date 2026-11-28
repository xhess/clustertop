# 0029: .deb built on Debian fails in postinst
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-28 (commit "fix(packaging): add the debhelper token to the maintainer scripts")
## Description
A `.deb` of `v2026.11.0.18` built on Debian fails to configure on install:
`clustertop.postinst: 17: n#: not found` (exit status 127).
The user and group are created before the failure. `packaging/deb/scripts/postinst` has 16 lines and no such text, so the line is added or altered while the package is built. A package built on Arch (`v2026.11.0.16`, same script) carries the script unchanged.
Cause: a build recipe outside this repository reuses the maintainer scripts under debhelper and appends a malformed `#DEBHELPER#` line (`printf` without quoting loses the backslashes). `prerm` and `postrm` are affected too. `scripts/package.sh` is not involved.
Related: with debhelper, `dh_installsystemd` enables and starts the agent units by default, which contradicts the opt-in design; such builds need `--no-enable --no-start --no-stop-on-upgrade` (without the last one, an upgrade stops an enabled agent and leaves it stopped).
## Acceptance criteria
- A `.deb` built with debhelper installs, upgrades and removes cleanly and leaves the agent disabled.
- Decide whether the repository documents debhelper-based builds or its scripts carry the `#DEBHELPER#` token.
## Notes
- Decision: both. `postinst`, `prerm` and `postrm` carry one `#DEBHELPER#` line, and `packaging/README.md` documents debhelper builds. A build recipe must not append a second one.
- cargo-deb 3.8.0 without systemd units configured ships the scripts byte for byte (the token stays a comment) and adds no `preinst`. `scripts/package.sh` now stops if a packaged maintainer script differs from its source; checked by configuring cargo-deb's systemd units, which made it stop.
- Verified on Debian 13 with systemd, x86_64, for the `package.sh` package and for a minimal debhelper 13.24.2 package around the release tarball's files: install leaves the agent disabled; after opting in, reinstall and upgrade keep the socket enabled and listening; remove and purge succeed. The generated scripts pass `sh -n`.
- Not verified: the outside recipe that produced the failure; a debhelper build that compiles from source.
- Found: `packaging/third-party-licenses.py` stops with Debian 13's own toolchain (`no license text in .../library/backtrace`).
