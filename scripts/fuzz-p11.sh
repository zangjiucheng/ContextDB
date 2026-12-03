#!/usr/bin/env bash
# P11 G4: valid format-6/7 rows, GC ledger records and kind-2 key headers
# seed both fuzzers. One hour per target by default; 8 workers each means
# at most 16 concurrent fuzz workers. Run on the verification Linux host.
set -euo pipefail
cd "$(dirname "$0")/.."
seconds=${FUZZ_SECONDS:-3600}
jobs=${FUZZ_JOBS:-8}
if (( jobs > 8 )); then jobs=8; fi
mkdir -p results/fuzz-p11
cargo run --locked -p contextdb-store --example p11_gate_data -- seeds fuzz/corpus
cd fuzz
for target in store_log store_records; do
  cargo fuzz build "$target" --release
done
pids=()
for target in store_log store_records; do
  cargo fuzz run "$target" --release -- \
    -max_total_time="$seconds" -fork="$jobs" -ignore_crashes=0 \
    -max_len=16384 -rss_limit_mb=2048 \
    > "../results/fuzz-p11/$target.log" 2>&1 &
  pids+=("$!")
done
status=0
for pid in "${pids[@]}"; do wait "$pid" || status=1; done
for target in store_log store_records; do
  tail -5 "../results/fuzz-p11/$target.log"
done
exit "$status"
