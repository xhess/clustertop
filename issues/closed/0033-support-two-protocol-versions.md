# 0033: Actually support more than one protocol version
- Status: closed
- Type: feat
- Opened: 2026-11-28
- Closed: 2026-12-06 (v2026.12.0.7, `feat(proto): report omitted scan entries with protocol 2`)
- Plan: [plans/0024-scan-limits-and-protocol-2.md](../plans/0024-scan-limits-and-protocol-2.md)
## Description
Negotiation exists (`Hello{proto_min, proto_max}`, the agent picks the highest common version, ADR 0009), but only version 1 exists. There is no code that encodes or decodes according to the negotiated version, so the rule to keep the previous version for a release month cannot be followed yet. Needed with the first version bump (e.g. #0024).
## Acceptance criteria
- Messages are encoded and decoded by negotiated version on both sides.
- Tests cover old client with new agent and new client with old agent, including the fallback without a common version.
