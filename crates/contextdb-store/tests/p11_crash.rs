//! P11 G4: deferred writes, idle slices and settle-time projection failure.
//! CONTEXTDB_P11_CRASH_RUNS=1000 exercises each point under all four tails.
use contextdb_core::{Budget, Drain, Kernel};
use contextdb_model::*;
use contextdb_store::*;
use std::path::Path;

const N: u32 = 24;
const DIR: &str = "/p11-crash";
const FATES: [TailFate; 4] = [
    TailFate::Torn,
    TailFate::ZeroFill,
    TailFate::Garbage,
    TailFate::OutOfOrder,
];

#[derive(Clone, Copy, Debug)]
enum Point {
    PreAppend,
    PreSync,
    PostSync,
    DeferredAck,
    IdleSlice,
    ProjectionWrite,
}

fn open(disk: &SimDisk) -> Store<SimDisk> {
    Store::open(
        disk.clone(),
        Path::new(DIR),
        &OpenOptions {
            lazy: Some(Budget { units: 1, chunk: 1 }),
            ..OpenOptions::default()
        },
    )
    .unwrap()
    .0
}

fn history(content: ContentHash) -> (Batch, Batch) {
    let mut ops = Vec::new();
    for n in 0..N {
        ops.push(Op::CreateLogical {
            origin: Origin::Local,
            key: format!("r{n}"),
            kind: RecordKind::Fact,
            scope_lane: "repo".into(),
            content,
            adopt_as_base: n == 0,
        });
    }
    for n in 1..N {
        ops.push(Op::AddRule {
            conclusion: RevRef::New(n as u16),
            incidences: vec![(RevRef::New(0), EdgeKind::Pin)],
            enabled: true,
        });
    }
    let mut retract = Batch::new(vec![Op::RetractBase {
        rev: RevisionId(0).into(),
    }]);
    retract.client_txn_id = Some([2; 16]);
    (Batch::new(ops), retract)
}

#[test]
fn every_deferred_crash_point_recovers_a_durable_prefix_and_retry_is_once() {
    let runs = std::env::var("CONTEXTDB_P11_CRASH_RUNS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(8);
    let points = [
        Point::PreAppend,
        Point::PreSync,
        Point::PostSync,
        Point::DeferredAck,
        Point::IdleSlice,
        Point::ProjectionWrite,
    ];
    let mut cases = 0u64;
    for point in points {
        for seed in 0..runs {
            for fate in FATES {
                let disk = SimDisk::new();
                let mut store = open(&disk);
                let content = store.put_blob(b"durable hub payload").unwrap();
                let (init, retract) = history(content);
                store.commit(&init).unwrap();
                store.settle().unwrap();
                let mut eager = Kernel::default();
                eager.commit(&init).unwrap();
                let before = eager.branch(MAIN).unwrap().digest();
                eager.commit(&retract).unwrap();
                let after = eager.branch(MAIN).unwrap().digest();
                assert_ne!(before, after);

                match point {
                    Point::PreAppend => disk.fail_next("append"),
                    Point::PreSync => disk.fail_next("sync"),
                    Point::PostSync => store.crash_after_next_sync(),
                    _ => {}
                }
                let result = store.commit(&retract);
                let acked = !matches!(point, Point::PreAppend | Point::PreSync | Point::PostSync);
                if acked {
                    result.unwrap();
                    assert!(store.read_row(Epoch(2)).unwrap().settling);
                    assert_eq!(store.frontier_epoch(), Some(Epoch(2)));
                    match point {
                        Point::IdleSlice => {
                            store.drain(Drain::Units(1 + seed % 9)).unwrap();
                        }
                        Point::ProjectionWrite => {
                            store.fail_next_projection_write();
                            assert!(store.settle().is_err());
                            assert_eq!(store.frontier_epoch(), None);
                            assert_eq!(
                                store.kernel().unwrap().branch(MAIN).unwrap().digest(),
                                after
                            );
                        }
                        _ => {}
                    }
                } else {
                    assert_eq!(result, Err(StoreError::Poisoned), "{point:?}");
                    assert!(store.kernel().is_err(), "poisoned state must not be served");
                }
                drop(store);
                let durable = disk.crash(fate, seed);
                let mut recovered = open(&durable);
                let epoch = recovered.epoch();
                assert!(
                    (1..=2).contains(&epoch.0),
                    "{point:?} seed={seed} fate={fate:?}: {epoch:?}"
                );
                if acked || matches!(point, Point::PostSync) {
                    assert_eq!(epoch, Epoch(2), "synced frame must survive");
                }
                assert_eq!(recovered.frontier_epoch(), None, "rebuild is eager");
                assert_eq!(
                    recovered.kernel().unwrap().branch(MAIN).unwrap().digest(),
                    if epoch == Epoch(1) { before } else { after },
                    "{point:?} seed={seed} fate={fate:?}"
                );
                let retried = recovered.commit(&retract).unwrap();
                assert_eq!(retried.epoch, Epoch(2));
                recovered.settle().unwrap();
                assert_eq!(recovered.epoch(), Epoch(2));
                assert_eq!(
                    recovered.kernel().unwrap().branch(MAIN).unwrap().digest(),
                    after
                );
                let again = recovered.commit(&retract).unwrap();
                assert_eq!(again, retried, "retry preserves the original ack");
                assert_eq!(recovered.epoch(), Epoch(2));
                cases += 1;
            }
        }
    }
    eprintln!(
        "P11 G4: {} points, {runs} runs per point and tail, {cases} cases",
        points.len()
    );
}
