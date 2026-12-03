//! ADR 0019 §9 G4: mixed-format durable rows, including settling results.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    contextdb_store::fuzz_log_records(data);
});
