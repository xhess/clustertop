# Plan 0024: Fair and visible agent scan limits, protocol 2
Issues: [0036](../closed/0036-agent-cgroup-baselines-exceed-memory.md) (first, independent), [0024](../closed/0024-agent-scan-limits-silent.md), [0033](../closed/0033-support-two-protocol-versions.md) · ADRs: 0003, 0007, 0009

## Goal
Agent scans have bounded memory, share their limits fairly and tell the client how much they left out and which rows have no rates. This is the first protocol version bump, so both sides learn to speak versions 1 and 2.

## Scope / non-goals
- In: the limits in `ct-agent/src/scan.rs` (including the PID and directory lists collected before them), the owner rule shared with Tier 0, the daemon's scan baselines, protocol 2, version-dependent encoding and decoding, golden files for both versions, flagging and showing cgroup rows without rates.
- Out: #0025 (activity-blind eviction in Tier 0, flapping, Tier 0 counting directories that are never shown), #0035, any probe script or probe version change, any UI layout change (a "no rate" placeholder in existing cells is not one), removing protocol 1.
- Not changed: the 4 MiB bound on `/etc/passwd`; scan time, which stays unbounded; a hung `/proc` read (plan 0006).

## Design

### Does 0024 need a wire change?
Only its first criterion. Fairness and the memory bound are agent-internal and ship first.

For "the client can tell" the information must cross the wire:
- The client cannot infer it: halving leaves a frame anywhere between about half and all of the limit.
- A new message without a bump ends an old client's session (unknown variant).
- A count appended after the list inside the existing frame would work without a bump, because `postcard::from_bytes` ignores trailing bytes (read in postcard 1.2.0, `src/de/mod.rs`). Rejected: it is a format change hidden from the golden test, it relies on decoder leniency, and ADR 0009 requires a bump. Do not use it.

So: protocol 2, as the criterion says and the roadmap pairs it with #0033.

### Protocol 2
Two appended variants; nothing existing changes:

```rust
enum Msg {
    /* Hello .. Cgroups: indices 0..=6 unchanged */
    ProcessList { processes: Vec<ProcessSample>, omitted: u32 }, // 7, protocol 2
    CgroupList {                                                 // 8, protocol 2
        cgroups: Vec<CgroupSample>,
        omitted: u32,
        no_rates: Vec<u32>,
    },
}
```

- `omitted` is one number: entries the agent left out at any stage (read or frame limit). It travels with the list, so the two cannot get out of step.
- `no_rates`: ascending indices into `cgroups` of the rows without previous values, whose CPU, IO and network rates are unknown and sent as 0 (see "Rows without rates"). Indices instead of a field in `CgroupSample`: that struct is also part of version 1, so changing it would need a frozen copy.
- `Msg::versions()` returns the protocol versions a message belongs to: `Processes`/`Cgroups` only 1, `ProcessList`/`CgroupList` from 2, everything else from 1. The `match` is exhaustive.
- `PROTOCOL_VERSION = 2`, `PROTOCOL_MIN_VERSION = 1`.

Because postcard identifies variants by declaration order, one `Msg` type decodes both versions. No mirrored v1 types or conversion code are needed.

