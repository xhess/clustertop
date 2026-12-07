# AGENTS.md: clustertop

Instructions for AI assistants and human contributors.

## What this is
`clustertop` (binary `clustertop`, optional alias `ct`): read-only multi-node btop-like TUI over SSH. Rust. Read [`README.md`](README.md) and [`ADR/`](ADR) first.

## Hard rules
1. **Generic.** No hard-coded hostnames, IPs, or assumptions about any one user's cluster. Examples/tests use neutral names (`node-a`, `node-b`).
2. **Read-only.** The program, probes and agent must never modify remote state. No kill/restart/write APIs, ever, without a new ADR.
3. **Linux only**, cgroup v2 first. No non-Linux support.
4. **No history/persistence** of metrics. Live window only (ring buffers).
5. Remote side: Tier 0 needs only POSIX `sh`, `/proc` and the common tools of GNU or busybox (ADR 0013). Never upload files to remote disks.
6. The agent daemon must stay minimal: unix socket only, no network port, hardening via systemd.

## Documentation hierarchy
- `ADR/NNNN-kebab-title.md`: decisions (Status, Date, Context, Decision, Consequences). Immutable; supersede with a new ADR.
- `docs/`: specs, protocol, versioning.
- `issues/`: open issues; `issues/closed/`: done; `issues/plans/`: implementation plans. Format in `issues/README.md`.
- `RELEASES.md`: one entry per release tag.

## Commits and versions
- Message: `type(scope): subject`. Types: `feat fix doc chore refactor test ci perf style` (enforced by `.githooks/commit-msg`; run `scripts/install-hooks.sh` once per clone).
- Only `feat`, `fix`, `perf` (and any `!`/`BREAKING CHANGE`) bump the version; see `docs/versioning.md`. Tag `vYYYY.MM.major.minor` and add a `RELEASES.md` entry.
- `scripts/next-version.sh` computes the next tag; `scripts/release.sh` (dry run by default, `--yes` to apply) updates Cargo version + `RELEASES.md`, commits and tags. Never push without the maintainer.
- A tag publishes nothing: `scripts/publish.sh` creates the `chore(publish): vX` commit that builds a GitHub draft release (ADR 0015); only when the maintainer asks.
- Reference issues as `#NNNN` in commit bodies; move closed issues to `issues/closed/`.

## Skills
Project skills in `.agents/skills/`: `ct-development`, `ct-issues-adrs`, `ct-release`, `ct-probe-authoring`, `handoff` (write `HANDOFF.md` at session end), `weiter` (session start, status check). `.claude/skills` is a symlink to that directory; `CLAUDE.md`/`GEMINI.md` only point here.

## Build
`cargo build --workspace`, `cargo test --workspace`, `cargo clippy --workspace`; release: musl target.

## Session handoff
A local untracked `HANDOFF.md` may exist; read it at session start.
