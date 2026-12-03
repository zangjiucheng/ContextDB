# Architecture

This page shows how ContextDB's processes, crates and files fit together.
The normative semantics are in [SPEC.md](../SPEC.md). Each design decision
has an ADR under [docs/adr/](adr/), cited below as "ADR nnnn".

## 1. System context

Agents work through their harness. A harness reaches ContextDB through two
paths:

- **MCP tools** (`ctx-mcp`), to read and write context;
- **hooks** (`ctx-hook`), so that edits are checked and recorded without the
  agent having to ask.

A trusted observer reports code changes. One `ctxd` per data directory is
the only writer. A team shares records through the git remote the code
already goes to (§9).

```mermaid
flowchart LR
  subgraph Harnesses
    CC["Claude Code<br/>(+ subagents)"]
    CX["Codex CLI<br/>(+ subagent threads)"]
    OC["OpenCode 2.0<br/>(+ child sessions)"]
    AG["Antigravity (agy)<br/>(+ child conversations)"]
  end
  subgraph Clients["Per-call client processes"]
    MCP["ctx-mcp<br/>MCP stdio server"]
    HOOK["ctx-hook<br/>hook adapter"]
    PLUG["OpenCode plugin<br/>.opencode/plugins/contextdb"]
  end
  subgraph Observer["Trusted observer"]
    GH["git hooks<br/>post-commit / checkout / merge"]
    WATCH["ctx anchors watch / scan"]
  end
  CTX["ctx CLI<br/>admin, setup, ui"]
  CTXD[("ctxd<br/>one per data dir")]
  DATA[("data dir<br/>op_log · blobs · session log · projections")]
  REMOTE[("git remote<br/>team chain refs/contextdb/team/*")]

  CC -- "MCP tools" --> MCP
  CX -- "MCP tools" --> MCP
  OC -- "MCP tools (code mode)" --> MCP
  AG -- "MCP tools (plugin)" --> MCP
  CC -- "command hooks" --> HOOK
  CX -- "command hooks" --> HOOK
  AG -- "command hooks (plugin)" --> HOOK
  OC -- "plugin hooks" --> PLUG
  PLUG -- "Claude-shaped stdin" --> HOOK
  MCP -- agent.sock --> CTXD
  HOOK -- agent.sock --> CTXD
  HOOK -. "outbox when ctxd is down" .-> DATA
  GH --> WATCH
  WATCH -- observer.sock --> CTXD
  CTX -- admin.sock --> CTXD
  CTX -. "ctx ui: read-only op_log replay" .-> DATA
  CTXD --> DATA
  GH -- "fetch: import · push: publish (§9)" --> REMOTE
```

## 2. Processes, sockets and channels

The socket a request arrives on decides its **channel**; the request never
claims an identity. Each channel may submit only its own kinds of writes
(SPEC §2.5 A7, ADR 0008 §2):

- only the observer channel writes code anchors and watermarks;
- only the admin channel writes validation records and policy.

```mermaid
flowchart TB
  subgraph ctxd["ctxd process"]
    direction TB
    A["agent.sock<br/>channel Agent"]
    O["observer.sock<br/>channel Observer"]
    D["admin.sock<br/>channel Admin"]
    SVC["service<br/>sessions · certificates · gating · anchors routing"]
    ACT["commit actor<br/>single writer, group commit"]
    SNAP["published Snapshot<br/>epoch-pinned, arc-swap"]
    A --> SVC
    O --> SVC
    D --> SVC
    SVC -- "writes" --> ACT
    SVC -- "reads" --> SNAP
    ACT -- "publish per group" --> SNAP
  end
  LEASE["ctxd.lease<br/>pid · protocol · sockets"]
  LOCK["LOCK (flock)<br/>single instance"]
  ctxd --- LEASE
  ctxd --- LOCK
  SVC_MGR["launchd / systemd --user<br/>ctx service"] -- "starts, restarts on failure" --> ctxd
```

- **Discovery.** Clients find `ctxd` through `ctxd.lease` and refuse a
  protocol mismatch; all four binaries ship from one build.
- **Service.** `ctx setup` installs the per-repository login service. A
  `ctxd` started by hand is left alone.

## 3. Crates

