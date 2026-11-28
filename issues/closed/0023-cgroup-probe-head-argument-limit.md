# 0023: Cgroup probe shows nothing on nodes with thousands of cgroups
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-28 (commit "fix(probe): keep probe commands within the argument limit")
## Description
`cgroup_probe.sh` passes six paths per cgroup to one `head` call. Beyond the kernel's argument limit the call fails with "Argument list too long" (discarded), so the tick holds no cgroup at all. A local `head` run with 6000 paths worked and one with 30000 paths failed (ARG_MAX 2 MiB); the probe itself was not run on such a node. Any delegated user or container can create cgroups.
## Acceptance criteria
- The probe delivers cgroups (all, or the shallow ones first) however many exist; a test covers it.
## Notes
- Found while fixing #0020.
- Reproduced with the real probe under a 128 KiB argument limit (`ulimit -s 512`): none of 400 cgroups and no host counters (`crates/ct-collect/tests/probe_arg_limit.rs`).
- Fix: `head` gets the files in batches of about 12000 path characters; the listing is byte for byte that of one call. The host `net/dev` has a call of its own. Where the host network namespace is readable, the `N` lines come from a first walk over the cgroups, because they precede all files. A process appearing between the two walks has no `N` line and is compared by interface names.
- Also found: growing one argument list was quadratic (locally, 1000 cgroups without processes took 2 to 4 s per tick and 5000 took 54 s; with batches about 0.4 to 0.7 s and 1.3 to 3 s).
- Same pattern in `proc_probe.sh` (`grep` over all `cmdline` files, some tens of thousands of processes): falls back to batches of 500 when `grep` cannot be executed. `probe.sh` has a fixed file list; the agent executes no commands.
- Not covered: the `printf` list of PIDs relies on `printf` being a builtin, as it is in dash, bash and busybox `ash` by default.
- Not verified: dash, a real node with thousands of cgroups, a run as root.
