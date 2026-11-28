# 0015: Cgroup names with trailing whitespace merge with a sibling
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
`cgroup_classify.rs` trims the whole path, so `x.service ` gets the same id as `x.service`: CPU and memory are overwritten and IO counters summed. Found by code reading, not reproduced.
## Acceptance criteria
- Whitespace inside path segments is preserved; a test covers it.
## Notes
Found in the review of 0012. Needs write access to the parent cgroup.
Related (by code reading, unconfirmed): names differing only in invalid UTF-8 bytes get the same `CgroupId` after lossy decoding.
