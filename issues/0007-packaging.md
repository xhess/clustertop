# 0007: Packaging (tarball, .deb, PKGBUILD, Ansible role)
- Status: in-progress
- Type: chore
- Opened: 2026-11-22
- Plan: [plans/0007-packaging.md](plans/0007-packaging.md)
## Description
Implement ADR 0008: static musl tarballs (x86_64, aarch64) with binary `clustertop`, systemd units, sysusers file, man page/README and licenses; `.deb`; Arch `PKGBUILD`; generic inventory-driven Ansible role in `ansible/` (binary + optional Tier 2 units). `ct` symlink only in an optional alias package.
## Acceptance criteria
- `scripts/package.sh` (or a Makefile target) builds all artifacts from a tag.
- Packages install cleanly on Debian 13 and Arch; `clustertop --version` matches the tag.
- No site-specific values in role defaults or package files.
## Notes
Depends on 0006 for units. Maintainer repo upload automation may live in packaging dirs only.
