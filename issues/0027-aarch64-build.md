# 0027: Build and test aarch64 packages
- Status: open
- Type: chore
- Opened: 2026-11-28
## Description
Split from #0007. `scripts/package.sh` targets aarch64 too (ADR 0008), but it has never been built: the Rust target was not installed. Low priority.
## Acceptance criteria
- aarch64 tarball and packages build from a tag; the binary is static and runs on aarch64.
