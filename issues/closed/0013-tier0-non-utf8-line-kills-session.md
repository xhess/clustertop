# 0013: One non-UTF-8 line stops a Tier 0 session
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-28 (commit "fix(session): replace invalid UTF-8 in probe output")
## Description
`read_line_into` (`crates/ct/src/transport.rs`) returns `InvalidData` on invalid UTF-8, so the session is dropped and reconnects with backoff without ever delivering data. Confirmed for the process scan (non-UTF-8 argv0, or a long UTF-8 command line cut mid-character by `head -c 256` in `proc_probe.sh`) and for the cgroup scan with busybox `head`. By code reading also: truncated `comm`, raw cgroup paths, interface names in `net/dev` (metrics session).
## Acceptance criteria
- Invalid UTF-8 is replaced lossily, as the agent does; no session is dropped.
- Tests cover a cut multibyte command line and a non-UTF-8 cgroup name.
## Notes
Found in the review of 0012. Also run `head` with `LC_ALL=C` in `cgroup_probe.sh`: in a non-UTF-8 locale GNU head 9.12 can emit invalid header lines that lossy reading alone would decode wrongly.
Resolution: `read_line_into` decodes lossily and caps a line at 512 KiB (previously unbounded); this also covers the runtime-name lookup. stderr, the dispatch line and the agent readers were already lossy. `cgroup_probe.sh` runs `head` with `LC_ALL=C` (probe version unchanged: framing and sections are the same). The other probes only pass ASCII paths to `head`. Tests: `crates/ct/tests/non_utf8_output.rs`, `crates/ct-collect/tests/cgroup_quoted_paths.rs`.
