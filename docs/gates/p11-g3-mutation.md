# P11 G3 mutation closure — 2026-12-03

Universe: the P11 product diff from `1c7278e^` to baseline `89aefae8`,
restricted to the core, store and daemon files listed in
`scripts/mutation-p11.sh`. cargo-mutants 27.1.0, pinned Linux host,
separate target directories, ≤48 cores. Each mutant first had a successful
unmutated baseline. The broad runs use short property slices; the separate
10,000-seed gate runs are in [P11-report.md](P11-report.md).

| Initial universe | Caught after closure | Unviable | Audited timeout | Written survivor |
|---|---:|---:|---:|---:|
| Core, 382 | 299 | 56 | 6 | 21 |
| Store, 308 | 255 | 35 | 4 | 14 |
| Daemon, 194 | 128 | 56 | 0 | 10 |
| **Total, 884** | **682** | **147** | **10** | **45** |

Each original mutant has a final outcome and proving run in
[`p11-closeout/mutation.json`](p11-closeout/mutation.json). Supplemental
runs may select overlapping mutants; their counts are not added to 884.
Interrupted/failed launch attempts are not complete runs. A compiler
failure is unviable, not a caught test; an audited timeout is not an
assertion failure. There are no unexplained survivors.

## Coverage gaps closed

Added counterexamples for rank/cursor/frontier APIs, pending-list equality
and completion, signature discrimination, queue membership, fixed work
counts and both wide fan-in/out budgets; observer freshness while
unsettled; result and trailer replay comparisons independently; individual
segment-chain fields; GC planning epochs, historical validation metadata,
op-only K3 references, absent pack bodies, late references/pins and a new
key position; exact change-page endings and genesis checksums; the
admin-only checkpoint, configured read waits, zero-wait pulls, Busy
fallback and explicit-certificate head selection.

The first two-phase GC test accidentally rewrote all key positions before
checking late references. The position recheck then hid defects in the
reference/pin checks. It was split into independent fixtures and the
corresponding mutants were caught. Short focused reruns exercise these
new deterministic counterexamples; the broader reruns retain earlier
P3/P6/P7/P8/P9 tests. No runtime defect was fixed by this audit.

## Survivor arguments

These arguments cover the exact entries in
[`scripts/mutation-p11-waivers.txt`](../../scripts/mutation-p11-waivers.txt).
They do not authorise changing the production code. Some change
diagnostic hashes, scheduling or cleanup work; those are explicitly
distinguished from bit-for-bit equivalence.

### Core

- **C1 — `settled_read`, `<` → `<=`.** The only extra input is the first
  unknown revision. `settled` returns true for unknown ids, and the query
  still returns `UnknownRef`; no valid revision changes.
- **C2 — chunk stop policy.** `full` using `+`, `&&` → `||`, and `<` →
  `<=` at fan-out boundaries make the inner chunk yield sooner or leave
  an exhausted step for the next invocation. The outer `advance` still
  runs until its own work budget or rank limit. The cursor/list and work
  units are preserved. Empty-step cleanup performs no incidence work.
  Mutations that skip a whole row's budget checks are caught by the wide
  fan-in/out goldens; these survivors only change internal yield points.
- **C3 — four fan-in `pos += 1` → `*= 1`.** These offsets are used only
  by `Step::position` in the debug replica signature. Actual progress is
  the detached `Cursor`, which is unchanged. Units, pending membership,
  answers and drain order are unchanged. Hash sensitivity to the redundant
  offset is weaker; this is a diagnostic-only survivor, not an assertion
  of equal hash bytes.
- **C4 — non-head Sem fan-out guard → true.** This schedules an extra
  re-evaluation of incidences of the same logical. The incidence evaluator
  still reads the actual current head, and its conclusion ranks above
  that head. No false support is introduced; extra work spends units and
  can cause an earlier bounded yield.
- **C5 — `counted` fallback.** The status walk already reaches these
  existing revisions: counting seeds from the transaction are layer seeds;
  a propagated L0 flip also propagates from the earlier-ranked walk node
  through all premise conclusions. That walk runs before the descendant
  counting pop and inserts its seed. The fallback's `seeds.insert` is
  therefore false on those valid paths. New revisions are seeded by the
  transaction; extending `< old_revisions` to include its first new id
  also attempts an existing seed. Removing this defensive fallback or
  changing its otherwise unspent unit increment has no observed effect
  under these invariants. The oracle properties, rank/slice goldens and
  fixed unit counts all still pass; the normal code keeps the safeguard.

### Store

