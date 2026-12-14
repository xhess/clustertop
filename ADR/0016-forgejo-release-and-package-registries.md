# ADR 0016: Releases and package registries on Forgejo
## Status
Accepted
## Date
2026-12-14
## Context
ADR 0014 and 0015 build releases on GitHub. The maintainer runs a Forgejo server, whose Debian and Arch package registries let `apt` and `pacman` install and update clustertop.
## Decision
- `.forgejo/workflows/release.yml` starts like the GitHub workflow (ADR 0015: publish commit, or by hand for a tag) and reuses `scripts/package.sh` and `.github/ci/`.
- It uploads the `.deb` packages to the Forgejo Debian registry and the Arch packages to the Arch registry, and attaches tarball, packages and `SHA256SUMS` to a draft release.
- One job, no artifact actions (Forgejo supports only the v3 ones). The repository is fetched with plain `git`; the object format follows the commit id.
- The secret `RELEASE_TOKEN` (write:repository, write:package) is needed.
- The `.deb` test and the Arch build run in Docker containers started through the runner's Docker socket (`container.docker_host: automount`), driven with the `docker` client and `docker cp`. Jobs stay unprivileged.
- `package.sh` stays upload-free (ADR 0014).
## Consequences
- Registry uploads happen before the draft release is published; a rerun fails on the Debian 409 until the old version is deleted.
- Packages are signed by the registry's key, not by the maintainer.
- The checks of `ci.yml` are not mirrored on Forgejo; only GitHub runs them.
