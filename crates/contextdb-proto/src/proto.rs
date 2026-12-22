//! IPC protocol (ADR 0008 §5, ADR 0010 §4): length-prefixed, versioned frames
//! whose body is the Wire encoding of a `Request` or an `Envelope`. Requests
//! carry no channel or principal: identity comes from the socket and peer
//! credentials. Version 2 (P4) binds session-scoped requests through
//! [`Binding`] and adds the hook requests.
use contextdb_core::{EpochDiff, Impact, Proof};
use contextdb_model::*;
use std::io::{self, Read, Write};

/// 7 (P9, ADR 0017 §10): addressed handoffs, `dropped_unauthorized`.
/// 8 (P10): team sync, proposals and team lines. 9 (P11, ADR 0019 §4):
/// `settling` on commit responses and `TxnStatus`.
pub const PROTOCOL_VERSION: u16 = 9;
pub const MAX_FRAME: u32 = 16 << 20;
/// The line a commit tool shows for a `settling` ack (ADR 0019 §3.9).
pub fn settling_note(epoch: Epoch) -> String {
    format!(
        "status changes settling (epoch {}); see ctx_changes",
        epoch.0
    )
}
const KIND_REQUEST: u16 = 1;
const KIND_RESPONSE: u16 = 2;

pub type SessionId = [u8; 16];

macro_rules! wire_struct {
    ($name:ident { $($field:ident),* $(,)? }) => {
        impl Wire for $name {
            fn encode(&self, o: &mut Vec<u8>) {
                $(self.$field.encode(o);)*
            }
            fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
                Ok(Self { $($field: Wire::decode(i)?,)* })
            }
        }
    };
}

/// Which session and agent a session-scoped request acts for (ADR 0010 §2).
/// `agent` is None for the root agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binding {
    /// An explicit session (P3 clients, hooks after `SessionAttach`).
    Session {
        session: SessionId,
        agent: Option<String>,
    },
    /// A harness session key, attached on first use (Codex MCP `_meta`).
    Key {
        harness: String,
        harness_session: String,
        agent: Option<String>,
    },
    /// A tool-call id claimed by the PreToolUse hook (Claude Code MCP).
    Call { id: String },
}
impl Binding {
    pub fn root(session: SessionId) -> Self {
        Self::Session {
            session,
            agent: None,
        }
    }
}
/// One `context_update` line (ADR 0010 §4.4): a read whose head or status
/// changed since it was last reported to this agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateItem {
    pub logical: LogicalId,
    pub key: String,
    pub cert_rev: RevisionId,
    pub current: Option<RevisionId>,
    pub summary: Summary,
}
/// A read in the checked agent's view that is no longer certified at its
/// head, with the agent whose read put it there (ADR 0010 §6.1 reasons).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedRead {
    pub key: String,
    pub agent: Option<String>,
    pub read: RevisionId,
    pub current: Option<RevisionId>,
    pub summary: Summary,
}
/// One report input (ADR 0010 §10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TelemetryEntry {
    Gate {
        session: SessionId,
        agent: Option<String>,
        action: Action,
        mode: GateMode,
        verdict: String,
        decision: Decision,
        available: bool,
        harness_version: String,
        epoch: Epoch,
        /// Wall-clock seconds (the dogfood period, ADR 0010 §10).
        at: u64,
    },
    Write {
        session: SessionId,
        agent: Option<String>,
        with_deps: bool,
        epoch: Epoch,
    },
    Drift {
        session: SessionId,
        agent: Option<String>,
        report: DriftReport,
    },
    Skip {
        stream: [u8; 16],
        from: u64,
        to: u64,
    },
    Unclaimed {
        epoch: Epoch,
    },
}

