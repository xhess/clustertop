# ADR 0009: Versioning rules and wire protocol version
## Status
Accepted (amends ADR 0006)
## Date
2026-11-22
## Context
ADR 0006 and the draft `docs/versioning.md` left open: month rollover semantics, mapping of the 4-part tag to Cargo's 3-part semver, the redundant `fix`/`bug` prefixes, and how a local `ct` and a different remote `ct` version stay compatible.
## Decision
- Tag format `vYYYY.MM.major.minor`. `YYYY.MM` = release month. `major.minor` are counters **within that month** and reset on month change (`0.1` for a normal bump, `1.0` for a breaking one). The tag carries no compatibility promise.
- Commit types: `feat fix doc chore refactor test ci perf style`. **`bug` is dropped**. `feat`, `fix`, `perf` bump `minor`; `!` or a `BREAKING CHANGE:` footer bumps `major`; the rest do not release.
- Cargo `version = "YYYY.M.(major*1000 + minor)"` (no leading zero in the month, semver forbids it), e.g. `v2026.11.0.3` -> `2026.11.3`, `v2026.11.1.2` -> `2026.11.1002`. Written by `scripts/release.sh`.
- Compatibility between client and agent is expressed by an integer **protocol version** in `ct-proto`. Handshake: client sends `[min, max]` it supports, agent answers with the highest common version or an error; on error the client falls back to a lower tier. The Tier 0 probe script carries its own integer script version in its first output line.
## Consequences
- `scripts/next-version.sh` and the commit-msg hook drop `bug`.
- Protocol changes require bumping the protocol version and keeping at least the previous version decodable for one release month.
- Issue type `bug` in `issues/` stays (it is an issue type, not a commit type).
