# 0007: Packaging (tarball, .deb, PKGBUILD, Ansible role)
- Status: in-progress
- Type: chore
- Opened: 2026-11-22
- Plan: [plans/0007-packaging.md](plans/0007-packaging.md)
## Description
Implement ADR 0008: static musl tarballs (x86_64, aarch64) with binary `clustertop`, systemd units, sysusers file, man page/README and licenses; `.deb`; Arch `PKGBUILD`; generic inventory-driven Ansible role in `ansible/` (binary + optional Tier 2 units). `ct` symlink only in an optional alias package. Packages with the binary also carry the third-party license texts, and dependency licenses are checked with cargo-deny.
## Acceptance criteria
- `scripts/package.sh` (or a Makefile target) builds all artifacts from a tag.
- Packages install cleanly on Debian 13 and Arch; `clustertop --version` matches the tag.
- No site-specific values in role defaults or package files.
- Packages with the binary contain `THIRD-PARTY-LICENSES`; `scripts/check.sh` checks dependency licenses.
## Notes
Depends on 0006 for units. Maintainer repo upload automation may live in packaging dirs only.
Usage: [packaging/README.md](../packaging/README.md), [ansible/README.md](../ansible/README.md).

### Verification (2026-11-28, tag `v2026.11.0.14`)
- `scripts/package.sh --allow-missing`: x86_64 tarball, `.deb`, `all` alias `.deb` and Arch recipe built. Binary is static, reports `clustertop 2026.11.14` and contains no build-host home path. Control data and contents listed; no empty `Depends:`. Paths with spaces and shell/sed metacharacters work.
- sysusers file applied to a scratch root; man page renders without groff warnings.
- Verified with a clean Arch chroot build: `check()` passes, both packages install and remove cleanly, `clustertop --version` matches. In a booted throwaway system the socket is not enabled by default and, once enabled, serves Tier 2 to a member of group `clustertop`.
- namcap, remaining findings: no `url`; no maintainer line when none is given; the alias symlink and dependency messages follow from the split package.
- Ansible role: `yamllint`, `ansible-lint` (production profile) and `--syntax-check` pass. Run locally in the throwaway system: defaults, opt-in agent, user and alias, second run without changes, check mode, restart of a running agent on upgrade, refusal of unknown users, a foreign `/usr/bin/ct` and a missing tarball.
- `cargo deny check licenses` passes offline.

### Standard library license texts (2026-11-28, Arch toolchain, tag `v2026.11.0.15`)
- `scripts/package.sh --arch x86_64` builds all x86_64 artifacts; `THIRD-PARTY-LICENSES` holds the standard library notice, the bundled components, 12 standard library dependencies, LLVM libunwind and musl.
- Clean Arch chroot build with `rust-src` from `makedepends`: `check()` passes, both packages install and remove, `clustertop --version` matches, `THIRD-PARTY-LICENSES` has the standard library sections.
- Aborts tried with an altered copy of the toolchain: missing library sources, dependency or component license text, libunwind license, notice license text, musl copyright file, and a source version differing from the toolchain.
- `./scripts/check.sh` passes.

### Pre-merge review fixes (2026-11-28, tag `v2026.11.0.16`)
- `check()` also skips `crates/ct-agent/tests/socket.rs`; `scripts/package.sh --arch x86_64 --makepkg` succeeds from the default temporary build directory.
- `scripts/package.sh` fills the output directory only at the end: an aborted run (missing musl copyright file) left the existing files and `SHA256SUMS` untouched.
- Ansible role, run from a controller against throwaway Debian 13 and Arch containers: refusal with the distribution package installed (also in check mode, nothing changed); refusal of an altered tarball, a missing entry and a missing `SHA256SUMS`; install, second run without changes, check mode, tarball override without `clustertop_dist_dir`. The `.deb` installed and removed with `dpkg`.

### Not verified / open
- Follow-up: `/run/clustertop/agent.sock` survives package removal, because `clustertop-agent.socket` lacks `RemoveOnStop=yes`.
- On Debian 13 only the main `.deb` was installed and removed; the alias `.deb` was not read by `dpkg`.
- aarch64 was not built (target not installed).
- The Ansible role was not run over SSH.
- No project URL is defined.
- The standard library license collection is untested with rustup and Debian toolchains; they now abort if a text is not found where expected.
- The musl copyright file comes from the installed `musl` package, which need not be the version in the Rust target's `libc.a`.
- The static binaries also contain GCC start-up objects from the Rust target (GCC Runtime Library Exception); no text for them is included.
