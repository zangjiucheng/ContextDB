//! Isolated data for P11 G4: `seeds <out>` or `downgrade <out>`.
use contextdb_core::Db;
use contextdb_model::*;
use contextdb_store::{gc, log, migrate, *};
use std::{collections::BTreeSet, path::Path};

fn create(content: ContentHash) -> Op {
    Op::CreateLogical {
        origin: Origin::Local,
        key: "fixture".into(),
        kind: RecordKind::Fact,
        scope_lane: "repo".into(),
        content,
        adopt_as_base: false,
    }
}

fn seeds(out: &Path) {
    let records = out.join("store_records");
    let rows = out.join("store_log");
    std::fs::create_dir_all(&records).unwrap();
    std::fs::create_dir_all(&rows).unwrap();
    let (key, pack) = encrypted_payload_files(b"seed payload");
    for (name, data) in [("key", key), ("pack", pack)] {
        fuzz_record_parsers(&data);
        std::fs::write(records.join(name), data).unwrap();
    }
    for n in [0u64, 1, u64::MAX] {
        let mut header = b"CXKH\x02".to_vec();
        header.extend_from_slice(&n.to_le_bytes());
        header.extend_from_slice(&n.to_le_bytes());
        let check = blake3::hash(&header);
        header.extend_from_slice(&check.as_bytes()[..8]);
        fuzz_record_parsers(&header);
        std::fs::write(records.join(format!("kind2-{n}")), header).unwrap();

        let mut ledger = b"CXGL".to_vec();
        ledger.extend_from_slice(&[n as u8; 32]);
        ledger.extend_from_slice(&(n as u32).to_le_bytes());
        for word in [29, n, n, n] {
            ledger.extend_from_slice(&word.to_le_bytes());
        }
        let check = blake3::hash(&ledger[4..]);
        ledger.extend_from_slice(&check.as_bytes()[..8]);
        fuzz_record_parsers(&ledger);
        std::fs::write(records.join(format!("ledger-{n}")), ledger).unwrap();
    }
    let batch = Batch::new(vec![create(*blake3::hash(b"payload").as_bytes())]);
    let result = Db::default().commit(&batch).unwrap();
    for (name, format, settling) in [
        ("format6", 6, false),
        ("format7-eager", 7, false),
        ("format7-settling", 7, true),
    ] {
        let mut ack = result.clone();
        if settling {
            ack.l0_flips.clear();
            ack.status_diff.clear();
        }
        let encoded = log::encode_result(&ack, &ResultTrailer::default());
        let row = log::LogRow {
            epoch: result.epoch,
            branch: MAIN,
            principal: PrincipalId::STORE_OWNER,
            channel: Channel::Agent,
            client_txn_id: Some([1; 16]),
            batch_hash: *blake3::hash(&batch.canonical_bytes()).as_bytes(),
            batch_blob: batch.canonical_bytes(),
            result_blob: encoded.clone(),
            acked_result: Some(encoded),
            prev_checksum: [0; 32],
            group: log::GroupPos {
                seq: 1,
                idx: 0,
                count: 1,
            },
            client_hash: None,
            settling,
        };
        let bytes = row.encode_body_format(format);
        fuzz_log_records(&bytes);
        std::fs::write(rows.join(name), bytes).unwrap();
    }
}

fn downgrade(out: &Path) {
    let texts: [&[u8]; 2] = [b"old body", b"new body"];
    let contents = texts.map(|b| *blake3::hash(b).as_bytes());
    let batches = [
        Batch::new(vec![create(contents[0])]),
        Batch::new(vec![
            Op::AddRevision {
                logical: LogicalId(0).into(),
                content: contents[1],
                adopt_as_base: false,
            },
            Op::SetHead {
                logical: LogicalId(0).into(),
                expected: RevisionId(0).into(),
                new: RevRef::New(0),
            },
        ]),
    ];
    for name in ["control", "gc", "compact"] {
        let dir = out.join(name);
        assert!(!dir.exists(), "fixture directory must be fresh: {dir:?}");
        let disk = StdDisk::default();
        migrate::write_format6(&disk, &dir, &batches).unwrap();
        let mut store = Store::open(disk.clone(), &dir, &OpenOptions::default())
            .unwrap()
            .0;
        for text in texts {
            store.put_blob(text).unwrap();
        }
        assert_eq!(store.epoch(), Epoch(2));
        let digest = store.kernel().unwrap().branch(MAIN).unwrap().digest();
        if name == "gc" {
            let nested = |_: &[u8]| Vec::new();
            let plan = gc::gc_plan(
                store.kernel().unwrap(),
                &store.log_reader(),
                Epoch(2),
                Epoch(2),
                &nested,
            )
            .unwrap();
            let report = store
                .gc_apply(&plan, &BTreeSet::new(), Epoch(2), &nested)
                .unwrap();
            assert_eq!(report.collected, vec![contents[0]]);
        }
        drop(store);
        if name == "compact" {
            gc::compact(disk.clone(), &dir).unwrap();
        }
        let store = Store::open(disk, &dir, &OpenOptions::default()).unwrap().0;
        assert_eq!(store.epoch(), Epoch(2), "no post-upgrade commit");
        assert_eq!(
            store.kernel().unwrap().branch(MAIN).unwrap().digest(),
            digest
        );
        println!("{name}: {dir:?}, epoch=2, digest unchanged");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    assert_eq!(args.len(), 3, "p11_gate_data seeds|downgrade <out>");
    let out = Path::new(&args[2]);
    match args[1].as_str() {
        "seeds" => seeds(out),
        "downgrade" => downgrade(out),
        _ => panic!("expected seeds or downgrade"),
    }
}
