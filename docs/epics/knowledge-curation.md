# Knowledge curation — EPIC draft

Status: **Draft, 2026-12-03.** Requested scope: classify knowledge records,
find duplicates, review outdated knowledge and handle conflicts. This is a
product backlog and design proposal, not an accepted ADR, phase gate or
implementation. P11's gate is now closed; the next step is an ADR and G0
review for this proposal. Keep P12's recursive-support research separate.
A phase number is not assigned here.

## Current baseline

Baseline: P11 closeout commit `b79dd6f`, verified on local and remote
`main` on 2026-12-03:

- v0.5.0 is released: P11 lazy maintenance, payload GC, format 7 / protocol
  9 and the fourth harness, Antigravity (`agy`).
- P0–P11 passed. P11 shipped with its gate open, then closed G1–G4,
  G7 and G8 on 2026-12-03 with the non-implementing review and
  [acceptance evidence](../gates/P11-report.md). SPEC is v1.11.3;
  the closeout did not change runtime semantics or make a new release.
- G6's three deployments ran about 74.6 hours each; all 12 checkpoints
  matched eager replay. Only quant-engine had real agent reads and writes
  on three days. The owner accepted that deviation, and the inconclusive
  G5 store settle ratio. This EPIC does not reopen those decisions.
- A release or a successful docs workflow alone does not close an
  implementation gate; the P11 report records the actual verification.

Sources: [status](../IMPLEMENTATION_STATUS.md), [P11 gate](../gates/P11.md),
[SPEC](../../SPEC.md), [reference](../REFERENCE.md).

The initial inventory at `89aefae` found that the certified ContextDB record
`plan/p11-lazy-gc-scale@27` described the 2026-11-26 pre-dogfood plan while
the repository documented the completed run and release. This was a source /
record discrepancy, not a kernel consistency failure. Recheck the record's
current head before using it as a curation dogfood case; this draft does
not update the live record.

## EPIC 0 — Close P11 (complete)

Completed in `b79dd6f`, with the [report](../gates/P11-report.md) and
[independent implementation review](../gates/p11-closeout-review.md):

1. G1 build, lint, workspace and dependency checks passed; G2 goldens and
   G3 properties / mutation were mapped to the verified implementation.
2. G4 format-7 / GC fuzzing, kill points and actual downgrade checks passed.
3. G7 regression, including P9 and P10, passed.
4. G8 docs / threat model and the independent implementation review
   required by SPEC §4.2 closed; the early pending evidence table was
   reconciled with the dated G6 acceptance.

Future phases must also close each gate with current evidence; a release
or an old green run does not close it automatically. No new timing or
performance budget is chosen by this EPIC.

## EPIC 1 — Inventory and classify

Outcome: an agent or user can see what needs attention in one place.

- A bounded, paginated scan by branch, readable lane, record kind and tag.
- Show existing CERTIFIED / STALE / PENDING / CONFLICTED status separately
  from curation labels. Include the dependency explanation and affected
  dependents when available; an unsettled result remains explicitly so.
- Reports group unclassified records, duplicate candidates, items needing
  source review and unresolved conflicts. Each finding names the exact
  revisions, evidence and reason; counts cover only the caller's visible
  records.
- Suggest topic tags. Apply tags through the existing SetMetadata model,
  preserving unrelated tags and dirs. Classification never changes a
  lane, owner or access policy.

Backend tags / dirs exist today, but the general MCP `ctx_commit` parser
does not expose SetMetadata. Adding a supported metadata path is real
implementation work, not an already available user command.

Acceptance: a read-only scan changes no kernel inputs; inaccessible
records do not leak through candidates, reasons or counts; classification
preserves derivation and authorization.

## EPIC 2 — Build and apply a curation plan

Proposed CLI shape, **not implemented**:

```text
ctx curate scan <dir> --branch main
ctx curate plan <dir> --out plan.json
ctx curate apply <dir> --plan plan.json
```

