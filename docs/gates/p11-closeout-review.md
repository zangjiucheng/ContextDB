# P11 implementation acceptance review — 2026-12-03

Reviewed baseline: `89aefae8c2a64cce38135a6e7f28c16ef724a1bc` (v0.5.0
implementation), plus the verification-only delta recorded in
[`p11-closeout/evidence.json`](p11-closeout/evidence.json). Reviewer: Codex
`/root`, which did not implement the P11 runtime. This review added test
fixtures, assertions, fuzz entry points and verification tooling; it made
no correction to the live lazy-maintenance or GC algorithms. The earlier
ADR review is not used as implementation acceptance.

## Adversarial checks

| Boundary | Review and counterexample | Evidence |
|---|---|---|
| Partially propagated state | Followed counting/walk rank ordering, paused fan-in/out and the bounded backward search. Compared every claimed-settled node to eager state, including slices after the cursor passes a changed ancestor. Checked that input-level visibility, currency and conflicts remain exact. | PROP1-lazy, T61, S13-rows-e2e, `p11_validate`, small-budget hub/chain/fan-in goldens |
| Budget accounting | Equality with eager alone can hide a shared unit under-count. Added fixed hub/chain/multi-support unit goldens and per-slice lower/upper bounds, with both wide incidence lists and many alternative rules. Checked rank boundaries and pending-list membership through slices. | `p11_lazy_goldens`, core unit tests, mutation closure |
| Store entry and acknowledgement | Traced every writer, WHAT_IF, IMPACT and snapshot entry through settle; `replace_kernel` never drains. Checked deferred group termination, publication before ack, frame-exact idempotent retries, eager replay of a settling frame and settle-time projections. | `p11_store`, `p11_actor`, new deferred-crash suite; G7 |
| Read pull and overload | Checked configured waits, zero-wait scheduling, a full actor queue, explicit certificate selection without a session ledger, and the admin-only checkpoint channel. No positive certificate is inferred from a timeout or Busy result. | daemon `p11_reads`, `p11_gc`, controlled-mailbox unit tests |
| GC planning race | Checked K1–K5 across branches and sync points, replaced validation metadata, old reader epochs, late op-only references, certificate pins, and a collect/re-stage with a new key position between phases. Invalid plans must fail before the ledger changes. | `p11_gc`, PROP20 at 10,000 seeds, daemon GC tests |
| Ledger / compaction interruption | Followed the version barrier, fail-stop boundary at ledger append, shared reader index and key rewrite at reopen. Injected every durable operation and verified kept bodies, durable-prefix recovery, original acks and repeated reopen. Checked actual key records after interrupted rewrite. | G4: 24,000 deferred cases; 18,000 key-rewrite cases; I/O failure enumeration; `p11_crash`, `p11_gc` |
| Compatibility | Used the released macOS ARM64 v0.4.1 binary on a control store and GC-only / compact-only upgrades with no later kernel commit. Old opens fail with `FormatTooNew(7)` and leave durable files byte-identical. Replayed random mixed format-6/7 branch histories, preserving old checksums and original acknowledgements. | [`downgrade.json`](p11-closeout/downgrade.json), mixed PROP10 at 10,000 seeds |
| Mirrors and shred | Collection is distinct from shred. Reviewed body hash and front-matter checks over collected Git history, egress filtering, snapshot pins and cache marks. A collected body cannot be accepted merely because it exists in Git. | `p11_mirror`, P8/P9/P10 regressions; updated SPEC §10 and reference |

## Findings and disposition

No runtime correctness blocker was reproduced. The initial verification
did have gaps: shared unit accounting, rank/API edges, independent result
and trailer comparisons, individual segment-chain fields, op-only K3
references, historical validation metadata, stale GC plans, read scheduling
and the missing real-binary downgrade probe. These were closed with
deterministic tests and mutation reruns, rather than treated as evidence
that the original tests already covered them.

The detached remote launcher also failed to preserve an argument
containing a Rust lifetime. Its shell quoting is fixed and a regression
test verifies quotes, newlines and metacharacters remain data. This is
verification tooling, not a change to the database contract.

The final mutation dispositions are recorded separately; a survivor is
not counted as caught. Diagnostic-only changes, redundant checks and
scheduling changes require a written argument. Timeouts are reported
separately and inspected for nontermination. Broad gate-count properties
are distinct from the short slices used for mutation.

## Limits retained

- G5's store settle ratio remains inconclusive, accepted by the owner on
  2026-11-29; this review does not manufacture a new performance result.
- G6 retains the owner's 2026-11-29 acceptance: three daemons ran 74.6 h,
  with 12 matching checkpoints, but only one deployment had real agent
  activity. No new dogfood interval or live rollout is claimed.
- GC does not remove topology or the op_log and does not erase mirrors,
  exports or backups. Old certificates outside current session pins do
  not promise permanent body retention. Rollback across collection needs
  the bytes again; program downgrade requires the earlier backup.
- Local CLI lease checks require process inspection. The sandbox denied
  `/bin/ps`; the successful full macOS G1 run was executed outside that
  sandbox. The failed sandbox attempt is not counted as a product defect
  or as successful evidence.
