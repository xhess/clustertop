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

### When the wire format test fails

`crates/ct-proto/tests/wire_golden.rs` pins every message in `crates/ct-proto/tests/golden/wire-v<PROTOCOL_VERSION>.txt`: the frame bytes and the types in encoding order. A failure means this build and a released build of the same protocol version may not understand each other. The output names the first sample that differs.

- **Change not intended** (including a changed encoding after a `postcard` update): undo it.
- **Change intended** (new, removed, reordered or retyped field or variant, new message):
  1. Raise `PROTOCOL_VERSION` in `crates/ct-proto/src/wire.rs`.
  2. Add samples for the new parts in `wire_golden.rs`.
  3. Create the new file: `CT_BLESS_WIRE=1 cargo test -p ct-proto --test wire_golden`. It only writes a missing file.
  4. Commit it. Leave the files of earlier versions as they are.

  The previous version must stay decodable (see above). The code cannot yet encode by negotiated version (#0033), so that comes with the first bump.
- **Only the test changed** (a sample added or edited), or the current version has not been in any release yet: delete `wire-v<PROTOCOL_VERSION>.txt` and create it again. For a released version, check in the diff that the existing samples that you did not edit are unchanged.

Not covered by the test: changes in meaning with the same types (for example another unit), the text line before the frames (`CTAGENT <tier> <proto>`), and the Tier 0 probe output.
