# 0039: CI and release pipeline on GitHub
- Status: closed
- Type: chore
- Opened: 2026-12-07
## Description
Workflows for checks and for draft releases with packages (ADR 0014).
## Acceptance criteria
- The CI workflow passes on GitHub.
- The release workflow produces a draft with the x86_64 tarball, both `.deb`, the Arch packages and `SHA256SUMS`.
## Notes
Done 2026-12-07: CI passes, and the release workflow built and published `v2026.12.0.10` with all files. A single new tag starts it by itself. First runs showed that `package.sh` needed `cargo fetch` and that the Arch image leaves out `/usr/share/doc`; runs ending in `startup_failure` coincided with a GitHub Actions outage.
