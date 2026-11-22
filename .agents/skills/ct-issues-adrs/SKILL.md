---
name: ct-issues-adrs
description: How to create, update, plan and close issues and ADRs in the clustertop repo (issues/, issues/plans/, issues/closed/, ADR/). Use when filing an issue, writing an implementation plan, recording a decision, or closing work.
---

# Issues, plans and ADRs

## Issues
- File: `issues/NNNN-kebab-title.md`, next free 4-digit number across `issues/` **and** `issues/closed/`:
  `ls issues issues/closed | grep -Eo '^[0-9]{4}' | sort -n | tail -1`
- Template in `issues/README.md` (Status, Type, Opened, Description, Acceptance criteria, Notes).
- Set `Status: in-progress` when starting; link the plan: `- Plan: [plans/NNNN-title.md](plans/NNNN-title.md)`.
- Closing: set `Status: closed`, add `- Closed: YYYY-MM-DD` and the closing commit/tag, then `git mv issues/NNNN-*.md issues/closed/`. Fix the plan link to `../plans/...`.
- Reference issues in commit bodies as `#NNNN` (e.g. `Closes #0002`).

## Plans
`issues/plans/NNNN-title.md`, sections: Goal, Scope / non-goals, Design, Steps (checkbox list, each step = one reviewable commit), Testing, Risks / open points. Plans may change; note changes at the bottom with a date.

## ADRs
- `ADR/NNNN-kebab-title.md`: `# ADR NNNN: Title`, `## Status`, `## Date`, `## Context`, `## Decision`, `## Consequences`.
- ADRs are immutable. To change a decision, write a new ADR and set the old one's Status to `Superseded by ADR NNNN` (or `Amended by ADR NNNN`). Only the Status line of an old ADR may be edited.
- Update the ADR list in `README.md` if present.
- Commit as `doc(adr): NNNN title`.