- **S1 — redundant `Named::frame` arms.** OpenArtifact bodies remain in
  the immutable artifact table and in `new_artifacts`. CreateLogical and
  AddRevision bodies remain in `allocations.new_revisions`, including a
  deduplicated AddRevision (`txn.rs` appends its resolved id). SetHead's
  new head is in `head_moves`, or is a no-op current head in K1.
  MirrorAttach creates an initial head, also in the delta. AddRule and
  Rebind members remain in K1 because rules, including disabled/rebound
  rules and their references, are never deleted. By contrast, an already
  false RetractBase has no delta: its arm is necessary and is now caught.
- **S2 — repair resync `pos + 1` → `pos * 1`.** The parser just failed at
  `pos`. Trying that same invalid offset once more before searching later
  offsets cannot add a valid frame or change progress.
- **S3 — key generation `<` → `>`.** Recovery also calls `rewrite_keys`
  whenever `collected_keys` is nonempty, before serving any reader. A
  ledger append needing application has matching old keys in that set.
  Thus the mutated extra generation test is redundant for the reachable
  collection-recovery state. The crash suite checks the actual removal
  of collected key records, not only reader masking.
- **S4 — `key_next += 1` → `*= 1` in the first append.** That branch is
  entered only without a key tail. It installs the tail, so later appends
  do not reuse the counter; reopen derives the next id from the files.
  Key rewrite sets its own generation and next id. The stale transient
  value cannot cause reuse on those paths.
- **S5 — catch-up `>` → `>=`.** The extra watermark epoch is ignored by
  `Projections::apply`, which only applies exactly `watermark + 1`.
- **S6 — replace-kernel `&&` → `||`.** Equal replicas either both have a
  frontier or both do not. A mismatched pair is rejected by the existing
  debug checks; choosing the whole-state assertion changes the panic
  path, not acceptance of a valid replica.
- **S7 — drain's `l0_flips` field omitted.** The reconstructed result is
  only passed to projection capture/rows, which consumes status_diff,
  net_delta and allocations, not l0_flips. The kernel's completed result,
  published steps and durable original acknowledgement are untouched.
- **S8 — leftover directory sync omitted.** A crash can resurrect only
  the disposable `.new`/`.tmp` files. The next opener ignores/removes
  them again before sweeping; authoritative packs, ledger and keys remain
  protected by their own syncs/renames. This changes cleanup durability,
  not retained payloads or recovery state.
- **S9 — compact verification `||` → `&&`.** On an ordinary read-back,
  byte equality implies the same authenticated record list. If only
  unparsed bytes differ, the authenticated retained-body list remains
  exact; any lost or altered authenticated body changes that list and is
  still rejected. The survivor weakens rejection of harmless non-record
  byte changes; it does not permit a missing or modified kept body.

### Daemon

- **D1 — idle predicates.** The three loop mutations permit an extra
  bounded idle slice alongside handled work. FIFO message handling and
  publication-before-ack remain intact; writes settle at the store entry
  independently. This changes scheduling/latency, not acknowledged state
  or fail-closed reads. It is not a replacement G5 measurement.
- **D2 — GC publication generation guard.** An empty collection needs no
  new kernel state. Applied collection is already visible through the
  shared pack index. `publish_changes` also publishes any drain steps
  from settling at the start of GC. Changing the guard adds/removes a
  redundant notification, without concealing a collected body.
- **D3 — fresh-ack epoch comparison `>` → `<`.** For a fresh commit the
  fallback reads the row's settling flag, exactly the flag captured from
  the frontier when the group ended. Retries of older rows already take
  that fallback. Original acknowledgements remain exact.
- **D4 — clean cache GC equality → inequality.** GC does not add a shred;
  the independent shred watermark still invalidates a clean cache when
  necessary. Rechecking the same Git history gives the same shred verdict.
  The survivor changes cache work, not acceptance of a shredded body.
- **D5 — duplicate Unsettled mapping.** WHY/DIFF have `read_err`, and the
  outer dispatcher also maps raw Unsettled to retryable Settling. Deleting
  either individual mapping leaves the other for its reachable paths.
  This argument does not cover removing both. Other whole-state kernel
  entries settle at the store before running.

## Timeouts

Six core timeouts are direct nontermination mutations: list termination
inverted; drain never consumes its frontier; CountOut/WalkOut offsets
multiply a zero offset; the WalkOut stage never advances; and Counting::pop
returns an id without popping the heap. Four GC-ledger parser timeouts
stop forward resynchronization/record advancement. Their unmutated
baselines finish normally, and the changed loops demonstrably retain the
same cursor/heap entry. They are recorded as robustness detections, never
merged into the caught-assertion count.
