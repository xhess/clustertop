# ADR 0006: Issue, ADR and release tracking in-repo
## Status
Accepted; amended by ADR 0009 (commit type `bug` dropped, versioning details)
## Date
2026-11-22
## Context
Maintainer wants tracking inside the repo.
## Decision
`issues/` (open), `issues/closed/`, `issues/plans/`, `ADR/`. Conventional-style commits (`feat fix bug doc chore ...`); only feat/fix/bug/perf/breaking bump version. Tags `vYYYY.MM.major.minor`; releases tracked in `RELEASES.md`. See `docs/versioning.md`.
## Consequences
No external tracker required. Version computation scripted.
