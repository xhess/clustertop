# 0022: Unix socket tests fail in long build directories
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
`crates/ct/tests/agent_socket.rs` and `crates/ct-agent/tests/socket.rs` put sockets under `CARGO_TARGET_TMPDIR` and exceed `sun_path` in long build directories. The PKGBUILD `check()` therefore skips both files completely.
## Acceptance criteria
- Both pass from long paths (short temporary socket directory); `check()` runs them again.
