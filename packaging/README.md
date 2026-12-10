# Packaging

Artifacts of [ADR 0008](../ADR/0008-packaging-and-binary-name.md), built from a release tag.
Nothing here installs or uploads anything.

```sh
scripts/package.sh                          # newest tag, x86_64 and aarch64, into dist/<tag>/
scripts/package.sh --arch x86_64 vYYYY.MM.major.minor
scripts/package.sh --allow-missing          # skip targets that are not installed
scripts/package.sh --maintainer 'Full Name <address>'
scripts/package.sh --makepkg                # also build the Arch packages on this host
```

Needs git, cargo with the `<arch>-unknown-linux-musl` targets, `cargo-deb`, `readelf`, `ar`,
`xz`, `python3` (3.11 or newer) and the usual shell tools, plus what the
[third-party licenses](#third-party-licenses) are read from. Cross builds link with `rust-lld` unless
`CARGO_TARGET_<TARGET>_LINKER` says otherwise; the version of a cross-built binary is only checked
if `qemu-<arch>` is available.

Program, units, README and licenses come from the tag. The recipes in this directory come from the
checkout that runs the script, so older tags can be packaged too.

## Artifacts

| File | Content |
|---|---|
| `clustertop-<version>-<arch>-linux.tar.gz` | static binary, units, sysusers file, man page, README, licenses |
| `clustertop_<version>-1_<debarch>.deb` | the same as a Debian package; the agent is not enabled |
| `clustertop-ct-alias_<version>-1_all.deb` | only the `ct` symlink |
| `arch/` | `PKGBUILD` with its source files (packages `clustertop`, `clustertop-ct-alias`) |
| `SHA256SUMS` | checksums |

Artifacts are built in a temporary directory and moved into the output directory at the end, so an
aborted run leaves the artifacts and `SHA256SUMS` there as they were. `SHA256SUMS` lists the
artifacts of the last complete run only.

`<version>` is the tag without `v`. `clustertop --version` prints the Cargo form of it
([versioning](../docs/versioning.md)).

## Maintainer scripts and debhelper builds

[`deb/scripts/`](deb/scripts) holds `postinst`, `prerm` and `postrm`. Each has one `#DEBHELPER#`
line, so a debhelper-based build can use them unchanged. `scripts/package.sh` (cargo-deb, no
systemd snippets configured) ships them byte for byte, the line staying a comment, and stops if a
packaged maintainer script differs from its source.

A debhelper build is not provided here. If you write one:

- Take the scripts as they are. Do not append a second `#DEBHELPER#` line.
- Do not let debhelper enable or start the agent, which is opt-in:
  `dh_installsystemd --no-enable --no-start --no-stop-on-upgrade`. Without the last option an
  upgrade stops an enabled agent and leaves it stopped.
- Ship [`THIRD-PARTY-LICENSES`](#third-party-licenses) in `usr/share/doc/clustertop/`. Generate it
  during the build, with the toolchain and `<triple>` that build the binary, once the crates are
  available offline:

  ```sh
  python3 -I packaging/third-party-licenses.py --manifest-path Cargo.toml \
    --target <triple> --out THIRD-PARTY-LICENSES
  ```

  The needs and limits of [Third-party licenses](#third-party-licenses) apply. With Debian's
  `rustc` and `rust-src` (such as Debian 13's 1.85), duplicate license files stripped from
  `library/` components in `rust-src` are covered by the Debian package `copyright` file
  (`/usr/share/doc/libstd-rust-dev/copyright` or `/usr/share/doc/rustc/copyright`).

## Maintainer address

The repository contains no address. Give one at build time with `--maintainer` or the
`CT_MAINTAINER` environment variable, as `Full Name <address>`. It goes into the `.deb`
`Maintainer` field and the `# Maintainer:` line of the `PKGBUILD`. Without it, the `.deb` field
holds only the author name (the script says so) and the `PKGBUILD` has no maintainer line. Debian
tools expect an address, so set it for packages you distribute.

## Arch package

Copy `arch/` to a build machine and build it with `makepkg`, preferably in a clean chroot.
`check()` runs all workspace tests. The socket tests create their sockets in short temporary
directories below `TMPDIR` (default `/tmp`), so a long build directory does not matter; a long
`TMPDIR` would exceed the unix socket path limit.

## Third-party licenses

The binaries link Rust crates statically, so every package that contains the binary also contains
`THIRD-PARTY-LICENSES` (in `usr/share/licenses/clustertop/`, in the `.deb` in
`usr/share/doc/clustertop/`). [`third-party-licenses.py`](third-party-licenses.py) generates it
during the build, offline, from `cargo metadata` of the packaged source for the build target:

- the license, copyright and notice files of every crate reachable over normal dependencies
  (procedural macros included); build and dev dependencies are left out;
- the Rust standard library notice of the toolchain in use and the license texts it refers to;
- the license files of the third-party code in the standard library: the components with their own
  files below `library/`, and every crate from outside the Rust source tree for which the toolchain
  ships a library for the target (versions from the library's `Cargo.lock`, texts from its
  `vendor/` directory). This may list more than what ends up in the binary;
- for musl targets, LLVM libunwind and the musl copyright file.

The texts are only taken from the build system, so it needs the Rust library sources matching the
toolchain (Arch package `rust-src`, a `makedepends` of the `PKGBUILD`; with rustup the component
`rust-src`) and, for musl targets, musl's `COPYRIGHT` (Arch package `musl`, or set
`CT_MUSL_COPYRIGHT` to the file). **Any missing text stops the package build**, as do library
sources whose crate versions differ from the ones named in the toolchain's libraries. Only packaging
runs this script; `cargo build`, `cargo test` and `scripts/check.sh` need none of it. It is tested
with the Arch distribution toolchain.

Which licenses dependencies may have is set in [`deny.toml`](../deny.toml);
`scripts/check.sh` runs `cargo deny check licenses` offline, and skips it if `cargo-deny` is not
installed.

## Ansible

See [`ansible/`](../ansible).

## Verification

Per release, on a clean Debian 13 and a clean Arch system: install the packages, compare
`clustertop --version` with the tag, list the package contents, remove them again.
