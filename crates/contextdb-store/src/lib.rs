//! Durable operation log, blobs and recovery (SPEC §5 P2, ADR 0006).
//!
//! op_log is an own append-only segment log and the only source of truth.
//! All durable I/O goes through [`Durability`]; [`SimDisk`] drives crash tests.
pub mod doctor;
pub mod durability;
pub mod gc;
mod keys;
pub mod log;
pub mod migrate;
pub mod migrate5;
mod pack;
pub mod projection;
pub mod purge;
pub mod recall;
pub mod session;
#[doc(hidden)]
pub mod snapshot;
mod store;
pub mod vectors;
pub use durability::{Durability, SimDisk, StdDisk, TailFate};
pub use keys::KeyPos;
pub use projection::{PROJECTIONS_FILE, ProjectionFile};
pub use store::{
    ChangePage, LogReader, OpenOptions, OpenReport, Payload, Prepare, Step, Store, StoreError,
    StorePresence, TruncatedTail, TxnStatus, Unavailable, Write,
};

/// Test support (G4, T104): the bytes one payload leaves in a key-log
/// segment (header and key record) and an encrypted pack segment (header
/// and record), as a process of this version writes them.
#[doc(hidden)]
pub fn encrypted_payload_files(bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let key = keys::fresh().expect("getrandom");
    let mut k = keys::header(keys::Kind::Append, contextdb_model::Epoch(0), 0);
    let (hash, rec) = pack::sealed(bytes, &key).expect("seal");
    k.extend(keys::record(&hash, &key));
    let mut p = pack::SEGMENT_HEADER.to_vec();
    p.extend(rec);
    (k, p)
}
/// Test support (T104): a plaintext pack record, as stores before P9
/// wrote them.
#[doc(hidden)]
pub fn plaintext_pack_record(bytes: &[u8]) -> Vec<u8> {
    let mut r = b"CXBP".to_vec();
    r.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    r.extend_from_slice(blake3::hash(bytes).as_bytes());
    r.extend_from_slice(bytes);
    r
}
/// Fuzz support (ADR 0017 §11 G4): runs the pack (`CXBP`/`CXBE`), key-log
/// (`CXKH`/`CXKY`) and GC ledger (`CXGL`, ADR 0019 §5.2) parsers over
/// arbitrary bytes, with keys taken from the key records found, and checks
/// what they accept.
#[doc(hidden)]
pub fn fuzz_record_parsers(data: &[u8]) {
    if let Some((kind, purged, collected)) = keys::parse_header(data) {
        let encoded = keys::header(kind, purged, collected);
        assert_eq!(data.get(..encoded.len()), Some(encoded.as_slice()));
    }
    for e in gc::parse(data) {
        assert_eq!(gc::parse(&gc::record(&e)), vec![e]);
    }
    let found = keys::parse(data);
    let map: std::collections::HashMap<_, _> = found.iter().map(|(h, k, _)| (*h, *k)).collect();
    for (hash, offset, len, nonce) in pack::parse_all(data, &|h| map.get(h).copied()) {
        let body = &data[offset as usize..offset as usize + len as usize];
        match nonce {
            // A plaintext record is valid only when its bytes hash to it.
            None => assert_eq!(*blake3::hash(body).as_bytes(), hash),
            // An encrypted one authenticates under its key and decrypts to
            // bytes with its hash.
            Some(n) => {
                let pt = pack::open_sealed(&map[&hash], &hash, &n, body).expect("accepted");
                assert_eq!(*blake3::hash(&pt).as_bytes(), hash);
            }
        }
    }
}

/// Fuzz support (ADR 0019 §9 G4): format-6/7 log rows and their nested
/// batch, result, ack and trailer decoders. Accepted rows round-trip in
/// their own format; arbitrary nested blobs may still fail to decode.
#[doc(hidden)]
pub fn fuzz_log_records(data: &[u8]) {
    use contextdb_model::Wire;
    for format in [6, 7] {
        if let Ok(row) = log::LogRow::decode_format(data, format) {
            assert_eq!(row.encode_body_format(format), data);
            if let Ok(batch) = row.batch() {
                assert_eq!(
                    contextdb_model::Batch::from_bytes_with(
                        &batch.canonical_bytes(),
                        contextdb_model::DecodeLimits::DURABLE,
                    ),
                    Ok(batch)
                );
            }
            for result in [row.result(), row.acked()].into_iter().flatten() {
                assert_eq!(
                    contextdb_model::CommitResult::from_bytes_with(
                        &result.canonical_bytes(),
                        contextdb_model::DecodeLimits::DURABLE,
                    ),
                    Ok(result)
                );
            }
            if let Ok(Some(trailer)) = row.trailer() {
                assert_eq!(
                    contextdb_model::ResultTrailer::from_bytes_with(
                        &trailer.canonical_bytes(),
                        contextdb_model::DecodeLimits::DURABLE,
                    ),
                    Ok(trailer)
                );
            }
        }
    }
}
