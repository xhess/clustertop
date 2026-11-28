# Plan 0007: Packaging
Issue: [0007](../0007-packaging.md) · ADRs: 0007, 0008, 0011

## Goal
One command builds every artifact of ADR 0008 from a release tag, and a generic Ansible role deploys the result.

## Scope / non-goals
- In: `scripts/package.sh`, static musl tarballs (x86_64, aarch64), `.deb`, Arch `PKGBUILD`, `ct` alias packages, man page, Ansible role.
- Out: repository uploads, signing, CI jobs, changes to program code under `crates/`.

## Design
- **Inputs**: program source, units, sysusers file, README, licenses and NOTICE come from the tag (`git archive` into a temp dir). The recipes (`packaging/{man,deb,arch}`) come from the checkout that runs the script, so tags older than the recipes can be packaged.
- **Versions**: artifact and package versions are the tag without `v` (`YYYY.MM.major.minor`). The script checks that the tag's Cargo version follows `docs/versioning.md` and that the built binary reports it.
- **Binary**: `cargo build --release --locked --target <arch>-unknown-linux-musl`, stripped, host paths remapped. A missing target is an error unless `--allow-missing`; the script never installs toolchains.
- **Tarball**: `clustertop-<version>-<arch>-linux.tar.gz`, FHS-like tree under one top directory, deterministic metadata.
- **.deb**: `cargo-deb` metadata kept in `packaging/deb/` and appended to the exported copy of `crates/ct/Cargo.toml`, so the checkout stays untouched.
- **Arch**: split `PKGBUILD` (`clustertop`, `clustertop-ct-alias`) building from a source tarball of the tag; `package.sh` fills in version and checksums. `makepkg` runs only on request.
- **Alias**: `ct` symlink only in `clustertop-ct-alias`.
- **Ansible**: role `clustertop` installs from a tarball on the controller; agent units and alias are opt-in; no defaults that name hosts, URLs or repositories.

## Steps
- [ ] This plan.
- [ ] Man page, deb and Arch recipes, `scripts/package.sh`, `packaging/README.md`.
- [ ] Ansible role, example playbook and inventory.
- [ ] Verification notes, issue update.

## Testing
Build from the latest tag; list package contents and control data; check the binary is static; sysusers and units against a scratch root; `makepkg` in a temp dir; `ansible-playbook --syntax-check`, `ansible-lint`, `yamllint`. Clean install on Debian 13 and Arch is a manual check.

## Risks / open points
- `clustertop --version` prints the Cargo form of the tag (`2026.11.13` for `v2026.11.0.13`).
- No project URL and no maintainer address are defined yet.
- The static binary bundles third-party crates whose license texts are not collected.
