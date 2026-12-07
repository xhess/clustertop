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

## Publishing on GitHub

A tag alone publishes nothing. To build the packages of a tag (ADR 0015):

```
scripts/publish.sh [vX]               # commits "chore(publish): vX" (default: newest tag)
git push github main --follow-tags    # the publish commit must be the newest one pushed
```

The workflow creates a draft release, which the maintainer publishes by hand. Its notes hold the `RELEASES.md` entries since the last published release.

## Protocol version

`ct-proto` defines integer bounds `PROTOCOL_MIN_VERSION..=PROTOCOL_VERSION`. Handshake: client sends its supported `[min, max]`, agent replies with the highest common version; on mismatch the client falls back to a lower tier. Both sides enforce the negotiated version (`Msg::versions()`, `FrameDecoder::set_protocol` on the client, and `serve_connection` on the agent). The Tier 0 probe has its own integer script version (first output line). Keep at least the previous protocol version decodable for one release month (ADR 0009).

### When the wire format test fails

`crates/ct-proto/tests/wire_golden.rs` pins every message of each supported version (`PROTOCOL_MIN_VERSION..=PROTOCOL_VERSION`) in `crates/ct-proto/tests/golden/wire-v<N>.txt`: the frame bytes and the types in encoding order. A failure means this build and a released build of the same protocol version may not understand each other. The output names the first sample that differs.

- **Change not intended** (including a changed encoding after a `postcard` update): undo it.
- **Change intended** (new, removed, reordered or retyped field or variant, new message):
  1. Raise `PROTOCOL_VERSION` in `crates/ct-proto/src/wire.rs` and update `Msg::versions()`.
  2. Add samples for the new parts in `wire_golden.rs`.
  3. Create the new file: `CT_BLESS_WIRE=1 cargo test -p ct-proto --test wire_golden`. It only writes a missing file for `PROTOCOL_VERSION`; a missing older file is always a failure.
  4. Commit it. Leave the files of earlier versions as they are.
- **Only the test changed** (a sample added or edited), or the current version has not been in any release yet: delete `wire-v<PROTOCOL_VERSION>.txt` and create it again. For a released version, check in the diff that the existing samples that you did not edit are unchanged.

### Later changes

- Prefer appending a new `Msg` variant. Changing a struct used by an older version requires a frozen copy of the old type, which the golden test enforces.
- Handshake messages (`Hello`, `Welcome`, `Reject`) never change.
- Retiring a version never removes a `Msg` variant (that would renumber later ones): replace it with a unit placeholder that belongs to no version, and keep the golden file of the retired version.

Not covered by the test: changes in meaning with the same types (for example another unit), the text line before the frames (`CTAGENT <tier> <proto>`), and the Tier 0 probe output.
