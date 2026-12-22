# Getting started

[README](../README.md) · **Getting started** · [Reference](REFERENCE.md) · [Development](DEVELOPMENT.md)

## Install and connect a repository

```sh
# 1. Install ctx, ctxd, ctx-mcp and ctx-hook (release builds for macOS arm64 / x86_64, Linux x86_64 / arm64)
curl -fsSL https://raw.githubusercontent.com/zangjiucheng/ContextDB/main/install.sh | bash
#    Installs into ~/.local/bin after checking the SHA-256 against checksums.txt.
#    Options: ... | bash -s -- --version vX.Y.Z --dir DIR --setup
#    Uses an authenticated gh when present; or clone and run bash install.sh.
#    From source (needs Rust 1.95.0): scripts/install.sh, into ~/.cargo/bin

# 2. Connect a repository in one step
cd /path/to/repo
ctx setup                          # Claude Code and Codex by default; --harness claude|codex|opencode|agy for one, all for all four
```

`ctx setup`:

- creates the data directory (default `<repo>/.contextdb/db`) and adds it to `.git/info/exclude`;
- starts `ctxd` through a per-repository user service (launchd on macOS, systemd `--user` on Linux), so it starts at login and restarts after a crash. A `ctxd` that is already running is left alone. If it was started by hand, `ctx shutdown <dir>` followed by `ctx setup` hands it to the service. Without a usable service manager (an SSH session, CI), `ctxd` is started detached and setup says so. `--no-service` starts it detached on purpose; `--no-start` starts nothing. If a `ctxd` speaking another protocol version already serves the directory, setup reports an error and changes nothing;
- registers the `contextdb` MCP server per project: `.mcp.json` for Claude Code, `.codex/config.toml` for Codex, `opencode.json` for OpenCode, and `.agents/plugins/contextdb/mcp_config.json` for Antigravity (`agy`), keeping all other configuration;
- installs the hooks for each harness (`.claude/settings.local.json`, `.codex/hooks.json`, the OpenCode plugin `.opencode/plugins/contextdb/`, and the Antigravity plugin `.agents/plugins/contextdb/hooks.json`) with the default gating mode `warn`;
- keeps the files it writes out of Git, since they hold machine-specific paths: untracked ones are added to `.git/info/exclude`, and a tracked one (e.g. a team `.mcp.json`) gets a warning. Commit `.contextdb/gating.toml` and `.contextdb/policy.toml` to share gating and policy.

Then follow the prompts: approve the project MCP server the next time Claude Code starts, open `/hooks` in Codex to trust the new hooks, restart OpenCode in the project so it loads the plugin, or start a new Antigravity (`agy`) session in the project. Re-running `ctx setup` is idempotent. In a Git submodule, run `ctx setup --project <submodule>` to give it its own store; its hooks and MCP server then both use that store. A submodule without one shares the superproject's. `ctx service status <dir>` shows the service and `ctxd`; `ctx service uninstall <dir>` removes the service (after a deliberate `ctx shutdown`, the service does not restart `ctxd`).

Once connected, agents read the decisions they rely on with `ctx_recall` / `ctx_read` (certified mode) and record decisions and plans with `ctx_record` (with `deps`; a refused dep says which one and what to send instead). When PreToolUse finds that context the agent read is out of date, it adds an explanation without blocking; switch to `enforce` once the false-alarm rate is low enough (see [Hooks and action gating](REFERENCE.md#hooks-and-action-gating-p4)). Other common commands:

```sh
ctx anchors add .contextdb/db . src/main.rs docs/design.md   # register key files as code anchors
ctx status .contextdb/db                                      # record and session counts
ctx ui .contextdb/db                                          # read-only context graph viewer at http://127.0.0.1:7787/
```

**Upgrade**: stop `ctxd` and back up `.contextdb/db` first if you might roll back (skip the `run/` directory, which holds sockets). Run the install command again, then `ctx service restart <dir>` (or `ctx shutdown <dir>` followed by `ctx setup`). Install all four binaries from the same build and restart the agent sessions; a protocol mismatch is rejected explicitly. Upgrading from 0.4.x to 0.5.0 is one way: a commit, GC apply or compaction can create the op_log format-7 barrier, after which 0.4.x refuses the store. Downgrading the program requires restoring the earlier backup; truncating history does not restore collected bodies.

**When a hook says `unavailable`**: `ctx gate-report P4 <dir>` counts how often it happened, and `<data>/ctxd.log` says why. Every line has a UTC time. A `ctxd: start` line marks a restart, and a `ctxd: request … outcome=Busy`, `outcome=Timeout` or slow (≥ 250 ms) request line marks an overloaded or stalled daemon ([Log](REFERENCE.md#daemon-and-mcp-p3)).

**Uninstall**: in each repository run `ctx service uninstall <dir>` and `ctx hooks uninstall --harness … --project …`, then `bash install.sh --uninstall`.

**Releases**: pushing a `v*` tag runs `.github/workflows/release.yml`, which builds `contextdb-<os>-<arch>.tar.gz` for four platforms plus `checksums.txt` and publishes a release. When hosted Actions are unavailable, `scripts/release.sh <tag>` builds both macOS architectures locally and Linux x86_64 on the remote host, then publishes with `gh`.

## Maintenance and retention

Lazy maintenance is enabled by default. A large write may reply
`settling: true`; certified consumers fail closed until the required state
settles. Deferred propagation continues on idle slices or read pulls.
See [lazy settings and responses](REFERENCE.md#lazy-maintenance-p11).

`ctx gc .contextdb/db` is a dry run. Add `--apply` to collect eligible
payloads through the running daemon; use `--compact` with `ctxd` stopped
to reclaim disk space. GC does not remove records, dependencies or the
op_log. A collected historical body reads `collected`; returning it to
active use needs the bytes again. [Payload GC](REFERENCE.md#payload-gc)
explains retention, certificate pins, re-staging and rollback.

P11's [acceptance report](gates/P11-report.md) records the verification and
the owner-accepted performance/dogfood exceptions. The
[knowledge-curation proposal](epics/knowledge-curation.md) is future work;
there is no `ctx curate` command in the current release.

## Viewing the context: `ctx ui`

`ctx ui` serves a local, read-only viewer with three tabs:
- **Records** (the default) lists every head grouped by key path, with its status, kind and stored abstract, any changed Summary premises, and the latest head moves. Search covers keys and abstracts.
- **Graph** shows the justification DAG, whole or 1–3 hops around the selected record, with `ref` edges and open Conflict artifacts.
- **Timeline** lists the commits.

It shows one branch at a time, with a selector when there are several. The header shows only the statuses that occur and says so when every head is certified. The detail panel shows the body as abstract, outline or full, code anchors by path and symbol with their decoded descriptors, structured WHY / WHY-NOT, and the live status from `ctxd` next to the replayed one.

![ctx ui: this repository's own dogfood context graph, with one plan selected](images/ctx-ui-detail.png)

*`ctx ui` on this repository's own dogfood data: decisions and plans with their `pin` / `cur` dependencies; the panel shows a plan's body, the rules it depends on, its dependents and its L0/L1/L2 certification.*
