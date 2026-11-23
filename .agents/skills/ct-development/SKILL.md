---
name: ct-development
description: Build, test, lint and code-layout rules for the clustertop Rust workspace (crates ct-proto, ct-collect, ct-agent, ct-tui, clustertop). Use before writing or reviewing any Rust code, adding dependencies, or changing crate boundaries.
---

# clustertop development

## Before coding
1. Read `AGENTS.md` (hard rules), the relevant `ADR/` and the issue + plan (`issues/NNNN-*.md`, `issues/plans/NNNN-*.md`).
2. If the change contradicts an ADR, stop and propose a new ADR instead.

## Crate boundaries
| Crate | Owns | Must not depend on |
|---|---|---|
| `ct-proto` | data model (samples, node/process/cgroup records), protocol version, handshake, encoding | tokio, ratatui, anything I/O |
| `ct-collect` | parsing `/proc` + cgroup text into `ct-proto` types (pure functions over `&str`), Tier 0 probe script (embedded via `include_str!`), delta computation | ratatui |
| `ct-agent` | `agent --stdio/--serve/--connect`, local collection loop | ratatui |
| `ct-tui` | ratatui widgets, app state, key handling | ssh/process spawning directly |
| `clustertop` (`crates/ct`) | CLI parsing, wiring, ssh session manager | — |

Parsers take text and return types so they are testable with fixtures; I/O lives at the edges.

## Commands
```
./scripts/check.sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
# release build (static):
cargo build --release --target x86_64-unknown-linux-musl
```

### Static musl target setup
- Via `rustup`: `rustup target add x86_64-unknown-linux-musl` (and `musl-tools` / `musl` C toolchain if linking any C deps).
- Via distro packages (without `rustup`): Arch Linux `pacman -S rust-musl`; Debian/Ubuntu `apt install musl-tools` alongside the musl stdlib target.

## Testing
- Parser tests use captured fixtures under `crates/<crate>/tests/fixtures/<case>/` (copies of `/proc/stat`, `/proc/meminfo`, cgroup files...). Fixture hostnames/paths must be neutral (`node-a`).
- The Tier 0 probe must be tested with `dash` and `busybox sh` when available (see skill `ct-probe-authoring`).
- No test may require network or a real remote host; ssh paths are tested with a fake transport (spawn local `sh`).

## UI changes
All drawing goes through `crates/ct-tui/src/ui_kit.rs` (ADR 0010): no ad-hoc bars, number formatting or truncation in views. Visual changes are reviewed as `insta` snapshot diffs; workflow in `docs/testing.md` (`cargo insta review`).

## Hard rules (repeat of AGENTS.md)
Generic (no hostnames/IPs), read-only (no kill/write APIs), Linux-only, no persistence, never upload files to remotes, agent = unix socket only.

## Dependencies
Prefer few, well-maintained crates (ratatui, crossterm, tokio, serde, toml, clap, anyhow/thiserror). Justify new deps in the commit body. musl compatibility required (no openssl; no C deps unless vendored).
