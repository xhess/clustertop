---
name: ct-release
description: Commit message conventions, version bump rules and the release procedure (scripts/next-version.sh, scripts/release.sh, RELEASES.md, vYYYY.MM.major.minor tags) for clustertop. Use when committing, deciding whether a change releases, or cutting a release.
---

# Commits and releases

Authoritative: `docs/versioning.md`, ADR 0006, ADR 0009.

## Commit messages
`type(scope)!: subject`, types `feat fix doc chore refactor test ci perf style` (no `bug`). Enforced by `.githooks/commit-msg`; enable once per clone with `scripts/install-hooks.sh`.
- `feat`/`fix`/`perf` -> minor bump; `!` or `BREAKING CHANGE:` footer -> major bump; others no release.
- Body: why, plus `#NNNN` issue references.
- **Always ask the maintainer before committing.**

## Release procedure (ask the maintainer before tagging)
1. `git status` clean, `cargo test --workspace` and `cargo clippy --workspace` pass.
2. `scripts/release.sh` (dry run) -> show tag, Cargo version and RELEASES.md entry to the maintainer.
3. Optionally edit wording later with a `doc:` commit; never rewrite a pushed tag.
4. `scripts/release.sh --yes` -> commits `chore(release): vX`, creates annotated tag. Never pushes.
5. Move closed issues to `issues/closed/` before the release commit.

## Mapping
Tag `vYYYY.MM.major.minor` -> Cargo `YYYY.M.(major*1000+minor)`. Counters reset each month. Compatibility is the protocol version in `ct-proto`, not the tag.
