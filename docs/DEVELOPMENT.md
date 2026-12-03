# Development and verification

[README](../README.md) · [Getting started](GETTING_STARTED.md) · [Reference](REFERENCE.md) · **Development**

Requires Rust 1.95.0 and Python 3.11+. Install the check tools once:

```sh
cargo install cargo-deny --version 0.20.2 --locked
```

The same base checks as CI (fmt, Clippy, all tests, loom model, dependency boundaries, licenses):

```sh
bash scripts/check.sh
```

Heavier verification:

```sh
cargo test --release --locked -p contextdb-testkit --test exhaustive -- --ignored --nocapture   # finite-state exhaustive exploration
bash scripts/gate-regression.sh     # earlier phases' G2/G3/G4 at gate counts
bash scripts/mutation.sh            # cargo-mutants (also mutation-p4.sh, -p5a, -p5b, -p6)
bash scripts/fuzz.sh                # cargo-fuzz targets
bash scripts/remote.sh run <name> <cmd...>   # long jobs on the remote Linux host
```

## P11 verification

The [closeout report](gates/P11-report.md) records the tested source
manifest, commands and results; the [mutation audit](gates/p11-g3-mutation.md)
distinguishes caught mutants, unviable changes, audited nontermination and
written survivors. The [implementation review](gates/p11-closeout-review.md)
is separate from ADR design acceptance.

Additional runners:

| Runner | Purpose |
|---|---|
| `scripts/fuzz-p11.sh` | Seeded format-6/7 frame and store-record fuzzing, including GC ledger and kind-2 key headers; 3,600 s per target by default |
| `scripts/mutation-p11.sh core\|store\|daemon\|all` | Mutate the P11 diff with short property slices; requires `P11_MUTATION_DIFF` pointing to that diff |
| `scripts/p11-downgrade.py` | Probe fresh control, GC-only and compact-only fixtures with a real v0.4.1 binary; compare durable file hashes before/after rejected opens |
| `ctx g6 checkpoint` / `ctx g6 verify` | Capture a prefix-pinned live checkpoint and compare it with isolated eager replay; [methodology](gates/p11-g6/README.md) |

Run mutation, stress, fuzz and Linux checks on the pinned verification
host through `scripts/remote.sh`, with `CTXDB_REMOTE` and
`CTXDB_REMOTE_JOBS` set, using at most 48 cores. Mutation must unset
`CARGO_TARGET_DIR` so workers cannot run each other's binaries; the P11
runner does this. G5 performance measurements stay on the local baseline
machine. Full gate-count properties are separate from mutation's short
slices.

`cargo-mutants` can exit nonzero for survivors or timeouts. Review its
outcomes and the exact survivor arguments; a raw nonzero audit is not a
clean pass. Check missed entries against the P11-specific written waivers:

```sh
python3 scripts/mutation_missed.py <output-dir> scripts/mutation-p11-waivers.txt
```

Timeout arguments still require review.

## Documentation

Build the same site as the documentation workflow (MkDocs Material
9.5.49):

```sh
python3 scripts/build-docs.py target/docs-src
mkdocs build --strict
```

Install the pinned documentation dependency in a virtual environment.
The builder rewrites repository links for the site; reports and proposals
need entries in `mkdocs.yml` to appear in navigation. Keep draft roadmap
items explicitly separate from accepted ADRs and implemented commands.

## Phase process

**Process**: every phase starts with an ADR and an independent review (G0); after implementation, evidence is collected layer by layer, a reviewer who did not implement the phase looks for counterexamples, and the results go into `docs/gates/<phase>.md`. The project runs an agent-autonomous process (SPEC §4.4): labelling, independent reviews, dogfood upkeep and phase reports are done by agents without requiring human participation; labels keep their provenance, rationale and evidence hashes, and historical human judgments are optional comparisons only. Real-use duration, deterministic oracles, performance budgets and failure states are still verified item by item.
