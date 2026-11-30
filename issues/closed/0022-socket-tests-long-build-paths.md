# 0022: Unix socket tests fail in long build directories
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-30 (fix(packaging): run the socket tests in long build directories)
## Description
`crates/ct/tests/agent_socket.rs` and `crates/ct-agent/tests/socket.rs` put sockets under `CARGO_TARGET_TMPDIR` and exceed `sun_path` in long build directories. The PKGBUILD `check()` therefore skips both files completely.
## Acceptance criteria
- Both pass from long paths (short temporary socket directory); `check()` runs them again.
## Notes
Both test files create their sockets in a temporary directory per socket (`tempfile`, dev-dependency) below `TMPDIR`; `check()` in the PKGBUILD runs the whole workspace.

Verified 2026-11-30 (working tree on top of `v2026.11.0.22`):
- Target directory path of 155 characters: before the fix 7 tests of `ct-agent` and 3 of `clustertop` fail; after it both files pass.
- `makepkg` with a long `BUILDDIR`, source tarball of the working tree, on the Arch host (no clean chroot): `check()` passes including both files.
- `./scripts/check.sh` passes.

The new `check()` needs a source tag that contains this fix: `scripts/package.sh` takes the recipe from the checkout and the tests from the tag. A long `TMPDIR` still exceeds the socket path limit.