Expose the same workflow to agents through MCP. CLI and MCP share the
daemon implementation; a UI queue can follow later. A human approval step
is not required: an authorized maintenance agent can inspect evidence,
construct a plan and apply it within its existing permissions.

- The plan contains explicit actions, reasons, evidence hashes and the
  exact branch / logical / revisions it observed. It is inspectable before
  application; scan and plan do not implicitly apply changes.
- Apply rechecks permissions, expected heads, artifact state and relevant
  metadata values inside the writer's serialized operation. A changed
  target requires a fresh plan; unrelated commits do not invalidate a plan
  merely because the global epoch advanced.
- Metadata edits must detect concurrent metadata changes as well as head
  changes: SetMetadata replaces sets and could otherwise lose another
  agent's tags. Validate and write without a race between the two.
- Use existing transaction limits and idempotency / TxnStatus. For large
  plans, expose chunk boundaries and completed results; retries must not
  silently repeat actions or claim whole-plan atomicity.
- Preserve the plan and per-action result, transaction id and log epoch
  for audit. Reversing a change uses a new, precondition-checked transaction
  rather than rewriting history or replaying an old inverse blindly.

Acceptance: a stale plan is rejected without modifying its transaction;
retries converge; partial completion of a chunked plan is visible; no
direct SQLite mutation becomes a new source of truth.

## EPIC 3 — Duplicates, outdated knowledge and conflicts

| Need | Initial behavior | Correctness boundary |
|---|---|---|
| Exact duplicates | Group visible heads with the same content hash; propose a preferred record and classification | Equal bytes do not imply equal purpose, permissions or dependency identity |
| Similar records | Rank suggestions using existing lexical / optional embedding retrieval | Similarity is evidence for a candidate, not proof of equivalence or contradiction |
| Outdated knowledge | Triage derived STALE / PENDING, source discrepancies and review-age suggestions | Age alone never changes kernel validity; wall-clock scheduling stays outside derived state |
| Conflicts | Group existing candidates, PendingReviews and open Conflicts; offer source comparison and evidence-backed resolution | Reuse P7 open / resolve and validation boundaries; LLM output never self-certifies a ValidationRecord |

The first version does not fuse logical identities or redirect existing
Pin / Cur / Sem / Ref edges. Choosing a preferred duplicate can organize
discovery while preserving both originals and their incoming dependencies.
Any proposed supersede, base withdrawal, rule change or conflict resolution
is a distinct explicit plan action with an impact preview and current
authorization, not a side effect of tagging or deduplication.

Proposed archive behavior is a reversible curation label / discovery
filter, orthogonal to CERTIFIED and to formal retraction. Direct revision
reads, history, certificates and GC keep sets retain their semantics. A
record archive feature does not exist today; only branch archive does.
Its representation and recall-filter API must be settled in the ADR;
this draft does not silently change current recall defaults.

For the stale P11-plan example, compare the source evidence, propose an
updated revision with provenance, preview downstream impact, and apply
through the existing supersede / CAS mechanism. Recheck its dependents
afterwards. A candidate should state uncertainty when evidence is absent.

## Delivery order and verification

1. After P11 closure, write the G0 ADR / SPEC changes for inventory,
   classification and plan application, including archive semantics and
   conflict / validation authority. Do not renumber P12 silently.
2. Ship read-only scan and grouping, then tagging and the guarded plan
   executor through CLI / MCP.
3. Add duplicate / outdated / conflict workflows using the same executor.
4. Add a UI queue showing evidence, impact and per-action outcomes once
   the CLI / MCP behavior is stable.

Verify permissions across lanes / branches, concurrent head and tag
changes, retries and partial failures, preserved dependency identity,
clock-independent derivation, archive / direct-read behavior and payload
availability. Dogfood on real stores with provenance-bearing agent review:
report candidate precision by category, applied / rejected / reverted
actions, unexpected invalidations, retrieval usefulness and latency.
Fix sample sizes, review criteria and budgets in G0 before collecting
acceptance evidence. No feature or new gate is marked passed by this draft.
