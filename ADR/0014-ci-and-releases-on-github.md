# ADR 0014: CI and releases on GitHub
## Status
Accepted
## Date
2026-12-07
## Context
The project is published on GitHub, as a SHA-256 repository. Checks ran only locally, and `scripts/package.sh` (ADR 0008) builds artifacts but never uploads them.
## Decision
- GitHub Actions runs `scripts/check.sh`, an MSRV build, a dependency advisory check and the Ansible linters.
- A tag builds the x86_64 musl tarball, the `.deb` packages and the Arch packages, tests their installation and attaches them with `SHA256SUMS` to a **draft** release. The maintainer publishes it by hand.
- `package.sh` stays upload-free; only the workflow talks to GitHub, and only its last job may write.
- The repository is fetched with plain `git`. The only actions used are GitHub's artifact upload and download, pinned by commit.
## Consequences
- The toolchain and tool versions are pinned in the workflows and need updates by hand.
- GitHub starts no workflow when more than three tags are pushed at once; the release workflow can be started manually for an existing tag.
- aarch64 stays open (#0027).
