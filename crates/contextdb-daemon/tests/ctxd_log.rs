//! `ctxd`'s log: every line starts with a UTC time; a request over the slow
//! threshold gets one line naming its method and outcome, never its payload.
//! `CTXD_SLOW_MS=0` (debug builds only) makes every request slow.
use contextdb_model::*;
use contextdb_proto::client::Client;
use contextdb_proto::proto::*;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[test]
fn slow_request_logs_method_and_outcome_but_no_payload() {
    let dir = std::env::temp_dir().join(format!("ctxd-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let data = dir.join("db");
    let err = dir.join("stderr");
    let mut ctxd = Command::new(env!("CARGO_BIN_EXE_ctxd"))
        .arg(&data)
        .env("CTXD_SLOW_MS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&err).unwrap())
        .spawn()
        .unwrap();
    let mut stdout = Vec::new();
    for line in BufReader::new(ctxd.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        let done = line.ends_with("admin.sock");
        stdout.push(line);
        if done {
            break;
        }
    }
    let (_, admin) = stdout.last().unwrap().split_once(" listening ").unwrap();
    let mut c = Client::connect(&PathBuf::from(admin)).unwrap();
    let (key, body) = ("secret-key-9c1e", "secret body 7f3a");
    let r = c
        .call(&Request::Raw {
            blobs: vec![body.as_bytes().to_vec()],
            batch: Batch::new(vec![Op::CreateLogical {
                origin: Default::default(),
                key: key.into(),
                kind: RecordKind::Fact,
                scope_lane: "repo".into(),
                content: *blake3::hash(body.as_bytes()).as_bytes(),
                adopt_as_base: true,
            }]),
        })
        .unwrap();
    assert!(matches!(r.response, Response::Committed { .. }), "{r:?}");
    c.call(&Request::Shutdown).unwrap();
    assert!(ctxd.wait().unwrap().success());

    let log = std::fs::read_to_string(&err).unwrap();
    let lines: Vec<&str> = log
        .lines()
        .chain(stdout.iter().map(String::as_str))
        .collect();
    for l in &lines {
        let b = l.as_bytes();
        assert!(
            b.len() > 25 && b[4] == b'-' && b[10] == b'T' && b[19] == b'.' && b[23] == b'Z',
            "no timestamp: {l}"
        );
        assert!(!l.contains(key) && !l.contains(body), "payload logged: {l}");
    }
    let raw: Vec<_> = lines
        .iter()
        .filter(|l| l.contains(" request Raw "))
        .collect();
    assert_eq!(raw.len(), 1, "{log}");
    assert!(raw[0].contains(" outcome=ok ms="), "{}", raw[0]);
    assert!(lines.iter().any(|l| l.contains(&format!(
        " ctxd: start version={} pid={}",
        env!("CARGO_PKG_VERSION"),
        ctxd.id()
    ))));
    assert!(
        lines
            .iter()
            .any(|l| l.contains(" request Shutdown outcome=ok"))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.ends_with(" ctxd: stop reason=shutdown-request"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}
