//! What `ctx-hook <harness> <event>` does (ADR 0010 §3–§6, §9): one hook
//! event in, at most one JSON object out. The daemon is reached with a hard
//! deadline; when it is unavailable the hook fails open or closed per the
//! gating configuration, and facts that must not be lost go to the outbox.
use crate::{
    adapter::{self, EventName, Harness, HookEvent, Kind},
    outbox::{self, Delivered, Outbox, Reply, Stream},
    paths,
    render::{self, Output},
};
use contextdb_model::*;
use contextdb_proto::{
    Client,
    gate::{self, GateConfig},
    lease,
    proto::{Binding, Envelope, FrameError, Request, Response, UpdateItem},
};
use std::{
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// ContextDB's session-scoped MCP tools, which the PreToolUse hook claims
/// (ADR 0010 §2.3).
pub const CLAIMED_TOOLS: [&str; 16] = [
    "ctx_recall",
    "ctx_read",
    "ctx_record",
    "ctx_supersede",
    "ctx_check",
    // Session-branch reads and writes (protocol 4, ADR 0013 §10).
    "ctx_why",
    "ctx_why_not",
    "ctx_impact",
    "ctx_commit",
    "ctx_what_if",
    "ctx_merge",
    // Conflicts and reviews on the session's branch (P7, ADR 0015 §6).
    "ctx_conflicts",
    "ctx_resolve",
    // Handoff between sessions (P7, ADR 0015 §7).
    "ctx_handoff_begin",
    "ctx_handoff_accept",
    // Status changes on the session's branch (P7, ADR 0015 §8).
    "ctx_changes",
];
const GIT_LIMIT: Duration = Duration::from_millis(300);

/// Runs `git` in `dir`, bounded by `limit`; None on error or timeout.
pub fn git(dir: &Path, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    git_with_input(dir, args, None, limit)
}
fn git_with_input(
    dir: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    limit: Duration,
) -> Option<Vec<u8>> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        use std::io::Write;
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok()?;
                return status.success().then_some(out);
            }
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(2)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}
fn line(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).trim().to_owned()
}
/// Where a working directory lives in its repository (ADR 0010 §3.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roots {
    /// The main worktree root (the superproject's, inside a submodule
    /// without its own store): locates the data directory and names the
    /// repository.
    pub main: PathBuf,
    /// This checkout's top level (a linked worktree's, or the submodule's):
    /// the base of action paths and where git runs (review M2).
    pub top: PathBuf,
}
pub fn repo_roots(cwd: &Path) -> Option<Roots> {
    let out = git(
        cwd,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-superproject-working-tree",
            "--show-toplevel",
        ],
        GIT_LIMIT,
    )?;
    let text = String::from_utf8_lossy(&out).into_owned();
    let lines: Vec<&str> = text.lines().collect();
    // With no superproject the middle line is absent.
    let (common, superproject, top) = match lines.as_slice() {
        [c, s, t] => (*c, Some(*s), *t),
        [c, t] => (*c, None, *t),
        _ => return None,
    };
    let top = PathBuf::from(top);
    if let Some(sp) = superproject.filter(|s| !s.is_empty()) {
        if owns_store(&top) {
            return Some(Roots {
                main: top.clone(),
                top,
            });
        }
        let outer = repo_roots(Path::new(sp))?;
        return Some(Roots {
            main: outer.main,
            top,
        });
    }
    let common = Path::new(common);
    let main = match (common.file_name(), common.parent()) {
        (Some(n), Some(parent)) if n == ".git" => parent.to_path_buf(),
        _ => top.clone(),
    };
    Some(Roots { main, top })
}
/// Whether a checkout top holds its own store (`ctx setup --project <top>`
/// made it): `.contextdb/db` or `.contextdb/dir.wire`. A committed
/// `.contextdb/gating.toml` alone is no store.
fn owns_store(top: &Path) -> bool {
    let dot = top.join(".contextdb");
    dot.join("db").is_dir() || dot.join("dir.wire").is_file()
}
/// The per-user cache directory for repository roots.
fn cache_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(h) => PathBuf::from(h).join(".cache/contextdb/roots"),
        None => std::env::temp_dir().join(format!(
            "ctx-hook-{}",
            std::env::var("USER").unwrap_or_default()
        )),
    }
}
/// Whether `top` is still the innermost checkout containing `cwd`: it holds
/// `.git`, contains `cwd`, and no `.git` appeared in between (a new nested
/// repository; review minor 11).
fn still_innermost(cwd: &Path, top: &Path) -> bool {
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    if !top.join(".git").exists() || !cwd.starts_with(top) {
        return false;
    }
    cwd.ancestors()
        .take_while(|a| *a != top)
        .all(|a| !a.join(".git").exists())
}
/// [`repo_roots`], cached per working directory: `git rev-parse` costs
/// ~15 ms, more than the rest of a PreToolUse hook (ADR 0010 G5).
pub fn repo_roots_cached(cwd: &Path) -> Option<Roots> {
    roots_cached_in(&cache_dir(), cwd)
}
/// The cache entry for `cwd` under `dir`.
fn cache_file(dir: &Path, cwd: &Path) -> PathBuf {
    let key = blake3::hash(cwd.as_os_str().as_encoded_bytes()).to_hex();
    dir.join(&key[..32])
}
fn roots_cached_in(dir: &Path, cwd: &Path) -> Option<Roots> {
    let file = cache_file(dir, cwd);
    // An entry is `main\ntop\nowned`, `owned` being whether `top` held a
    // store when written. A store set up or removed since can change `main`,
    // so the entry is resolved again, as is one without `owned` (older).
    if let Ok(text) = std::fs::read_to_string(&file)
        && let [main, top, owned] = text.lines().collect::<Vec<_>>()[..]
    {
        let top = PathBuf::from(top);
        if still_innermost(cwd, &top) && (owned == "1") == owns_store(&top) {
            return Some(Roots {
                main: PathBuf::from(main),
                top,
            });
        }
    }
    let roots = repo_roots(cwd)?;
    if std::fs::create_dir_all(dir).is_ok() {
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        let text = format!(
            "{}\n{}\n{}",
            roots.main.display(),
            roots.top.display(),
            u8::from(owns_store(&roots.top))
        );
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &file);
        }
    }
    Some(roots)
}
/// The data directory for a repository (ADR 0010 §6.2): `CTX_DIR`, else the
/// path in `<root>/.contextdb/dir.wire`, else `<root>/.contextdb/db`.
pub fn data_dir(root: Option<&Path>) -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CTX_DIR") {
        return Some(PathBuf::from(d));
    }
    let root = root?;
    let dot = root.join(".contextdb");
    if let Ok(bytes) = std::fs::read(dot.join("dir.wire"))
        && let Ok(p) = String::from_bytes(&bytes)
    {
        let p = PathBuf::from(p);
        return Some(if p.is_absolute() { p } else { root.join(p) });
    }
    Some(dot.join("db"))
}
/// The compiled gating configuration (defaults when absent).
pub fn gate_config(data: &Path) -> GateConfig {
    std::fs::read(data.join("gating.wire"))
        .ok()
        .and_then(|b| GateConfig::from_bytes(&b).ok())
        .unwrap_or_default()
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
/// The harness version from the newest transcript line that records one
/// (Claude Code writes a top-level `"version"` on its entries). Reads at most
/// the last 1 MiB; a partial first line is skipped.
pub fn transcript_version(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 1 << 20;
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(TAIL).read_to_end(&mut buf).ok()?;
    let mut lines: Vec<&[u8]> = buf.split(|b| *b == b'\n').collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    lines.iter().rev().find_map(|l| {
        let v: serde_json::Value = serde_json::from_slice(l).ok()?;
        let s = v.get("version")?.as_str()?;
        (!s.is_empty() && s.len() <= 64).then(|| s.to_owned())
    })
}
/// What makes two non-Empty warnings the same: verdict, the named reads
/// (key, reader, read and current revision) and git HEAD.
fn warning_digest(
    verdict: &str,
    named: &[contextdb_proto::proto::NamedRead],
    head: &str,
) -> ContentHash {
    let mut reads: Vec<String> = named
        .iter()
        .map(|n| {
            format!(
                "{}\u{0}{}\u{0}{}\u{0}{:?}",
                n.key,
                n.agent.as_deref().unwrap_or(""),
                n.read.0,
                n.current.map(|c| c.0)
            )
        })
        .collect();
    reads.sort();
    let mut h = blake3::Hasher::new();
    h.update(verdict.as_bytes());
    h.update(&[0]);
    h.update(head.as_bytes());
    for r in &reads {
        h.update(&[1]);
        h.update(r.as_bytes());
    }
    *h.finalize().as_bytes()
}
fn summary(s: &Summary) -> String {
    match s {
        Summary::Certified => "CERTIFIED".into(),
        Summary::Conflicted => "CONFLICTED".into(),
        Summary::Unavailable => "UNAVAILABLE".into(),
        Summary::Stale(r) => format!("STALE({r:?})"),
        Summary::Pending(r) => format!("PENDING({r:?})"),
    }
}
fn update_line(u: &UpdateItem) -> String {
    match u.current {
        Some(c) if c != u.cert_rev => format!(
            "{}: read r{}, now r{} {}",
            u.key,
            u.cert_rev.0,
            c.0,
            summary(&u.summary)
        ),
        _ => format!("{}: r{} {}", u.key, u.cert_rev.0, summary(&u.summary)),
    }
}
struct Daemon {
    client: Client,
    /// Every call shares this deadline (review minor 6: `timeout_ms` bounds
    /// the whole check, not each read).
    deadline: Instant,
    budget: Duration,
}
impl Daemon {
    /// Connects within `timeout`; every call shares the `budget` deadline.
    fn connect(data: &Path, timeout: Duration, budget: Duration) -> Result<Self, String> {
        let budget = budget.max(timeout);
        let deadline = Instant::now() + budget;
        let l = lease::read_lease(&data.join("ctxd.lease")).ok_or("no ctxd lease")?;
        let sock = l
            .sockets
            .iter()
            .find(|s| s.ends_with("agent.sock"))
            .ok_or("lease has no agent socket")?;
        let client = Client::connect_timeout(sock, timeout).map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            deadline,
            budget,
        })
    }
    fn call(&mut self, r: Request) -> Result<Envelope, String> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("deadline passed".into());
        }
        self.client.set_timeout(left).map_err(|e| e.to_string())?;
        let env = self.client.call(&r).map_err(|e| match e {
            // A read timeout is EAGAIN on macOS, ETIMEDOUT elsewhere.
            FrameError::Io(e)
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                format!("ctxd did not answer within {} ms", self.budget.as_millis())
            }
            e => format!("{e:?}"),
        })?;
        match &env.response {
            Response::Error { code, detail } => Err(format!("{code}: {detail}")),
            _ => Ok(env),
        }
    }
}
/// One hook invocation's context.
pub struct Hook {
    pub harness: Harness,
    pub event: EventName,
    pub data: PathBuf,
    /// Base of action paths and where git runs (this checkout).
    pub root: PathBuf,
    /// The main worktree root: names the repository.
    pub main: PathBuf,
    pub cfg: GateConfig,
    pub outbox: Outbox,
    pub stream: Stream,
    pub ev: HookEvent,
}
fn generation_file(data: &Path, harness: Harness, session: &str) -> PathBuf {
    let base = outbox::stream_id(harness.name(), session);
    data.join("outbox")
        .join(format!("{}.gen", outbox::hex(&base)))
}
/// The outbox stream of a harness session: generation 0 is the plain stream
/// id; each SessionEnd starts the next generation for a resumed session.
pub fn stream_of(data: &Path, harness: Harness, session: &str) -> Stream {
    let generation = std::fs::read_to_string(generation_file(data, harness, session))
        .ok()
        .and_then(|g| g.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if generation == 0 {
        outbox::stream_id(harness.name(), session)
    } else {
        outbox::stream_id(harness.name(), &format!("{session}\u{0}{generation}"))
    }
}
/// Splits queued notices into those shown now and those kept for later.
/// `used` is the length (chars) already taken by the context updates. Notices
/// are taken in order, each joined with a newline, while the message stays
/// within [`render::CONTEXT_CHARS`]; from the first that does not fit on,
/// the rest are kept, so the order is preserved and nothing is cut.
fn pack_notices(used: usize, queue: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut fits = used;
    let (mut shown, mut keep) = (Vec::new(), Vec::new());
    for n in queue {
        let len = n.chars().count() + usize::from(fits > 0);
        if keep.is_empty() && fits + len <= render::CONTEXT_CHARS {
            fits += len;
            shown.push(n);
        } else {
            keep.push(n);
        }
    }
    (shown, keep)
}
fn next_generation(data: &Path, harness: Harness, session: &str) {
    let file = generation_file(data, harness, session);
    let g = std::fs::read_to_string(&file)
        .ok()
        .and_then(|g| g.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let _ = std::fs::create_dir_all(file.parent().expect("outbox dir"));
    let tmp = file.with_extension("gen.tmp");
    if std::fs::write(&tmp, (g + 1).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}
/// Runs one hook event; returns stdout (None: print nothing).
pub fn run(harness: Harness, event: EventName, stdin: &str) -> Option<String> {
    let ev = match adapter::parse(harness, event, stdin) {
        Ok(ev) => ev,
        Err(adapter::Unparsed(why)) => {
            // Unparsed input follows on_unavailable and is always reported
            // (ADR 0010 §3.1, review M11).
            // The input's own `cwd`, when it has one: Antigravity runs hooks
            // in the plugin directory, which for a user-level plugin is not
            // inside the repository (ADR 0020 §3).
            let cwd = serde_json::from_str::<serde_json::Value>(stdin)
                .ok()
                .and_then(|v| v.get("cwd")?.as_str().map(PathBuf::from))
                .or_else(|| std::env::current_dir().ok())?;
            let data = data_dir(repo_roots_cached(&cwd).map(|r| r.main).as_deref())?;
            if !data.exists() {
                return None;
            }
            let cfg = gate_config(&data);
            let note = format!(
                "ContextDB could not read the {} input ({why})",
                event.wire()
            );
            return render::render_for(harness, event, &unavailable_output(event, &cfg, note));
        }
    };
    let cwd = PathBuf::from(&ev.cwd);
    let roots = repo_roots_cached(&cwd).unwrap_or_else(|| Roots {
        main: cwd.clone(),
        top: cwd.clone(),
    });
    // Not a ContextDB repository: nothing, in every mode (§6.3).
    let data = data_dir(Some(&roots.main))?;
    if !data.exists() {
        return None;
    }
    let hook = Hook {
        harness,
        event,
        cfg: gate_config(&data),
        outbox: Outbox::new(&data),
        stream: stream_of(&data, harness, &ev.session),
        root: roots.top,
        main: roots.main,
        data,
        ev,
    };
    let out = hook.dispatch();
    render::render_for(harness, event, &out)
}
fn unavailable_output(event: EventName, cfg: &GateConfig, note: String) -> Output {
    if event == EventName::PreToolUse && cfg.fail_closed {
        Output {
            decision: Some(Decision::Deny),
            reason: format!("{note}; gating is fail-closed"),
            ..Output::default()
        }
    } else {
        Output {
            system: format!("{note}: action not checked"),
            ..Output::default()
        }
    }
}
impl Hook {
    fn timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.cfg.timeout_ms.max(1)))
    }
    fn agent(&self) -> Option<String> {
        self.ev.agent_id.clone()
    }
    fn harness_version(&self) -> String {
        match self.harness {
            // Claude Code sets CLAUDE_CODE_EXECPATH for its shell tool but
            // not for hooks (P4 audit: every Claude entry was unknown). Its
            // transcript records the version on every line; the first one
            // found is cached for the stream.
            Harness::Claude => {
                if let Some(v) = std::env::var("CLAUDE_CODE_EXECPATH")
                    .ok()
                    .and_then(|p| {
                        Path::new(&p)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                    })
                    .filter(|v| !v.is_empty())
                {
                    return v;
                }
                let cached = self.outbox.state(&self.stream).harness_version;
                if !cached.is_empty() {
                    return cached;
                }
                let found = self
                    .ev
                    .transcript
                    .as_deref()
                    .and_then(|t| transcript_version(Path::new(t)))
                    .unwrap_or_default();
                if !found.is_empty() {
                    let _ = self
                        .outbox
                        .update_state(&self.stream, |st| st.harness_version = found.clone());
                }
                found
            }
            // Written by `ctx hooks install` (none of these pass a version).
            Harness::Codex | Harness::OpenCode | Harness::Agy => {
                std::fs::read_to_string(self.data.join(format!("{}.version", self.harness.name())))
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default()
            }
        }
    }
    /// Repository-relative paths. git reports canonical paths, the harness
    /// may not (`/tmp` → `/private/tmp` on macOS), so a path that does not
    /// fall under the root lexically is retried through its canonical parent.
    fn normalize(&self, a: &mut Action) {
        let cwd = Path::new(&self.ev.cwd);
        a.paths = a
            .paths
            .iter()
            .map(|p| {
                let n = paths::normalize(&self.root, cwd, p);
                if !Path::new(&n).is_absolute() {
                    return n;
                }
                let abs = Path::new(&n);
                match (
                    abs.parent().and_then(|d| d.canonicalize().ok()),
                    abs.file_name(),
                ) {
                    (Some(dir), Some(name)) => {
                        paths::normalize(&self.root, cwd, &dir.join(name).to_string_lossy())
                    }
                    _ => n,
                }
            })
            .collect();
    }
    /// The daemon and this harness session's ctxd session.
    fn attach(&self) -> Result<(Daemon, [u8; 16]), String> {
        self.attach_within(self.timeout())
    }
    /// As `attach`, with the calls bounded by `budget` instead of
    /// `timeout_ms` (SessionStart's briefing; closure check N2).
    fn attach_within(&self, budget: Duration) -> Result<(Daemon, [u8; 16]), String> {
        let mut d = Daemon::connect(&self.data, self.timeout(), budget)?;
        let env = d.call(Request::SessionAttach {
            harness: self.harness.name().into(),
            harness_session: self.ev.session.clone(),
            repo: self.main.to_string_lossy().into_owned(),
            head_sha: String::new(),
            // The session's branch (ADR 0013 §7, D1): `CONTEXTDB_BRANCH`,
            // else the branch named like this checkout's git branch.
            branch: std::env::var("CONTEXTDB_BRANCH")
                .ok()
                .filter(|b| !b.is_empty()),
            git_branch: contextdb_proto::git::checked_out_branch(&self.root),
        })?;
        match env.response {
            Response::Attached { session, .. } => Ok((d, session)),
            other => Err(format!("unexpected {other:?}")),
        }
    }
    fn binding(&self, session: [u8; 16]) -> Binding {
        Binding::Session {
            session,
            agent: self.agent(),
        }
    }
    fn dispatch(&self) -> Output {
        match self.ev.kind.clone() {
            Kind::SessionStart { .. } => self.session_start(),
            Kind::UserPrompt => self.user_prompt(),
            Kind::PreInvocation => self.pre_invocation(),
            Kind::PreTool { mut action } => {
                self.normalize(&mut action);
                let out = self.pre_tool(action);
                // Antigravity cannot surface non-blocking PreToolUse warnings
                // directly: queue them for the immediately following
                // PreInvocation (ADR 0020 §3).
                if self.harness == Harness::Agy && out.decision != Some(Decision::Deny) {
                    let msg = if !out.context.is_empty() {
                        &out.context
                    } else if !out.reason.is_empty() {
                        &out.reason
                    } else {
                        &out.system
                    };
                    if !msg.is_empty() {
                        self.queue_notice(msg.to_owned());
                    }
                }
                out
            }
            Kind::McpCall { tool } => self.claim(&tool),
            Kind::PostTool { mut action, ok } => {
                self.normalize(&mut action);
                self.append(Fact::Action { action, ok });
                self.deliver(Duration::from_millis(50), false);
                Output::default()
            }
            Kind::SubagentStart => {
                // Report the child before it calls MCP tools, so Codex
                // `_meta` calls with its thread id count as its own (minor 9).
                if self.agent().is_some()
                    && let Ok((mut d, session)) = self.attach()
                {
                    let _ = d.call(Request::Updates {
                        binding: self.binding(session),
                        ack: None,
                        max_items: 0,
                    });
                }
                Output::default()
            }
            Kind::OtherTool { .. } => Output::default(),
            Kind::SubagentStop | Kind::Stop | Kind::PreCompact => {
                let out = self.drift(Duration::from_millis(500));
                if self.harness == Harness::Agy && !out.system.is_empty() {
                    self.queue_notice(out.system.clone());
                }
                out
            }
            Kind::SessionEnd { .. } => self.session_end(),
        }
    }
    /// Queues a notice on this stream for the next `PreInvocation` (ADR 0020 §3).
    fn queue_notice(&self, msg: String) {
        const MAX_PENDING: usize = 8;
        let msg = render::cut_chars(&msg, render::CONTEXT_CHARS);
        let _ = self.outbox.update_state(&self.stream, |st| {
            if st.harness.is_empty() {
                st.harness = self.harness.name().into();
                st.harness_session = self.ev.session.clone();
            }
            if !st.pending_notices.contains(&msg) {
                if st.pending_notices.len() >= MAX_PENDING {
                    st.pending_notices.remove(0);
                }
                st.pending_notices.push(msg);
            }
        });
    }
    /// Drains queued notices and combines them with unacked context updates
    /// for Antigravity's `PreInvocation` hook (ADR 0020 §3).
    ///
    /// The updates come first: their token is acked by the next call, so they
    /// must never be the part the injection limit cuts. Notices are drained in
    /// order only while the whole message still fits; the rest stay queued
    /// for the next `PreInvocation`.
    fn pre_invocation(&self) -> Output {
        let updates = self.user_prompt();
        let mut parts = Vec::new();
        let mut used = 0;
        if !updates.context.is_empty() {
            used = updates.context.chars().count();
            parts.push(updates.context);
        }
        let mut drained = Vec::new();
        let _ = self.outbox.update_state(&self.stream, |st| {
            let (shown, keep) = pack_notices(used, std::mem::take(&mut st.pending_notices));
            drained = shown;
            st.pending_notices = keep;
        });
        parts.extend(drained);
        if parts.is_empty() {
            return Output::default();
        }
        Output {
            context: parts.join("\n"),
            ..Output::default()
        }
    }
    fn append(&self, fact: Fact) {
        // The stream must name its harness session, or no one else (sweeper,
        // other hooks) can deliver it (review minor 1).
        if self.outbox.state(&self.stream).harness.is_empty() {
            self.remember_stream(None, None);
        }
        // An outbox that cannot be written is reported by the next delivery
        // (dropped count); the hook itself never fails the harness.
        let _ = self.outbox.append(&self.stream, self.agent(), fact);
    }
    /// Delivers this stream, then (`all`) every other dirty stream, within
    /// `budget`. Returns the drift reports the daemon computed.
    fn deliver(&self, budget: Duration, all: bool) -> Vec<DriftReport> {
        let start = Instant::now();
        // Delivery has its own budget, not the 150 ms check deadline (N2).
        let Ok(mut d) = Daemon::connect(&self.data, self.timeout(), budget) else {
            return Vec::new();
        };
        let mut streams = vec![self.stream];
        if all {
            streams.extend(
                self.outbox
                    .dirty()
                    .into_iter()
                    .filter(|s| *s != self.stream),
            );
        }
        let mut drift = Vec::new();
        for s in streams {
            let left = budget.saturating_sub(start.elapsed());
            if left.is_zero() {
                break;
            }
            let st = self.outbox.state(&s);
            let (harness, key) = if s == self.stream {
                (self.harness.name().to_owned(), self.ev.session.clone())
            } else if st.harness.is_empty() {
                continue; // a stream whose state was never written
            } else {
                (st.harness.clone(), st.harness_session.clone())
            };
            let result = self.outbox.deliver(&s, left, |packets, skip| {
                let env = d.call(Request::Facts {
                    harness: harness.clone(),
                    harness_session: key.clone(),
                    stream: s,
                    packets: packets.to_vec(),
                    skip,
                })?;
                match env.response {
                    Response::Facts {
                        applied_through,
                        drift: reports,
                    } => {
                        drift.extend(reports);
                        Ok(Reply::Applied(applied_through))
                    }
                    Response::Gap { expected } => Ok(Reply::Gap(expected)),
                    other => Err(format!("unexpected {other:?}")),
                }
            });
            if !matches!(result, Ok(Delivered::Done { .. } | Delivered::Busy)) {
                break;
            }
        }
        drift
    }
    fn remember_stream(
        &self,
        head_sha: Option<String>,
        baseline: Option<Vec<(String, ContentHash)>>,
    ) {
        let _ = self.outbox.update_state(&self.stream, |st| {
            st.harness = self.harness.name().into();
            st.harness_session = self.ev.session.clone();
            if let Some(h) = head_sha {
                st.head_sha = h;
            }
            if let Some(b) = baseline {
                st.baseline = b;
            }
        });
    }
    fn session_start(&self) -> Output {
        // Claude fires SessionStart again on compact and resume with the same
        // session id: the baseline and HEAD are taken once per stream, else
        // the session's own earlier edits would turn into "baseline" (M5).
        if self.outbox.state(&self.stream).head_sha.is_empty() {
            let head = git(&self.root, &["rev-parse", "HEAD"], GIT_LIMIT).map(line);
            let baseline = self.baseline();
            self.remember_stream(head, Some(baseline.clone()));
            self.append(Fact::Baseline { dirty: baseline });
        }
        let mut out = Output::default();
        match self.attach_within(Duration::from_secs(2)) {
            Ok((mut d, session)) => {
                if let Ok(Envelope {
                    epoch,
                    response:
                        Response::Briefing {
                            stale,
                            pending,
                            conflicted,
                            items,
                            summaries,
                        },
                    ..
                }) = d.call(Request::Briefing {
                    binding: Some(self.binding(session)),
                    budget_chars: 1_500,
                }) {
                    let mut text = format!(
                        "<contextdb_briefing epoch={}>\nHeads: {stale} STALE, {pending} PENDING, {conflicted} CONFLICTED.\n",
                        epoch.0
                    );
                    if !items.is_empty() {
                        text.push_str("Recently changed:\n");
                        for i in &items {
                            text.push_str(&format!(
                                "- {} ({:?}) r{} {}\n",
                                i.key,
                                i.kind,
                                i.rev.0,
                                summary(&i.summary)
                            ));
                        }
                    }
                    // ADR 0016 §6: Summaries whose premises moved.
                    if !summaries.is_empty() {
                        text.push_str("Summaries with changed premises:\n");
                        for i in &summaries {
                            let (moved, total) = i.premises.map_or((0, 0), |c| (c.moved, c.total));
                            text.push_str(&format!(
                                "- {} r{} {} (summary; {moved} of {total} premises changed)\n",
                                i.key,
                                i.rev.0,
                                summary(&i.summary)
                            ));
                        }
                    }
                    text.push_str("Read what you rely on with ctx_recall/ctx_read (certified) before acting; edits are checked against those reads.\n</contextdb_briefing>");
                    out.context = text;
                }
                if self.gating_file_changed() {
                    out.system =
                        "ContextDB: .contextdb/gating.toml changed; run `ctx gating apply`".into();
                }
            }
            Err(e) => out.system = format!("ContextDB unavailable ({e}): no briefing"),
        }
        self.deliver(Duration::from_millis(500), true);
        out
    }
    fn gating_file_changed(&self) -> bool {
        match std::fs::read(self.main.join(".contextdb/gating.toml")) {
            Ok(src) => *blake3::hash(&src).as_bytes() != self.cfg.source_hash,
            Err(_) => false,
        }
    }
    fn user_prompt(&self) -> Output {
        let Ok((mut d, session)) = self.attach() else {
            return Output::default(); // fail-open (SPEC §6.5)
        };
        let agent = self.agent();
        let ack = self
            .outbox
            .state(&self.stream)
            .tokens
            .iter()
            .find(|(a, _)| *a == agent)
            .map(|(_, t)| *t);
        let Ok(env) = d.call(Request::Updates {
            binding: self.binding(session),
            ack,
            max_items: 30,
        }) else {
            return Output::default();
        };
        let Response::Updates { token, items, more } = env.response else {
            return Output::default();
        };
        let _ = self.outbox.update_state(&self.stream, |st| {
            st.tokens.retain(|(a, _)| *a != agent);
            if !items.is_empty() {
                st.tokens.push((agent.clone(), token));
            }
        });
        if items.is_empty() {
            return Output::default();
        }
        let mut text = format!("<context_update epoch={}>\n", env.epoch.0);
        for u in &items {
            text.push_str(&update_line(u));
            text.push('\n');
        }
        if more {
            text.push_str("(more changes: run ctx_check)\n");
        }
        text.push_str("</context_update>");
        Output {
            context: text,
            ..Output::default()
        }
    }
    fn claim(&self, tool: &str) -> Output {
        let short = tool.rsplit("__").next().unwrap_or("");
        let Some(call) = self.ev.tool_use_id.clone() else {
            return Output::default();
        };
        if self.harness != Harness::Claude || !CLAIMED_TOOLS.contains(&short) {
            return Output::default();
        }
        if let Ok((mut d, session)) = self.attach() {
            // Wait for the reply: the claim must exist before the tool runs.
            let _ = d.call(Request::Claim {
                session,
                agent: self.agent(),
                call,
            });
        }
        Output::default()
    }
    fn pre_tool(&self, action: Action) -> Output {
        let mode = gate::resolve_mode(&self.cfg, &action);
        if mode == GateMode::Off {
            return Output::default();
        }
        let checked = self.attach().and_then(|(mut d, session)| {
            let env = d.call(Request::Check {
                binding: self.binding(session),
                cert_id: None,
                live_pos: Vec::new(),
                action: Some(action.clone()),
                mode: Some(mode),
                harness_version: self.harness_version(),
                strict: false,
            })?;
            match env.response {
                Response::Check {
                    validation,
                    gate,
                    named,
                    ..
                } => Ok((validation, gate.unwrap_or(Decision::Warn), named)),
                other => Err(format!("unexpected {other:?}")),
            }
        });
        let (validation, decision, named) = match checked {
            Ok(v) => v,
            Err(e) => {
                let out = unavailable_output(
                    EventName::PreToolUse,
                    &self.cfg,
                    format!("ContextDB unavailable ({e})"),
                );
                self.append(Fact::Gate {
                    action,
                    mode,
                    decision: out.decision.unwrap_or(Decision::Allow),
                    harness_version: self.harness_version(),
                    at: now(),
                });
                return out;
            }
        };
        if decision == Decision::Allow {
            return Output::default();
        }
        if validation == Validation::Empty {
            // The decision is logged every time; the warning is rendered once
            // per stream and agent.
            let agent = self.agent();
            let last = self
                .outbox
                .state(&self.stream)
                .empty_warned
                .iter()
                .find(|(a, _)| *a == agent)
                .map_or(0, |(_, t)| *t);
            if last != 0 {
                return Output::default();
            }
            let _ = self.outbox.update_state(&self.stream, |st| {
                st.empty_warned.retain(|(a, _)| *a != agent);
                st.empty_warned.push((agent.clone(), now()));
            });
            let reason = "ContextDB: this session has no certified reads, so nothing backs this action (Empty). Read the decisions it relies on with ctx_recall/ctx_read (certified).".to_owned();
            return Output {
                decision: Some(decision),
                reason: reason.clone(),
                context: reason,
                system: "ContextDB: no certified reads back this edit".into(),
            };
        }
        // Name the changed reads from the check itself, with the agent whose
        // read it was (review M3; ADR 0010 §6.1).
        let verdict = gate::verdict_code(&validation);
        let mut reason = format!("ContextDB {verdict}");
        let changed: Vec<String> = named
            .iter()
            .take(8)
            .map(|n| {
                let who = match &n.agent {
                    Some(a) if Some(a) != self.agent().as_ref() => {
                        format!(" (read by subagent {a})")
                    }
                    None if self.agent().is_some() => " (read by the main agent)".into(),
                    _ => String::new(),
                };
                match n.current {
                    Some(c) if c != n.read => format!(
                        "{}: read r{}, now r{} {}{who}",
                        n.key,
                        n.read.0,
                        c.0,
                        summary(&n.summary)
                    ),
                    _ => format!("{}: r{} {}{who}", n.key, n.read.0, summary(&n.summary)),
                }
            })
            .collect();
        if !changed.is_empty() {
            reason.push_str(": ");
            reason.push_str(&changed.join("; "));
        }
        reason.push_str(match &validation {
            Validation::Invalid {
                reason: InvalidReason::LogMismatch,
                ..
            } => ". The session log was cut under this session: start a new session.",
            _ => ". Re-read them (ctx_read/ctx_recall, certified) or supersede before editing.",
        });
        // A warning is said once per stale read set: an identical one (same
        // verdict, named reads and git HEAD) is not repeated on a shell
        // command, which mostly reads. File edits always see it, and a commit
        // moves HEAD, so it is said again (P4 audit follow-up 2). The
        // decision is logged by the daemon every time; a deny always shows.
        if decision == Decision::Warn {
            let head = git(&self.root, &["rev-parse", "HEAD"], GIT_LIMIT)
                .map(line)
                .unwrap_or_default();
            let digest = warning_digest(verdict, &named, &head);
            let agent = self.agent();
            let repeat = self
                .outbox
                .state(&self.stream)
                .warned
                .iter()
                .any(|(a, d)| *a == agent && *d == digest);
            if repeat {
                if matches!(action.tool, ToolClass::Shell | ToolClass::Other(_)) {
                    return Output::default();
                }
            } else {
                let _ = self.outbox.update_state(&self.stream, |st| {
                    st.warned.retain(|(a, _)| *a != agent);
                    st.warned.push((agent.clone(), digest));
                });
            }
        }
        let system = match decision {
            Decision::Deny => format!("ContextDB denied {:?} ({verdict})", action.tool),
            _ => format!("ContextDB warning: {verdict}"),
        };
        Output {
            decision: Some(decision),
            context: reason.clone(),
            reason,
            system,
        }
    }
    /// Paths dirty now, with content hashes (the SessionStart baseline).
    fn baseline(&self) -> Vec<(String, ContentHash)> {
        let paths = self.dirty_paths(None).unwrap_or_default();
        self.hashes(&paths)
    }
    fn hashes(&self, paths: &[String]) -> Vec<(String, ContentHash)> {
        let paths: Vec<&String> = paths.iter().take(2_000).collect();
        if paths.is_empty() {
            return Vec::new();
        }
        let input: String = paths.iter().map(|p| format!("{p}\n")).collect();
        let Some(out) = git_with_input(
            &self.root,
            &["hash-object", "--stdin-paths"],
            Some(input.as_bytes()),
            GIT_LIMIT,
        ) else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&out).into_owned();
        paths
            .into_iter()
            .zip(text.lines())
            .map(|(p, h)| (p.clone(), *blake3::hash(h.as_bytes()).as_bytes()))
            .collect()
    }
    /// Changed and untracked paths, relative to the root: against `since`
    /// (a commit) when given, else against HEAD.
    fn dirty_paths(&self, since: Option<&str>) -> Option<Vec<String>> {
        let mut out = std::collections::BTreeSet::new();
        let diff = match since {
            Some(c) => git(&self.root, &["diff", "--name-only", "-z", c], GIT_LIMIT)?,
            None => git(
                &self.root,
                &["diff", "--name-only", "-z", "HEAD"],
                GIT_LIMIT,
            )?,
        };
        let untracked = git(
            &self.root,
            &["ls-files", "--others", "--exclude-standard", "-z"],
            GIT_LIMIT,
        )?;
        // The data directory may live inside the repository: its own files
        // are never the agent's work.
        let data = self
            .data
            .canonicalize()
            .ok()
            .and_then(|d| d.strip_prefix(&self.root).ok().map(Path::to_path_buf));
        for chunk in diff.split(|b| *b == 0).chain(untracked.split(|b| *b == 0)) {
            let path = String::from_utf8_lossy(chunk).into_owned();
            if path.is_empty()
                || data
                    .as_ref()
                    .is_some_and(|d| Path::new(&path).starts_with(d))
            {
                continue;
            }
            out.insert(path);
        }
        Some(out.into_iter().collect())
    }
    fn drift(&self, budget: Duration) -> Output {
        let st = self.outbox.state(&self.stream);
        let since = (!st.head_sha.is_empty()).then_some(st.head_sha.as_str());
        let done = self.dirty_paths(since).map(|paths| {
            // Paths dirty at SessionStart and unchanged since are not ours.
            let base: std::collections::BTreeMap<&String, &ContentHash> =
                st.baseline.iter().map(|(p, h)| (p, h)).collect();
            let touched: Vec<String> = paths
                .iter()
                .filter(|p| base.contains_key(p))
                .cloned()
                .collect();
            let now: std::collections::BTreeMap<String, ContentHash> =
                self.hashes(&touched).into_iter().collect();
            paths
                .into_iter()
                .filter(|p| match base.get(p) {
                    Some(h) => now.get(p) != Some(*h),
                    None => true,
                })
                .collect()
        });
        self.append(Fact::Drift { done });
        let reports = self.deliver(budget, true);
        let Some(r) = reports.last() else {
            return Output::default();
        };
        // Show only paths new since this agent's last Stop: the report is of
        // the whole session, and repeating it each turn was noise (P4 audit
        // follow-up 4). A path that leaves the report and comes back is new.
        let agent = self.agent();
        let shown = st
            .drift_shown
            .iter()
            .find(|(a, _, _)| *a == agent)
            .map(|(_, u, n)| (u.clone(), n.clone()))
            .unwrap_or_default();
        let _ = self.outbox.update_state(&self.stream, |st| {
            st.drift_shown.retain(|(a, _, _)| *a != agent);
            st.drift_shown
                .push((agent.clone(), r.undeclared.clone(), r.unrealised.clone()));
        });
        let fresh = |all: &[String], seen: &[String]| -> Vec<String> {
            all.iter().filter(|p| !seen.contains(p)).cloned().collect()
        };
        let r = DriftReport {
            undeclared: fresh(&r.undeclared, &shown.0),
            unrealised: fresh(&r.unrealised, &shown.1),
            ..r.clone()
        };
        if r.undeclared.is_empty() && r.unrealised.is_empty() {
            return Output::default();
        }
        let list = |v: &[String]| {
            let mut s = v.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
            if v.len() > 8 {
                s.push_str(&format!(" (+{} more)", v.len() - 8));
            }
            s
        };
        let mut msg = String::from("ContextDB drift:");
        if !r.undeclared.is_empty() {
            msg.push_str(&format!(
                " changed without a recorded edit: {};",
                list(&r.undeclared)
            ));
        }
        if !r.unrealised.is_empty() {
            msg.push_str(&format!(
                " edited but no longer changed: {};",
                list(&r.unrealised)
            ));
        }
        Output {
            system: msg,
            ..Output::default()
        }
    }
    /// The stream ends: its StreamEnd, once delivered (now, or later by the
    /// sweeper), ends the session the stream belongs to. A resumed harness
    /// session with the same id then writes a new stream generation, so
    /// nothing of this one lands in the next session (closure check N1).
    fn session_end(&self) -> Output {
        self.append(Fact::StreamEnd);
        next_generation(&self.data, self.harness, &self.ev.session);
        self.deliver(Duration::from_millis(900), false);
        Output::default()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use contextdb_model::{PendingReason, StaleReason};

    /// ADR 0020 §3: a `PreInvocation` never cuts the context updates (their
    /// token is acked) or a notice; what does not fit stays queued, in order.
    #[test]
    fn agy_notices_never_cut_and_keep_order() {
        let n = |c: char, len: usize| c.to_string().repeat(len);
        let queue = vec![n('a', 700), n('b', 700), n('c', 700), n('d', 10)];
        // Updates of 500 chars: a and b fit (500 + 701 + 701 = 1902), c does
        // not, and d stays behind c to keep the order.
        let (shown, keep) = pack_notices(500, queue.clone());
        assert_eq!(shown, queue[..2]);
        assert_eq!(keep, queue[2..]);
        let joined = std::iter::once(n('u', 500))
            .chain(shown)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.chars().count() <= render::CONTEXT_CHARS);
        // Without updates the first notice takes no separator.
        let (shown, keep) = pack_notices(0, vec![n('x', render::CONTEXT_CHARS)]);
        assert_eq!((shown.len(), keep.len()), (1, 0));
        // Updates that fill the message leave every notice queued.
        let (shown, keep) = pack_notices(render::CONTEXT_CHARS, queue.clone());
        assert!(shown.is_empty());
        assert_eq!(keep, queue);
    }

    /// A fresh canonical temporary directory (macOS: /var → /private/var).
    fn tmp(name: &str) -> PathBuf {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ctx-hook-unit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }
    fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "protocol.file.allow=always",
            ])
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?} in {}", dir.display());
    }
    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        sh(dir, &["init", "-q"]);
        std::fs::write(dir.join("README"), "x").unwrap();
        sh(dir, &["add", "README"]);
        sh(dir, &["commit", "-q", "-m", "init"]);
    }

    #[test]
    fn git_is_killed_at_its_limit() {
        let dir = tmp("git-limit");
        repo(&dir);
        let t = Instant::now();
        let out = git(
            &dir,
            &["-c", "alias.zz=!sleep 3", "zz"],
            Duration::from_millis(100),
        );
        assert_eq!(out, None, "a git that overruns its limit yields None");
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        // Within the limit the output comes back.
        let head = git(&dir, &["rev-parse", "HEAD"], Duration::from_secs(5)).map(line);
        assert_eq!(head.map(|h| h.len()), Some(40));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn still_innermost_requires_git_containment_and_no_nested_repo() {
        let base = tmp("innermost");
        let top = base.join("top");
        std::fs::create_dir_all(top.join(".git")).unwrap();
        std::fs::create_dir_all(top.join("a/b")).unwrap();
        // The top itself and a directory below it.
        assert!(still_innermost(&top, &top));
        assert!(still_innermost(&top.join("a/b"), &top));
        // A `.git` appeared in between: a nested repository.
        std::fs::create_dir_all(top.join("a/.git")).unwrap();
        assert!(!still_innermost(&top.join("a/b"), &top));
        assert!(!still_innermost(&top.join("a"), &top));
        // cwd outside the top (no .git above it either).
        let outside = base.join("outside/x");
        std::fs::create_dir_all(&outside).unwrap();
        assert!(!still_innermost(&outside, &top));
        // The top lost its .git, though it still contains cwd.
        let gone = base.join("gone");
        std::fs::create_dir_all(gone.join("c")).unwrap();
        assert!(!still_innermost(&gone.join("c"), &gone));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn root_cache_lives_under_home() {
        if let Some(h) = std::env::var_os("HOME") {
            assert_eq!(cache_dir(), PathBuf::from(h).join(".cache/contextdb/roots"));
        }
    }

    #[test]
    fn repo_roots_of_plain_separate_git_dir_and_submodule_checkouts() {
        let base = tmp("roots");
        // Plain repository: main is top.
        let plain = base.join("plain");
        repo(&plain);
        std::fs::create_dir_all(plain.join("d")).unwrap();
        assert_eq!(
            repo_roots(&plain.join("d")),
            Some(Roots {
                main: plain.clone(),
                top: plain.clone()
            })
        );
        // `--separate-git-dir`: the common dir is not named `.git`, so the
        // top names the repository, not the git dir's parent.
        let work = base.join("work");
        let store = base.join("store.git");
        sh(
            &base,
            &[
                "init",
                "-q",
                &format!("--separate-git-dir={}", store.display()),
                &work.to_string_lossy(),
            ],
        );
        assert_eq!(
            repo_roots(&work),
            Some(Roots {
                main: work.clone(),
                top: work.clone()
            })
        );
        // A submodule: the superproject's root names the repository.
        let sup = base.join("super");
        repo(&sup);
        let lib = base.join("lib");
        repo(&lib);
        sh(
            &sup,
            &["submodule", "add", "-q", &lib.to_string_lossy(), "sub"],
        );
        assert_eq!(
            repo_roots(&sup.join("sub")),
            Some(Roots {
                main: sup.clone(),
                top: sup.join("sub")
            })
        );
        // A submodule with its own store (`ctx setup --project sub`) names
        // itself, as its MCP registration does.
        std::fs::create_dir_all(sup.join("sub/.contextdb/db")).unwrap();
        assert_eq!(
            repo_roots(&sup.join("sub")),
            Some(Roots {
                main: sup.join("sub"),
                top: sup.join("sub")
            })
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn root_cache_follows_a_submodule_store_appearing() {
        let base = tmp("roots-cache");
        let cache = base.join("cache");
        let sup = base.join("super");
        repo(&sup);
        let lib = base.join("lib");
        repo(&lib);
        sh(
            &sup,
            &["submodule", "add", "-q", &lib.to_string_lossy(), "sub"],
        );
        let sub = sup.join("sub");
        let shared = Roots {
            main: sup.clone(),
            top: sub.clone(),
        };
        let own = Roots {
            main: sub.clone(),
            top: sub.clone(),
        };
        // No store in the submodule: the superproject's root, then cached.
        assert_eq!(roots_cached_in(&cache, &sub), Some(shared.clone()));
        std::fs::create_dir_all(sub.join(".contextdb/db")).unwrap();
        assert_eq!(roots_cached_in(&cache, &sub), Some(own.clone()));
        assert_eq!(roots_cached_in(&cache, &sub), Some(own.clone()));
        // An entry written before this rule (`main\ntop`, main = superproject)
        // is corrected too.
        std::fs::write(
            cache_file(&cache, &sub),
            format!("{}\n{}", sup.display(), sub.display()),
        )
        .unwrap();
        assert_eq!(roots_cached_in(&cache, &sub), Some(own));
        // A gating file alone is no store.
        let other = base.join("other");
        repo(&other);
        sh(
            &sup,
            &["submodule", "add", "-q", &other.to_string_lossy(), "other"],
        );
        std::fs::create_dir_all(sup.join("other/.contextdb")).unwrap();
        std::fs::write(sup.join("other/.contextdb/gating.toml"), "").unwrap();
        assert_eq!(
            roots_cached_in(&cache, &sup.join("other")),
            Some(Roots {
                main: sup.clone(),
                top: sup.join("other")
            })
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn summaries_and_update_lines() {
        assert_eq!(summary(&Summary::Certified), "CERTIFIED");
        assert_eq!(summary(&Summary::Conflicted), "CONFLICTED");
        assert_eq!(summary(&Summary::Unavailable), "UNAVAILABLE");
        assert_eq!(
            summary(&Summary::Stale(StaleReason::HeadSuperseded)),
            "STALE(HeadSuperseded)"
        );
        assert_eq!(
            summary(&Summary::Pending(PendingReason::Semantic)),
            "PENDING(Semantic)"
        );
        let item = |current| UpdateItem {
            logical: LogicalId(1),
            key: "db".into(),
            cert_rev: RevisionId(2),
            current,
            summary: Summary::Stale(StaleReason::HeadSuperseded),
        };
        assert_eq!(
            update_line(&item(Some(RevisionId(3)))),
            "db: read r2, now r3 STALE(HeadSuperseded)"
        );
        assert_eq!(
            update_line(&item(Some(RevisionId(2)))),
            "db: r2 STALE(HeadSuperseded)"
        );
        assert_eq!(update_line(&item(None)), "db: r2 STALE(HeadSuperseded)");
    }

    #[test]
    fn session_end_starts_the_next_stream_generation() {
        let data = tmp("gen");
        assert_eq!(
            stream_of(&data, Harness::Claude, "s"),
            outbox::stream_id("claude", "s")
        );
        next_generation(&data, Harness::Claude, "s");
        assert_eq!(
            stream_of(&data, Harness::Claude, "s"),
            outbox::stream_id("claude", "s\u{0}1")
        );
        next_generation(&data, Harness::Claude, "s");
        assert_eq!(
            stream_of(&data, Harness::Claude, "s"),
            outbox::stream_id("claude", "s\u{0}2")
        );
        // Per harness and session.
        assert_eq!(
            stream_of(&data, Harness::Codex, "s"),
            outbox::stream_id("codex", "s")
        );
        assert_eq!(
            stream_of(&data, Harness::Claude, "t"),
            outbox::stream_id("claude", "t")
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn unavailable_output_denies_with_a_reason_or_notices() {
        let closed = GateConfig {
            fail_closed: true,
            ..GateConfig::default()
        };
        assert_eq!(
            unavailable_output(EventName::PreToolUse, &closed, "down".into()),
            Output {
                decision: Some(Decision::Deny),
                reason: "down; gating is fail-closed".into(),
                ..Output::default()
            }
        );
        for (event, cfg) in [
            (EventName::PreToolUse, GateConfig::default()),
            (EventName::Stop, closed),
        ] {
            assert_eq!(
                unavailable_output(event, &cfg, "down".into()),
                Output {
                    system: "down: action not checked".into(),
                    ..Output::default()
                }
            );
        }
    }
}
