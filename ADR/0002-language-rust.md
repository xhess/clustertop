# ADR 0002: Rust, static binary
## Status
Accepted
## Date
2026-11-22
## Context
Candidates: Rust (ratatui), Go (bubbletea), Python (textual). Needed: single static binary for nodes, low-overhead agent, good TUI charting.
## Decision
Rust, musl static builds, Cargo workspace. UI: ratatui + crossterm, async: tokio, remote via system `ssh` process (reuses user's ssh config, ProxyJump, agent).
## Consequences
Custom braille stacked-area widget needed. Cross-compilation via musl targets.
