# ADR 0008: Packaging scope and binary name
## Status
Accepted
## Date
2026-11-22
## Context
`ct` collides with other well-known binaries (e.g. Helm chart-testing `ct`, CoreOS config transpiler `ct`). The project name `clustertop` was checked on 2026-11-22: free on crates.io, AUR and Debian; only a few unrelated 0-star GitHub repos. Distribution targets were open.
## Decision
- Project and crate name stay `clustertop`. The installed binary is **`clustertop`**; `ct` is an optional symlink. The program behaves identically under both names (`argv[0]` is not significant).
- Packaging targets (all outside program code, under `packaging/` and `ansible/`):
  1. Static musl tarball for `x86_64` and `aarch64`: binary, systemd units, sysusers.d file, man page/README, licenses.
  2. `.deb` (via `cargo-deb` metadata or a `debian/` dir).
  3. Arch `PKGBUILD`.
  4. Generic, inventory-driven Ansible role installing the binary and optionally the Tier 2 agent units.
- Distro packages ship the `ct` symlink in a separate sub-package (`clustertop-ct-alias`) or not at all, to avoid file conflicts.
## Consequences
- The Cargo binary target is renamed from `ct` to `clustertop`.
- Documentation uses `ct` as the short name only where the alias is explicitly mentioned.
- Maintainer-specific repo upload steps live in packaging automation, never in program code.
