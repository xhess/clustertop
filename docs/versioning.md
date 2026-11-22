# Versioning and releases

Tag format: `vYYYY.MM.major.minor` (e.g. `v2026.11.0.1`).

| Commit prefix | Effect |
|---|---|
| `feat`, `fix`, `bug`, `perf` | bump `minor` |
| any type with `!` (e.g. `feat!:`) or `BREAKING CHANGE:` footer | bump `major`, reset `minor` to 0 |
| `doc`, `chore`, `refactor`, `test`, `ci`, `style` | no new version |

If the calendar month differs from the last tag's `YYYY.MM`, the new tag uses the current month with `major.minor` reset to `0.1` (or `1.0` for breaking). Baseline tag: `v2026.11.0.0`.
Each tag gets an entry in `RELEASES.md`. `scripts/next-version.sh` prints the next tag (or nothing if no bump is due) based on commits since the last tag.

> Draft rules; confirm in a session (issue to be filed if changed).
