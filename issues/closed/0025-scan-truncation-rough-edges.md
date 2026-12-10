# 0025: Rough edges of scan tick truncation
- Status: closed
- Type: bug
- Opened: 2026-11-28
## Description
Low priority; only affects ticks over their budget (#0020, `crates/ct-collect/src/tick_buffer.rs`).
- The cgroup "omitted" count includes directories that are never shown (slices, `init.scope`, monitor cgroups).
- Process eviction ignores activity: a user's latest listed processes are dropped, however busy.
- Entries near the limit can alternate between kept and dropped. One that returns has no previous sample, so it loses a tick of rates, and its sparkline history is lost.
## Acceptance criteria
- The cgroup count only covers cgroups that would be listed.
- Busy processes survive truncation.
- Entries do not flap between ticks, or keep their history across a gap.
## Notes
- From review and code reading, not observed on a real node.
- Cgroup owners are compared by bytes, so with very many single-cgroup owners the ones with the longest paths and counters are dropped first.
- cgroupfs driver layouts (`/docker/<id>`, `/kubepods/...`) have no slices, so all their containers count as one owner.
