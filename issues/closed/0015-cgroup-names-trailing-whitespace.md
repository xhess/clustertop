# 0015: Cgroup names with trailing whitespace merge with a sibling
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-30 (commit "fix(probe): keep whitespace in cgroup names")
## Description
`cgroup_classify.rs` trims the whole path, so `x.service ` gets the same id as `x.service`: CPU and memory are overwritten and IO counters summed. Found by code reading, not reproduced.
## Acceptance criteria
- Whitespace inside path segments is preserved; a test covers it.
## Notes
Found in the review of 0012. Needs write access to the parent cgroup.
Related: names differing only in invalid UTF-8 bytes get the same `CgroupId` after lossy decoding. Confirmed, filed as 0035.
Resolution: the classifier no longer trims paths. Process cgroup paths were trimmed too (`proc_parser.rs`), and a final CR was also lost as a line ending: `proc_probe.sh` now ends `G` lines with a slash, which the parser drops (same format, no version bump), and the agent splits `/proc/<pid>/cgroup` at LF only. A name such as `x.service ` is no unit, so like other unrecognized cgroups it is no longer listed. `--once` does not output cgroups. Tests: `crates/ct-collect/tests/cgroup_name_bytes.rs`, `whitespace_is_part_of_the_name` (`ct-collect`), `whitespace_in_cgroup_names_is_preserved` (`ct-agent`).
