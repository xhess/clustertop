# 0008: Developer tooling baseline
- Status: closed
- Type: chore
- Opened: 2026-11-22
- Closed: 2026-11-22
## Description
Pin toolchain expectations and add a single local check entry point before feature work starts.
## Acceptance criteria
- `rust-version` (MSRV) set in `[workspace.package]`; decide edition 2021 vs 2024.
- `rustfmt.toml` (if any non-defaults), workspace `[workspace.lints]` (clippy pedantic subset, `unsafe_code = "forbid"` except where justified).
- `scripts/check.sh`: fmt check, clippy `-D warnings`, tests, `sh -n`/`dash -n` on the probe, `shellcheck` on scripts if installed.
- musl target documented (`rustup target add x86_64-unknown-linux-musl` or distro package).
- Optional: `.githooks/pre-push` running `scripts/check.sh`.
## Notes
No CI forge chosen yet (no git remote). Revisit when the repo is published.
## Resolution
Pinned `edition = "2021"` and `rust-version = "1.85"` in `Cargo.toml`, added `[workspace.lints.rust]` (`unsafe_code = "forbid"`) and `[workspace.lints.clippy]` (`pedantic` warn, `module_name_repetitions = "allow"`), `rustfmt.toml`, `scripts/check.sh`, `.githooks/pre-push`, `.agents/hooks.json`, and musl setup docs in `.agents/skills/ct-development/SKILL.md`.
