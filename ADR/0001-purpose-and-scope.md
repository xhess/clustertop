# ADR 0001: Purpose and scope
## Status
Accepted
## Date
2026-11-22
## Context
Wanted: a btop-like process/resource view combining several machines instead of the local one.
## Decision
Build `clustertop` (`ct`): read-only, Linux-only (cgroup v2 first), live-only (no history; use Prometheus/Grafana), generic for any node set and common distros. Node set configurable in the TUI; hints from `~/.ssh/config` and `known_hosts`.
## Consequences
No write/kill actions, no storage layer, no non-Linux support. Program contains no site-specific logic.
