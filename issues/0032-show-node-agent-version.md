# 0032: Show the version of a node's agent
- Status: open
- Type: feat
- Opened: 2026-11-28
## Description
The agent sends `agent_version` in `Welcome`, and the negotiated protocol version, but the client shows neither. Only "agent too old/new" is visible, after a fallback to Tier 0.
## Acceptance criteria
- The TUI and `--once` output show the agent version and negotiated protocol of a node; a difference to the client version is recognisable.
- The text from the node is sanitised like other remote strings.
