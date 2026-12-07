# 0034: Open points before publishing
- Status: open
- Type: chore
- Opened: 2026-11-30
## Description
Points that are left open on purpose or untested and must be settled before the project is published (see also `issues/closed/0007-packaging.md`).
## Acceptance criteria
- Done (2026-12-07): the project URL is in `NOTICE`, `Cargo.toml` and the package recipes.
- The standard library license collection of `scripts/package.sh` is tested with rustup and Debian toolchains.
- Packages and agent are tested on real nodes (manual checklist in `issues/plans/0006-agent-tiers.md`).
## Notes
