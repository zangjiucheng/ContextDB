# P11 closeout report — 2026-12-03

Baseline: `89aefae8c2a64cce38135a6e7f28c16ef724a1bc`. Runtime code is the
shipped v0.5.0 implementation; this closeout adds verification and
documentation. Machine-readable commands, counts, hashes and provenance:
[`p11-closeout/evidence.json`](p11-closeout/evidence.json).

| Gate | Evidence |
|---|---|
| G0 | ADR 0019 r0.7 accepted 2026-11-20 |
| G1 | `scripts/check.sh` passed on macOS and pinned Linux; 1,005 and 1,004 successful Rust test executions respectively, plus lint, dependency policy, deny, loom, Python and fuzz type checks. Final additions passed full-target/all-feature clippy, fmt, 127 selected Rust test executions and 23 Python tests. |
| G2 | T61, S13-rows-e2e, T67 and extended T107; the P11 core/store/daemon goldens, plus the acceptance counterexamples described in the implementation review |
| G3 | PROP1-lazy, validation contract, PROP20 and mixed-format PROP10 at 10,000 seeds each; settled PROP2/2b and PROP11 in G7; [884 mutants](p11-g3-mutation.md): 682 caught, 147 unviable, 10 audited nontermination timeouts and 45 written survivors; zero unexplained |
| G4 | Two seeded fuzz targets for ≥3,600 s each, no crashes/timeouts/OOM; 24,000 deferred crash cases, 18,000 GC key-rewrite cases, durable-operation failure enumeration and a real v0.4.1 downgrade golden |
| G5 | Owner accepted 2026-11-29, retaining the inconclusive store settle-ratio measurement |
| G6 | Owner accepted 2026-11-29; [scenario and dogfood report](p11-g6-report.md), including the single real-use deployment exception |
| G7 | `scripts/gate-regression.sh` passed: 859 successful Rust test executions; paranoid oracle suites, earlier store/daemon crash tests, P9/P10, and exhaustive depths 6 and 8 |
| G8 | [Non-implementing acceptance review](p11-closeout-review.md); README/status, reference, semantic mapping, changelog and SPEC threat model synchronized on final closure |

## Counts and boundaries

- PROP1-lazy: 120,000 commits, 38,335 deferred commits, 71,188 drain
  slices, 17,909 rank drains and 194,073 unsettled reads checked.
- Validation contract: 601,953 full settled comparisons; 49,432
  input-level verdict comparisons; 54,060 partial negative comparisons;
  103,492 cases with an unsettled dependency, 39,486 issued certificates
  and 383,937 slices.
- PROP20: 50,042 collections, 16,527 collected payloads, 2,577 re-stages
  and 8,946 multi-branch histories.
- Mixed PROP10: 10,000 format-6/7 histories, 9,332 multi-branch histories,
  5,000 snapshots and 10,000 deferred commits. Old segment bytes and
  checksums stay unchanged; retry returns the original acknowledgement.
- Exhaustive depth 6: 770 states, 11,275 transitions, zero violations;
  depth 8: 1,711 states, 30,350 transitions, zero violations.
- `store_log`: 1,646,572,691 executions, 3,445 coverage edges, 11,055
  features, 2,216 corpus entries, 3,616 s.
- `store_records`: 122,572,784 executions, 750 coverage edges, 4,804
  features, 423 corpus entries, 3,613 s. Both fuzz targets exit 0.

Rust counts above are test executions, not a claim of that many unique
test definitions. Mutation uses short slices; the gate-count runs are
separate. The verification host is pinned to
`j7zang@ubuntu2404-012.student.cs.uwaterloo.ca` with at most 48 cores.
G5 is not measured on that host. No release, install or live daemon
restart is part of this closeout.

## Reproduce

```sh
bash scripts/check.sh
bash scripts/gate-regression.sh
PROP1_LAZY_SEEDS=10000 P11_VALIDATE_SEEDS=10000 CONTEXTDB_P11_GC_SEEDS=10000 \
  cargo test --release --locked -p contextdb-testkit -p contextdb-store \
  --test p11_prop1_lazy --test p11_validate --test p11_gc -- --nocapture
CONTEXTDB_P6_PROP10_SEEDS=10000 CONTEXTDB_P11_MIXED_SEEDS=10000 \
  cargo test --release --locked -p contextdb-store --test p6_prop10 -- --nocapture
CONTEXTDB_P11_CRASH_RUNS=1000 CONTEXTDB_P11_IO_STEPS=64 \
  cargo test --release --locked -p contextdb-store --test p11_crash --test p11_gc -- --nocapture
bash scripts/fuzz-p11.sh
git diff 1c7278e^ -- crates > /tmp/p11-product.diff
P11_MUTATION_DIFF=/tmp/p11-product.diff bash scripts/mutation-p11.sh all
cargo run --locked -p contextdb-store --example p11_gate_data -- downgrade /tmp/p11-fresh-fixtures
python3 scripts/p11-downgrade.py --old-ctx /path/to/v0.4.1/ctx \
  --fixtures /tmp/p11-fresh-fixtures --out /tmp/p11-downgrade.json
```

Run long verification through `scripts/remote.sh` on the pinned host;
fuzz requires the pinned nightly toolchain. Mutation must unset
`CARGO_TARGET_DIR`, as the script does. The downgrade fixture directory
must be fresh. The tested release archive SHA-256 is
`afbbeac30a574929e09ef6331ef0b937b1ec9603da88c0f0c6fe8af74a5aab03`;
the binary hash and before/after file hashes are in
[`p11-closeout/downgrade.json`](p11-closeout/downgrade.json).
