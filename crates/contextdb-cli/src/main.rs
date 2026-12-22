//! `ctx`: operator commands over a durable store (SPEC §5 P2, ADR 0006) and,
//! with a running `ctxd`, admin commands over its socket (ADR 0008 §8.3).
mod access;
mod anchors;
mod daemon;
mod g6;
mod gc;
mod githooks;
mod p4;
mod setup;
mod shred;
mod team;
mod ui;

use contextdb_model::*;
use contextdb_store::{OpenOptions, ProjectionFile, StdDisk, Store, doctor, migrate};
use std::{path::Path, process::ExitCode};

const HELP: &str = "ContextDB CLI

Usage (offline; refused while ctxd runs):
  ctx replay <dir>                     open the store, replay, print the open report
  ctx doctor <dir> [--rebuild]         verify chain, replay, full oracle check, blobs;
                                       --rebuild discards and rebuilds projections
  ctx doctor <dir> --fix-modes          private modes, no ACLs in the data directory
                                       (multi-user mode; safe while ctxd runs)
  ctx doctor <dir> --truncate-before <epoch> [--yes] [--force]
                                       repair a broken chain: drop frames from <epoch>;
                                       without --yes only prints what would be lost;
                                       below the payload GC cutoff it needs --force
  ctx snapshot <dir>                   write an input-layer snapshot
  ctx migrate <dir>                    migrate an older op_log format (keeps a backup)
  ctx export <dir>                     print the op_log as EventLog JSONL (v0 lines unless a batch needs v1)
  ctx gc <dir> --compact               reclaim the disk space of collected and shredded
                                       payloads (pack segments, GC ledger, stale snapshots)

Usage (via a running ctxd, admin socket):
  ctx status <dir> [--branch B]        epoch, logicals, revisions, sessions
                                       (--branch on status, why, why-not, impact,
                                       diff and validate reads that branch)
  ctx why <dir> <key[@rev]>            base, active rules, premises
  ctx why-not <dir> <key[@rev]>        failing incidences per rule
  ctx impact <dir> <key[@rev]>         dependents (reachable impact)
  ctx diff <dir> <from> <to>           status changes between epochs
  ctx validate <dir> <key@rev> verified|rejected [--label L] [--rationale T]
               [--evidence key@rev]... [--from-review ID] [--yes]
                                       controlled validation of Sem rules (shows the
                                       vectors, records exactly what was shown)
  ctx shutdown <dir>                   stop ctxd
  ctx branch create <dir> <name> [--from B] | list <dir> | archive <dir> <name>
                                       branches (sessions bind to the branch named
                                       like their git branch)
  ctx merge <dir> <source> [--into B] [--no-require-certified] [--certify K ...]
                                       merge a branch (default into main)
  ctx conflicts list <dir> [--state open|review|candidates|all] [--branch B]
  ctx conflicts open <dir> <key@rev> [<key@rev>] --reason R [--branch B]
               [--from-candidate ID | --from-review ID]
  ctx conflicts resolve <dir> <artifact>... [--note T] [--branch B]
                                       contradictions and validator reviews (SD20)
  ctx changes <dir> [--since E] [--branch B] [--scope S] [--max N] [--follow]
                                       status changes per epoch (P7); --follow waits
                                       for new epochs and keeps printing
  ctx gc <dir> [--apply] [--keep-epochs N]
                                       payload GC: report what would be collected (dry
                                       run), or collect it with --apply; keeps what the
                                       last N epochs named (default [gc] keep_epochs)
  ctx g6 checkpoint <dir> [--out FILE] [--live-pos SCOPE=HEX]...
                                       P11 G6: after a full settle, the epoch, op_log
                                       checksum, branch digests and the verdict of every
                                       certificate ctxd holds, saved as JSON
  ctx g6 verify <dir> <checkpoint.json> [--work DIR]
                                       replay the checkpoint's op_log prefix eagerly in an
                                       isolated copy and compare every field (read-only
                                       on <dir>; safe while ctxd runs); exit 1 on a
                                       mismatch or error
  ctx reindex <dir> [--fts|--vectors|--all]
                                       rebuild a retrieval projection in the background
  ctx mirror export <dir> [--branch B] [--project <repo>] [--force] [--adopt]
                    [--readable-ok] [--rebuild]
                                       render the branch into refs/contextdb/b<id> of the
                                       project repository (never pushed; never read back);
                                       multi-user stores export only egress lanes every
                                       principal reads, into a .git others cannot read
                                       unless --readable-ok; --rebuild replaces the ref's
                                       history with one fresh commit and deletes every
                                       backup ref (after a shred: MirrorStale PayloadGone)
  ctx mirror proposals <dir> [--branch B] [--project <repo>]
                                       hand edits of the mirror as supersede proposals
  ctx mirror status <dir> [--project <repo>] | prune <dir> --older-than <days>d
                                       mirror refs, cached tips and backup refs; prune
                                       deletes backup refs older than <days>
  ctx validators status|reload|check <dir> | retry <dir> <job-key>|--failed
                                       P7 validator jobs (<dir>/validators.toml;
                                       check runs each validator on a probe task)

