# Plan 0007: Packaging
Issue: [0007](../closed/0007-packaging.md) · ADRs: 0007, 0008, 0011, 0012

## Goal
One command builds every artifact of ADR 0008 from a release tag, and a generic Ansible role deploys the result.

## Scope / non-goals
- In: `scripts/package.sh`, static musl tarballs (x86_64, aarch64), `.deb`, Arch `PKGBUILD`, `ct` alias packages, man page, Ansible role, third-party license bundling, dependency license check.
- Out: repository uploads, signing, CI jobs, changes to program code under `crates/`.

## Design
- **Inputs**: program source, units, sysusers file, README, licenses and NOTICE come from the tag (`git archive` into a temp dir). The recipes in `packaging/` come from the checkout that runs the script, so tags older than the recipes can be packaged.
- **Versions**: artifact and package versions are the tag without `v` (`YYYY.MM.major.minor`). The script checks that the tag's Cargo version follows `docs/versioning.md` and that the built binary reports it.
- **Binary**: `cargo build --release --locked --target <arch>-unknown-linux-musl`, stripped, host paths remapped. A missing target is an error unless `--allow-missing`; the script never installs toolchains.
- **Tarball**: `clustertop-<version>-<arch>-linux.tar.gz`, FHS-like tree under one top directory, deterministic metadata.
- **.deb**: `cargo-deb` metadata kept in `packaging/deb/` and appended to the exported copy of `crates/ct/Cargo.toml`, so the checkout stays untouched. The script removes the empty `Depends:` field. cargo-deb cannot build `Architecture: all`, so the script assembles the alias package itself (ADR 0012).
- **Maintainer**: build-time parameter (`--maintainer` / `CT_MAINTAINER`); the repository holds no address.
- **Arch**: split `PKGBUILD` (`clustertop`, `clustertop-ct-alias`) building from a source tarball of the tag; `package.sh` fills in version and checksums. `makepkg` runs only on request. `check()` leaves out the socket end-to-end tests (`crates/ct/tests/agent_socket.rs`, unix socket path limit).
- **Alias**: `ct` symlink only in `clustertop-ct-alias`.
- **Third-party licenses**: `packaging/third-party-licenses.py` (Python 3.11 standard library only; `python` is an accepted build dependency) writes `THIRD-PARTY-LICENSES` per target; used by `package.sh` and the `PKGBUILD` only. Crates come from `cargo metadata` of the packaged source. The standard library stays the distribution toolchain's: its notice, plus the license files from the library sources (`rust-src`, a `makedepends`): bundled components, `vendor/` crates matching the toolchain's `.rlib` files with versions from `library/Cargo.lock`, and LLVM libunwind for musl. Any missing text or a source/toolchain version mismatch stops the package build; the dev build and `scripts/check.sh` do not run the script.
- **License check**: `deny.toml`; `scripts/check.sh` runs `cargo deny check licenses` offline when cargo-deny is installed.
- **Ansible**: role `clustertop` installs from a tarball on the controller; agent units and alias are opt-in; no defaults that name hosts, URLs or repositories.

## Steps
- [x] This plan.
- [x] Man page, deb and Arch recipes, `scripts/package.sh`, `packaging/README.md`.
- [x] Ansible role, example playbook and inventory.
- [x] Third-party license bundling and dependency license check.
- [x] Verification notes, issue update.
- [x] Clean install on Debian 13; upgrade, alias and Ansible-over-SSH tests.
- [ ] aarch64 build (low priority, not blocking).

## Testing
Build from the latest tag; list package contents and control data; check the binary is static; sysusers and units against a scratch root; clean Arch chroot build; `ansible-playbook --syntax-check`, `ansible-lint`, `yamllint`, and the role against a throwaway system. Results are in the issue.

## Risks / open points
- `clustertop --version` prints the Cargo form of the tag (`2026.11.14` for `v2026.11.0.14`).
- No project URL is defined yet (`PKGBUILD` has no `url`, the `.deb` no `Homepage`).
- The list of standard library crates follows what the toolchain ships, so it can exceed what is linked. Other toolchains than Arch's are untested.
- The musl copyright file is that of the installed `musl` package, not read from the toolchain's own `libc.a`.

## Changes
- 2026-11-28: standard library license texts are read from the library sources; missing texts abort instead of warning; ADR 0012.
- 2026-11-30: `check()` runs all workspace tests again, including the socket tests (#0022).