Product crates, with arrows pointing at dependencies. `contextdb-model` is
the dependency-free vocabulary (ids, the Ops, wire encoding).
`contextdb-oracle` is an independent reference implementation that core
uses only for its paranoid self-checks.

```mermaid
flowchart BT
  model["contextdb-model<br/>ids · typed Ops · wire"]
  oracle["contextdb-oracle<br/>InputModel · Jacobi · Kahn"]
  core["contextdb-core<br/>kernel · branches · certificates"]
  store["contextdb-store<br/>op_log · blobs · projections · session log"]
  proto["contextdb-proto<br/>IPC · lease · client · gate · outbox"]
  anchors["contextdb-anchors<br/>file observer: Git OID capture, classify"]
  symbols["contextdb-symbols<br/>tree-sitter extraction, normaliser"]
  team["contextdb-team<br/>team doc · CXTB · signed chain · replica"]
  daemon["contextdb-daemon<br/>ctxd"]
  mcp["contextdb-mcp<br/>ctx-mcp"]
  hooks["contextdb-hooks<br/>ctx-hook"]
  cli["contextdb-cli<br/>ctx"]

  oracle --> model
  core --> model
  core --> oracle
  store --> core
  proto --> core
  anchors --> proto
  symbols --> anchors
  team --> core
  daemon --> store
  daemon --> team
  daemon --> proto
  daemon --> anchors
  mcp --> daemon
  mcp --> proto
  hooks --> proto
  cli --> daemon
  cli --> store
  cli --> symbols
  cli --> team
```

Two splits are deliberate:

- **`ctxd` never links `contextdb-symbols`.** The daemon's live path never
  parses source (ADR 0012); symbol hashing happens in the observer.
- **`ctx-hook` links only `proto` and `model`.** It stays small and fast:
  it runs on every tool call.

Verification crates (`testkit`, `harness`, `workload`, `bench`) and the
separate `contextdb-dd` research workspace are left out.

## 4. Inside ctxd: one write

Writes go through a single actor. It commits queued writes as a group:

1. settle any previous frontier before entering the kernel;
2. append the group's frames to the op_log with **one** sync;
3. only then publish the new epoch's snapshot;
4. only then acknowledge. A deferred commit ends the group; later queued
   writes are resubmitted in order.

Readers hold an epoch-pinned snapshot and never see half a group (ADR 0006,
ADR 0008 §3).

```mermaid
sequenceDiagram
  autonumber
  participant C as client (ctx-mcp / ctx-hook / observer)
  participant S as service
  participant A as commit actor
  participant St as store
  participant K as kernel (core)
  participant P as published snapshot
  C->>S: Request (Record, Commit, Merge, ...)
  S->>S: resolve session / binding, deps, channel rules
  S->>A: WriteRequest (batch + blobs + client_txn_id)
  A->>St: group of queued writes
  St->>St: settle prior frontier
  St->>St: idempotency (client_txn_id) and capacity checks
  St->>K: apply batch: staging, admission, cycle check, maintenance
  K-->>St: CommitResult (input result; diffs when settled)
  St->>St: blobs to pack, frame to op_log (hash chain), one sync per group
  St-->>A: committed group
  A->>P: publish Snapshot(epoch) via arc-swap
  A-->>S: results
  S-->>C: Committed / error
```

A failed sync poisons the store until a fresh process opens it, so an
acknowledged write is always durable. SQLite projections and the FTS recall
index are updated after the log. They can be rebuilt from it and are never
read past their watermark.

## 5. The data directory

```mermaid
flowchart LR
  subgraph dir["&lt;data dir&gt; (.contextdb/db)"]
    LOG["log/seg-*.log<br/>op_log: checksummed, hash-chained frames<br/>THE source of truth"]
    BLOBS["blobs/pack-*<br/>self-verifying payload records"]
    KEYS["keys/keylog-*<br/>one encryption key per content"]
    GC["gc/ledger<br/>collected key positions and generations"]
    COMPACT["compact/*.new<br/>offline compaction scratch files"]
    SESS["sessions/seg-*.log<br/>session log: sessions, read ledgers,<br/>certificates, hook facts, telemetry"]
    PROJ["projections(.v3).sqlite<br/>diff_log · head/base history · branches"]
    REC["recall.sqlite<br/>FTS5 over key, kind, scope, payload"]
    OUT["outbox/*<br/>per hook stream, at-least-once facts"]
    RUN["run/*.sock · ctxd.lease · LOCK"]
    SNAPF["snapshots<br/>input-layer accelerators"]
  end
  LOG -- "replay rebuilds" --> PROJ
  LOG -- "replay rebuilds" --> REC
  LOG -- "replay checked against" --> SNAPF
  KEYS -- "authenticate and decrypt" --> BLOBS
  GC -- "exclude collected key positions" --> KEYS
  COMPACT -. "verify, sync, atomic rename" .-> BLOBS
  OUT -- "delivered idempotently per (stream, seq)" --> SESS
```

