# 0013: One non-UTF-8 line stops a Tier 0 session
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
`read_line_into` (`crates/ct/src/transport.rs`) returns `InvalidData` on invalid UTF-8, so the session is dropped and reconnects with backoff without ever delivering data. Confirmed for the process scan (non-UTF-8 argv0, or a long UTF-8 command line cut mid-character by `head -c 256` in `proc_probe.sh`) and for the cgroup scan with busybox `head`. By code reading also: truncated `comm`, raw cgroup paths, interface names in `net/dev` (metrics session).
## Acceptance criteria
- Invalid UTF-8 is replaced lossily, as the agent does; no session is dropped.
- Tests cover a cut multibyte command line and a non-UTF-8 cgroup name.
## Notes
Found in the review of 0012. Also run `head` with `LC_ALL=C` in `cgroup_probe.sh`: in a non-UTF-8 locale GNU head 9.12 can emit invalid header lines that lossy reading alone would decode wrongly.
