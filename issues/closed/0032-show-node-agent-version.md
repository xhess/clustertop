# 0032: Show the version of a node's agent
- Status: closed
- Type: feat
- Opened: 2026-11-28
- Closed: 2026-11-30 (feat(tui): show the version of a node's agent)
## Description
The agent sends `agent_version` in `Welcome`, and the negotiated protocol version, but the client shows neither. Only "agent too old/new" is visible, after a fallback to Tier 0.
## Acceptance criteria
- The TUI and `--once` output show the agent version and negotiated protocol of a node; a difference to the client version is recognisable.
- The text from the node is sanitised like other remote strings.
## Notes
- No wire change: the session keeps `Welcome` as `AgentRelease` and sends `NodeEvent::AgentConnected`; TUI and `--once` forget it on `Connecting`, `Down` and Tier 0.
- Nodes panel: agent column after the state (only if some node has an agent). Single-node views: a matching agent is in the CPU panel title and leaves the header unchanged; a differing one follows the state in the header.
- A refused agent (too old/new) shows only the existing fallback badge, not its release.