- **Source of truth.** Only `log/` defines kernel state.
- **Never feeds the kernel.** The session log is a second hash-chained log
  family for agent-side records.
- **Rebuildable.** Everything in SQLite can be dropped and rebuilt
  (`ctx doctor --rebuild`).
- **Format compatibility.** Formats 6 and 7 can coexist, in that order,
  without rewriting old segments. The first format-7 change persists a
  version barrier before changing GC/key state; old binaries refuse it.
  Earlier incompatible formats require explicit `ctx migrate` with a
  backup. A program downgrade after the barrier needs the earlier backup.

## 6. The kernel

`Kernel` holds the branch table, the global key namespace and the global id
counters. Every branch is an ordinary single-branch `Db` that holds only the
objects visible in it, under local ids. Ids are mapped at the boundary
(SD19, ADR 0013).

Inside a `Db`, a batch goes through these steps:

1. it is staged;
2. it is admitted: CAS, the kind admission matrix, the rule canonical form,
   policy;
3. it is checked for cycles on an incrementally maintained topological order;
4. the derived state is maintained incrementally:
   - support counts and witnesses (L0);
   - the L1/L2 certification columns;
   - semantic gates.

```mermaid
flowchart TB
  subgraph K["Kernel"]
    BT["branch table · sync points<br/>global keys and ids"]
    MAIN["main: Db"]
    BR["branch b: Db (copy-on-write)"]
    MERGE["kernel_merge<br/>merge base by containment, 3-way,<br/>Conflict artifacts, certify"]
    WI["whatif<br/>undo-journal dry run"]
  end
  subgraph DB["Db (one branch)"]
    STAGE["stage / txn<br/>CAS · admission (§2.5) · canonical rules"]
    PK["PearceKelly<br/>incremental topological order, cycle check"]
    CNT["Counting engine<br/>unsat · support · witness (L0)"]
    LAY["LayerColumns<br/>L1 / L2 · semantic gate · stale reason"]
    Q["queries<br/>why · why_not · impact · diff · certificates"]
  end
  BV["BranchView<br/>global-id reads"]
  ORA["contextdb-oracle<br/>InputModel + Jacobi / Kahn"]
  BT --- MAIN
  BT --- BR
  MERGE --> MAIN
  STAGE --> PK --> CNT --> LAY
  LAY --> Q
  MAIN -.-> DB
  BV --> Q
  ORA -. "exact comparison: property tests,<br/>paranoid builds, store open self-check" .-> CNT
```

- **Rules.** A rule's conclusion holds when the rule is enabled, has at
  least one premise, and every premise literal holds (SD3).
- **Reference-only rules.** A rule with only `Ref` incidences records
  references and never supports its conclusion (SPEC v1.6.11).
- **Pure state.** Derived state is a pure function of committed inputs.
- **Two independent checks.** Two oracles, plus a full-recompute engine,
  check the incremental engine exactly.

## 7. Hooks and gating

Every harness turns a tool call into the same check. The hook asks `ctxd`
to validate the session's certificate (the reads it relied on) for this
action:

- `warn` explains which reads changed;
- `enforce` denies.

Facts that must not be lost go through the outbox when `ctxd` is
unreachable (ADR 0010, ADR 0014, ADR 0020).

