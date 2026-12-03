//! Pull scheduling at a zero deadline and at queue overload is observable
//! independently of the actor's opportunistic idle drain.
use super::*;
use contextdb_store::{OpenOptions, SimDisk, Store};
use std::{cell::Cell, path::Path};

fn fixture() -> (
    Service<SimDisk>,
    ActorHandle<SimDisk>,
    mpsc::Receiver<Message>,
) {
    let disk = SimDisk::new();
    let dir = Path::new("/pull-policy");
    let store = Store::open(disk.clone(), dir, &OpenOptions::default())
        .unwrap()
        .0;
    let (log, events, _) = SessionLog::open(disk, dir, false, 1 << 20).unwrap();
    let actor = crate::actor::spawn(store).unwrap();
    let mut service = Service::new(actor.clone(), log, events).unwrap();
    service.stop_indexer();
    let (mailbox, rx) = actor.with_test_mailbox(1);
    service.actor = mailbox;
    (service, actor, rx)
}

#[test]
fn zero_wait_still_schedules_one_pull_without_waiting() {
    let (service, actor, rx) = fixture();
    let snap = service.actor.snapshot();
    let epoch = snap.epoch;
    let reads = Cell::new(0);
    let (_, answer) = service.pulled(snap, Duration::ZERO, |_| {
        reads.set(reads.get() + 1);
        (
            "fallback",
            Some(Need {
                epoch,
                through: Some(7),
            }),
        )
    });
    assert_eq!(answer, "fallback");
    assert_eq!(reads.get(), 1);
    assert!(
        matches!(rx.try_recv(), Ok(Message::Settle { epoch: e, through: Some(7) }) if e == epoch)
    );
    assert!(rx.try_recv().is_err());
    drop(service);
    let (tx, rx) = mpsc::channel();
    actor.submit(Message::Shutdown { reply: tx }).unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn full_queue_returns_the_read_fallback_without_spinning_to_its_deadline() {
    let (service, actor, _rx) = fixture();
    let snap = service.actor.snapshot();
    let epoch = snap.epoch;
    service
        .actor
        .submit(Message::Settle {
            epoch,
            through: None,
        })
        .unwrap();
    let reads = Cell::new(0);
    let started = Instant::now();
    let (_, answer) = service.pulled(snap, Duration::from_secs(1), |_| {
        reads.set(reads.get() + 1);
        (
            "fallback",
            Some(Need {
                epoch,
                through: None,
            }),
        )
    });
    assert_eq!(answer, "fallback");
    assert_eq!(
        reads.get(),
        2,
        "one attempted pull, then a refreshed fallback"
    );
    assert!(started.elapsed() < Duration::from_millis(500));
    drop(service);
    let (tx, rx) = mpsc::channel();
    actor.submit(Message::Shutdown { reply: tx }).unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn an_explicit_certificate_pulls_its_heads_without_a_session_ledger() {
    use contextdb_core::{Budget, IssueRequest, Kernel};
    use contextdb_testkit::{Shape, shape};
    let (mut service, actor, rx) = fixture();
    let mut kernel = Kernel::default();
    for batch in shape(Shape::Hub, 24, 42).batches {
        kernel.commit(&batch).unwrap();
    }
    let db = kernel.branch(MAIN).unwrap();
    let rev = RevisionId(23);
    let logical = db.revision_logical(rev).unwrap();
    let cert = db
        .db()
        .issue_certificate(
            &IssueRequest {
                session_id: [8; 16],
                principal: PrincipalId::STORE_OWNER,
                branch: MAIN,
                log_checksum: [0; 32],
                code_commit: String::new(),
                strict_no_aba: false,
            },
            &[CertItem {
                logical,
                rev,
                required: true,
                via: Via::Head,
                since_epoch: kernel.epoch(),
            }],
            &BTreeMap::new(),
        )
        .unwrap();
    let cert_id = cert.cert_id;
    kernel
        .commit_detailed_lazy(
            &Batch::new(vec![Op::RetractBase {
                rev: RevisionId(0).into(),
            }]),
            &AllPresent,
            Some(Budget { units: 1, chunk: 1 }),
        )
        .unwrap();
    let view = kernel.branch(MAIN).unwrap();
    assert!(!view.settled(rev));
    let rank = view.rank(rev).unwrap();
    service.actor = service.actor.with_test_snapshot(kernel);
    let mut session = Session::new(
        PrincipalId::STORE_OWNER,
        String::new(),
        String::new(),
        Epoch(0),
        MAIN,
    );
    session.certs.push(cert);
    let bound = ([8; 16], Arc::new(Mutex::new(session)), None, false);
    let snap = service.actor.snapshot();
    let epoch = snap.epoch;
    service.settle_session(snap, &bound, Some(cert_id), Duration::ZERO);
    assert!(
        matches!(rx.try_recv(), Ok(Message::Settle { epoch: e, through: Some(k) }) if e == epoch && k == rank)
    );
    drop(service);
    let (tx, rx) = mpsc::channel();
    actor.submit(Message::Shutdown { reply: tx }).unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
}
