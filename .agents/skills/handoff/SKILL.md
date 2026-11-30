---
name: handoff
description: Create or update HANDOFF.md with the current project state and subagent-manager operating instructions for optimal token usage in the next session. Use at session end or before switching/compacting conversations.
---

# Session Handoff & Subagent Manager Playbook

Use this skill when wrapping up a session or preparing a clean restart so the next session starts with minimal context overhead and optimal model/token routing.

`HANDOFF.md` is temporary and may be deleted at any time. Anything that must outlive it does not go only there: put open work and open points into `issues/`, ordering into `docs/roadmap.md`, decisions into `ADR/`.

## 1. Update `HANDOFF.md`

Write or update `HANDOFF.md` (gitignored, local to this workspace) with four concise sections:

1. **Current State**: Last commit/tag, which milestones/issues are closed vs. open, and whether `./scripts/check.sh` passes.
2. **Active Harness**: Any new hooks (`.agents/hooks.json`), git hooks (`.githooks/`), or skills in `.agents/skills/`.
3. **Subagent Manager Instructions** (keep this block in `HANDOFF.md` so the next coordinator follows it):
   - Act as a **thin coordinator**: keep plans, issue/ADR state, and short summaries in the main session; never dump raw large files or compiler logs into main context.
   - **Define roles once per session** with `define_subagent`:
     - `ct-coder` (`EnableWriteTools: true`, `Model: "inherit"` e.g. Hydrogen) — implements a cohesive issue/plan slice and iterates on `./scripts/check.sh` inside its own context until green.
     - `ct-verifier` (`EnableWriteTools: false`, `Model: "pro"` or `swarm` pinned to Neon) — audits `git diff`, crate boundaries, `AGENTS.md` hard rules, and issue acceptance criteria.
     - `research` (`Model: "flash"` or `"flash_lite"`) — read-only exploration, large-file/fixture extraction, and web/docs lookups, returning a short structured summary.
   - **Parallelism**: Use `swarm` (with `workspace: "share"` for writers and explicit model IDs from `swarm(action: "models", all: true)`) only when 2+ independent crates/modules can progress in parallel (M2–M4). For linear M1 work, one `ct-coder` at a time is cheaper and faster.
   - **Token hygiene**:
     - Pass **file paths and issue/plan references** (e.g. `issues/plans/0002-ssh-session-manager.md`), never paste file contents into subagent prompts.
     - Have `ct-coder` close its own `./scripts/check.sh` loop before reporting back.
     - Reuse an idle subagent via `send_message` for follow-up fixes on the same slice; kill finished subagents via `manage_subagents` (`kill` / `kill_all`) once the slice is verified.
     - **Prevent subagent context bloat**: For long-running tasks or multi-round fix loops, don't keep reusing the same subagent indefinitely—once a subagent's context grows large (~200–300k tokens or after several heavy iterations), kill it and spawn a fresh subagent with the current file/issue paths and a brief status summary.
     - Note that `ct-verifier` (`EnableWriteTools: false`) has no shell tool, so run `./scripts/check.sh` and `git status` in the coordinator or `ct-coder` before/after verification.
     - Use `/compact` if the coordinator context grows long.
4. **Next**: Exact next milestone/issue and first concrete step.

## 2. Checklist Before Ending

- [ ] No stale/idle subagents left running (`manage_subagents(Action: "list")` empty).
- [ ] `git status` clean (or uncommitted work explicitly noted in `HANDOFF.md`).
- [ ] `./scripts/check.sh` passed on the final state.