```mermaid
sequenceDiagram
  autonumber
  participant H as harness
  participant P as OpenCode plugin (OpenCode only)
  participant K as ctx-hook (harness)
  participant D as ctxd (agent.sock)
  participant OB as outbox
  H->>P: tool.hook("execute.before")
  P->>K: pre-tool-use, Claude-shaped stdin
  Note over H,K: Claude Code and Codex run ctx-hook directly
  K->>D: SessionAttach + Check(action, mode)
  alt ctxd answers within timeout_ms (500 ms default)
    D-->>K: Validation + Decision (allow / warn / deny)
  else unavailable
    K->>OB: append Gate fact
    K-->>H: notice, or deny when fail-closed
  end
  K-->>P: hookSpecificOutput (deny reason / additionalContext)
  P-->>H: throw (deny) or append the warning to the tool result
  H->>K: post-tool-use (after the edit)
  K->>OB: append Action fact
  OB->>D: Facts(stream, seq...) delivered at least once
```

- **Binding a session:**
  - hook events bind by the harness `session_id`;
  - Codex MCP calls bind by the `sessionId`/`threadId` in `_meta`;
  - OpenCode MCP calls bind by `_meta["ai.opencode/sessionID"]`;
  - Antigravity (`agy`) MCP calls bind by `_meta["antigravity.google/conversation_id"]`;
  - Claude Code MCP calls are claimed through the tool-use id the
    PreToolUse hook saw.
- **Getting context to the agent.** The briefing (SessionStart) and the
  changed reads (UserPromptSubmit / PreInvocation) are injected as context.
  OpenCode has no context hook, so its plugin adds them to the system prompt
  of every model request instead. Antigravity injects `injectSteps` from
  `SessionStart` and `PreInvocation`, and queues `PreToolUse` warnings and
  `Stop` drift notices onto the next `PreInvocation`.

## 8. Code anchors

A code anchor makes a file, or a symbol inside a file, a record. Only the
trusted observer channel writes anchors. An observer submits its captures
and classifications for a scope as one batch, together with a CAS on the
scope's `ObserverWatermark`.

Freshness is decided at read time: the committed watermark is compared with
the live position. A lagging observer makes dependents
`PENDING(ObservationLag)`, never silently certified (SD14b, SD18,
ADR 0011/0012).

```mermaid
flowchart LR
  subgraph repo["Git working tree"]
    F["files"]
    G["HEAD + index"]
  end
  subgraph obs["observer (ctx anchors scan / watch, git hooks)"]
    CAP["capture<br/>Git blob OID of raw bytes"]
    SYM["contextdb-symbols<br/>tree-sitter spans, normaliser walk 4,<br/>same-file context hash"]
    CLS["classify<br/>Present · Missing · Broken · moved"]
  end
  subgraph ctxd2["ctxd"]
    REG["anchor registry<br/>bounded, trusted routing"]
    WM["ObserverWatermark CAS"]
    LIVE["live position<br/>sampled on read"]
  end
  F --> CAP
  G --> CAP
  CAP --> SYM --> CLS
  CAP --> CLS
  CLS -- "observer.sock: one batch per scope" --> REG
  REG --> WM
  LIVE -- "read-time comparison" --> WM
  WM -- "Fresh → CERTIFIED / Lagging → PENDING" --> DEP["dependent decisions and plans"]
```

## 9. Team exchange

A team shares records through a git remote its members already use
(ADR 0018, SPEC SD21). The remote holds a signed, append-only chain of
entries under `refs/contextdb/team/<team-id>/g<n>`; the ref's
compare-and-swap decides their order ("the root decides"). Each clone keeps
a **replica** of the chain in `<data>/teams/<team-id>/` and a read-only
**mirror** (`team/<team-id>/<path>`) of every team record on each of its
open branches. Mirrors can be premises of local records, so a team change
invalidates local dependents like any other change.

Syncing rides on ordinary git commands in the clone that joined; nothing
syncs on its own:

