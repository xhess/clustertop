# ADR 0015: A publish commit starts GitHub releases
## Status
Accepted
## Date
2026-12-07
## Context
ADR 0014 let every `v*` tag build a release. Tags mark every version (ADR 0006), but not each one is meant to be published.
## Decision
- Replaces the tag trigger of ADR 0014: the release workflow runs for a push to `main` whose newest commit is `chore(publish): vX`, or when started by hand for a tag.
- `scripts/publish.sh` creates that empty commit.
- The release notes hold the `RELEASES.md` entries since the last published release.
- Everything else of ADR 0014 stays.
## Consequences
- Tags can be pushed at any time; publishing is a separate, visible step in the history.
- Other pushes to `main` appear as skipped release runs.
