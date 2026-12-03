//! PROP10 per branch (ADR 0013 §11 G3): reopening a multi-branch store from
//! the op_log, with or without a snapshot, rebuilds every branch exactly as
//! the incrementally maintained kernel had it: digest, branch record,
//! imports, and the branch's DIFF from every epoch to the tail (below the
//! kernel's first retained epoch through log replay, as the daemon reads).
#[path = "../../contextdb-testkit/tests/common/branch_gen.rs"]
mod branch_gen;
use branch_gen::Gen;
use contextdb_core::{EpochDiff, Import};
use contextdb_model::*;
use contextdb_store::*;
use std::path::Path;

const DIR: &str = "/db";
fn open(disk: &SimDisk) -> (Store<SimDisk>, OpenReport) {
    Store::open(disk.clone(), Path::new(DIR), &OpenOptions::default()).unwrap()
}
fn with_blobs(store: &mut Store<SimDisk>, batch: &Batch) -> Batch {
    let mut b = batch.clone();
    for op in &mut b.ops {
        if let Op::CreateLogical { content, .. } | Op::AddRevision { content, .. } = op {
            *content = store.put_blob(content).unwrap();
        }
    }
    b
}
type BranchState = (
    ContentHash,
    String,
    Option<BranchId>,
    Epoch,
    bool,
    Vec<(Import, Epoch)>,
    Vec<Result<EpochDiff, TxError>>,
);
fn branches(store: &Store<SimDisk>) -> Vec<BranchState> {
    let k = store.kernel().unwrap();
    let end = k.epoch();
    let replayed = store.log_reader().replay_kernel_to(end).unwrap();
    k.branches()
        .map(|info| {
            let view = k.branch(info.id).unwrap();
            let diffs = (0..=end.0)
                .map(|a| match Epoch(a) {
                    a if a >= view.initial_epoch() => view.diff(a, end),
                    a => replayed.branch(info.id).unwrap().diff(a, end),
                })
                .collect();
            (
                view.digest(),
                info.name.clone(),
                info.parent,
                info.fork_epoch,
                info.archived,
                view.imports().to_vec(),
                diffs,
            )
        })
        .collect()
}

#[test]
fn prop10_every_branch_rebuilds_from_the_op_log() {
    let seeds: u64 = std::env::var("CONTEXTDB_P6_PROP10_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);
    let (mut multi, mut snapshots) = (0, 0);
    for seed in 0..seeds {
        let disk = SimDisk::new();
        let (mut store, _) = open(&disk);
        let mut g = Gen::new(seed ^ 0x10);
        let steps = 20 + g.pick(30);
        let snap_at = g.pick(steps + 1);
        for n in 0..steps {
            if n == snap_at && seed % 2 == 0 {
                store.snapshot().unwrap();
                snapshots += 1;
            }
            let b = g.step(store.kernel().unwrap());
            let b = with_blobs(&mut store, &b);
            let _ = store.commit(&b);
        }
        let (epoch, before) = (store.epoch(), branches(&store));
        multi += usize::from(before.len() > 1);
        drop(store);
        let (store, _) = open(&disk);
        assert_eq!(store.epoch(), epoch, "seed {seed}");
        assert_eq!(branches(&store), before, "seed {seed}");
    }
    assert!(
        multi as u64 * 2 > seeds && snapshots > 0,
        "{multi} {snapshots}"
    );
}

/// P11 carries PROP10 across the actual format boundary, including lazy
/// frames, branch histories, snapshots and unchanged format-6 checksums.
#[test]
fn prop10_mixed_format_6_7_branches_rebuild_exactly() {
    use contextdb_core::Budget;
    use contextdb_testkit::{Shape, shape};
    let seeds: u64 = std::env::var("CONTEXTDB_P11_MIXED_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let (mut multi, mut snapshots, mut deferred) = (0, 0, 0);
    for seed in 0..seeds {
        let disk = SimDisk::new();
        let dir = Path::new(DIR);
        let generated = shape(
            if seed % 2 == 0 {
                Shape::Hub
            } else {
                Shape::Chain
            },
            12 + seed as usize % 12,
            seed,
        );
        let legacy_epochs = migrate::write_format6(&disk, dir, &generated.batches).unwrap();
        let legacy_file = dir.join("log").join(log::segment_name(Epoch(1)));
        let legacy_bytes = disk.read(&legacy_file).unwrap();
        let opts = OpenOptions {
            lazy: Some(Budget {
                units: 1 + seed % 4,
                chunk: 1 + seed as usize % 2,
            }),
            ..OpenOptions::default()
        };
        let mut store = Store::open(disk.clone(), dir, &opts).unwrap().0;
        let sums: Vec<_> = (1..=legacy_epochs)
            .map(|e| store.checksum_at(Epoch(e)).unwrap())
            .collect();
        let mut retract = Batch::new(vec![Op::RetractBase {
            rev: RevisionId(0).into(),
        }]);
        retract.client_txn_id = Some([seed as u8; 16]);
        let ack = store.commit(&retract).unwrap();
        deferred += usize::from(store.frontier_epoch().is_some());
        let mut g = Gen::new(seed ^ 0x6710);
        let steps = 20 + g.pick(30);
        let snap_at = g.pick(steps);
        for n in 0..steps {
            store.settle().unwrap();
            if n == snap_at && seed % 2 == 0 {
                store.snapshot().unwrap();
                snapshots += 1;
            }
            let b = g.step(store.kernel().unwrap());
            let b = with_blobs(&mut store, &b);
            let _ = store.commit(&b);
        }
        store.settle().unwrap();
        let (epoch, before) = (store.epoch(), branches(&store));
        multi += usize::from(before.len() > 1);
        assert_eq!(
            disk.read(&legacy_file).unwrap(),
            legacy_bytes,
            "legacy segment changed, seed {seed}"
        );
        drop(store);
        let mut reopened = Store::open(disk.clone(), dir, &opts).unwrap().0;
        assert_eq!(reopened.epoch(), epoch, "seed {seed}");
        assert_eq!(branches(&reopened), before, "seed {seed}");
        for (n, sum) in sums.iter().enumerate() {
            assert_eq!(reopened.checksum_at(Epoch(n as u64 + 1)).unwrap(), *sum);
        }
        assert_eq!(
            reopened.commit(&retract).unwrap(),
            ack,
            "original ack, seed {seed}"
        );
        assert_eq!(reopened.epoch(), epoch);
    }
    assert!(multi as u64 * 2 > seeds && snapshots > 0 && deferred > 0);
    eprintln!(
        "PROP10 mixed 6/7: {seeds} seeds, {multi} multi-branch, {snapshots} snapshots, {deferred} deferred commits"
    );
}
