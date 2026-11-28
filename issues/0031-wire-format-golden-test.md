# 0031: Detect wire format changes without a protocol version bump
- Status: open
- Type: test
- Opened: 2026-11-28
## Description
The agent protocol is `postcard`-encoded, so field order, count and types are part of the format. The existing tests encode and decode with the same build. An incompatible change to `Msg` or the sample types without raising `PROTOCOL_VERSION` would likely pass and break mixed installations.
## Acceptance criteria
- A test pins the encoded bytes of every message per protocol version and fails on any change.
- `docs/versioning.md` says what to do when it fails.
