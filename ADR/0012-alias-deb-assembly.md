# ADR 0012: The alias .deb is assembled by package.sh
## Status
Accepted
## Date
2026-11-28
## Context
ADR 0008 builds `.deb` packages with `cargo-deb` metadata or a `debian/` directory, and ships the `ct` symlink in a separate package, `clustertop-ct-alias`. That package holds no compiled code, so it is `Architecture: all`. `cargo-deb` cannot build an `Architecture: all` package, and a `debian/` directory would bring a second build path and the Debian packaging tools only for a symlink and a copyright file.
## Decision
This amends ADR 0008 for the `.deb` target:
- The main package is built with `cargo-deb` metadata, as before.
- `scripts/package.sh` assembles `clustertop-ct-alias` (`Architecture: all`) itself from `packaging/deb/`: `debian-binary`, `control.tar.xz` and `data.tar.xz` in an `ar` archive, with deterministic metadata.
## Consequences
- Building the packages needs neither `dpkg` nor `debhelper`.
- The control file of the alias package, including `Installed-Size`, is maintained by hand; no Debian tool checks it at build time, so the package has to be verified by installing it.
- A change to the contents of the alias package means changing `scripts/package.sh` too.
- The rest of ADR 0008 stays in force.
