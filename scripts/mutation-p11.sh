#!/usr/bin/env bash
# P11 G3: mutate P11's changed product code, with short property slices.
# Full gate-count properties run separately. Build directories must never
# share a CARGO_TARGET_DIR (parallel mutants would run the wrong binary).
# Usage: P11_MUTATION_DIFF=<git diff from pre-P11 to tested tree> bash
#        scripts/mutation-p11.sh core|store|daemon|all [cargo-mutants options]
set -euo pipefail
cd "$(dirname "$0")/.."
part=${1:?core, store, daemon or all}; shift
diff=${P11_MUTATION_DIFF:?set P11_MUTATION_DIFF to the audited P11 diff}
test -f "$diff"
if [[ $part == all ]]; then
  status=0
  for part in core store daemon; do
    bash scripts/mutation-p11.sh "$part" "$@" || status=1
  done
  exit "$status"
fi
unset CARGO_TARGET_DIR
export CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CARGO_INCREMENTAL=0
export CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0
export PROP1_LAZY_SEEDS=${PROP1_LAZY_SEEDS:-200}
export P11_VALIDATE_SEEDS=${P11_VALIDATE_SEEDS:-200}
export CONTEXTDB_PROP11_SEEDS=${CONTEXTDB_PROP11_SEEDS:-200}
export CONTEXTDB_P9_ACCESS_SEEDS=${CONTEXTDB_P9_ACCESS_SEEDS:-100}
export CONTEXTDB_P9_WRITE_SEEDS=${CONTEXTDB_P9_WRITE_SEEDS:-100}
export CONTEXTDB_P9_MERGE_SEEDS=${CONTEXTDB_P9_MERGE_SEEDS:-100}
export CONTEXTDB_P11_GC_SEEDS=${CONTEXTDB_P11_GC_SEEDS:-50}
export CONTEXTDB_P11_IO_STEPS=${CONTEXTDB_P11_IO_STEPS:-8}
export CONTEXTDB_P9_SHRED_SEEDS=${CONTEXTDB_P9_SHRED_SEEDS:-50}
export CONTEXTDB_P11_MIXED_SEEDS=${CONTEXTDB_P11_MIXED_SEEDS:-20}
jobs=${MUTATION_JOBS:-8}
if (( jobs > 8 )); then jobs=8; fi
core=crates/contextdb-core/src
store=crates/contextdb-store/src
daemon=crates/contextdb-daemon/src
case $part in
  core)
    packages=(--package contextdb-core --test-package contextdb-testkit --test-package contextdb-store)
    files=(--file "$core/lazy.rs" --file "$core/pending.rs" --file "$core/lib.rs"
      --file "$core/engine/counting.rs" --file "$core/layers.rs" --file "$core/cert.rs"
      --file "$core/txn.rs" --file "$core/kernel.rs" --file "$core/kernel_merge.rs"
      --file "$core/kernel_view.rs")
    tests=(--package contextdb-core --package contextdb-testkit --package contextdb-store --lib
      --test p11_lazy_goldens --test p11_prop1_lazy --test p11_validate
      --test p11_collected --test memory_accounting --test p11_store
      --test p0 --test p1 --test p3_certificates --test p9_access)
    ;;
  store)
    packages=(--package contextdb-store --test-package contextdb-daemon)
    files=(--file "$store/store.rs" --file "$store/store/collect.rs"
      --file "$store/gc.rs" --file "$store/keys.rs" --file "$store/log.rs"
      --file "$store/projection.rs")
    tests=(--package contextdb-store --package contextdb-daemon --lib --test p11_store --test p11_gc --test p11_crash
      --test recovery --test p6_review --test p6_prop10 --test p9_packs --test p9_shred
      --test p11_actor --test p11_mirror --test p7_changes)
    ;;
  daemon)
    packages=(--package contextdb-daemon)
    files=(--file "$daemon/actor.rs" --file "$daemon/service.rs"
      --file "$daemon/mirror.rs" --file "$daemon/publish.rs")
    tests=(--package contextdb-daemon --lib --test p11_actor --test p11_reads
      --test p11_gc --test p11_mirror --test p7_changes --test p9_reads
      --test p8_mirror --test p8_ranking --test service_details --test actor)
    ;;
  *) echo "expected core, store or daemon" >&2; exit 2 ;;
esac
# Focused closure runs keep the same mutation universe and run only the
# new deterministic counterexamples; full properties and broad suites
# remain separate evidence. `bridge` exercises the kernel through Store.
case ${P11_MUTATION_SUITE:-broad}:$part in
  focused:core) tests=(--package contextdb-core --package contextdb-testkit --lib --test p11_lazy_goldens) ;;
  bridge:core) tests=(--package contextdb-store --test p11_store) ;;
  focused:store) tests=(--package contextdb-store --test p11_store --test p11_gc --test p11_crash) ;;
  focused:daemon) tests=(--package contextdb-daemon --lib --test p11_reads --test p11_gc) ;;
  broad:*) ;;
  *) echo "unsupported P11_MUTATION_SUITE" >&2; exit 2 ;;
esac
mkdir -p "${MUTATION_OUTPUT:-results/p11-mutation-$part}"
cargo mutants "${packages[@]}" "${files[@]}" --in-diff "$diff" \
  --jobs "$jobs" --jobserver-tasks 16 --timeout 300 \
  --output "${MUTATION_OUTPUT:-results/p11-mutation-$part}" "$@" -- \
  "${tests[@]}" --locked