/// What a read or a dep refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `<12 hex of cert_id>.<index>` from a certificate of this session.
    Handle(String),
    /// Explicit `logical@rev`.
    Pinned { logical: LogicalId, rev: RevisionId },
    /// A logical's current head.
    Logical(LogicalId),
    /// A logical's current head, by key.
    Key(String),
    /// Explicit `key@rev` (the MCP spelling of `logical@rev`).
    KeyRev { key: String, rev: RevisionId },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Certified,
    Advisory,
}
/// The health of one retrieval projection (ADR 0016 §2.2). Lag only ever
/// misses records: status always comes from the snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexState {
    Ready {
        watermark: Epoch,
    },
    Lagging {
        watermark: Epoch,
        head_epoch: Epoch,
    },
    Rebuilding {
        done: u64,
        total: u64,
    },
    /// The last update failed; it is retried.
    Failed {
        error: String,
    },
    /// No embedder configured (vectors).
    Disabled,
}
impl Wire for IndexState {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Ready { watermark } => {
                0u8.encode(o);
                watermark.encode(o);
            }
            Self::Lagging {
                watermark,
                head_epoch,
            } => {
                1u8.encode(o);
                watermark.encode(o);
                head_epoch.encode(o);
            }
            Self::Rebuilding { done, total } => {
                2u8.encode(o);
                done.encode(o);
                total.encode(o);
            }
            Self::Failed { error } => {
                3u8.encode(o);
                error.encode(o);
            }
            Self::Disabled => 4u8.encode(o),
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Ready {
                watermark: Wire::decode(i)?,
            },
            1 => Self::Lagging {
                watermark: Wire::decode(i)?,
                head_epoch: Wire::decode(i)?,
            },
            2 => Self::Rebuilding {
                done: Wire::decode(i)?,
                total: Wire::decode(i)?,
            },
            3 => Self::Failed {
                error: Wire::decode(i)?,
            },
            4 => Self::Disabled,
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
/// Both retrieval projections' health (ADR 0016 §2.2, T94).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexReport {
    pub fts: IndexState,
    pub vectors: IndexState,
}
wire_struct!(IndexReport { fts, vectors });
/// A recall's structured scope beyond the lane (ADR 0016 §3.1): an empty
/// `kinds` admits every kind; `dir` is a path prefix that must cover one of
/// the revision's anchors or one of the logical's `dirs` entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecallOpts {
    pub kinds: Vec<RecordKind>,
    pub dir: Option<String>,
    /// The highest level to render (ADR 0016 §5.2); `outline` when only a
    /// budget is given.
    pub level: Option<levels::Level>,
    /// Pack within this many estimated tokens (`bytes/4`, §5.1).
    pub budget_tokens: Option<u32>,
}
wire_struct!(RecallOpts {
    kinds,
    dir,
    level,
    budget_tokens
});
/// `ctx mirror` (admin, ADR 0016 §8). `project` is the git work tree whose
/// `refs/contextdb/*` the mirror writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MirrorAction {
    /// Export the branch (default `main`). `force` moves a modified ref
    /// after backing it up; `adopt` accepts an unknown tip that validates.
    /// `readable_ok` lets a multi-user store export into a repository whose
    /// `.git` directory others can read (ADR 0017 §7). `rebuild` replaces
    /// the ref with a fresh one-commit history and deletes every backup ref
    /// (ADR 0017 §8.4 item 5).
    Export {
        branch: Option<String>,
        project: String,
        force: bool,
        adopt: bool,
        readable_ok: bool,
        rebuild: bool,
    },
    /// List hand edits of the branch's mirror as supersede proposals.
    Proposals {
        branch: Option<String>,
        project: String,
    },
    /// Mirror refs, cached tips and backups.
    Status { project: String },
    /// Delete backup refs older than `older_than_secs`.
    Prune {
        project: String,
        older_than_secs: u64,
    },
}
impl Wire for MirrorAction {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Export {
                branch,
                project,
                force,
                adopt,
                readable_ok,
                rebuild,
            } => {
                0u8.encode(o);
                branch.encode(o);
                project.encode(o);
                force.encode(o);
                adopt.encode(o);
                readable_ok.encode(o);
                rebuild.encode(o);
            }
            Self::Proposals { branch, project } => {
                1u8.encode(o);
                branch.encode(o);
                project.encode(o);
            }
            Self::Status { project } => {
                2u8.encode(o);
                project.encode(o);
            }
            Self::Prune {
                project,
                older_than_secs,
            } => {
                3u8.encode(o);
                project.encode(o);
                older_than_secs.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Export {
                branch: Wire::decode(i)?,
                project: Wire::decode(i)?,
                force: Wire::decode(i)?,
                adopt: Wire::decode(i)?,
                readable_ok: Wire::decode(i)?,
                rebuild: Wire::decode(i)?,
            },
            1 => Self::Proposals {
                branch: Wire::decode(i)?,
                project: Wire::decode(i)?,
            },
            2 => Self::Status {
                project: Wire::decode(i)?,
            },
            3 => Self::Prune {
                project: Wire::decode(i)?,
                older_than_secs: Wire::decode(i)?,
            },
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
/// A hand edit of a mirror file, as a supersede proposal (ADR 0016 §8.4).
/// `base_rev` comes from the valid render, never from the edited file;
/// `new_body` is untrusted text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorProposal {
    pub key: String,
    pub base_rev: RevisionId,
    pub kind: String,
    pub new_body: String,
}
wire_struct!(MirrorProposal {
    key,
    base_rev,
    kind,
    new_body
});
/// What a `ctx mirror` action did or found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MirrorReport {
    /// Human-readable lines: the ref, the commit, the range, warnings.
    pub lines: Vec<String>,
    pub proposals: Vec<MirrorProposal>,
    /// Files added or deleted by hand (paths, and keys where known).
    pub added: Vec<String>,
    pub deleted: Vec<String>,
}
wire_struct!(MirrorReport {
    lines,
    proposals,
    added,
    deleted
});
/// Which projection `ctx reindex` rebuilds (ADR 0016 §2.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReindexTarget {
    Fts,
    Vectors,
    All,
}
impl Wire for ReindexTarget {
    fn encode(&self, o: &mut Vec<u8>) {
        (*self as u8).encode(o);
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Fts,
            1 => Self::Vectors,
            2 => Self::All,
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dep {
    pub target: Target,
    pub kind: EdgeKind,
}
/// `ctx_record` precondition (mandatory CAS, ADR 0008 §8.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteTarget {
    Create {
        key: String,
        scope_lane: String,
    },
    Revise {
        logical: LogicalId,
        expected_head: RevisionId,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// `branch` names the session's branch explicitly; otherwise the
    /// branch named like `git_branch` (the client's checked-out git branch)
    /// if it exists and is open, else `main` (ADR 0013 §7, D1).
    SessionStart {
        harness: String,
        repo: String,
        head_sha: String,
        parent: Option<SessionId>,
        branch: Option<String>,
        git_branch: Option<String>,
    },
    SessionEnd {
        session: SessionId,
    },
    Recall {
        binding: Binding,
        query: String,
        scope: String,
        mode: Mode,
        limit: u32,
        /// How long to wait for the text index to reach the snapshot
        /// (ADR 0016 §2.2; capped at 2 s).
        index_wait_ms: u32,
        opts: RecallOpts,
    },
    Read {
        binding: Binding,
        target: Target,
        mode: Mode,
        /// `None` is `full` (ADR 0016 §4.2).
        level: Option<levels::Level>,
    },
    Record {
        binding: Binding,
        kind: RecordKind,
        body: Vec<u8>,
        target: WriteTarget,
        deps: Vec<Dep>,
        adopt_as_base: bool,
        client_txn_id: Option<[u8; 16]>,
    },
    Supersede {
        binding: Binding,
        logical: LogicalId,
        body: Vec<u8>,
        expected_head: RevisionId,
        adopt_as_base: bool,
        carry_rules: bool,
        reason: String,
        client_txn_id: Option<[u8; 16]>,
    },
    Why {
        target: Target,
        depth: u32,
    },
    WhyNot {
        target: Target,
        depth: u32,
    },
    Impact {
        target: Target,
    },
    ImpactBatch {
        batch: Batch,
        /// As for `WhatIf` (ADR 0017 §6.3).
        blobs: Vec<Vec<u8>>,
    },
    /// `ctx_check` for the bound agent's view (ADR 0010 §6, §7). With
    /// `mode`, the daemon applies the gate predicate, logs the decision and
    /// returns it; `action` is recorded, never used to filter in P4.
    Check {
        binding: Binding,
        cert_id: Option<ContentHash>,
        live_pos: Vec<(String, Vec<u8>)>,
        action: Option<Action>,
        mode: Option<GateMode>,
        harness_version: String,
        /// Validate and issue with `strict_no_aba` (`ctx check --strict`).
        strict: bool,
    },
    Diff {
        from: Epoch,
        to: Epoch,
    },
    Status,
    TxnStatus {
        id: [u8; 16],
    },
    /// Admin only (ADR 0008 §0.4). Protocol 5 (ADR 0015 §3.2, §4.2): the
    /// daemon writes a `ValidationMeta` blob (kind Admin) with the label,
    /// rationale and evidence; `from_review` also resolves that open
    /// PendingReview in the same batch.
    Validate {
        rule: RuleId,
        verdict: Verdict,
        curvec_seen: HeadVector,
        validator: String,
        label: Option<crate::docs::Label>,
        rationale: String,
        evidence: Vec<String>,
        from_review: Option<ArtifactId>,
    },
    /// Observer and admin only; kernel channel rules still apply. `blobs`
    /// are stored before the batch (e.g. anchor contents).
    Raw {
        blobs: Vec<Vec<u8>>,
        batch: Batch,
    },
    /// Admin only.
    Shutdown,
    /// The live session of a harness session, started if missing (ADR 0010 §2.1).
    SessionAttach {
        harness: String,
        harness_session: String,
        repo: String,
        head_sha: String,
        branch: Option<String>,
        git_branch: Option<String>,
    },
    /// Claude Code PreToolUse on a ContextDB MCP tool: the call with this
    /// tool-use id acts for this session and agent (ADR 0010 §2.3).
    Claim {
        session: SessionId,
        agent: Option<String>,
        call: String,
    },
    /// `context_update`: peek (`ack: None`) or acknowledge token and peek
    /// the next batch (ADR 0010 §4.4).
    Updates {
        binding: Binding,
        ack: Option<u64>,
        max_items: u32,
    },
    /// Outbox delivery for one stream, in seq order; replies once durable
    /// (ADR 0010 §5.2–5.3). `skip` names a range the client cannot resend.
    Facts {
        harness: String,
        harness_session: String,
        stream: [u8; 16],
        packets: Vec<Packet>,
        skip: Option<(u64, u64)>,
    },
    /// Advisory SessionStart briefing; adds nothing to the ledger (ADR 0010
    /// §4.5). No binding: repository-wide counts only (`ctx check --all`).
    Briefing {
        binding: Option<Binding>,
        budget_chars: u32,
    },
    /// Admin only: report inputs from index `since` (ADR 0010 §10).
    Telemetry {
        since: u64,
        limit: u32,
    },
    /// Bounded committed scope state, observer/admin only (ADR 0011).
    /// `branch` is the observer worktree's git branch: the scope is read
    /// (and its next batch committed) on the branch of that name if it
    /// exists and is open, else `main` (ADR 0013 §7, m3).
    AnchorState {
        scope: String,
        branch: Option<String>,
    },
    /// Point-in-time range check of all current roots reachable from anchors.
    CheckAnchors {
        scope: String,
        paths: Vec<String>,
        expected_head: Vec<u8>,
        expected_position: Vec<u8>,
    },
    /// An unbound request (`Why`, `WhyNot`, `Impact`, `ImpactBatch`, `Diff`,
    /// `Status`, `Validate`) on a branch instead of `main` (protocol 4,
    /// ADR 0013 §8). Not nested.
    OnBranch {
        branch: BranchSel,
        request: Box<Request>,
    },
    /// `ctx_commit` (ADR 0013 §4): the client's ops as one batch on the
    /// session's branch. With `expect_cert_valid`, the session's certificate
    /// must validate at commit time and its vector is checked by the kernel
    /// in the same step. Branch ops and certificate read sets are refused.
    Commit {
        binding: Binding,
        ops: Vec<Op>,
        blobs: Vec<Vec<u8>>,
        expect_cert_valid: bool,
        client_txn_id: Option<[u8; 16]>,
    },
    /// `ctx_what_if` (ADR 0013 §5): the result the ops would have on the
    /// session's branch; nothing changes.
    WhatIf {
        binding: Binding,
        ops: Vec<Op>,
        /// Payload bodies, for proof of possession only (ADR 0017 §6.3):
        /// a dry run answers a hash exactly as the commit would. Never
        /// stored.
        blobs: Vec<Vec<u8>>,
    },
    /// Forks `from` (default `main`) as `name`.
    BranchCreate {
        name: String,
        from: Option<String>,
        client_txn_id: Option<[u8; 16]>,
    },
    BranchList,
    BranchArchive {
        name: String,
        client_txn_id: Option<[u8; 16]>,
    },
    /// `ctx_merge` (ADR 0013 §6): `source` into `into`, else the bound
    /// session's branch, else `main`. `certify` names logical keys.
    Merge {
        binding: Option<Binding>,
        source: String,
        into: Option<String>,
        require_certified: bool,
        certify: Vec<String>,
        client_txn_id: Option<[u8; 16]>,
    },
    /// `ctx validators …` (ADR 0015 §4.4). Admin only.
    Validators {
        action: ValidatorsAction,
    },
    /// `ctx_conflicts list` (ADR 0015 §6) on the bound session's branch, or
    /// `branch` (admin), else `main`.
    Conflicts {
        binding: Option<Binding>,
        branch: Option<String>,
        scope: Option<String>,
        state: ConflictState,
        limit: u32,
    },
    /// `ctx_conflicts open`: a Conflict pair (or one side) sharing one
    /// `ConflictDoc` (SD20); `from` names the review it converts (resolved
    /// in the same batch) or the candidate it confirms.
    ConflictOpen {
        binding: Option<Binding>,
        branch: Option<String>,
        a: Target,
        b: Option<Target>,
        reason: String,
        evidence: Vec<String>,
        from: Option<ConflictFrom>,
        expect_cert_valid: bool,
        client_txn_id: Option<[u8; 16]>,
    },
    /// `ctx_resolve`: Conflict and PendingReview artifacts only, with a note.
    Resolve {
        binding: Option<Binding>,
        branch: Option<String>,
        artifacts: Vec<ArtifactId>,
        note: String,
        expect_cert_valid: bool,
        client_txn_id: Option<[u8; 16]>,
    },
    /// `ctx_handoff_begin` (ADR 0015 §7): hands the caller's certified
    /// state to another session; `to_agent` limits who may accept. `to`
    /// names the accepting principal (P9, ADR 0017 §3.4); without it only
    /// the caller's own principal may accept.
    HandoffBegin {
        binding: Binding,
        summary: String,
        to_agent: Option<String>,
        to: Option<String>,
    },
    /// `ctx_handoff_accept`: claims a handoff once; without an id, lists
    /// the open handoffs on the caller's branch the caller may accept.
    HandoffAccept {
        binding: Binding,
        id: Option<[u8; 16]>,
    },
    /// `ctx_changes` (ADR 0015 §8): a branch's per-epoch status diffs after
    /// `since_epoch`, from the durable `diff_log`. The branch is the bound
    /// session's unless named (an unbound admin call: named or `main`).
    /// With `wait_ms` (at most 30 s), waits for a later epoch when nothing
    /// is there yet.
    Changes {
        binding: Option<Binding>,
        branch: Option<String>,
        since_epoch: Epoch,
        scope: Option<String>,
        max_items: u32,
        wait_ms: u32,
    },
    /// `ctx reindex` (admin, ADR 0016 §2.3): clear and rebuild a retrieval
    /// projection from the current snapshot, in the background.
    Reindex {
        target: ReindexTarget,
    },
    /// `ctx mirror` (admin, ADR 0016 §8).
    Mirror {
        action: MirrorAction,
    },
    /// `ctx access apply` (admin, ADR 0017 §4.1): commits `SetAccess` on
    /// `main` after the daemon's own checks (the owner entry's uid).
    SetAccess {
        doc: AccessDoc,
        client_txn_id: Option<[u8; 16]>,
    },
    /// `ctx access show` (store owner).
    AccessShow,
    /// `ctx access check` (store owner): `Authorized` for `principal` and
    /// the logical `key` on `branch` (default `main`), and the deciding step.
    AccessCheck {
        principal: String,
        key: String,
        branch: Option<String>,
    },
    /// `ctx shred` (admin, ADR 0017 §8.3): the payload of `key` (at `rev`,
    /// default its head on `main`), plus, with `with_reviews`, the review
    /// payloads, validation metadata and resolution notes on the revisions
    /// sharing it. Without `confirm` it only lists what would be shredded.
    Shred {
        key: String,
        rev: Option<RevisionId>,
        with_reviews: bool,
        confirm: bool,
        client_txn_id: Option<[u8; 16]>,
    },
    /// `ctx gc` (admin, ADR 0019 §5.2, §5.7): payload GC with the cutoff
    /// `min(now − keep_epochs, oldest held snapshot)` (`None`: `[gc]
    /// keep_epochs` of `ctxd.toml`; at least 100). Without `apply` it only
    /// reports what would be collected.
    Gc {
        keep_epochs: Option<u64>,
        apply: bool,
    },
    /// `ctx g6 checkpoint` (admin, P11 G6): after a full settle, one
    /// published snapshot's epoch, op_log checksum, per-branch digests and
    /// the verdict of every certificate ctxd holds, with `live_pos` (`None`:
    /// each certificate's branch watermarks at that epoch). `Settling` when
    /// the frontier does not drain within the wait.
    Checkpoint {
        live_pos: Option<Vec<(String, Vec<u8>)>>,
    },
    /// P10 `ctx team sync` (ADR 0018 §8.1): import every joined team (or
    /// one), then catch every open branch up. Store owner only.
    TeamSync {
        team: Option<[u8; 16]>,
    },
    /// P10 `ctx team status` (store owner).
    TeamStatus {
        team: Option<[u8; 16]>,
    },
    /// P10 publish step 5 (ADR 0018 §7.2): fix the publish set. `yes`
    /// publishes from a confirm listing's token; `confirm` only lists.
    TeamPublishPrepare {
        team: [u8; 16],
        yes: Option<[u8; 32]>,
        confirm: bool,
    },
    /// P10 publish step 7, the linearization point: the signed entry's
    /// commit id.
    TeamPublishBegin {
        team: [u8; 16],
        commit: String,
    },
    /// P10 publish step 9: the push was refused (non-fast-forward).
    TeamPublishRefused {
        team: [u8; 16],
    },
    /// P10 `ctx team join`: a team joined while `ctxd` runs is opened from
    /// `<data>/teams/<hex>` and imported. Store owner, admin socket.
    TeamOpen {
        team: [u8; 16],
    },
    /// P10 announce fence (ADR 0018 §8.3), from `reference-transaction` in
    /// `prepared`: the team ref `refname` is about to move to `oid` in git
    /// process `pid`. Acknowledged once recorded under the lock reads take.
    TeamAnnounce {
        team: [u8; 16],
        refname: String,
        oid: String,
        pid: u32,
    },
    /// `aborted`: the transaction ended without the move.
    TeamWithdraw {
        team: [u8; 16],
        refname: String,
        oid: String,
    },
    /// `committed` (and `post-merge`): import now; not waited for.
    TeamNotify {
        team: [u8; 16],
    },
    /// P10 `ctx team leave` (ADR 0018 §8.5): `leaving` recorded durably,
    /// every open branch's mirrors retracted with the watermark `left`,
    /// then the replica and queue deleted. Store owner, admin socket.
    TeamLeave {
        team: [u8; 16],
    },
    /// P10 `ctx team why` (ADR 0018 §5.4): the replica's justification of
    /// a team record. Store owner, admin socket.
    TeamWhy {
        team: [u8; 16],
        path: String,
    },
    /// P10 `ctx team rebuild` (ADR 0018 §8.5): the replica discarded and
    /// replayed from its trust anchor, then every branch caught up.
    TeamRebuild {
        team: [u8; 16],
    },
    /// P10 `ctx team compact` (ADR 0018 §8.6), admins: the `Compact` entry
    /// to sign, or with one pending, its successor. Answered
    /// `TeamPrepared` with the entry.
    TeamCompact {
        team: [u8; 16],
    },
    /// P10 `ctx team access` / `ctx team shred` (ADR 0018 §9.1, §11): a
    /// proposal given in portable form — a `CXTB` batch of one proposal —
    /// queued like any other. Store owner, admin socket.
    TeamPropose {
        team: [u8; 16],
        batch: Vec<u8>,
        blobs: Vec<Vec<u8>>,
    },
}
impl Request {
    /// The request's method name, for `ctxd`'s log: no payload, no allocation.
    /// An `OnBranch` request is named by the request it wraps.
    pub fn name(&self) -> &'static str {
        match self {
            Self::OnBranch { request, .. } => request.name(),
            Self::SessionStart { .. } => "SessionStart",
            Self::SessionEnd { .. } => "SessionEnd",
            Self::Recall { .. } => "Recall",
            Self::Read { .. } => "Read",
            Self::Record { .. } => "Record",
            Self::Supersede { .. } => "Supersede",
            Self::Why { .. } => "Why",
            Self::WhyNot { .. } => "WhyNot",
            Self::Impact { .. } => "Impact",
            Self::ImpactBatch { .. } => "ImpactBatch",
            Self::Check { .. } => "Check",
            Self::Diff { .. } => "Diff",
            Self::Status => "Status",
            Self::TxnStatus { .. } => "TxnStatus",
            Self::Validate { .. } => "Validate",
            Self::Raw { .. } => "Raw",
            Self::Shutdown => "Shutdown",
            Self::SessionAttach { .. } => "SessionAttach",
            Self::Claim { .. } => "Claim",
            Self::Updates { .. } => "Updates",
            Self::Facts { .. } => "Facts",
            Self::Briefing { .. } => "Briefing",
            Self::Telemetry { .. } => "Telemetry",
            Self::AnchorState { .. } => "AnchorState",
            Self::CheckAnchors { .. } => "CheckAnchors",
            Self::Commit { .. } => "Commit",
            Self::WhatIf { .. } => "WhatIf",
            Self::BranchCreate { .. } => "BranchCreate",
            Self::BranchList => "BranchList",
            Self::BranchArchive { .. } => "BranchArchive",
            Self::Merge { .. } => "Merge",
            Self::Validators { .. } => "Validators",
            Self::Conflicts { .. } => "Conflicts",
            Self::ConflictOpen { .. } => "ConflictOpen",
            Self::Resolve { .. } => "Resolve",
            Self::HandoffBegin { .. } => "HandoffBegin",
            Self::HandoffAccept { .. } => "HandoffAccept",
            Self::Changes { .. } => "Changes",
            Self::Reindex { .. } => "Reindex",
            Self::Mirror { .. } => "Mirror",
            Self::SetAccess { .. } => "SetAccess",
            Self::AccessShow => "AccessShow",
            Self::AccessCheck { .. } => "AccessCheck",
            Self::Shred { .. } => "Shred",
            Self::Gc { .. } => "Gc",
            Self::Checkpoint { .. } => "Checkpoint",
            Self::TeamSync { .. } => "TeamSync",
            Self::TeamStatus { .. } => "TeamStatus",
            Self::TeamPublishPrepare { .. } => "TeamPublishPrepare",
            Self::TeamPublishBegin { .. } => "TeamPublishBegin",
            Self::TeamPublishRefused { .. } => "TeamPublishRefused",
            Self::TeamOpen { .. } => "TeamOpen",
            Self::TeamAnnounce { .. } => "TeamAnnounce",
            Self::TeamWithdraw { .. } => "TeamWithdraw",
            Self::TeamNotify { .. } => "TeamNotify",
            Self::TeamLeave { .. } => "TeamLeave",
            Self::TeamWhy { .. } => "TeamWhy",
            Self::TeamRebuild { .. } => "TeamRebuild",
            Self::TeamCompact { .. } => "TeamCompact",
            Self::TeamPropose { .. } => "TeamPropose",
        }
    }
}
/// A confirm listing (publish step 5): its token and `(proposal, author)`.
pub type TeamListing = ([u8; 32], Vec<([u8; 16], PrincipalId)>);
/// A prepared team entry (publish step 5): the unsigned commit object the
/// signature covers, its tree already written to the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamEntry {
    pub payload: Vec<u8>,
    pub tree: String,
    pub seq: u64,
    pub parent: Option<String>,
    pub proposals: Vec<[u8; 16]>,
    /// The ref to push to: `refs/contextdb/team/<hex>/g<n>`.
    pub refname: String,
}
/// One payload `ctx shred` names: what it is and where it is attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShredTarget {
    pub content: ContentHash,
    /// `body`, `review`, `validation` or `note`.
    pub what: String,
    pub branch: String,
    pub key: String,
    pub rev: RevisionId,
}
wire_struct!(ShredTarget {
    content,
    what,
    branch,
    key,
    rev
});
/// What set a GC cutoff (ADR 0019 §5.1): `now − keep_epochs`, or the oldest
/// snapshot a reader still holds (K5), when that is lower.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GcCause {
    #[default]
    KeepEpochs,
    HeldSnapshot,
}
impl Wire for GcCause {
    fn encode(&self, o: &mut Vec<u8>) {
        (*self as u8).encode(o);
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::KeepEpochs,
            1 => Self::HeldSnapshot,
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
/// `ctx gc` (ADR 0019 §5.7). A dry run plans at `e0` and changes nothing
/// (`generation` 0); `--apply` collects at `now`. The kept counts are
/// distinct contents per keep set (the sets overlap).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GcSummary {
    pub applied: bool,
    pub keep_epochs: u64,
    pub e0: Epoch,
    pub cutoff: Epoch,
    pub cause: GcCause,
    /// K5: the oldest epoch a published snapshot still alive holds.
    pub held: Epoch,
    /// Collectable (dry run) or collected (`--apply`) payloads and their
    /// pack bytes.
    pub payloads: u64,
    pub bytes: u64,
    pub kept_k1: u64,
    pub kept_k2: u64,
    pub kept_k3: u64,
    pub kept_k4: u64,
    /// `--apply`: candidates phase 2 kept (named, pinned or staged again
    /// since phase 1).
    pub rechecked_out: u64,
    pub generation: u64,
    pub now: Epoch,
    /// `--apply`: every projection purged the collected payloads.
    pub purged: bool,
}
wire_struct!(GcSummary {
    applied,
    keep_epochs,
    e0,
    cutoff,
    cause,
    held,
    payloads,
    bytes,
    kept_k1,
    kept_k2,
    kept_k3,
    kept_k4,
    rechecked_out,
    generation,
    now,
    purged
});
/// A G6 checkpoint (P11 G6 B): what one settled snapshot says, so an
/// offline eager replay of the same op_log prefix can be compared with it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckpointReport {
    pub epoch: Epoch,
    /// The op_log frame checksum at `epoch` (it chains every earlier frame).
    pub log_checksum: ContentHash,
    pub protocol: u16,
    pub log_format: u32,
    /// `[maintenance]` as this ctxd runs it: the lazy budget (`None`:
    /// eager) and `read_settle_ms`; `[gc] keep_epochs`.
    pub lazy_budget: Option<u64>,
    pub read_settle_ms: u64,
    pub keep_epochs: u64,
    pub pid: u32,
    /// The executable this process runs, as `current_exe` named it at start,
    /// and the BLAKE3 of the file opened then (`unavailable: <reason>`).
    pub exe: String,
    pub exe_blake3: String,
    /// The request gave `live_pos`; otherwise each certificate was checked
    /// with its branch's watermarks.
    pub live_pos_given: bool,
    pub branches: Vec<CheckpointBranch>,
    /// Ordered by `cert_id`; a certificate kept in several places once.
    pub certs: Vec<CheckpointCert>,
}
wire_struct!(CheckpointReport {
    epoch,
    log_checksum,
    protocol,
    log_format,
    lazy_budget,
    read_settle_ms,
    keep_epochs,
    pid,
    exe,
    exe_blake3,
    live_pos_given,
    branches,
    certs
});
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckpointBranch {
    pub id: BranchId,
    pub name: String,
    pub kernel_digest: ContentHash,
    pub derived_digest: ContentHash,
}
wire_struct!(CheckpointBranch {
    id,
    name,
    kernel_digest,
    derived_digest
});
/// One certificate ctxd holds, the `live_pos` it was checked with, and the
/// answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointCert {
    /// Where ctxd keeps it: `session`, `root_proof`, `session_cert`,
    /// `handoff`.
    pub sources: Vec<String>,
    pub cert: Certificate,
    pub live_pos: Vec<(String, Vec<u8>)>,
    pub check: CertCheck,
}
wire_struct!(CheckpointCert {
    sources,
    cert,
    live_pos,
    check
});
/// `validate_certificate`'s answer: a verdict, or the history a strict
/// check needs is older than the kernel's first epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CertCheck {
    Verdict(Validation),
    HistoryUnavailable { since: Epoch },
}
impl Wire for CertCheck {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Verdict(v) => {
                0u8.encode(o);
                v.encode(o);
            }
            Self::HistoryUnavailable { since } => {
                1u8.encode(o);
                since.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Verdict(Wire::decode(i)?),
            1 => Self::HistoryUnavailable {
                since: Wire::decode(i)?,
            },
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
/// One `ctx_changes` item: revision `rev` of `key` changed status at
/// `epoch`, to `summary`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeItem {
    pub epoch: Epoch,
    pub logical: LogicalId,
    pub rev: RevisionId,
    pub key: String,
    pub summary: Summary,
}
/// One open handoff, as `ctx_handoff_accept` without an id lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffInfo {
    pub id: [u8; 16],
    pub owner: SessionId,
    pub owner_agent: Option<String>,
    pub to_agent: Option<String>,
    pub summary: String,
    pub epoch: Epoch,
    pub reads: u32,
}
/// Which items `ctx_conflicts list` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictState {
    Open,
    Review,
    Candidates,
    All,
}
impl Wire for ConflictState {
    fn encode(&self, o: &mut Vec<u8>) {
        (*self as u8).encode(o)
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Open,
            1 => Self::Review,
            2 => Self::Candidates,
            3 => Self::All,
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
/// What a `ConflictOpen` converts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictFrom {
    Candidate(u64),
    Review(ArtifactId),
}
impl Wire for ConflictFrom {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Candidate(id) => {
                0u8.encode(o);
                id.encode(o);
            }
            Self::Review(a) => {
                1u8.encode(o);
                a.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Candidate(Wire::decode(i)?),
            1 => Self::Review(Wire::decode(i)?),
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
/// One side of a listed item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictSide {
    pub rev: RevisionId,
    pub key: String,
    /// Whether `rev` is still its logical's head on the branch.
    pub current: bool,
}
/// One `ctx_conflicts list` item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictItem {
    /// `conflict`, `review` or `candidate`.
    pub kind: String,
    pub artifacts: Vec<ArtifactId>,
    pub sides: Vec<ConflictSide>,
    /// A Conflict's reason; a review's suggestion and rationale.
    pub reason: String,
    /// Who opened it: agent, admin, candidate N, review N, merge, or the
    /// validator (and model) of a review.
    pub origin: String,
    pub rule: Option<RuleId>,
    /// `side superseded` (a Conflict side is no longer the head), `stale
    /// curvec` (a review's vector moved on).
    pub marks: Vec<String>,
    pub evidence: Vec<String>,
    /// A candidate pair's id, for `open{from: candidate}`.
    pub candidate: Option<u64>,
}
/// What `ctx validators` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidatorsAction {
    Status,
    /// Re-reads `validators.toml`.
    Reload,
    /// Requeues one job by key, or every `Failed` one, with the generation
    /// bumped.
    Retry {
        key: Option<ContentHash>,
        failed: bool,
    },
    /// Runs each configured validator on a fixed probe task.
    Check,
}
impl Wire for ValidatorsAction {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Status => 0u8.encode(o),
            Self::Reload => 1u8.encode(o),
            Self::Retry { key, failed } => {
                2u8.encode(o);
                key.encode(o);
                failed.encode(o);
            }
            Self::Check => 3u8.encode(o),
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Status,
            1 => Self::Reload,
            2 => Self::Retry {
                key: Wire::decode(i)?,
                failed: Wire::decode(i)?,
            },
            3 => Self::Check,
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
/// One configured validator in a report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatorInfo {
    pub name: String,
    pub kind: crate::docs::ValidatorKind,
    pub version: String,
}
/// One job row in a report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobInfo {
    pub key: ContentHash,
    pub branch: BranchId,
    pub rule: RuleId,
    pub curvec: HeadVector,
    pub generation: u32,
    pub attempts: u32,
    pub last_error: Option<String>,
}
/// A named counter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counter {
    pub name: String,
    pub value: u64,
}
/// `ctx validators` output.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ValidatorsReport {
    pub validators: Vec<ValidatorInfo>,
    /// workers, lease seconds, attempts, LLM calls per hour.
    pub limits: Vec<Counter>,
    /// Job rows per state.
    pub jobs: Vec<Counter>,
    pub failed: Vec<JobInfo>,
    pub stats: Vec<Counter>,
    /// The last `validators.toml` error; the previous configuration stays.
    pub error: Option<String>,
    /// Rows a retry requeued.
    pub retried: u64,
    /// `check`: one line per validator.
    pub check: Vec<String>,
}
/// A payload's content hash (SPEC §6.1 contract 4), for clients that send
/// ops with their bodies (`Commit`, `WhatIf`).
pub fn content_hash(bytes: &[u8]) -> ContentHash {
    *blake3::hash(bytes).as_bytes()
}
/// Which branch an `OnBranch` request reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchSel {
    /// A branch by name.
    Named(String),
    /// The bound session's branch.
    Session(Binding),
}
impl Wire for BranchSel {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Named(name) => {
                0u8.encode(o);
                name.encode(o);
            }
            Self::Session(binding) => {
                1u8.encode(o);
                binding.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Named(Wire::decode(i)?),
            1 => Self::Session(Wire::decode(i)?),
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
/// One branch-table entry (ADR 0013 §2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchEntry {
    pub id: BranchId,
    pub name: String,
    pub parent: Option<BranchId>,
    pub fork_epoch: Epoch,
    pub archived: bool,
}
impl Wire for BranchEntry {
    fn encode(&self, o: &mut Vec<u8>) {
        self.id.encode(o);
        self.name.encode(o);
        self.parent.encode(o);
        self.fork_epoch.encode(o);
        self.archived.encode(o);
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(Self {
            id: Wire::decode(i)?,
            name: Wire::decode(i)?,
            parent: Wire::decode(i)?,
            fork_epoch: Wire::decode(i)?,
            archived: Wire::decode(i)?,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnchorEntry {
    pub logical: LogicalId,
    pub key: String,
    pub head: RevisionId,
    pub content: ContentHash,
    pub base: bool,
    pub breaks: Vec<ArtifactId>,
    pub descriptor: Vec<u8>,
}
impl Wire for AnchorEntry {
    fn encode(&self, o: &mut Vec<u8>) {
        self.logical.encode(o);
        self.key.encode(o);
        self.head.encode(o);
        self.content.encode(o);
        self.base.encode(o);
        self.breaks.encode(o);
        self.descriptor.encode(o);
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(Self {
            logical: Wire::decode(i)?,
            key: Wire::decode(i)?,
            head: Wire::decode(i)?,
            content: Wire::decode(i)?,
            base: Wire::decode(i)?,
            breaks: Wire::decode(i)?,
            descriptor: Wire::decode(i)?,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub logical: LogicalId,
    pub key: String,
    pub kind: RecordKind,
    pub rev: RevisionId,
    pub state: NodeState,
    pub summary: Summary,
    pub handle: Option<String>,
    /// For a Summary: how many of its witness rule's Sem premises moved
    /// since the last Verified vector (ADR 0016 §6).
    pub premises: Option<PremiseCount>,
    /// The rendering shown (ADR 0016 §4–§5): present when the request
    /// asked for a level or a budget; `None` is the pre-P8 header-only
    /// shape (and a full `ctx_read`, whose body is the payload).
    pub body: Option<Rendering>,
    /// P10 (ADR 0018 §6.3): queued or published team proposals that write
    /// this record, `(proposal id, local author)`; for a principal other
    /// than the store owner, only its own.
    pub proposed: Vec<([u8; 16], PrincipalId)>,
}
/// A Summary's pending count (ADR 0016 §6): `moved` of its witness rule's
/// `total` Sem premises have a head other than the nearest Verified vector
/// (or, with none, the vector the rule asserted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PremiseCount {
    pub moved: u32,
    pub total: u32,
}
wire_struct!(PremiseCount { moved, total });
/// An item's text at one level, and whether anything was left out
/// (ADR 0016 §4.1). `Header` has empty text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendering {
    pub level: levels::Level,
    pub cut: bool,
    pub text: String,
}
wire_struct!(Rendering { level, cut, text });
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    /// Stable code (SPEC §6.2 name) plus human detail.
    Error {
        code: String,
        detail: String,
    },
    Session {
        session: SessionId,
    },
    Done,
    Recall {
        items: Vec<Item>,
        withheld: Vec<Item>,
        cert_id: Option<ContentHash>,
        index: IndexReport,
        /// `limit` was above 100 and was clamped (ADR 0016 §3.1).
        limit_clamped: bool,
        /// Eligible items left out because their header no longer fit the
        /// budget (§5.2): no handle, no text, no ledger entry.
        omitted: u32,
        /// The token estimate used, when a budget was given (§5.1).
        estimate: Option<String>,
    },
    Read {
        item: Item,
        payload: Option<Vec<u8>>,
        /// Why a full read has no payload: `missing`, `corrupt` or
        /// `shredded` (ADR 0017 §8.3).
        unavailable: Option<String>,
    },
    Committed {
        result: CommitResult,
        /// The commit's maintenance was still pending at ack (ADR 0019
        /// §3.9): `l0_flips` and `status_diff` are empty, and the epoch's
        /// status changes arrive through `ctx_changes` once it settles.
        settling: bool,
    },
    Why {
        proof: Proof,
    },
    WhyNot {
        why_not: WhyNot,
    },
    Impact {
        impact: Impact,
    },
    ImpactExact {
        result: CommitResult,
    },
    Check {
        decision: Decision,
        validation: Validation,
        cert: Option<Box<Certificate>>,
        superseded: Vec<CertDiff>,
        /// The gate decision when the request carried a mode.
        gate: Option<Decision>,
        /// `context_update` items waiting for this agent (not consumed).
        updates_pending: u32,
        /// The view's reads that changed (for warn/deny reasons).
        named: Vec<NamedRead>,
    },
    Diff {
        diff: EpochDiff,
    },
    Status {
        revisions: u64,
        logicals: u64,
        sessions: u64,
        index: IndexReport,
        /// Shred epochs whose purge has not completed (ADR 0017 §8.4).
        purge_pending: Vec<Epoch>,
    },
    TxnStatus {
        committed: Option<(Epoch, CommitResult)>,
        /// The committed result was acknowledged `settling` (ADR 0019 §3.9).
        settling: bool,
    },
    Attached {
        session: SessionId,
        created: bool,
    },
    Updates {
        token: u64,
        items: Vec<UpdateItem>,
        more: bool,
    },
    /// `drift`: the reports computed from `Drift` facts of this batch, so
    /// the Stop hook can show them (ADR 0010 §5.4).
    Facts {
        applied_through: u64,
        drift: Vec<DriftReport>,
    },
    /// The batch does not continue the stream: resend from `expected`, or
    /// skip what cannot be resent (ADR 0010 §5.3).
    Gap {
        expected: u64,
    },
    Briefing {
        stale: u32,
        pending: u32,
        conflicted: u32,
        items: Vec<Item>,
        /// Summaries with moved premises (ADR 0016 §6), at most 16.
        summaries: Vec<Item>,
    },
    Telemetry {
        entries: Vec<TelemetryEntry>,
        next: u64,
    },
    AnchorState {
        /// The branch the state was read on; the observer commits there.
        branch: BranchId,
        watermark: Option<Vec<u8>>,
        anchors: Vec<AnchorEntry>,
    },
    WhatIf {
        result: CommitResult,
        merge: Option<MergeReport>,
    },
    Branches {
        branches: Vec<BranchEntry>,
    },
    Merged {
        result: CommitResult,
        report: MergeReport,
    },
    /// `expect_cert_valid`: the certificate's verdict at commit time; nothing
    /// was committed.
    Refused {
        validation: Validation,
    },
    Validators {
        report: ValidatorsReport,
    },
    /// `ctx_handoff_begin`: the handoff id and the certificate it carries.
    HandoffBegun {
        id: [u8; 16],
        cert_id: ContentHash,
    },
    /// `ctx_handoff_accept`: the claim, the handoff certificate's verdict
    /// now (with the changed reads), the summary, and how many reads were
    /// copied into the acceptor's ledger (and skipped as already read).
    HandoffAccepted {
        id: [u8; 16],
        owner: SessionId,
        owner_agent: Option<String>,
        summary: String,
        validation: Validation,
        copied: u32,
        skipped: u32,
        /// Reads of another principal's handoff the acceptor may not read:
        /// dropped, and only counted (ADR 0017 §3.4).
        dropped_unauthorized: u32,
    },
    /// `ctx_handoff_accept` without an id.
    Handoffs {
        items: Vec<HandoffInfo>,
    },
    /// A `ctx_changes` page: items in epoch order, the epoch reached (pass
    /// it as the next `since_epoch`) and whether more items follow.
    Changes {
        items: Vec<ChangeItem>,
        reached: Epoch,
        more: bool,
    },
    /// `ctx_changes` cannot serve the epochs after `since_epoch` (the
    /// history was cut or the projection rebuilt): re-read with
    /// `ctx_check`, then follow from `earliest`.
    Truncated {
        earliest: Epoch,
    },
    /// `ctx reindex` accepted: the projections' state after marking.
    Reindexed {
        index: IndexReport,
    },
    /// `ctx_conflicts open` for a pair that already has an open two-sided
    /// Conflict on the branch (P7 m7): that Conflict's artifacts, nothing
    /// committed.
    AlreadyOpen {
        artifacts: Vec<ArtifactId>,
    },
    /// `ctx mirror` done (ADR 0016 §8).
    Mirror {
        report: MirrorReport,
    },
    /// `ctx access show`: the committed document, every id it assigned, and
    /// whether the uid mapping is in effect (multi-user mode).
    Access {
        doc: Option<AccessDoc>,
        ids: Vec<(String, PrincipalId)>,
        multi_user: bool,
    },
    /// `ctx access check`.
    AccessDecision {
        principal: PrincipalId,
        allowed: bool,
        step: String,
    },
    /// `ctx shred`: what is (or would be) shredded; `epoch` once committed,
    /// and whether the purge completed (ADR 0017 §8.4).
    Shred {
        targets: Vec<ShredTarget>,
        epoch: Option<Epoch>,
        purged: bool,
    },
    /// `ctx gc`: the dry run's plan, or what `--apply` collected.
    Gc {
        report: GcSummary,
    },
    /// `ctx g6 checkpoint`.
    Checkpoint {
        report: Box<CheckpointReport>,
    },
    /// P10 (ADR 0018 §6.2): the write is a team proposal, now queued;
    /// it publishes on the next `git push`.
    Proposed {
        team: [u8; 16],
        id: [u8; 16],
    },
    /// P10: one line per team (`ctx team sync`).
    TeamLines {
        lines: Vec<String>,
    },
    /// P10 publish step 5's answer: an entry to sign, or a confirm listing
    /// (token and `(proposal, author)`), and the proposals left out.
    TeamPrepared {
        entry: Option<TeamEntry>,
        listed: Option<TeamListing>,
        conflicted: Vec<([u8; 16], String)>,
    },
    Conflicts {
        items: Vec<ConflictItem>,
        /// More items than `limit` matched.
        truncated: bool,
    },
    /// A read, WHY, WHY_NOT or IMPACT of a logical the caller may not read
    /// (ADR 0017 §5.2, §5.4): the target echoed as the caller sent it, and
    /// nothing else.
    Unavailable {
        target: String,
    },
}
/// Every response names the snapshot epoch it was computed on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub epoch: Epoch,
    pub response: Response,
    /// What redaction left out, for a principal other than the store owner
    /// (ADR 0017 §5); `None` for the store owner, whose responses are never
    /// filtered.
    pub redaction: Option<Redaction>,
}
impl Envelope {
    /// An unfiltered envelope (the store owner's, or a client's own).
    pub fn new(epoch: Epoch, response: Response) -> Self {
        Self {
            epoch,
            response,
            redaction: None,
        }
    }
}
/// The counts a redacted response carries instead of what it left out
/// (ADR 0017 §2.3, §5.4–§5.6). Names, ids and revisions are never in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Redaction {
    /// Entries dropped from the response's lists (§5.5); for IMPACT, the
    /// hidden supported dependants (§5.4).
    pub redacted: u32,
    /// IMPACT: the hidden reference-only dependants.
    pub redacted_references: u32,
    /// WHY / WHY_NOT: what was left out at each node shown (§5.4).
    pub nodes: Vec<NodeRedaction>,
    /// Each certificate in the response, by id, with the size of its
    /// vector; the vector itself is withheld (§5.6).
    pub vector_size: Vec<(ContentHash, u32)>,
}
/// What WHY or WHY_NOT left out at one shown revision (ADR 0017 §5.4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeRedaction {
    pub rev: RevisionId,
    /// WHY_NOT: the failing rule this count belongs to; `None` for the node
    /// itself.
    pub rule: Option<RuleId>,
    /// WHY: hidden premises of the witness rule and hidden references.
    /// WHY_NOT: hidden failing incidences and vector entries of `rule`.
    pub premises: u32,
    /// Rules whose premises are all hidden (`redacted_rules`).
    pub rules: u32,
}
wire_struct!(Redaction {
    redacted,
    redacted_references,
    nodes,
    vector_size
});
wire_struct!(NodeRedaction {
    rev,
    rule,
    premises,
    rules
});

wire_struct!(Dep { target, kind });
wire_struct!(ValidatorInfo {
    name,
    kind,
    version
});
wire_struct!(JobInfo {
    key,
    branch,
    rule,
    curvec,
    generation,
    attempts,
    last_error
});
wire_struct!(Counter { name, value });
wire_struct!(ConflictSide { rev, key, current });
wire_struct!(ChangeItem {
    epoch,
    logical,
    rev,
    key,
    summary
});
wire_struct!(HandoffInfo {
    id,
    owner,
    owner_agent,
    to_agent,
    summary,
    epoch,
    reads
});
wire_struct!(ConflictItem {
    kind,
    artifacts,
    sides,
    reason,
    origin,
    rule,
    marks,
    evidence,
    candidate
});
wire_struct!(ValidatorsReport {
    validators,
    limits,
    jobs,
    failed,
    stats,
    error,
    retried,
    check
});
wire_struct!(Item {
    logical,
    key,
    kind,
    rev,
    state,
    summary,
    handle,
    premises,
    body,
    proposed
});
wire_struct!(Envelope {
    epoch,
    response,
    redaction
});
wire_struct!(NamedRead {
    key,
    agent,
    read,
    current,
    summary
});
wire_struct!(UpdateItem {
    logical,
    key,
    cert_rev,
    current,
    summary
});

impl Wire for Binding {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Session { session, agent } => {
                0u8.encode(o);
                session.encode(o);
                agent.encode(o);
            }
            Self::Key {
                harness,
                harness_session,
                agent,
            } => {
                1u8.encode(o);
                harness.encode(o);
                harness_session.encode(o);
                agent.encode(o);
            }
            Self::Call { id } => {
                2u8.encode(o);
                id.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Session {
                session: Wire::decode(i)?,
                agent: Wire::decode(i)?,
            },
            1 => Self::Key {
                harness: Wire::decode(i)?,
                harness_session: Wire::decode(i)?,
                agent: Wire::decode(i)?,
            },
            2 => Self::Call {
                id: Wire::decode(i)?,
            },
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
impl Wire for TelemetryEntry {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Gate {
                session,
                agent,
                action,
                mode,
                verdict,
                decision,
                available,
                harness_version,
                epoch,
                at,
            } => {
                0u8.encode(o);
                session.encode(o);
                agent.encode(o);
                action.encode(o);
                mode.encode(o);
                verdict.encode(o);
                decision.encode(o);
                available.encode(o);
                harness_version.encode(o);
                epoch.encode(o);
                at.encode(o);
            }
            Self::Write {
                session,
                agent,
                with_deps,
                epoch,
            } => {
                1u8.encode(o);
                session.encode(o);
                agent.encode(o);
                with_deps.encode(o);
                epoch.encode(o);
            }
            Self::Drift {
                session,
                agent,
                report,
            } => {
                2u8.encode(o);
                session.encode(o);
                agent.encode(o);
                report.encode(o);
            }
            Self::Skip { stream, from, to } => {
                3u8.encode(o);
                stream.encode(o);
                from.encode(o);
                to.encode(o);
            }
            Self::Unclaimed { epoch } => {
                4u8.encode(o);
                epoch.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Gate {
                session: Wire::decode(i)?,
                agent: Wire::decode(i)?,
                action: Wire::decode(i)?,
                mode: Wire::decode(i)?,
                verdict: Wire::decode(i)?,
                decision: Wire::decode(i)?,
                available: Wire::decode(i)?,
                harness_version: Wire::decode(i)?,
                epoch: Wire::decode(i)?,
                at: Wire::decode(i)?,
            },
            1 => Self::Write {
                session: Wire::decode(i)?,
                agent: Wire::decode(i)?,
                with_deps: Wire::decode(i)?,
                epoch: Wire::decode(i)?,
            },
            2 => Self::Drift {
                session: Wire::decode(i)?,
                agent: Wire::decode(i)?,
                report: Wire::decode(i)?,
            },
            3 => Self::Skip {
                stream: Wire::decode(i)?,
                from: Wire::decode(i)?,
                to: Wire::decode(i)?,
            },
            4 => Self::Unclaimed {
                epoch: Wire::decode(i)?,
            },
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}

impl Wire for Target {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Handle(h) => {
                0u8.encode(o);
                h.encode(o);
            }
            Self::Pinned { logical, rev } => {
                1u8.encode(o);
                logical.encode(o);
                rev.encode(o);
            }
            Self::Logical(l) => {
                2u8.encode(o);
                l.encode(o);
            }
            Self::Key(k) => {
                3u8.encode(o);
                k.encode(o);
            }
            Self::KeyRev { key, rev } => {
                4u8.encode(o);
                key.encode(o);
                rev.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Handle(Wire::decode(i)?),
            1 => Self::Pinned {
                logical: Wire::decode(i)?,
                rev: Wire::decode(i)?,
            },
            2 => Self::Logical(Wire::decode(i)?),
            3 => Self::Key(Wire::decode(i)?),
            4 => Self::KeyRev {
                key: Wire::decode(i)?,
                rev: Wire::decode(i)?,
            },
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
impl Wire for Mode {
    fn encode(&self, o: &mut Vec<u8>) {
        (*self as u8).encode(o)
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        match u8::decode(i)? {
            0 => Ok(Self::Certified),
            1 => Ok(Self::Advisory),
            _ => Err(WireError::InvalidEncoding),
        }
    }
}
impl Wire for WriteTarget {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Create { key, scope_lane } => {
                0u8.encode(o);
                key.encode(o);
                scope_lane.encode(o);
            }
            Self::Revise {
                logical,
                expected_head,
            } => {
                1u8.encode(o);
                logical.encode(o);
                expected_head.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Create {
                key: Wire::decode(i)?,
                scope_lane: Wire::decode(i)?,
            },
            1 => Self::Revise {
                logical: Wire::decode(i)?,
                expected_head: Wire::decode(i)?,
            },
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
impl Wire for Request {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::SessionStart {
                harness,
                repo,
                head_sha,
                parent,
                branch,
                git_branch,
            } => {
                0u8.encode(o);
                harness.encode(o);
                repo.encode(o);
                head_sha.encode(o);
                parent.encode(o);
                branch.encode(o);
                git_branch.encode(o);
            }
            Self::SessionEnd { session } => {
                1u8.encode(o);
                session.encode(o);
            }
            Self::Recall {
                binding,
                query,
                scope,
                mode,
                limit,
                index_wait_ms,
                opts,
            } => {
                2u8.encode(o);
                binding.encode(o);
                query.encode(o);
                scope.encode(o);
                mode.encode(o);
                limit.encode(o);
                index_wait_ms.encode(o);
                opts.encode(o);
            }
            Self::Read {
                binding,
                target,
                mode,
                level,
            } => {
                3u8.encode(o);
                binding.encode(o);
                target.encode(o);
                mode.encode(o);
                level.encode(o);
            }
            Self::Record {
                binding,
                kind,
                body,
                target,
                deps,
                adopt_as_base,
                client_txn_id,
            } => {
                4u8.encode(o);
                binding.encode(o);
                kind.encode(o);
                body.encode(o);
                target.encode(o);
                deps.encode(o);
                adopt_as_base.encode(o);
                client_txn_id.encode(o);
            }
            Self::Supersede {
                binding,
                logical,
                body,
                expected_head,
                adopt_as_base,
                carry_rules,
                reason,
                client_txn_id,
            } => {
                5u8.encode(o);
                binding.encode(o);
                logical.encode(o);
                body.encode(o);
                expected_head.encode(o);
                adopt_as_base.encode(o);
                carry_rules.encode(o);
                reason.encode(o);
                client_txn_id.encode(o);
            }
            Self::Why { target, depth } => {
                6u8.encode(o);
                target.encode(o);
                depth.encode(o);
            }
            Self::WhyNot { target, depth } => {
                7u8.encode(o);
                target.encode(o);
                depth.encode(o);
            }
            Self::Impact { target } => {
                8u8.encode(o);
                target.encode(o);
            }
            Self::ImpactBatch { batch, blobs } => {
                9u8.encode(o);
                batch.encode(o);
                blobs.encode(o);
            }
            Self::Check {
                binding,
                cert_id,
                live_pos,
                action,
                mode,
                harness_version,
                strict,
            } => {
                10u8.encode(o);
                binding.encode(o);
                cert_id.encode(o);
                live_pos.encode(o);
                action.encode(o);
                mode.encode(o);
                harness_version.encode(o);
                strict.encode(o);
            }
            Self::Diff { from, to } => {
                11u8.encode(o);
                from.encode(o);
                to.encode(o);
            }
            Self::Status => 12u8.encode(o),
            Self::TxnStatus { id } => {
                13u8.encode(o);
                id.encode(o);
            }
            Self::Validate {
                rule,
                verdict,
                curvec_seen,
                validator,
                label,
                rationale,
                evidence,
                from_review,
            } => {
                14u8.encode(o);
                rule.encode(o);
                verdict.encode(o);
                curvec_seen.encode(o);
                validator.encode(o);
                label.encode(o);
                rationale.encode(o);
                evidence.encode(o);
                from_review.encode(o);
            }
            Self::Raw { blobs, batch } => {
                15u8.encode(o);
                blobs.encode(o);
                batch.encode(o);
            }
            Self::Shutdown => 16u8.encode(o),
            Self::SessionAttach {
                harness,
                harness_session,
                repo,
                head_sha,
                branch,
                git_branch,
            } => {
                17u8.encode(o);
                harness.encode(o);
                harness_session.encode(o);
                repo.encode(o);
                head_sha.encode(o);
                branch.encode(o);
                git_branch.encode(o);
            }
            Self::Claim {
                session,
                agent,
                call,
            } => {
                18u8.encode(o);
                session.encode(o);
                agent.encode(o);
                call.encode(o);
            }
            Self::Updates {
                binding,
                ack,
                max_items,
            } => {
                19u8.encode(o);
                binding.encode(o);
                ack.encode(o);
                max_items.encode(o);
            }
            Self::Facts {
                harness,
                harness_session,
                stream,
                packets,
                skip,
            } => {
                20u8.encode(o);
                harness.encode(o);
                harness_session.encode(o);
                stream.encode(o);
                packets.encode(o);
                skip.encode(o);
            }
            Self::Briefing {
                binding,
                budget_chars,
            } => {
                21u8.encode(o);
                binding.encode(o);
                budget_chars.encode(o);
            }
            Self::Telemetry { since, limit } => {
                22u8.encode(o);
                since.encode(o);
                limit.encode(o);
            }
            Self::AnchorState { scope, branch } => {
                23u8.encode(o);
                scope.encode(o);
                branch.encode(o);
            }
            Self::CheckAnchors {
                scope,
                paths,
                expected_head,
                expected_position,
            } => {
                24u8.encode(o);
                scope.encode(o);
                paths.encode(o);
                expected_head.encode(o);
                expected_position.encode(o);
            }
            Self::OnBranch { branch, request } => {
                25u8.encode(o);
                branch.encode(o);
                request.encode(o);
            }
            Self::Commit {
                binding,
                ops,
                blobs,
                expect_cert_valid,
                client_txn_id,
            } => {
                26u8.encode(o);
                binding.encode(o);
                ops.encode(o);
                blobs.encode(o);
                expect_cert_valid.encode(o);
                client_txn_id.encode(o);
            }
            Self::WhatIf {
                binding,
                ops,
                blobs,
            } => {
                27u8.encode(o);
                binding.encode(o);
                ops.encode(o);
                blobs.encode(o);
            }
            Self::BranchCreate {
                name,
                from,
                client_txn_id,
            } => {
                28u8.encode(o);
                name.encode(o);
                from.encode(o);
                client_txn_id.encode(o);
            }
            Self::BranchList => 29u8.encode(o),
            Self::BranchArchive {
                name,
                client_txn_id,
            } => {
                30u8.encode(o);
                name.encode(o);
                client_txn_id.encode(o);
            }
            Self::Merge {
                binding,
                source,
                into,
                require_certified,
                certify,
                client_txn_id,
            } => {
                31u8.encode(o);
                binding.encode(o);
                source.encode(o);
                into.encode(o);
                require_certified.encode(o);
                certify.encode(o);
                client_txn_id.encode(o);
            }
            Self::Validators { action } => {
                32u8.encode(o);
                action.encode(o);
            }
            Self::Conflicts {
                binding,
                branch,
                scope,
                state,
                limit,
            } => {
                33u8.encode(o);
                binding.encode(o);
                branch.encode(o);
                scope.encode(o);
                state.encode(o);
                limit.encode(o);
            }
            Self::ConflictOpen {
                binding,
                branch,
                a,
                b,
                reason,
                evidence,
                from,
                expect_cert_valid,
                client_txn_id,
            } => {
                34u8.encode(o);
                binding.encode(o);
                branch.encode(o);
                a.encode(o);
                b.encode(o);
                reason.encode(o);
                evidence.encode(o);
                from.encode(o);
                expect_cert_valid.encode(o);
                client_txn_id.encode(o);
            }
            Self::Resolve {
                binding,
                branch,
                artifacts,
                note,
                expect_cert_valid,
                client_txn_id,
            } => {
                35u8.encode(o);
                binding.encode(o);
                branch.encode(o);
                artifacts.encode(o);
                note.encode(o);
                expect_cert_valid.encode(o);
                client_txn_id.encode(o);
            }
            Self::HandoffBegin {
                binding,
                summary,
                to_agent,
                to,
            } => {
                36u8.encode(o);
                binding.encode(o);
                summary.encode(o);
                to_agent.encode(o);
                to.encode(o);
            }
            Self::HandoffAccept { binding, id } => {
                37u8.encode(o);
                binding.encode(o);
                id.encode(o);
            }
            Self::Changes {
                binding,
                branch,
                since_epoch,
                scope,
                max_items,
                wait_ms,
            } => {
                38u8.encode(o);
                binding.encode(o);
                branch.encode(o);
                since_epoch.encode(o);
                scope.encode(o);
                max_items.encode(o);
                wait_ms.encode(o);
            }
            Self::Reindex { target } => {
                39u8.encode(o);
                target.encode(o);
            }
            Self::Mirror { action } => {
                40u8.encode(o);
                action.encode(o);
            }
            Self::SetAccess { doc, client_txn_id } => {
                41u8.encode(o);
                doc.encode(o);
                client_txn_id.encode(o);
            }
            Self::AccessShow => 42u8.encode(o),
            Self::AccessCheck {
                principal,
                key,
                branch,
            } => {
                43u8.encode(o);
                principal.encode(o);
                key.encode(o);
                branch.encode(o);
            }
            Self::Shred {
                key,
                rev,
                with_reviews,
                confirm,
                client_txn_id,
            } => {
                44u8.encode(o);
                key.encode(o);
                rev.encode(o);
                with_reviews.encode(o);
                confirm.encode(o);
                client_txn_id.encode(o);
            }
            Self::TeamSync { team } => {
                45u8.encode(o);
                team.encode(o);
            }
            Self::TeamStatus { team } => {
                46u8.encode(o);
                team.encode(o);
            }
            Self::TeamPublishPrepare { team, yes, confirm } => {
                47u8.encode(o);
                team.encode(o);
                yes.encode(o);
                confirm.encode(o);
            }
            Self::TeamPublishBegin { team, commit } => {
                48u8.encode(o);
                team.encode(o);
                commit.encode(o);
            }
            Self::TeamPublishRefused { team } => {
                49u8.encode(o);
                team.encode(o);
            }
            Self::TeamOpen { team } => {
                50u8.encode(o);
                team.encode(o);
            }
            Self::TeamAnnounce {
                team,
                refname,
                oid,
                pid,
            } => {
                51u8.encode(o);
                team.encode(o);
                refname.encode(o);
                oid.encode(o);
                pid.encode(o);
            }
            Self::TeamWithdraw { team, refname, oid } => {
                52u8.encode(o);
                team.encode(o);
                refname.encode(o);
                oid.encode(o);
            }
            Self::TeamNotify { team } => {
                53u8.encode(o);
                team.encode(o);
            }
            Self::TeamLeave { team } => {
                54u8.encode(o);
                team.encode(o);
            }
            Self::TeamWhy { team, path } => {
                55u8.encode(o);
                team.encode(o);
                path.encode(o);
            }
            Self::TeamRebuild { team } => {
                56u8.encode(o);
                team.encode(o);
            }
            Self::TeamCompact { team } => {
                57u8.encode(o);
                team.encode(o);
            }
            Self::TeamPropose { team, batch, blobs } => {
                58u8.encode(o);
                team.encode(o);
                batch.encode(o);
                blobs.encode(o);
            }
            Self::Gc { keep_epochs, apply } => {
                59u8.encode(o);
                keep_epochs.encode(o);
                apply.encode(o);
            }
            Self::Checkpoint { live_pos } => {
                60u8.encode(o);
                live_pos.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::SessionStart {
                harness: Wire::decode(i)?,
                repo: Wire::decode(i)?,
                head_sha: Wire::decode(i)?,
                parent: Wire::decode(i)?,
                branch: Wire::decode(i)?,
                git_branch: Wire::decode(i)?,
            },
            1 => Self::SessionEnd {
                session: Wire::decode(i)?,
            },
            2 => Self::Recall {
                binding: Wire::decode(i)?,
                query: Wire::decode(i)?,
                scope: Wire::decode(i)?,
                mode: Wire::decode(i)?,
                limit: Wire::decode(i)?,
                index_wait_ms: Wire::decode(i)?,
                opts: Wire::decode(i)?,
            },
            3 => Self::Read {
                binding: Wire::decode(i)?,
                target: Wire::decode(i)?,
                mode: Wire::decode(i)?,
                level: Wire::decode(i)?,
            },
            4 => Self::Record {
                binding: Wire::decode(i)?,
                kind: Wire::decode(i)?,
                body: Wire::decode(i)?,
                target: Wire::decode(i)?,
                deps: Wire::decode(i)?,
                adopt_as_base: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            5 => Self::Supersede {
                binding: Wire::decode(i)?,
                logical: Wire::decode(i)?,
                body: Wire::decode(i)?,
                expected_head: Wire::decode(i)?,
                adopt_as_base: Wire::decode(i)?,
                carry_rules: Wire::decode(i)?,
                reason: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            6 => Self::Why {
                target: Wire::decode(i)?,
                depth: Wire::decode(i)?,
            },
            7 => Self::WhyNot {
                target: Wire::decode(i)?,
                depth: Wire::decode(i)?,
            },
            8 => Self::Impact {
                target: Wire::decode(i)?,
            },
            9 => Self::ImpactBatch {
                batch: Wire::decode(i)?,
                blobs: Wire::decode(i)?,
            },
            10 => Self::Check {
                binding: Wire::decode(i)?,
                cert_id: Wire::decode(i)?,
                live_pos: Wire::decode(i)?,
                action: Wire::decode(i)?,
                mode: Wire::decode(i)?,
                harness_version: Wire::decode(i)?,
                strict: Wire::decode(i)?,
            },
            11 => Self::Diff {
                from: Wire::decode(i)?,
                to: Wire::decode(i)?,
            },
            12 => Self::Status,
            13 => Self::TxnStatus {
                id: Wire::decode(i)?,
            },
            14 => Self::Validate {
                rule: Wire::decode(i)?,
                verdict: Wire::decode(i)?,
                curvec_seen: Wire::decode(i)?,
                validator: Wire::decode(i)?,
                label: Wire::decode(i)?,
                rationale: Wire::decode(i)?,
                evidence: Wire::decode(i)?,
                from_review: Wire::decode(i)?,
            },
            15 => Self::Raw {
                blobs: Wire::decode(i)?,
                batch: Wire::decode(i)?,
            },
            16 => Self::Shutdown,
            17 => Self::SessionAttach {
                harness: Wire::decode(i)?,
                harness_session: Wire::decode(i)?,
                repo: Wire::decode(i)?,
                head_sha: Wire::decode(i)?,
                branch: Wire::decode(i)?,
                git_branch: Wire::decode(i)?,
            },
            18 => Self::Claim {
                session: Wire::decode(i)?,
                agent: Wire::decode(i)?,
                call: Wire::decode(i)?,
            },
            19 => Self::Updates {
                binding: Wire::decode(i)?,
                ack: Wire::decode(i)?,
                max_items: Wire::decode(i)?,
            },
            20 => Self::Facts {
                harness: Wire::decode(i)?,
                harness_session: Wire::decode(i)?,
                stream: Wire::decode(i)?,
                packets: Wire::decode(i)?,
                skip: Wire::decode(i)?,
            },
            21 => Self::Briefing {
                binding: Wire::decode(i)?,
                budget_chars: Wire::decode(i)?,
            },
            22 => Self::Telemetry {
                since: Wire::decode(i)?,
                limit: Wire::decode(i)?,
            },
            23 => Self::AnchorState {
                scope: Wire::decode(i)?,
                branch: Wire::decode(i)?,
            },
            24 => Self::CheckAnchors {
                scope: Wire::decode(i)?,
                paths: Wire::decode(i)?,
                expected_head: Wire::decode(i)?,
                expected_position: Wire::decode(i)?,
            },
            25 => {
                let branch = Wire::decode(i)?;
                let request = Request::decode(i)?;
                // One level only: no recursion budget to spend.
                if matches!(request, Request::OnBranch { .. }) {
                    return Err(WireError::InvalidEncoding);
                }
                Self::OnBranch {
                    branch,
                    request: Box::new(request),
                }
            }
            26 => Self::Commit {
                binding: Wire::decode(i)?,
                ops: Wire::decode(i)?,
                blobs: Wire::decode(i)?,
                expect_cert_valid: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            27 => Self::WhatIf {
                binding: Wire::decode(i)?,
                ops: Wire::decode(i)?,
                blobs: Wire::decode(i)?,
            },
            28 => Self::BranchCreate {
                name: Wire::decode(i)?,
                from: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            29 => Self::BranchList,
            30 => Self::BranchArchive {
                name: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            31 => Self::Merge {
                binding: Wire::decode(i)?,
                source: Wire::decode(i)?,
                into: Wire::decode(i)?,
                require_certified: Wire::decode(i)?,
                certify: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            32 => Self::Validators {
                action: Wire::decode(i)?,
            },
            33 => Self::Conflicts {
                binding: Wire::decode(i)?,
                branch: Wire::decode(i)?,
                scope: Wire::decode(i)?,
                state: Wire::decode(i)?,
                limit: Wire::decode(i)?,
            },
            34 => Self::ConflictOpen {
                binding: Wire::decode(i)?,
                branch: Wire::decode(i)?,
                a: Wire::decode(i)?,
                b: Wire::decode(i)?,
                reason: Wire::decode(i)?,
                evidence: Wire::decode(i)?,
                from: Wire::decode(i)?,
                expect_cert_valid: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            35 => Self::Resolve {
                binding: Wire::decode(i)?,
                branch: Wire::decode(i)?,
                artifacts: Wire::decode(i)?,
                note: Wire::decode(i)?,
                expect_cert_valid: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            36 => Self::HandoffBegin {
                binding: Wire::decode(i)?,
                summary: Wire::decode(i)?,
                to_agent: Wire::decode(i)?,
                to: Wire::decode(i)?,
            },
            37 => Self::HandoffAccept {
                binding: Wire::decode(i)?,
                id: Wire::decode(i)?,
            },
            38 => Self::Changes {
                binding: Wire::decode(i)?,
                branch: Wire::decode(i)?,
                since_epoch: Wire::decode(i)?,
                scope: Wire::decode(i)?,
                max_items: Wire::decode(i)?,
                wait_ms: Wire::decode(i)?,
            },
            39 => Self::Reindex {
                target: Wire::decode(i)?,
            },
            40 => Self::Mirror {
                action: Wire::decode(i)?,
            },
            41 => Self::SetAccess {
                doc: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            42 => Self::AccessShow,
            43 => Self::AccessCheck {
                principal: Wire::decode(i)?,
                key: Wire::decode(i)?,
                branch: Wire::decode(i)?,
            },
            44 => Self::Shred {
                key: Wire::decode(i)?,
                rev: Wire::decode(i)?,
                with_reviews: Wire::decode(i)?,
                confirm: Wire::decode(i)?,
                client_txn_id: Wire::decode(i)?,
            },
            45 => Self::TeamSync {
                team: Wire::decode(i)?,
            },
            46 => Self::TeamStatus {
                team: Wire::decode(i)?,
            },
            47 => Self::TeamPublishPrepare {
                team: Wire::decode(i)?,
                yes: Wire::decode(i)?,
                confirm: Wire::decode(i)?,
            },
            48 => Self::TeamPublishBegin {
                team: Wire::decode(i)?,
                commit: Wire::decode(i)?,
            },
            49 => Self::TeamPublishRefused {
                team: Wire::decode(i)?,
            },
            50 => Self::TeamOpen {
                team: Wire::decode(i)?,
            },
            51 => Self::TeamAnnounce {
                team: Wire::decode(i)?,
                refname: Wire::decode(i)?,
                oid: Wire::decode(i)?,
                pid: Wire::decode(i)?,
            },
            52 => Self::TeamWithdraw {
                team: Wire::decode(i)?,
                refname: Wire::decode(i)?,
                oid: Wire::decode(i)?,
            },
            53 => Self::TeamNotify {
                team: Wire::decode(i)?,
            },
            54 => Self::TeamLeave {
                team: Wire::decode(i)?,
            },
            55 => Self::TeamWhy {
                team: Wire::decode(i)?,
                path: Wire::decode(i)?,
            },
            56 => Self::TeamRebuild {
                team: Wire::decode(i)?,
            },
            57 => Self::TeamCompact {
                team: Wire::decode(i)?,
            },
            58 => Self::TeamPropose {
                team: Wire::decode(i)?,
                batch: Wire::decode(i)?,
                blobs: Wire::decode(i)?,
            },
            59 => Self::Gc {
                keep_epochs: Wire::decode(i)?,
                apply: Wire::decode(i)?,
            },
            60 => Self::Checkpoint {
                live_pos: Wire::decode(i)?,
            },
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}
impl Wire for Response {
    fn encode(&self, o: &mut Vec<u8>) {
        match self {
            Self::Error { code, detail } => {
                0u8.encode(o);
                code.encode(o);
                detail.encode(o);
            }
            Self::Session { session } => {
                1u8.encode(o);
                session.encode(o);
            }
            Self::Done => 2u8.encode(o),
            Self::Recall {
                items,
                withheld,
                cert_id,
                index,
                limit_clamped,
                omitted,
                estimate,
            } => {
                3u8.encode(o);
                items.encode(o);
                withheld.encode(o);
                cert_id.encode(o);
                index.encode(o);
                limit_clamped.encode(o);
                omitted.encode(o);
                estimate.encode(o);
            }
            Self::Read {
                item,
                payload,
                unavailable,
            } => {
                4u8.encode(o);
                item.encode(o);
                payload.encode(o);
                unavailable.encode(o);
            }
            Self::Committed { result, settling } => {
                5u8.encode(o);
                result.encode(o);
                settling.encode(o);
            }
            Self::Why { proof } => {
                6u8.encode(o);
                proof.encode(o);
            }
            Self::WhyNot { why_not } => {
                7u8.encode(o);
                why_not.encode(o);
            }
            Self::Impact { impact } => {
                8u8.encode(o);
                impact.encode(o);
            }
            Self::ImpactExact { result } => {
                9u8.encode(o);
                result.encode(o);
            }
            Self::Check {
                decision,
                validation,
                cert,
                superseded,
                gate,
                updates_pending,
                named,
            } => {
                10u8.encode(o);
                decision.encode(o);
                validation.encode(o);
                cert.as_deref().cloned().encode(o);
                superseded.encode(o);
                gate.encode(o);
                updates_pending.encode(o);
                named.encode(o);
            }
            Self::Diff { diff } => {
                11u8.encode(o);
                diff.encode(o);
            }
            Self::Status {
                revisions,
                logicals,
                sessions,
                index,
                purge_pending,
            } => {
                12u8.encode(o);
                revisions.encode(o);
                logicals.encode(o);
                sessions.encode(o);
                index.encode(o);
                purge_pending.encode(o);
            }
            Self::TxnStatus {
                committed,
                settling,
            } => {
                13u8.encode(o);
                committed.encode(o);
                settling.encode(o);
            }
            Self::Attached { session, created } => {
                14u8.encode(o);
                session.encode(o);
                created.encode(o);
            }
            Self::Updates { token, items, more } => {
                15u8.encode(o);
                token.encode(o);
                items.encode(o);
                more.encode(o);
            }
            Self::Facts {
                applied_through,
                drift,
            } => {
                16u8.encode(o);
                applied_through.encode(o);
                drift.encode(o);
            }
            Self::Gap { expected } => {
                17u8.encode(o);
                expected.encode(o);
            }
            Self::Briefing {
                stale,
                pending,
                conflicted,
                items,
                summaries,
            } => {
                18u8.encode(o);
                stale.encode(o);
                pending.encode(o);
                conflicted.encode(o);
                items.encode(o);
                summaries.encode(o);
            }
            Self::Telemetry { entries, next } => {
                19u8.encode(o);
                entries.encode(o);
                next.encode(o);
            }
            Self::AnchorState {
                branch,
                watermark,
                anchors,
            } => {
                20u8.encode(o);
                branch.encode(o);
                watermark.encode(o);
                anchors.encode(o);
            }
            Self::WhatIf { result, merge } => {
                21u8.encode(o);
                result.encode(o);
                merge.encode(o);
            }
            Self::Branches { branches } => {
                22u8.encode(o);
                branches.encode(o);
            }
            Self::Merged { result, report } => {
                23u8.encode(o);
                result.encode(o);
                report.encode(o);
            }
            Self::Refused { validation } => {
                24u8.encode(o);
                validation.encode(o);
            }
            Self::Validators { report } => {
                25u8.encode(o);
                report.encode(o);
            }
            Self::Conflicts { items, truncated } => {
                26u8.encode(o);
                items.encode(o);
                truncated.encode(o);
            }
            Self::HandoffBegun { id, cert_id } => {
                27u8.encode(o);
                id.encode(o);
                cert_id.encode(o);
            }
            Self::HandoffAccepted {
                id,
                owner,
                owner_agent,
                summary,
                validation,
                copied,
                skipped,
                dropped_unauthorized,
            } => {
                28u8.encode(o);
                id.encode(o);
                owner.encode(o);
                owner_agent.encode(o);
                summary.encode(o);
                validation.encode(o);
                copied.encode(o);
                skipped.encode(o);
                dropped_unauthorized.encode(o);
            }
            Self::Handoffs { items } => {
                29u8.encode(o);
                items.encode(o);
            }
            Self::Changes {
                items,
                reached,
                more,
            } => {
                30u8.encode(o);
                items.encode(o);
                reached.encode(o);
                more.encode(o);
            }
            Self::Truncated { earliest } => {
                31u8.encode(o);
                earliest.encode(o);
            }
            Self::Reindexed { index } => {
                32u8.encode(o);
                index.encode(o);
            }
            Self::AlreadyOpen { artifacts } => {
                33u8.encode(o);
                artifacts.encode(o);
            }
            Self::Mirror { report } => {
                34u8.encode(o);
                report.encode(o);
            }
            Self::Access {
                doc,
                ids,
                multi_user,
            } => {
                35u8.encode(o);
                doc.encode(o);
                ids.encode(o);
                multi_user.encode(o);
            }
            Self::AccessDecision {
                principal,
                allowed,
                step,
            } => {
                36u8.encode(o);
                principal.encode(o);
                allowed.encode(o);
                step.encode(o);
            }
            Self::Unavailable { target } => {
                37u8.encode(o);
                target.encode(o);
            }
            Self::Shred {
                targets,
                epoch,
                purged,
            } => {
                38u8.encode(o);
                targets.encode(o);
                epoch.encode(o);
                purged.encode(o);
            }
            Self::Proposed { team, id } => {
                39u8.encode(o);
                team.encode(o);
                id.encode(o);
            }
            Self::TeamLines { lines } => {
                40u8.encode(o);
                lines.encode(o);
            }
            Self::TeamPrepared {
                entry,
                listed,
                conflicted,
            } => {
                41u8.encode(o);
                entry.encode(o);
                listed.encode(o);
                conflicted.encode(o);
            }
            Self::Gc { report } => {
                42u8.encode(o);
                report.encode(o);
            }
            Self::Checkpoint { report } => {
                43u8.encode(o);
                report.encode(o);
            }
        }
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(match u8::decode(i)? {
            0 => Self::Error {
                code: Wire::decode(i)?,
                detail: Wire::decode(i)?,
            },
            1 => Self::Session {
                session: Wire::decode(i)?,
            },
            2 => Self::Done,
            3 => Self::Recall {
                items: Wire::decode(i)?,
                withheld: Wire::decode(i)?,
                cert_id: Wire::decode(i)?,
                index: Wire::decode(i)?,
                limit_clamped: Wire::decode(i)?,
                omitted: Wire::decode(i)?,
                estimate: Wire::decode(i)?,
            },
            4 => Self::Read {
                item: Wire::decode(i)?,
                payload: Wire::decode(i)?,
                unavailable: Wire::decode(i)?,
            },
            5 => Self::Committed {
                result: Wire::decode(i)?,
                settling: Wire::decode(i)?,
            },
            6 => Self::Why {
                proof: Wire::decode(i)?,
            },
            7 => Self::WhyNot {
                why_not: Wire::decode(i)?,
            },
            8 => Self::Impact {
                impact: Wire::decode(i)?,
            },
            9 => Self::ImpactExact {
                result: Wire::decode(i)?,
            },
            10 => Self::Check {
                decision: Wire::decode(i)?,
                validation: Wire::decode(i)?,
                cert: Option::<Certificate>::decode(i)?.map(Box::new),
                superseded: Wire::decode(i)?,
                gate: Wire::decode(i)?,
                updates_pending: Wire::decode(i)?,
                named: Wire::decode(i)?,
            },
            11 => Self::Diff {
                diff: Wire::decode(i)?,
            },
            12 => Self::Status {
                revisions: Wire::decode(i)?,
                logicals: Wire::decode(i)?,
                sessions: Wire::decode(i)?,
                index: Wire::decode(i)?,
                purge_pending: Wire::decode(i)?,
            },
            13 => Self::TxnStatus {
                committed: Wire::decode(i)?,
                settling: Wire::decode(i)?,
            },
            14 => Self::Attached {
                session: Wire::decode(i)?,
                created: Wire::decode(i)?,
            },
            15 => Self::Updates {
                token: Wire::decode(i)?,
                items: Wire::decode(i)?,
                more: Wire::decode(i)?,
            },
            16 => Self::Facts {
                applied_through: Wire::decode(i)?,
                drift: Wire::decode(i)?,
            },
            17 => Self::Gap {
                expected: Wire::decode(i)?,
            },
            18 => Self::Briefing {
                stale: Wire::decode(i)?,
                pending: Wire::decode(i)?,
                conflicted: Wire::decode(i)?,
                items: Wire::decode(i)?,
                summaries: Wire::decode(i)?,
            },
            19 => Self::Telemetry {
                entries: Wire::decode(i)?,
                next: Wire::decode(i)?,
            },
            20 => Self::AnchorState {
                branch: Wire::decode(i)?,
                watermark: Wire::decode(i)?,
                anchors: Wire::decode(i)?,
            },
            21 => Self::WhatIf {
                result: Wire::decode(i)?,
                merge: Wire::decode(i)?,
            },
            22 => Self::Branches {
                branches: Wire::decode(i)?,
            },
            23 => Self::Merged {
                result: Wire::decode(i)?,
                report: Wire::decode(i)?,
            },
            24 => Self::Refused {
                validation: Wire::decode(i)?,
            },
            25 => Self::Validators {
                report: Wire::decode(i)?,
            },
            26 => Self::Conflicts {
                items: Wire::decode(i)?,
                truncated: Wire::decode(i)?,
            },
            27 => Self::HandoffBegun {
                id: Wire::decode(i)?,
                cert_id: Wire::decode(i)?,
            },
            28 => Self::HandoffAccepted {
                id: Wire::decode(i)?,
                owner: Wire::decode(i)?,
                owner_agent: Wire::decode(i)?,
                summary: Wire::decode(i)?,
                validation: Wire::decode(i)?,
                copied: Wire::decode(i)?,
                skipped: Wire::decode(i)?,
                dropped_unauthorized: Wire::decode(i)?,
            },
            29 => Self::Handoffs {
                items: Wire::decode(i)?,
            },
            30 => Self::Changes {
                items: Wire::decode(i)?,
                reached: Wire::decode(i)?,
                more: Wire::decode(i)?,
            },
            31 => Self::Truncated {
                earliest: Wire::decode(i)?,
            },
            32 => Self::Reindexed {
                index: Wire::decode(i)?,
            },
            33 => Self::AlreadyOpen {
                artifacts: Wire::decode(i)?,
            },
            34 => Self::Mirror {
                report: Wire::decode(i)?,
            },
            35 => Self::Access {
                doc: Wire::decode(i)?,
                ids: Wire::decode(i)?,
                multi_user: Wire::decode(i)?,
            },
            36 => Self::AccessDecision {
                principal: Wire::decode(i)?,
                allowed: Wire::decode(i)?,
                step: Wire::decode(i)?,
            },
            37 => Self::Unavailable {
                target: Wire::decode(i)?,
            },
            38 => Self::Shred {
                targets: Wire::decode(i)?,
                epoch: Wire::decode(i)?,
                purged: Wire::decode(i)?,
            },
            39 => Self::Proposed {
                team: Wire::decode(i)?,
                id: Wire::decode(i)?,
            },
            40 => Self::TeamLines {
                lines: Wire::decode(i)?,
            },
            41 => Self::TeamPrepared {
                entry: Wire::decode(i)?,
                listed: Wire::decode(i)?,
                conflicted: Wire::decode(i)?,
            },
            42 => Self::Gc {
                report: Wire::decode(i)?,
            },
            43 => Self::Checkpoint {
                report: Box::new(Wire::decode(i)?),
            },
            _ => return Err(WireError::InvalidEncoding),
        })
    }
}

impl Wire for TeamEntry {
    fn encode(&self, o: &mut Vec<u8>) {
        self.payload.encode(o);
        self.tree.encode(o);
        self.seq.encode(o);
        self.parent.encode(o);
        self.proposals.encode(o);
        self.refname.encode(o);
    }
    fn decode(i: &mut Decoder<'_>) -> Result<Self, WireError> {
        Ok(Self {
            payload: Wire::decode(i)?,
            tree: Wire::decode(i)?,
            seq: Wire::decode(i)?,
            parent: Wire::decode(i)?,
            proposals: Wire::decode(i)?,
            refname: Wire::decode(i)?,
        })
    }
}

/// Framing errors: the connection is closed after any of these.
#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    TooLarge(u32),
    Version(u16),
    Kind(u16),
    Body(WireError),
}
impl From<io::Error> for FrameError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
fn write_frame(w: &mut impl Write, kind: u16, body: &[u8]) -> io::Result<()> {
    let len = u32::try_from(body.len())
        .ok()
        .filter(|n| *n <= MAX_FRAME)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(body);
    w.write_all(&out)?;
    w.flush()
}
fn read_frame(r: &mut impl Read, kind: u16) -> Result<Vec<u8>, FrameError> {
    let mut head = [0u8; 8];
    r.read_exact(&mut head)?;
    let len = u32::from_le_bytes(head[..4].try_into().expect("four bytes"));
    let version = u16::from_le_bytes(head[4..6].try_into().expect("two bytes"));
    let k = u16::from_le_bytes(head[6..8].try_into().expect("two bytes"));
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    if version != PROTOCOL_VERSION {
        return Err(FrameError::Version(version));
    }
    if k != kind {
        return Err(FrameError::Kind(k));
    }
    let mut body = vec![0; len as usize];
    r.read_exact(&mut body)?;
    Ok(body)
}
/// Pure decoding of a request body (the cargo-fuzz target, ADR 0008 §5).
pub fn decode_request(body: &[u8]) -> Result<Request, WireError> {
    let mut i = Decoder::new(body, DecodeLimits::IPC);
    let r = Request::decode(&mut i)?;
    if i.remaining() != 0 {
        return Err(WireError::TrailingBytes);
    }
    Ok(r)
}
pub fn write_request(w: &mut impl Write, r: &Request) -> io::Result<()> {
    write_frame(w, KIND_REQUEST, &r.canonical_bytes())
}
pub fn read_request(r: &mut impl Read) -> Result<Request, FrameError> {
    let body = read_frame(r, KIND_REQUEST)?;
    decode_request(&body).map_err(FrameError::Body)
}
pub fn write_response(w: &mut impl Write, e: &Envelope) -> io::Result<()> {
    write_frame(w, KIND_RESPONSE, &e.canonical_bytes())
}
pub fn read_response(r: &mut impl Read) -> Result<Envelope, FrameError> {
    let body = read_frame(r, KIND_RESPONSE)?;
    let mut i = Decoder::new(&body, DecodeLimits::IPC);
    let e = Envelope::decode(&mut i).map_err(FrameError::Body)?;
    if i.remaining() != 0 {
        return Err(FrameError::Body(WireError::TrailingBytes));
    }
    Ok(e)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn requests() -> Vec<Request> {
        let s = [3u8; 16];
        vec![
            Request::AnchorState {
                scope: "code:repo".into(),
                branch: Some("feature/x".into()),
            },
            Request::CheckAnchors {
                scope: "code:repo".into(),
                paths: vec!["a.rs".into()],
                expected_head: vec![1; 20],
                expected_position: vec![2; 32],
            },
            Request::SessionStart {
                harness: "claude".into(),
                repo: "r".into(),
                head_sha: "abc".into(),
                parent: Some([1; 16]),
                branch: None,
                git_branch: Some("main".into()),
            },
            Request::SessionEnd { session: s },
            Request::Recall {
                binding: Binding::root(s),
                query: "db".into(),
                scope: "repo".into(),
                mode: Mode::Certified,
                limit: 8,
                index_wait_ms: 200,
                opts: RecallOpts {
                    kinds: vec![RecordKind::Decision],
                    dir: Some("src/".into()),
                    level: Some(levels::Level::Abstract),
                    budget_tokens: Some(800),
                },
            },
            Request::Read {
                binding: Binding::Call {
                    id: "toolu_01".into(),
                },
                target: Target::Handle("0123456789ab.2".into()),
                mode: Mode::Advisory,
                level: Some(levels::Level::Outline),
            },
            Request::Record {
                binding: Binding::Key {
                    harness: "codex".into(),
                    harness_session: "t1".into(),
                    agent: Some("t2".into()),
                },
                kind: RecordKind::Plan,
                body: b"plan".to_vec(),
                target: WriteTarget::Create {
                    key: "plan".into(),
                    scope_lane: "repo".into(),
                },
                deps: vec![Dep {
                    target: Target::Pinned {
                        logical: LogicalId(1),
                        rev: RevisionId(2),
                    },
                    kind: EdgeKind::Cur,
                }],
                adopt_as_base: false,
                client_txn_id: Some([9; 16]),
            },
            Request::Supersede {
                binding: Binding::Session {
                    session: s,
                    agent: Some("a".into()),
                },
                logical: LogicalId(1),
                body: vec![1, 2],
                expected_head: RevisionId(3),
                adopt_as_base: true,
                carry_rules: true,
                reason: "why".into(),
                client_txn_id: None,
            },
            Request::Why {
                target: Target::Logical(LogicalId(0)),
                depth: 3,
            },
            Request::WhyNot {
                target: Target::Key("db".into()),
                depth: 2,
            },
            Request::Impact {
                target: Target::Logical(LogicalId(4)),
            },
            Request::ImpactBatch {
                batch: Batch::new(vec![Op::RetractBase {
                    rev: RevisionId(0).into(),
                }]),
                blobs: vec![b"x".to_vec()],
            },
            Request::Check {
                binding: Binding::root(s),
                cert_id: Some([5; 32]),
                live_pos: vec![("repo".into(), vec![1])],
                action: Some(Action {
                    tool: ToolClass::Patch,
                    paths: vec!["a.rs".into()],
                    command: None,
                }),
                mode: Some(GateMode::Enforce),
                harness_version: "0.163.0".into(),
                strict: false,
            },
            Request::Diff {
                from: Epoch(1),
                to: Epoch(4),
            },
            Request::Status,
            Request::TxnStatus { id: [7; 16] },
            Request::Validate {
                rule: RuleId(2),
                verdict: Verdict::Verified,
                curvec_seen: vec![(LogicalId(0), RevisionId(1))],
                validator: "human".into(),
                label: Some(crate::docs::Label::Reinforcement),
                rationale: "checked".into(),
                evidence: vec!["db@1".into()],
                from_review: Some(ArtifactId(3)),
            },
            Request::Raw {
                blobs: vec![b"x".to_vec()],
                batch: Batch::new(Vec::new()),
            },
            Request::Shutdown,
            Request::Validators {
                action: ValidatorsAction::Retry {
                    key: Some([4; 32]),
                    failed: false,
                },
            },
            Request::Validators {
                action: ValidatorsAction::Check,
            },
            Request::Conflicts {
                binding: None,
                branch: Some("dev".into()),
                scope: Some("repo".into()),
                state: ConflictState::Review,
                limit: 9,
            },
            Request::ConflictOpen {
                binding: Some(Binding::root([1; 16])),
                branch: None,
                a: Target::Key("a".into()),
                b: Some(Target::KeyRev {
                    key: "b".into(),
                    rev: RevisionId(3),
                }),
                reason: "contradicts".into(),
                evidence: vec!["a@1".into()],
                from: Some(ConflictFrom::Review(ArtifactId(2))),
                expect_cert_valid: true,
                client_txn_id: Some([3; 16]),
            },
            Request::Resolve {
                binding: None,
                branch: None,
                artifacts: vec![ArtifactId(1), ArtifactId(4)],
                note: "fixed".into(),
                expect_cert_valid: false,
                client_txn_id: None,
            },
            Request::HandoffBegin {
                binding: Binding::root([1; 16]),
                summary: "half done".into(),
                to_agent: Some("reviewer".into()),
                to: Some("bob".into()),
            },
            Request::HandoffAccept {
                binding: Binding::root([2; 16]),
                id: Some([5; 16]),
            },
            Request::HandoffAccept {
                binding: Binding::root([2; 16]),
                id: None,
            },
            Request::Changes {
                binding: None,
                branch: Some("dev".into()),
                since_epoch: Epoch(4),
                scope: Some("repo".into()),
                max_items: 50,
                wait_ms: 30_000,
            },
            Request::Reindex {
                target: ReindexTarget::All,
            },
            Request::Mirror {
                action: MirrorAction::Export {
                    branch: Some("dev".into()),
                    project: "/p".into(),
                    force: true,
                    adopt: false,
                    readable_ok: false,
                    rebuild: true,
                },
            },
            Request::Mirror {
                action: MirrorAction::Proposals {
                    branch: None,
                    project: "/p".into(),
                },
            },
            Request::Mirror {
                action: MirrorAction::Status {
                    project: "/p".into(),
                },
            },
            Request::Mirror {
                action: MirrorAction::Prune {
                    project: "/p".into(),
                    older_than_secs: 86_400,
                },
            },
            Request::SetAccess {
                doc: AccessDoc {
                    version: 1,
                    owner: "alice".into(),
                    principals: [("alice".into(), 501), ("bob".into(), 502)].into(),
                    groups: [("g".into(), ["bob".to_owned()].into())].into(),
                    lanes: [("repo".into(), LaneEntry::code_default())].into(),
                    code_lanes: LaneEntry::code_default(),
                    personal_egress: true,
                    default_lane: LaneEntry::owner_only(),
                    team_lanes: None,
                },
                client_txn_id: Some([3; 16]),
            },
            Request::AccessShow,
            Request::Gc {
                keep_epochs: Some(100),
                apply: true,
            },
            Request::Gc {
                keep_epochs: None,
                apply: false,
            },
            Request::Checkpoint { live_pos: None },
            Request::Checkpoint {
                live_pos: Some(vec![("repo".into(), vec![7])]),
            },
            Request::AccessCheck {
                principal: "bob".into(),
                key: "db.engine".into(),
                branch: Some("f".into()),
            },
            Request::Shred {
                key: "vendor/keys".into(),
                rev: Some(RevisionId(4)),
                with_reviews: true,
                confirm: false,
                client_txn_id: Some([4; 16]),
            },
            Request::SessionAttach {
                harness: "claude".into(),
                harness_session: "abc".into(),
                repo: "r".into(),
                head_sha: "h".into(),
                branch: Some("b".into()),
                git_branch: None,
            },
            Request::Claim {
                session: s,
                agent: None,
                call: "toolu_02".into(),
            },
            Request::Updates {
                binding: Binding::root(s),
                ack: Some(4),
                max_items: 20,
            },
            Request::Facts {
                harness: "codex".into(),
                harness_session: "t1".into(),
                stream: [8; 16],
                packets: vec![Packet {
                    seq: 1,
                    agent: None,
                    fact: Fact::StreamEnd,
                }],
                skip: Some((2, 5)),
            },
            Request::Briefing {
                binding: Some(Binding::root(s)),
                budget_chars: 1500,
            },
            Request::Telemetry {
                since: 3,
                limit: 100,
            },
            Request::OnBranch {
                branch: BranchSel::Named("feature/x".into()),
                request: Box::new(Request::Status),
            },
            Request::OnBranch {
                branch: BranchSel::Session(Binding::root(s)),
                request: Box::new(Request::Diff {
                    from: Epoch(1),
                    to: Epoch(2),
                }),
            },
            Request::Commit {
                binding: Binding::root(s),
                ops: vec![Op::AssertBase {
                    rev: RevisionId(1).into(),
                }],
                blobs: vec![b"x".to_vec()],
                expect_cert_valid: true,
                client_txn_id: Some([3; 16]),
            },
            Request::WhatIf {
                binding: Binding::root(s),
                ops: Vec::new(),
                blobs: Vec::new(),
            },
            Request::BranchCreate {
                name: "b".into(),
                from: Some("main".into()),
                client_txn_id: Some([3; 16]),
            },
            Request::BranchList,
            Request::BranchArchive {
                name: "b".into(),
                client_txn_id: None,
            },
            Request::Merge {
                binding: None,
                source: "b".into(),
                into: Some("main".into()),
                require_certified: true,
                certify: vec!["plan".into()],
                client_txn_id: Some([4; 16]),
            },
        ]
    }
    fn responses() -> Vec<Response> {
        vec![
            Response::AnchorState {
                branch: BranchId(2),
                watermark: Some(vec![1; 32]),
                anchors: vec![AnchorEntry {
                    logical: LogicalId(1),
                    key: "code:repo/a.rs".into(),
                    head: RevisionId(2),
                    content: [3; 32],
                    base: true,
                    breaks: vec![ArtifactId(4)],
                    descriptor: vec![5],
                }],
            },
            Response::Check {
                decision: Decision::Warn,
                validation: Validation::Empty,
                cert: None,
                superseded: Vec::new(),
                gate: Some(Decision::Deny),
                updates_pending: 2,
                named: vec![NamedRead {
                    key: "db".into(),
                    agent: Some("c1".into()),
                    read: RevisionId(1),
                    current: Some(RevisionId(2)),
                    summary: Summary::Certified,
                }],
            },
            Response::Attached {
                session: [1; 16],
                created: true,
            },
            Response::Updates {
                token: 7,
                items: vec![UpdateItem {
                    logical: LogicalId(1),
                    key: "db".into(),
                    cert_rev: RevisionId(2),
                    current: Some(RevisionId(3)),
                    summary: Summary::Stale(StaleReason::HeadSuperseded),
                }],
                more: false,
            },
            Response::Facts {
                applied_through: 9,
                drift: vec![DriftReport::default()],
            },
            Response::Gap { expected: 4 },
            Response::Briefing {
                stale: 1,
                pending: 2,
                conflicted: 0,
                items: Vec::new(),
                summaries: Vec::new(),
            },
            Response::Telemetry {
                entries: vec![
                    TelemetryEntry::Skip {
                        stream: [0; 16],
                        from: 1,
                        to: 2,
                    },
                    TelemetryEntry::Unclaimed { epoch: Epoch(3) },
                    TelemetryEntry::Write {
                        session: [2; 16],
                        agent: None,
                        with_deps: true,
                        epoch: Epoch(4),
                    },
                ],
                next: 3,
            },
            Response::WhatIf {
                result: CommitResult {
                    epoch: Epoch(2),
                    allocations: Allocations::default(),
                    net_delta: NetDelta::default(),
                    l0_flips: Vec::new(),
                    status_diff: vec![RevisionId(1)],
                },
                merge: Some(MergeReport::default()),
            },
            Response::Branches {
                branches: vec![BranchEntry {
                    id: BranchId(1),
                    name: "b".into(),
                    parent: Some(MAIN),
                    fork_epoch: Epoch(3),
                    archived: false,
                }],
            },
            Response::Committed {
                result: CommitResult {
                    epoch: Epoch(5),
                    allocations: Allocations::default(),
                    net_delta: NetDelta::default(),
                    l0_flips: Vec::new(),
                    status_diff: Vec::new(),
                },
                settling: true,
            },
            Response::TxnStatus {
                committed: Some((
                    Epoch(5),
                    CommitResult {
                        epoch: Epoch(5),
                        allocations: Allocations::default(),
                        net_delta: NetDelta::default(),
                        l0_flips: Vec::new(),
                        status_diff: Vec::new(),
                    },
                )),
                settling: true,
            },
            Response::Merged {
                result: CommitResult {
                    epoch: Epoch(4),
                    allocations: Allocations::default(),
                    net_delta: NetDelta::default(),
                    l0_flips: Vec::new(),
                    status_diff: Vec::new(),
                },
                report: MergeReport {
                    source: BranchId(1),
                    convergent: 2,
                    ..MergeReport::default()
                },
            },
            Response::Refused {
                validation: Validation::Invalid {
                    reason: InvalidReason::BranchMismatch,
                    diffs: Vec::new(),
                },
            },
            Response::Conflicts {
                items: vec![ConflictItem {
                    kind: "conflict".into(),
                    artifacts: vec![ArtifactId(0), ArtifactId(1)],
                    sides: vec![ConflictSide {
                        rev: RevisionId(2),
                        key: "a".into(),
                        current: false,
                    }],
                    reason: "r".into(),
                    origin: "agent".into(),
                    rule: Some(RuleId(1)),
                    marks: vec!["side superseded".into()],
                    evidence: vec!["a@2".into()],
                    candidate: Some(4),
                }],
                truncated: true,
            },
            Response::HandoffBegun {
                id: [5; 16],
                cert_id: [6; 32],
            },
            Response::HandoffAccepted {
                id: [5; 16],
                owner: [1; 16],
                owner_agent: Some("a".into()),
                summary: "s".into(),
                validation: Validation::Valid,
                copied: 3,
                skipped: 1,
                dropped_unauthorized: 2,
            },
            Response::Changes {
                items: vec![ChangeItem {
                    epoch: Epoch(5),
                    logical: LogicalId(1),
                    rev: RevisionId(2),
                    key: "k".into(),
                    summary: Summary::Certified,
                }],
                reached: Epoch(7),
                more: true,
            },
            Response::Truncated { earliest: Epoch(9) },
            Response::Reindexed {
                index: IndexReport {
                    fts: IndexState::Rebuilding { done: 3, total: 9 },
                    vectors: IndexState::Disabled,
                },
            },
            Response::Status {
                revisions: 4,
                logicals: 3,
                sessions: 1,
                index: IndexReport {
                    fts: IndexState::Lagging {
                        watermark: Epoch(2),
                        head_epoch: Epoch(5),
                    },
                    vectors: IndexState::Failed {
                        error: "disk full".into(),
                    },
                },
                purge_pending: vec![Epoch(9)],
            },
            Response::Recall {
                items: Vec::new(),
                withheld: Vec::new(),
                cert_id: Some([7; 32]),
                index: IndexReport {
                    fts: IndexState::Ready {
                        watermark: Epoch(5),
                    },
                    vectors: IndexState::Disabled,
                },
                limit_clamped: true,
                omitted: 3,
                estimate: Some("bytes/4 v1".into()),
            },
            Response::AlreadyOpen {
                artifacts: vec![ArtifactId(4), ArtifactId(5)],
            },
            Response::Access {
                doc: None,
                ids: vec![
                    ("alice".into(), PrincipalId(0)),
                    ("bob".into(), PrincipalId(16)),
                ],
                multi_user: false,
            },
            Response::AccessDecision {
                principal: PrincipalId(16),
                allowed: false,
                step: "acl".into(),
            },
            Response::Unavailable {
                target: "billing/notes".into(),
            },
            Response::Gc {
                report: GcSummary {
                    applied: true,
                    keep_epochs: 100,
                    e0: Epoch(300),
                    cutoff: Epoch(180),
                    cause: GcCause::HeldSnapshot,
                    held: Epoch(180),
                    payloads: 2,
                    bytes: 140,
                    kept_k1: 9,
                    kept_k2: 1,
                    kept_k3: 4,
                    kept_k4: 1,
                    rechecked_out: 1,
                    generation: 3,
                    now: Epoch(302),
                    purged: true,
                },
            },
            Response::Checkpoint {
                report: Box::new(CheckpointReport {
                    epoch: Epoch(12),
                    log_checksum: [4; 32],
                    protocol: PROTOCOL_VERSION,
                    log_format: 7,
                    lazy_budget: Some(1_000_000),
                    read_settle_ms: 50,
                    keep_epochs: 10_000,
                    pid: 77,
                    exe: "/bin/ctxd".into(),
                    exe_blake3: "ab".repeat(32),
                    live_pos_given: false,
                    branches: vec![CheckpointBranch {
                        id: MAIN,
                        name: "main".into(),
                        kernel_digest: [1; 32],
                        derived_digest: [2; 32],
                    }],
                    certs: vec![CheckpointCert {
                        sources: vec!["session".into()],
                        cert: Certificate {
                            cert_id: [5; 32],
                            session_id: [6; 16],
                            principal: PrincipalId::STORE_OWNER,
                            branch: MAIN,
                            issued_epoch: Epoch(3),
                            log_checksum_at_issue: [7; 32],
                            code_commit: String::new(),
                            watermarks: Vec::new(),
                            entries: Vec::new(),
                            vector: Vec::new(),
                            strict_no_aba: false,
                        },
                        live_pos: vec![("repo".into(), vec![1])],
                        check: CertCheck::Verdict(Validation::Valid),
                    }],
                }),
            },
            Response::Shred {
                targets: vec![ShredTarget {
                    content: [9; 32],
                    what: "body".into(),
                    branch: "main".into(),
                    key: "vendor/keys".into(),
                    rev: RevisionId(4),
                }],
                epoch: Some(Epoch(12)),
                purged: false,
            },
            Response::Mirror {
                report: MirrorReport {
                    lines: vec!["exported".into()],
                    proposals: vec![MirrorProposal {
                        key: "db/engine".into(),
                        base_rev: RevisionId(3),
                        kind: "Decision".into(),
                        new_body: "use sqlite".into(),
                    }],
                    added: vec!["repo/Fact/x.md".into()],
                    deleted: vec!["old".into()],
                },
            },
            Response::Handoffs {
                items: vec![HandoffInfo {
                    id: [5; 16],
                    owner: [1; 16],
                    owner_agent: None,
                    to_agent: Some("b".into()),
                    summary: "s".into(),
                    epoch: Epoch(4),
                    reads: 2,
                }],
            },
            Response::Validators {
                report: ValidatorsReport {
                    retried: 2,
                    check: vec!["ok".into()],
                    ..ValidatorsReport::default()
                },
            },
        ]
    }
    /// `OnBranch` nests one level only.
    #[test]
    fn on_branch_does_not_nest() {
        let nested = Request::OnBranch {
            branch: BranchSel::Named("a".into()),
            request: Box::new(Request::OnBranch {
                branch: BranchSel::Named("b".into()),
                request: Box::new(Request::Status),
            }),
        };
        assert_eq!(
            Request::from_bytes(&nested.canonical_bytes()),
            Err(WireError::InvalidEncoding)
        );
    }
    #[test]
    fn new_responses_round_trip() {
        for r in responses() {
            let env = Envelope {
                epoch: Epoch(1),
                response: r,
                redaction: Some(Redaction {
                    redacted: 2,
                    redacted_references: 1,
                    nodes: vec![NodeRedaction {
                        rev: RevisionId(3),
                        rule: Some(RuleId(4)),
                        premises: 5,
                        rules: 6,
                    }],
                    vector_size: vec![([7; 32], 8)],
                }),
            };
            let mut buf = Vec::new();
            write_response(&mut buf, &env).unwrap();
            assert_eq!(read_response(&mut buf.as_slice()).unwrap(), env);
        }
    }
    #[test]
    fn every_request_round_trips_through_a_frame() {
        for r in requests() {
            let mut buf = Vec::new();
            write_request(&mut buf, &r).unwrap();
            assert_eq!(read_request(&mut buf.as_slice()).unwrap(), r);
        }
    }
    #[test]
    fn framing_rejects_version_kind_size_and_trailing_bytes() {
        let mut buf = Vec::new();
        write_request(&mut buf, &Request::Status).unwrap();
        let mut bad = buf.clone();
        bad[4] = 8;
        assert!(matches!(
            read_request(&mut bad.as_slice()),
            Err(FrameError::Version(8))
        ));
        let mut bad = buf.clone();
        bad[6] = KIND_RESPONSE as u8;
        assert!(matches!(
            read_request(&mut bad.as_slice()),
            Err(FrameError::Kind(_))
        ));
        let mut bad = buf.clone();
        bad[..4].copy_from_slice(&(MAX_FRAME + 1).to_le_bytes());
        assert!(matches!(
            read_request(&mut bad.as_slice()),
            Err(FrameError::TooLarge(_))
        ));
        let mut body = Request::Status.canonical_bytes();
        body.push(0);
        assert_eq!(decode_request(&body), Err(WireError::TrailingBytes));
    }
    #[test]
    fn decoding_garbage_never_panics() {
        // A cheap in-tree stand-in for the cargo-fuzz target: every prefix and
        // every single-byte corruption of valid requests decodes or errors.
        for r in requests() {
            let body = r.canonical_bytes();
            for n in 0..body.len() {
                let _ = decode_request(&body[..n]);
                for v in [0u8, 0x7F, 0xFF] {
                    let mut b = body.clone();
                    b[n] = v;
                    let _ = decode_request(&b);
                }
            }
        }
    }
}