```mermaid
sequenceDiagram
  autonumber
  participant Ag as agent (MCP)
  participant D as ctxd
  participant G as git (pre-push / reference-transaction)
  participant R as team remote
  Note over Ag,R: write and publish
  Ag->>D: ctx_record / ctx_commit on a team/id/… key
  D->>D: proposal queued (proposed: id), not committed locally
  G->>R: git push to the team remote (by name)
  G->>R: pre-push: fetch the team ref, import
  G->>D: publish: take the queued proposals
  G->>G: one entry on the tip, signed with the member's SSH key
  G->>R: push the entry: CAS on the team ref
  Note over Ag,R: fetch and import (also on every member)
  G->>R: git pull / git fetch from the team remote
  G->>D: reference-transaction (prepared): announce the new tip
  D->>D: reads over mirrors: PENDING(ReplicationLag)
  G->>D: (committed): import
  D->>D: replica: accept each entry (frozen accept_version)
  D->>D: catch-up: one replica-channel batch per open branch,<br/>mirrors' head/base + team watermark CAS
  D->>D: mirrors CERTIFIED again, dependents updated
```

- **What syncs.** A fetch or pull from the team's remote imports; a push to
  it, by its name, publishes. Another remote, a bare URL or a dry run does
  neither. `ctx team publish` fetches, imports and publishes without a code
  push. `ctx team sync` and `ctxd`'s 2 s `lag_check` only re-read refs
  already fetched; `ctxd` never fetches (REFERENCE, Team exchange).
- **Deterministic acceptance.** Every member runs the same frozen
  `accept` on the same chain: signature, author role, decode, then each
  proposal as a batch on the replica. Accepted or rejected, the decision is
  the same everywhere, so equal sequences give equal digests.
- **Root status locally.** A mirror's head is base exactly while the record
  is certified at the root. The root's rules stay in the replica and are not
  copied into the local kernel; `ctx team why` and `ctx ui` read them from
  it (`ctx ui` replays the team log read-only).
- **Files.** `teams/<team-id>/`: `anchor` (trust anchor, remote, format),
  `config` (repo, member, signing key path, publish policy), `log` (accepted
  entries, replayed into the replica), `proposals` and `proposal-blobs`
  (the queue), `announce` (the fence), `publish.lock`.

## 10. Lazy maintenance and payload GC

The counting pass and L1/L2 status walk run interleaved by rank. After
the commit's work budget (1,000,000 units by default), remaining work is
an in-memory frontier. The store is the only layer that drains it: before
another kernel entry, on an idle actor slice or for a read's rank pull.
The frontier is never persisted; reopen replays eagerly.

A deferred frame records the original acknowledgement with
`settling: true` and empty diffs. Each drain is replayed in order on the
publication replica. Settlement writes the completed projection rows and
publishes a new generation, even without advancing the epoch. Changes
queries stop at the last settled epoch. Unsettled reads withhold derived
support and certificates fail closed; they never expose a cached positive
verdict as current.

GC is a store operation, not a kernel transaction. Phase 1 plans outside
the actor using a published snapshot; phase 2 settles and exclusively
rechecks newer references, certificate/snapshot pins and key positions.
The ledger becomes durable before collected bodies disappear from the
shared reader index and the key log is rewritten. An error after ledger
append poisons the store until reopen completes recovery. Offline
compaction reclaims pack space with verified temporary files and atomic
renames. Graph inputs, the op_log and kernel/derived digests are unchanged.

The contract and retention boundaries are in [ADR 0019](adr/0019-p11-lazy-maintenance-gc-scale.md)
and the [reference](REFERENCE.md#lazy-maintenance-p11); the
[P11 report](gates/P11-report.md) records verification and accepted limits.

## 11. Where to read more

| Topic | Document |
|---|---|
| Semantics, gates, the phase plan | [SPEC.md](../SPEC.md), [SEMANTICS.md](SEMANTICS.md) |
| Durable log, recovery, snapshots | ADR 0006, ADR 0007 |
| Daemon, sessions, certificates | ADR 0008, ADR 0009 |
| Hooks and gating | ADR 0010; OpenCode: ADR 0014; Antigravity (`agy`): ADR 0020 |
| File and symbol anchors | ADR 0011, ADR 0012 |
| Branches, transactions, WHAT_IF | ADR 0013 |
| Team exchange | ADR 0018; day-to-day commands: [REFERENCE.md](REFERENCE.md), Team exchange |
| Lazy propagation, payload GC and downgrade protection | ADR 0019; [REFERENCE.md](REFERENCE.md#lazy-maintenance-p11), [P11 closeout](gates/P11-report.md) |
| Phase status | [IMPLEMENTATION_STATUS.md](IMPLEMENTATION_STATUS.md), [gates/](gates/) |