Code anchors (P5a/P5b; <repo> is the repository's worktree root):
  ctx anchors add <dir> <repo> <path>[#<symbol>]...
                                       register files or symbols as code anchors
  ctx anchors scan|watch|status <dir> <repo>
                                       observe registered files (once, continuously)
                                       or show their state
  ctx anchors hooks <dir> <repo> install [--pre-push] | uninstall
                                       git hooks: scan after commit, checkout and
                                       merge; --pre-push also gates pushes
  ctx anchors symbols <repo> <path>    list a file's symbols and their keys
  ctx anchors migrate <dir> <repo>     after a normaliser upgrade
  ctx anchors repair-announce <dir>    after fixing what made an announce fail

Hooks and gating (P4, ADR 0010):
  ctx check <dir> (--session HEX | --harness H --key K) [--agent A] [--strict]
            [--action-tool T --action-path P ...] [--dry-run] [--fail-on-warn]
                                       verdict and gate decision; exit 0 allow
                                       (warn too unless --fail-on-warn), 1 deny,
                                       2 error, 3 daemon unavailable
  ctx check <dir> --all                exit 1 if any head is STALE or CONFLICTED
  ctx policy show|apply <dir> [--file .contextdb/policy.toml]
                                       commit a policy (admin; kernel-enforced)
  ctx access apply <dir> [--file .contextdb/access.toml]
                                       commit the access document (admin, P9)
  ctx access show <dir>                the committed document and principal ids
  ctx shred <dir> <key>[@rev] [--with-reviews] [--yes]
                                       list, then (with --yes) shred a payload and every
                                       revision sharing it; prints what a shred cannot reach
  ctx access check <dir> <principal> <key> [--branch B]
                                       Authorized for one record, and the step
  ctx gating apply <dir> [--file .contextdb/gating.toml]
                                       compile gating for the hooks
  ctx hooks install|uninstall --harness claude|codex|opencode|agy [--project ROOT]
            [--dir DATA] [--ctx-hook PATH] [--mcp-name NAME]
  ctx hooks flush <dir>                deliver every pending outbox fact now
  ctx gate-report P4 <dir> [--out FILE]
                                       dogfood numbers (false-deny, coverage, ...)
  ctx dogfood review <dir>             label warn/deny decisions and sampled allows
Setup (one repository; binaries installed together, scripts/install.sh):
  ctx setup [--project ROOT] [--dir DATA] [--harness claude|codex|opencode|agy|both|all] [--no-start]
                                       data dir, ctxd, project MCP config, hooks
  ctx service install|uninstall|restart|status <dir> [--no-load] [--multi-user]
                                       launchd (macOS) / systemd --user service
                                       keeping ctxd running; --multi-user (install)
                                       runs `ctxd --multi-user`, so the access
                                       document may map other OS users
Viewer:
  ctx ui <dir> [--port N]              read-only context graph in the browser
                                       (127.0.0.1 only, default port 7787)
  ctx --help | --version

Specification: SPEC.md; durability: docs/adr/0006-p2-durable-log.md";

/// Operator commands never create a store: a mistyped path is an error.
fn options(dir: &Path) -> OpenOptions {
    OpenOptions {
        projections: ProjectionFile::Path(dir.join(contextdb_store::PROJECTIONS_FILE)),
        create: false,
        ..OpenOptions::default()
    }
}
fn hex(id: &[u8]) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}
fn open(dir: &Path) -> Result<Store<StdDisk>, String> {
    open_with(dir, &options(dir))
}
/// A store error for the user; a mid-migration store says what to run
/// (ADR 0017 §10).
fn store_err(what: &str, e: &contextdb_store::StoreError) -> String {
    match e {
        contextdb_store::StoreError::MigrationIncomplete { step } => format!(
            "{what}: MigrationIncomplete {{ step: {step} }}: the migration to format 5 did not \
             complete; run `ctx migrate <dir>` again"
        ),
        e => format!("{what}: {e:?}"),
    }
}
fn open_with(dir: &Path, options: &OpenOptions) -> Result<Store<StdDisk>, String> {
    let (store, report) =
        Store::open(StdDisk::default(), dir, options).map_err(|e| store_err("open", &e))?;
    println!(
        "epoch={} replayed={} snapshot={:?} projection_watermark={} self_checked={}",
        store.epoch().0,
        report.replayed,
        report.snapshot_epoch.map(|e| e.0),
        report.projection_watermark.0,
        report.self_checked
    );
    if let Some(t) = &report.truncated_tail {
        println!(
            "TRUNCATED TAIL after epoch {}: {} bytes ({:?})",
            t.after_epoch.0, t.bytes, t.reason
        );
    }
    if let Some(seg) = &report.removed_segment {
        println!("removed empty tail segment {}", seg.display());
    }
    for s in &report.rejected_snapshots {
        println!("ignored snapshot {s}");
    }
    Ok(store)
}
fn open_quiet(dir: &Path) -> Result<Store<StdDisk>, String> {
    Store::open(StdDisk::default(), dir, &options(dir))
        .map(|(store, _)| store)
        .map_err(|e| store_err("open", &e))
}
fn doctor(dir: &Path, rebuild: bool) -> Result<(), String> {
    // Projections are rebuildable: --rebuild clears them under the store lock.
    let mut store = open_with(
        dir,
        &OpenOptions {
            rebuild_projections: rebuild,
            ..options(dir)
        },
    )?;
    let mark = store
        .catch_up_projections()
        .map_err(|e| format!("projections: {e:?}"))?;
    println!("projections complete through epoch {}", mark.0);
    // Every branch (ADR 0013): each database is checked under its own ids.
    let kernel = store.kernel().map_err(|e| format!("{e:?}"))?;
    let mut contents = std::collections::BTreeSet::new();
    let mut revisions = 0;
    for info in kernel.branches() {
        let db = kernel.branch(info.id).expect("listed").db();
        let inputs = db.inputs();
        if DerivedView::derived(db) != &contextdb_oracle::jacobi(&inputs) {
            return Err(format!(
                "{}: derived state differs from the oracle",
                info.name
            ));
        }
        revisions += inputs.revisions.len();
        contents.extend(inputs.revisions.iter().map(|r| r.content));
    }
    println!(
        "oracle check: derived state == jacobi(inputs) on {} branches ({revisions} revisions)",
        kernel.branches().count()
    );
    // A collected payload is harmless unless a head reads it (ADR 0019
    // §5.4, §5.7).
    let mut heads: std::collections::BTreeMap<ContentHash, Vec<String>> = Default::default();
    for info in kernel.branches() {
        let v = kernel.branch(info.id).expect("listed");
        for l in v.logicals() {
            if let (Some(h), Some((key, _, _))) = (v.head(l), v.logical_info(l))
                && let Ok(c) = v.revision_content(h)
            {
                heads
                    .entry(c)
                    .or_default()
                    .push(format!("{key}@{} on {}", h.0, info.name));
            }
        }
    }
    use contextdb_store::{Payload, Unavailable};
    let mut by_reason: std::collections::BTreeMap<String, usize> = Default::default();
    let mut problems = 0;
    for content in &contents {
        let Payload::Unavailable(why) = store.get_blob(content).map_err(|e| format!("{e:?}"))?
        else {
            continue;
        };
        *by_reason.entry(format!("{why:?}")).or_default() += 1;
        match why {
            Unavailable::Collected => {
                for head in heads.get(content).into_iter().flatten() {
                    println!("problem: head {head} reads Collected ({})", hex(content));
                    problems += 1;
                }
            }
            Unavailable::Shredded => println!("payload {why:?} ({})", hex(content)),
            Unavailable::Missing | Unavailable::Corrupt => {
                println!("payload {why:?} ({})", hex(content));
                problems += 1;
            }
        }
    }
    let unavailable: usize = by_reason.values().sum();
    let reasons: Vec<String> = (by_reason.iter())
        .map(|(w, n)| format!("{w} {n}"))
        .collect();
    println!(
        "payloads: {unavailable} unavailable{}; {problems} problem(s)",
        match reasons.is_empty() {
            true => String::new(),
            false => format!(" ({})", reasons.join(", ")),
        }
    );
    Ok(())
}
fn truncate(dir: &Path, epoch: u64, yes: bool, force: bool) -> Result<(), String> {
    let disk = StdDisk::default();
    let plan = doctor::plan_truncate_before(&disk, dir, Epoch(epoch))
        .map_err(|e| store_err("plan", &e))?;
    println!("new tail: epoch {}", plan.keep_through.0);
    println!(
        "ACKED DATA LOSS: {} readable epochs {:?}{}",
        plan.dropped_epochs.len(),
        plan.dropped_epochs.iter().map(|e| e.0).collect::<Vec<_>>(),
        if plan.unreadable_tail {
            " plus unreadable bytes that may hold more acked epochs"
        } else {
            ""
        }
    );
    for id in &plan.dropped_txn_ids {
        println!("client_txn_id {} becomes NotCommitted", hex(id));
    }
    if let Some(cutoff) = plan.collected_cutoff {
        println!(
            "BELOW THE GC CUTOFF: payload GC collected with cutoff epoch {}; at the new tail a \
             collected payload may have been live (needs --force)",
            cutoff.0
        );
    }
    if !yes {
        println!("dry run: re-run with --yes to truncate");
        return Ok(());
    }
    // Projections above the new tail no longer name the log; open clears them.
    doctor::truncate_before_with(&disk, dir, &plan, force).map_err(|e| match e {
        contextdb_store::StoreError::TruncationBelowCollected { cutoff } => format!(
            "truncate: refused below the GC cutoff epoch {}: re-run with --force to truncate \
             anyway",
            cutoff.0
        ),
        e => store_err("truncate", &e),
    })?;
    println!("truncated");
    Ok(())
}
fn run(args: &[String]) -> Result<u8, String> {
    let dir = |n: usize| args.get(n).map(Path::new).ok_or("missing <dir>");
    match args.first().map(String::as_str) {
        Some("check") if args.iter().any(|a| a == "--range") => anchors::range(dir(1)?, &args[2..]),
        Some("check") => p4::check(dir(1)?, &args[2..]),
        Some("anchors") => anchors::run(&args[1..]),
        Some("anchors-pre-push") => anchors::pre_push(dir(1)?, dir(2)?),
        Some("policy") => {
            let sub = args.get(1).cloned().unwrap_or_default();
            let mut rest = vec![sub];
            rest.extend(args.iter().skip(3).cloned());
            p4::policy(dir(2)?, &rest)
        }
        Some("access") => {
            let sub = args.get(1).cloned().unwrap_or_default();
            let mut rest = vec![sub];
            rest.extend(args.iter().skip(3).cloned());
            access::run(dir(2)?, &rest)
        }
        Some("shred") => shred::run(dir(1)?, &args[2..]),
        Some("gc") => gc::run(dir(1)?, &args[2..]),
        Some("g6") => g6::run(&args[1..]),
        Some("git-hook") => githooks::run(&args[1..]),
        Some("team") => {
            let sub = args.get(1).cloned().unwrap_or_default();
            let mut rest = vec![sub];
            rest.extend(args.iter().skip(3).cloned());
            team::run(dir(2)?, &rest)
        }
        Some("gating") => {
            let sub = args.get(1).cloned().unwrap_or_default();
            let mut rest = vec![sub];
            rest.extend(args.iter().skip(3).cloned());
            p4::gating(dir(2)?, &rest)
        }
        Some("hooks") => p4::hooks(&args[1..]),
        Some("setup") => setup::setup(&args[1..]),
        Some("service") => setup::service(&args[1..]),
        Some("ui") => ui::run(&args[1..]),
        Some("gate-report") => p4::gate_report(&args[1..]),
        Some("dogfood") => p4::dogfood(&args[1..]),
        Some("branch") => {
            let sub = args.get(1).cloned().unwrap_or_default();
            daemon::branch(&sub, dir(2)?, &args[3.min(args.len())..]).map(|()| 0)
        }
        Some("merge") => daemon::merge(dir(1)?, &args[2.min(args.len())..]).map(|()| 0),
        Some("conflicts") => {
            let sub = args.get(1).cloned().unwrap_or_default();
            daemon::conflicts(&sub, dir(2)?, &args[3.min(args.len())..]).map(|()| 0)
        }
        Some("changes") => daemon::changes(dir(1)?, &args[2.min(args.len())..]).map(|()| 0),
        Some("reindex") => daemon::reindex(dir(1)?, &args[2.min(args.len())..]).map(|()| 0),
        Some("mirror") => {
            let sub = args.get(1).cloned().unwrap_or_default();
            daemon::mirror(&sub, dir(2)?, &args[3.min(args.len())..]).map(|()| 0)
        }
        Some("validators") => {
            let sub = args.get(1).cloned().unwrap_or_default();
            daemon::validators(&sub, dir(2)?, &args[3.min(args.len())..]).map(|()| 0)
        }
        _ => run_p3(args).map(|()| 0),
    }
}
fn run_p3(args: &[String]) -> Result<(), String> {
    let dir = |n: usize| args.get(n).map(Path::new).ok_or("missing <dir>");
    match args.first().map(String::as_str) {
        Some(
            cmd @ ("status" | "why" | "why-not" | "impact" | "diff" | "validate" | "shutdown"),
        ) => daemon::run(cmd, dir(1)?, &args[2..]),
        Some("replay") => open(dir(1)?).map(|_| ()),
        Some("snapshot") => {
            let mut store = open(dir(1)?)?;
            let e = store.snapshot().map_err(|e| format!("snapshot: {e:?}"))?;
            println!("snapshot at epoch {}", e.0);
            Ok(())
        }
        Some("export") => {
            let store = open_quiet(dir(1)?)?;
            let mut log = EventLog::default();
            for e in 1..=store.epoch().0 {
                let row = store
                    .read_row(Epoch(e))
                    .map_err(|e| format!("read: {e:?}"))?;
                // EventLog keeps its import limits (ADR 0006 review R4).
                let batch = Batch::from_bytes(&row.batch_blob).map_err(|_| {
                    format!("ExportLimit {{ epoch: {e} }}: batch exceeds EventLog limits")
                })?;
                log.batches.push(batch);
            }
            print!("{}", log.to_jsonl());
            Ok(())
        }
        Some("migrate") => {
            let d = dir(1)?;
            let r = migrate::migrate_with(
                &StdDisk::default(),
                d,
                &PrivateModes,
                &contextdb_store::migrate5::Faults::default(),
            )
            .map_err(|e| store_err("migrate", &e))?;
            match &r.encryption {
                None if r.from == r.to => {
                    println!("already at format {}; nothing changed", r.to)
                }
                // Format 5 → 6 rewrites only the log (ADR 0018 §12).
                None => println!(
                    "migrated format {} -> {} ({} frames); backup {}",
                    r.from, r.to, r.frames, r.backup
                ),
                Some(enc) => {
                    println!(
                        "migrated format {} -> {} ({} frames); backup {}",
                        r.from, r.to, r.frames, r.backup
                    );
                    println!(
                        "re-encrypted {} records from {} pack segments and {} loose blobs \
                         ({} shredded dropped); rebuilt {}",
                        enc.records,
                        enc.segments,
                        enc.loose,
                        enc.dropped_shredded,
                        if enc.projections.is_empty() {
                            "no projection".to_owned()
                        } else {
                            enc.projections.join(", ")
                        }
                    );
                    if enc.missing > 0 {
                        println!(
                            "warning: {} payloads the log references were already missing",
                            enc.missing
                        );
                    }
                }
            }
            if !r.changed.is_empty() {
                let epochs: Vec<String> = r.changed.iter().map(|e| e.0.to_string()).collect();
                println!(
                    "{} results changed under the new kernel (originally acked results kept): epochs {}",
                    r.changed.len(),
                    epochs.join(", ")
                );
            }
            Ok(())
        }
        Some("doctor") => {
            let d = dir(1)?;
            match args.get(2).map(String::as_str) {
                None => doctor(d, false),
                Some("--rebuild") => doctor(d, true),
                Some("--fix-modes") => fix_modes(d),
                Some("--truncate-before") => {
                    let epoch = args
                        .get(3)
                        .and_then(|e| e.parse().ok())
                        .ok_or("missing <epoch>")?;
                    let opts = &args[4.min(args.len())..];
                    if let Some(o) = opts
                        .iter()
                        .find(|o| !["--yes", "--force"].contains(&o.as_str()))
                    {
                        return Err(format!("unknown doctor option {o}"));
                    }
                    let has = |o: &str| opts.iter().any(|a| a == o);
                    truncate(d, epoch, has("--yes"), has("--force"))
                }
                Some(other) => Err(format!("unknown doctor option {other}")),
            }
        }
        Some(other) => Err(format!("unknown command {other}; see ctx --help")),
        None => Err("no command".into()),
    }
}
/// `ctx doctor <dir> --fix-modes` (ADR 0017 §3.2): private modes and no ACL
/// on every entry of the data directory. Safe while ctxd runs; it never
/// changes an owner, so foreign-owned entries are only reported.
/// Step 5 of the format-5 migration (ADR 0017 §3.2): private modes, no
/// ACLs, every entry owned by the store owner.
struct PrivateModes;
impl contextdb_store::migrate5::Modes for PrivateModes {
    fn apply(&self, dir: &Path) -> Result<(), String> {
        use contextdb_proto::fsguard;
        let d = dir.canonicalize().map_err(|e| e.to_string())?;
        fsguard::fix_modes(&d, fsguard::current_uid())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    fn check(&self, dir: &Path) -> Result<(), String> {
        use contextdb_proto::fsguard;
        let d = dir.canonicalize().map_err(|e| e.to_string())?;
        match fsguard::walk(&d, fsguard::current_uid(), 1).first() {
            Some(v) => Err(v.to_string()),
            None => Ok(()),
        }
    }
}
fn fix_modes(d: &Path) -> Result<(), String> {
    use contextdb_proto::fsguard;
    let d = d
        .canonicalize()
        .map_err(|e| format!("{}: {e}", d.display()))?;
    let (fixed, left) =
        fsguard::fix_modes(&d, fsguard::current_uid()).map_err(|e| e.to_string())?;
    println!("fixed {fixed} entries");
    if let Err(v) = fsguard::check_ancestors(&d, fsguard::current_uid()) {
        println!("ancestor: {v}");
    }
    if left.is_empty() {
        return Ok(());
    }
    for v in &left {
        println!("{v}");
    }
    Err(format!(
        "{} entries need the store owner's attention",
        left.len()
    ))
}
fn main() -> ExitCode {
    contextdb_proto::fsguard::private_umask();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("--help") | Some("-h") => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Some("--version") | Some("-V") => {
            println!("ctx {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("ctx: {e}");
            ExitCode::from(p4::EXIT_ERROR)
        }
    }
}
