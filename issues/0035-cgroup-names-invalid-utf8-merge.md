# 0035: Cgroup names differing only in invalid UTF-8 merge
- Status: open
- Type: bug
- Opened: 2026-11-30
## Description
Names are decoded lossily, so siblings such as `a\xfe.service` and `a\xff.service` (raw bytes) both become `a\u{fffd}.service` and get one `CgroupId`: CPU and memory are overwritten and IO counters summed. Confirmed with the real Tier 0 probe on a fixture tree.
## Acceptance criteria
- Such siblings stay apart in Tier 0 (GNU and busybox `head`) and in the agent, and their processes get the matching id.
- Ids of valid UTF-8 names do not change.
- The ignored test `siblings_differing_in_invalid_utf8_stay_apart` (`crates/ct-collect/tests/cgroup_name_bytes.rs`) runs and passes.
## Notes
Found while fixing 0015. Needs write access to the parent cgroup; low priority.
Bytes are lost in four places: the client's line decoding (`transport.rs`, which sees busybox `head` headers and the process probe's `G` lines raw), `unquote_header_path` (GNU `head` quoting), and in the agent the directory names and `/proc/<pid>/cgroup` (`scan.rs`). A fix needs one escaping, applied in all of them, that no valid name can produce; `CgroupId` is a string on the wire.