### Rows without rates
The baseline bound (#0036) leaves cgroups without previous values, permanently the same ones while the node does not change. Their rates are not zero but unknown.
- `CgroupBaseline::diff` also reports the ids it had no values for. A cgroup new since the last scan counts too, rightly: it has no rate yet. On a client's first scan, without a baseline, nothing is flagged, as now.
- The scanner turns the ids into indices after the frame selection and its sort. The indices count against the frame limit.
- An index outside `cgroups` is ignored by the client.
- The client carries the flag with the list (`NodeEvent`, the `watch` channel) and the TUI shows a placeholder instead of 0 for CPU, IO and, for isolated namespaces, network rates; sorting treats such a row as 0. Any sum that includes such a row is a lower bound.
- Version 1 lists and Tier 0 flag nothing: there such rows stay indistinguishable from idle ones.

### Version-dependent encoding and decoding
- `Hello`, `Welcome` and `Reject` are exchanged before or while the version is agreed. They must never change. `Subscribe` is unchanged in version 2.
- **Agent sends**: `serve_connection` takes `Welcome.proto` from its own answer, stores it in `Stream` and passes it to both scanners, which build the v1 or v2 variant. Snapshots shared between clients are raw, so clients of different versions share them without conflict.
- **Agent receives**: `serve_connection` knows the negotiated version and, after `Welcome`, answers a message whose `versions()` does not contain it with `Reject{UnexpectedMessage}`, before looking at its kind. This is the agent's half of "decoded by negotiated version" (#0033). Today the only valid messages, `Hello` and `Subscribe`, are identical in both versions, so `ChannelInput` and `SocketInput` (which decode before and beside the handshake) stay as they are. A later version that changes `Subscribe` adds its variant here.
- **Client sends**: the same two messages. No change.
- **Client receives**: `FrameDecoder::set_protocol(v)`, called after `check_handshake_reply`; from then on a message whose `versions()` does not contain `v` is a decode error. Decoding is lazy (one frame per `next_msg`), so frames already buffered are checked too. Before the call everything is accepted (handshake).
- Client event mapping: v1 lists give `omitted: 0`, v2 lists their count. The cgroup `watch` channel in `session.rs` carries `(list, omitted, no_rates)`; `forward_agent_cgroups` no longer hard-codes 0. `NodeEvent` and the TUI already show "N omitted"; only the "(Tier 0 only)" doc comments change.

| Client | Agent | Negotiated | Result |
|---|---|---|---|
| old (1) | new (1..2) | 1 | v1 lists, truncated fairly but silently |
| new (1..2) | old (1) | 1 | v1 lists accepted, no omitted count |
| new | new | 2 | v2 lists with count |
| no overlap | | none | `Reject{NoCommonVersion}`, Tier 0 with badge |

Tier 2: the negotiation is end to end between client and daemon, because `--connect`/`--auto` only copy bytes. The `CTAGENT 2 <proto>` line comes from the bridge binary and can differ from a still running older daemon; the client only uses it to give up early (`proto < PROTOCOL_MIN_VERSION`), so this stays correct while the minimum is 1.

`AgentRelease::differs_from` already marks a protocol 1 agent with `≠client`. No change.

### Who shares the limits (owner rule)
Per-UID fairness is not enough: a user with an `/etc/subuid` range can run one process under each of thousands of UIDs. Each is a tiny owner, so the legitimate users become the "largest" ones and lose first. That defeats the acceptance criterion in both tiers.

**Decided by the maintainer (2026-11-30): option B**, owner = user slice, else container, else UID. Options considered:

| Option | For | Against |
|---|---|---|
| A. Map subordinate UIDs to their `/etc/subuid` owner | Follows the allocation itself, wherever the process runs | LDAP/SSSD ranges (`subid:` in `nsswitch.conf`) are not in the file; reading them needs libsubid plugins (not loadable by the static musl binary) or running `getsubids`. Entries may name users that only NSS knows, so the name cannot be mapped from `/etc/passwd`. Tier 0 needs a probe change and a new probe version |
| B. Take the owner from the cgroup: systemd user slice, else container, else UID | No new file; same for local and LDAP users; data already in both tiers; an unprivileged user cannot leave `user-<uid>.slice` | Needs cgroup v2; user slices need systemd-logind; processes outside a user slice or container stay per UID |
| C. Accept and document | No work | The criterion "one user cannot push all others out" is only true for users without subordinate UIDs; it has to be reworded |

Readability for A is not the obstacle: `/etc/subuid` is normally mode 0644 (checked on the development host only), `ProtectSystem=strict` leaves `/etc` readable and `ProtectHome` does not cover it.

The rule:

- A path below `user.slice/user-<N>.slice` belongs to UID N, whatever the process's UID. This is the same owner as plain UID N.
- Else a path below a container cgroup (the container kinds of `classify_cgroup`) belongs to the outermost such container, so the UID range of an unprivileged container counts once.
- Else processes belong to their UID, and cgroups to today's `cgroup_owner` (path up to the first non-slice).
- One function in `ct-collect`, used for every budget below. For cgroups it also stops one user's many `session-<n>.scope` from counting as many owners.
- Tier 0: `ProcTickBuffer` learns a process's cgroup from the `G` line after its `P` line, so it charges the entry only once that line (or the next entry) has arrived. The command line pool uses the same owner: the probe writes all `P`/`G` lines before the first `C` line (`awk` gets the `/proc/<pid>` list before the output of `head`; checked with one local run), so the owner is known when a command line arrives. No probe change, no probe version change.

Limits, accepted and to be documented (`README.md`):
- Hosts without systemd-logind have no user slices, and without cgroup v2 there is no cgroup to use: owners are UIDs, so subordinate UIDs count separately.
- Subordinate UIDs used outside user slices and containers (a service or a job without a logind session) count separately.
- Whoever may create containers can create many owners, and that does not require root-equivalent rights (restricted Incus or LXD projects, creating pods in Kubernetes).

### Fair frame limit (replaces the halving in `encode_capped`)
- Make the max-min `Pool` of `ct-collect/src/tick_buffer.rs` public, so Tier 0 and the agent share one rule.
- `MAX_SCAN_FRAME_BYTES` goes from 1 MiB to 512 KiB (decided); the compile-time assertion on all clients' frames becomes 16 MiB.
- If the whole list does not fit it: sort busiest first (CPU, then memory), feed the entries into a `Pool` by owner with their encoded size as cost, keep the survivors. The owner holding the most bytes loses its least busy entry. Reserve a few bytes for the envelope and count, and for flagged cgroups the size of their index; encode once.
- Encoded size comes from a small `ct-proto` helper (`postcard::experimental::serialized_size`).

### Bounded process scan
- `ProcTickBuilder` today pushes every entry into a `Vec`. It gets a budget (`with_budget(bytes)`): entries are held by PID with their arrival number, each `process()` charges a `Pool` under the entry's owner and removes whatever the pool drops, and `finish` returns the survivors in arrival order together with the number dropped. Cost: the entry's fixed size plus the lengths of user, command and cgroup path. The builder without a budget behaves as now.
- Budget: 1 MiB (decided; roughly 5 000 ordinary processes).
- PID names: `pid_names` collects and sorts all of them first. Iterate `read_dir` straight into the builder instead and sort the survivors afterwards.
- The per-client baseline shrinks to what the delta needs: PID, start ticks, CPU ticks (a `ProcBaseline` type in `ct-collect`; `diff_processes` keeps its signature for Tier 0). Today each baseline entry is a whole `RawProcEntry`.
- The snapshot type becomes `(RawProcTick, omitted)`; `RawProcTick` is unchanged.
- Activity is unknown while scanning, so an owner over budget loses its latest listed processes, as in Tier 0 (#0025).

### Bounded cgroup scan
- Directory list: `cgroup_dirs` collects five levels before any limit. Feed each directory found into a `Pool` by owner (cost: path length plus the per-entry overhead, budget 1 MiB) and descend only into survivors. Memory is then bounded; the time to walk the tree is not.
- Reading: group the surviving directories by owner. Always read next from the owner with the fewest bytes read so far (within an owner: shallow first, as now). Stop at `MAX_CGROUP_TICK_BYTES`. Keep the output in directory order.
- Count dropped and unread directories that would be listed (`classify_cgroup` is `Some`), not slices or monitor cgroups. Below a dropped directory nothing is seen, so the count is then a lower bound.
- Snapshot type: `(RawCgroupTick, omitted)`.

### Cgroup baselines (#0036, first step)
Each `CgroupScanner` keeps the previous `Arc<RawCgroupTick>`. Clients that scan together share it, but with mixed intervals there can be 32 different ones. Parsed `net/dev` data is about as large as its text, so a full tick can approach the 4 MiB read limit: about 128 MiB in the worst case against `MemoryMax=64M`. This exists today (estimated from code, not measured) and is fixed first, independently of the rest.

- Keep only what `diff_cgroups` reads from the previous tick: uptime; per cgroup the id, CPU and IO counters and first PID; `net/dev` only of PIDs outside the host network namespace (for host namespace PIDs the previous counters are never used).
- Build it once per snapshot, so aligned clients still share it. It lives in `ct-collect`, which owns the delta.
- Bound it to about 256 KiB. Cgroups beyond that have no previous values and show zero rates until protocol 2 flags them ("Rows without rates"); choose them max-min fairly by `cgroup_owner` (`Pool`), so the later owner rule applies here without further change.

### Daemon memory
**Decided by the maintainer (2026-11-30):** smaller limits (512 KiB frames, 1 MiB process budget), `MemoryMax=64M` and 32 clients stay, and the result is measured.

Estimated worst case, 32 clients, after this plan; nothing measured except the base:

| Term | MiB |
|---|---|
| Base with thread stacks (plan 0006 measurement) | about 12 |
| One stalled 512 KiB frame per client | 16 |
| Socket send buffers of stalled clients (`wmem_default` about 208 KiB; whether it is charged to the unit is to be measured) | up to 7 |
| Process baselines | up to 6 |
| Cgroup baselines (256 KiB each) | 8 |
| Current snapshots, delta and encoding | about 6, more with a very large `/etc/passwd` |
| **Sum** | **about 55** |

Measure in a user unit with the service's `MemoryMax` and syscall filter: 32 clients, both scans, all intervals different, many processes and cgroups, part of the clients not reading and part reading very slowly (a client that reads nothing is dropped after the 10 s write timeout, a trickling one stays). Record `memory.peak`. Target: at most 56 MiB. If over, lower the cgroup baseline bound, then the process budget, then the frame limit. Fewer than 32 clients or a higher `MemoryMax` would reopen the decision with the maintainer. Tier 1 agents are not under this limit.

### Tier 0 parity
| After this plan | Tier 0 | Agent |
|---|---|---|
| Shares between | owner rule | same, same code |
| Who loses within an owner | latest listed | frame limit: least busy; scan limits: latest |
| Count shown | panel title | same field and text |
| Cgroup count covers | all directories (#0025) | listed cgroups only |

No probe change, no probe version change. With the container part of the owner rule, `/docker/<id>` and `/kubepods/...` containers are separate owners (the third limit noted in #0025).

### Golden test
- `tests/golden/wire-v1.txt` stays byte for byte as committed.
- The test loops over `PROTOCOL_MIN_VERSION..=PROTOCOL_VERSION`. For each `v` it renders the samples whose `versions()` contain `v` and compares them with `wire-v<v>.txt`.
- The file header ("Wire format of protocol version N") takes the looped `v`, not `PROTOCOL_VERSION`. The comparison skips comment lines and would not notice a wrong one, and a recreated `wire-v1.txt` must stay byte for byte identical.
- New samples (`process_list`, `process_list_empty`, `cgroup_list`, `cgroup_list_empty`, with non-zero `omitted` in the filled ones and non-empty `no_rates` in `cgroup_list`) are appended to `samples()`. `wire-v2.txt` is the v1 blocks without the four old list blocks, plus the four new ones.
- `CT_BLESS_WIRE=1` still only creates a missing file, and only for `PROTOCOL_VERSION`; a missing older file is always a failure.
- `samples_decode_to_themselves` uses a decoder set to each version, and asserts that a message outside the version is refused.
- Since both files are compared against the current types, any change to a handshake message or to a sample struct fails for version 1 too.
- `wire_enums!` gets the two variants.

### Later changes (goes into `docs/versioning.md`)
- Prefer appending a variant. Changing a struct used by an older version needs a frozen copy of the old type, which the golden test enforces.
- Handshake messages never change.
- Retiring a version never removes a variant: that would renumber the later ones. Replace it with a unit placeholder that belongs to no version. The golden file of the retired version stays.

### ADR
No new ADR. ADR 0009 already decides negotiation, the bump and keeping the previous version, and the maintainer decided (2026-11-30) to keep its retention rule as written. The rest is technique and belongs in `docs/versioning.md`. An ADR would be needed to change that rule or to allow format changes without a bump.

## Steps
Each step is one commit, passes `scripts/check.sh` and leaves a working program. `feat`/`fix` commits are followed by a minor release (`scripts/release.sh`); nothing is pushed.

- [x] `fix(agent): bound the cgroup scan baselines` (#0036): compact, bounded baseline; measure cgroup scans with 32 clients and different intervals, note the result below, close #0036. Independent of everything after it.
  Done 2026-11-30. Peak RSS with 32 clients and cgroup scans only, three fixtures: 135 to 138 MiB before, 17 to 36 MiB after with 32 distinct baselines; 62 to 124 MiB before, 20 to 41 MiB after with mixed intervals and stalled or slow readers (static musl, private namespace, no `MemoryMax`, socket buffers not counted; details in the issue).
- [x] `fix(collect): share Tier 0 scan limits per user slice and container` (#0024): owner function, used by both Tier 0 buffers including the command line pool; public `Pool`; the limits in `README.md`. This changes what Tier 0 omits, and the release note must say so: `scripts/release.sh` builds `RELEASES.md` from commit subjects, so keep "Tier 0" in the subject.
- [x] `fix(agent): share the scan frame limit between users` (#0024): new selection in `scan.rs`; 512 KiB frames. No wire change.
- [x] `fix(agent): bound the memory of a process scan` (#0024): 1 MiB builder budget, streamed PID names, compact baseline. No wire change.
- [x] `fix(agent): bound and share the cgroup scan` (#0024): directory budget, read order by owner. No wire change.
  Done 2026-12-06. Measured static musl `agent --serve` in a `systemd-run --user` unit (`MemoryMax=64M`, `TasksMax=40`) over a bind-mounted fixture (6 000 processes, 2 000 isolated cgroups × 10 interfaces), 32 clients, both scans, distinct intervals 1.0–5.25 s, 25 s: `memory.peak` 34.94 MiB (`VmHWM` 30.9 MiB) with 18 fast / 7 trickling / 7 stalled clients, and 42.25 MiB (`VmHWM` 34.8 MiB) with 16 trickling / 16 stalled clients (`oom 0`, `oom_kill 0`, target ≤ 56 MiB). Separately verified the service's `SystemCallFilter` (`@system-service`, `~@privileged @resources open_by_handle_at name_to_handle_at`) on host `/proc` and `/sys/fs/cgroup` (`memory.peak` 3.57 MiB).
- [x] `refactor(proto): handle messages by protocol version` (#0033): `Msg::versions()`, `FrameDecoder::set_protocol` (called by the client after the handshake), the check in `serve_connection`, golden loop. Still only version 1, no change for valid peers.
- [x] `feat(proto): report omitted scan entries with protocol 2` (#0024, #0033), in one commit because a partial bump would be a released half format:
  - `ct-proto`: variants (`CgroupList` with `no_rates`), version constants, new samples, `wire-v2.txt`.
  - `ct-agent`: variant by negotiated version; counts from all three stages; `no_rates` from the baseline delta.
  - `clustertop`: handle the new variants.
  - `ct-tui`: show rows without rates differently from idle ones (through `ui_kit`).
  - Tests and snapshots that expect `p1` for a current agent (`ct-tui` `view_snapshots` and `render_snapshot.rs`).
  - Docs: `docs/versioning.md` (replace the "#0033" sentence, add "Later changes", the retention rule, one golden file per supported version), `README.md` (omitted count, rows without rates, `p2` example).
  Done 2026-12-06. Real-binary cross-version interop tested against tag `v2026.12.0.6`: both old-client ↔ new-agent and new-client ↔ old-agent negotiated protocol 1 (`--once --json`, with `differs_from_client: true` on new client ↔ old agent) and streamed v1 `Sample`, `Processes`, and `Cgroups` over `agent --stdio` without errors.
- [x] `doc(issues): close 0024 and 0033`: move both, fix plan links, update `docs/roadmap.md`.

Until the release of the `feat(proto)` step, `wire-v2.txt` may still be deleted and recreated; afterwards it is frozen.

## Testing
- Fair frame limit: one UID with thousands of busy processes and another with a few idle ones; the few survive, the busiest of the large one survive, kept plus omitted equals the input, frame within the limit. Same for cgroup owners.
- Cgroup baseline (#0036): rates equal those from the full tick; host namespace `net/dev` is not kept; an oversized tick gives a baseline within the bound.
- Owner rule, in `ProcTickBuffer` and in the agent: thousands of UIDs with one process each inside one user slice (and inside one container) do not displace another user; a `P` line without `G` is charged to its UID; command lines are shared by the same owners.
- Process budget: fixture tree over a small test budget; kept plus omitted equals the processes; deltas still correct against the compact baseline.
- Cgroup limits: one large subtree at a shallow level does not displace another owner, in the directory list and in reading; slices are not counted.
- Old client, new agent (real `agent --stdio`): `Hello{1,1}` gives `Welcome{proto:1}`, and a decoder set to 1 reads process and cgroup lists. Unit test: the scanners build the v1 variant for proto 1 even when entries were omitted.
- New client, old agent (scripted frames, as in `agent_dispatch.rs`): `Welcome{proto:1}` plus v1 lists give events with `omitted: 0`.
- New and new: `omitted` arrives in `NodeEvent` for processes and cgroups.
- Rows without rates: over a small baseline bound the indices name exactly the rows without previous values, also after the frame sort; none on the first scan; a TUI snapshot shows the placeholder.
- A v2 variant on a v1 session, and the reverse, ends the session with a decode error.
- Agent side by version: after `Welcome{proto:1}` a v2 variant from the client gets `Reject{UnexpectedMessage}`.
- No common version: agent answers `Hello{3,3}` with `NoCommonVersion{1,2}`. Client: add a scripted `NoCommonVersion{3,3}` case ("agent too new") to `fallback_matrix` in `crates/ct/tests/agent_dispatch.rs`. "Agent too old" is already covered there by `reject_old` (`no_common(0, 0)`, case "agent max below client min after handshake"), which stays valid while the client minimum is 1. Both end on Tier 0.
- The memory measurement described under "Daemon memory".
- Once, by hand before the release of the `feat(proto)` step: build tag `v2026.11.0.26` (or the last protocol 1 tag) in the scratch directory and run old client against new agent and new client against old agent, with both scan views, over a local fake transport or a test node. Scripted tests cannot show what the released binary really does.

## Risks / open points

Decided by the maintainer (2026-11-30):
1. **Owner rule**: user slice, else container, else UID.
2. **Daemon memory**: 512 KiB frames and a 1 MiB process budget; `MemoryMax=64M` and 32 clients stay; measure.
3. **Protocol 1 retention**: ADR 0009 as written ("at least the previous version decodable for one release month"). This plan removes nothing; protocol 1 is removed later only when it gets in the way.

No decision is open.

Risks:
- An old (protocol 1) agent truncates silently, so its lists look complete (`omitted` 0) although they may not be. The agent column's `≠client` is the only hint.
- Scan time is not bounded: the agent still reads every process and walks the whole cgroup tree. On extreme nodes scans fall behind their interval.
- A byte-fair limit lets another user's idle entries stay while a large user's moderately busy ones go. That follows from the acceptance criterion and matches Tier 0.
- The omitted count of cgroups can be a lower bound (see "Bounded cgroup scan").
- All budgets and the memory table are estimates until measured.
- The owner rule's limits (see "Who shares the limits").

## Changes
- 2026-11-30: after review. Owner rule for subordinate UIDs; daemon memory with cgroup baselines and send buffers; PID and directory lists bounded; agent-side version check; builder change; golden header; step and test corrections.
- 2026-11-30: maintainer decisions recorded; cgroup baselines split off as #0036 and made the first step; owner rule limits; command line pool follows the owner rule.
- 2026-11-30: after the review of #0036: protocol 2 flags cgroup rows without rates (`no_rates`).
