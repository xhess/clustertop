# 0031: Detect wire format changes without a protocol version bump
- Status: closed
- Type: test
- Opened: 2026-11-28
- Closed: 2026-11-30 (commit "test(proto): pin the wire format per protocol version")
## Description
The agent protocol is `postcard`-encoded, so field order, count and types are part of the format. The existing tests encode and decode with the same build. An incompatible change to `Msg` or the sample types without raising `PROTOCOL_VERSION` would likely pass and break mixed installations.
## Acceptance criteria
- A test pins the encoded bytes of every message per protocol version and fails on any change.
- `docs/versioning.md` says what to do when it fails.
## Notes
- `crates/ct-proto/tests/wire_golden.rs` pins frames and serde types in `tests/golden/wire-v1.txt`. The types are needed because some retypings (e.g. `u32` to `u64`) keep the bytes.
- A new enum variant breaks the build until listed in `wire_enums!` and fails the test until it has a sample; a new field breaks the build of the samples.
- Not enforced by code: that the sample of a new field is a non-default value (`Some`, filled `Vec`).
- Decoding of earlier versions is not tested; it needs #0033.
