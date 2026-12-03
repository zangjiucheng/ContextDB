# P11 G6 scenario and dogfood report

**Accepted by the owner on 2026-11-29.** This report consolidates the
historical evidence already recorded in [P11.md](P11.md); it does not
claim a new deployment or a new dogfood interval. The owner accepted one
deployment with real agent activity instead of the two required by the
original definition.

## A. End-to-end scenario, 2026-11-26

Build `a477305`, local baseline machine, real release `ctxd` and client
sockets. Running image BLAKE3:
`684ada17bba9b7f91faf425567e8e02da849ac34922248309a84df18cc6b1182`.
Protocol 9 / log format 7; default lazy budget 1,000,000 and read wait
50 ms. [Commands and methodology](p11-g6/README.md);
[raw scenario evidence](p11-g6/run-2026-11-26-a477305/).

- **Hub:** 1,000,000 revisions and 2,999,991 incidences. Both retract and
  restore produced deferred acknowledgements with the default budget.
  The retract probe saw 14 frontier answers over seven rounds and no
  false positive. Settled certificates and kernel/derived digests matched
  independent eager replay. The mirror exported after pulling through
  settlement; exporting again found the ref unchanged.
- **Recovery:** SIGKILL while a frontier was pending, then restart. All
  46 acknowledged client transactions were present at their acknowledged
  epochs; 14 certificates at the restart checkpoint had zero mismatches.
- **GC:** 2,000 records, 500 superseded payloads and a revision retained
  only by a session certificate. Dry run and apply agreed on 500
  collected bodies; kept/pinned bodies remained readable. A rollback
  without bytes was `MissingBlob`, and re-staging restored readability.
  Offline compaction dropped 500 records and reclaimed 100,390 bytes.
  Before/apply/compact checkpoints were all epoch 117 with equal digests;
  the re-stage checkpoint was epoch 118, again with no mismatch.
- Both scenario runs exited 0 with `errors=0`. This correctness run does
  not substitute for the G5 performance measurement.

## B. Real-agent dogfood

Window: **2026-11-26T18:48:47Z to 2026-11-29T21:23:56Z**, about **74.6 h**
per deployment, no recorded restart. ContextDB, quant-engine and btcflow
ran the image above, built from `1e0b27f` (same runtime as `a477305`),
with lazy enabled, budget 1,000,000 and read wait 50 ms. Pre-upgrade
backups and running-image checks are recorded in P11.md. The image still
printed 0.4.2; its commit and BLAKE3 identify the actual P11 build.

| Deployment | Epoch start → end | Non-Empty certs start → end | Real agent activity |
|---|---|---|---|
| ContextDB | 28 → 28 | 47 → 47 | Reads only; no commits |
| quant-engine | 319 → 334 | 1,843 → 1,858 | Reads and writes on Nov 26, 27 and 28 local time; 15 commits |
| btcflow | 165 → 165 | 634 → 634 | No agent activity during the window |

The [12 checkpoint summaries](p11-g6/dogfood/summary.tsv) contain UTC
times, exact epochs/prefix checksums, kernel/derived digests, image hash,
settings, certificate counts and verdicts. All twelve independently
eager-replayed comparisons reported `mismatches=0 errors=0`.
Checkpoints were taken at the start, on Nov 28 and 29, and at the end;
there was no Nov 27 checkpoint. Raw private checkpoint files contain
real repository certificates and were not published.

There was no reported false positive, lost acknowledged transaction,
missing kept payload or crash. The 31 ContextDB and 134 quant-engine
`Invalid(LogMismatch)` certificates already existed at window start;
eager replay agreed. The original report inferred that they predated the
format-5/6 migration; it did not establish that cause frame by frame.
The retained summaries do not provide complete daily read/check,
Pending/Settling/Busy/timeout or latency denominators. They cannot be
used to claim zero event rates or a dogfood latency distribution.

Only quant-engine satisfied the real-use activity requirement. The owner
explicitly accepted this exception on 2026-11-29, closing G6. The later
P11 closeout retains that decision and separately verifies implementation
correctness; it does not turn the other two idle/read-only deployments
into real-use samples.
