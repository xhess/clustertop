# Versioning and releases

Decided in [ADR 0006](../ADR/0006-issue-and-release-tracking.md) and [ADR 0009](../ADR/0009-versioning-and-protocol-version.md).

## Commit messages

Format: `type(scope)!: subject` (scope and `!` optional). Enforced by `.githooks/commit-msg` (install: `scripts/install-hooks.sh`).

| Type | Effect |
|---|---|
| `feat`, `fix`, `perf` | bump `minor` |
| any type with `!` (e.g. `feat!:`) or a `BREAKING CHANGE:` footer | bump `major`, reset `minor` to 0 |
| `doc`, `chore`, `refactor`, `test`, `ci`, `style` | no new version |

Also accepted by the hook: `Merge ...`, `Revert "..."`, `fixup!`/`squash!`/`amend!` (for local rebases).

## Tags

Format `vYYYY.MM.major.minor` (e.g. `v2026.11.0.1`). `major.minor` count within the calendar month.
On a new month the next tag is `vYYYY.MM.0.1` (or `vYYYY.MM.1.0` if breaking). Baseline: `v2026.11.0.0`.
The tag is not a compatibility promise; client/agent compatibility is the protocol version (see below).

## Cargo version

Cargo needs 3-part semver without leading zeros:
`vYYYY.MM.major.minor` -> `YYYY.M.(major*1000+minor)`, e.g. `v2026.11.1.2` -> `2026.11.1002`, `v2027.01.0.1` -> `2027.1.1`.

## Releasing

```
scripts/next-version.sh          # prints next tag, or nothing if no bump is due
scripts/release.sh               # dry run: shows tag, Cargo version, RELEASES.md entry
scripts/release.sh --yes         # writes Cargo.toml/Cargo.lock/RELEASES.md, commits "chore(release): vX", tags annotated vX
```

The release script never pushes. Each tag has an entry in `RELEASES.md` (newest first).

## Protocol version

`ct-proto` defines an integer `PROTOCOL_VERSION`. Handshake: client sends its supported `[min, max]`, agent replies with the highest common version; on mismatch the client falls back to a lower tier. The Tier 0 probe has its own integer script version (first output line). Keep the previous protocol version decodable for at least one release month.
