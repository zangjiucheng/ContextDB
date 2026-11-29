# ADR 0020 — Antigravity (`agy`) as a fourth harness

Status: **accepted r0.1**, 2026-11-29. The owner asked for full Antigravity
(`agy`) support, covering the shared Antigravity plugin layout used by `agy`
CLI, Antigravity 2.0, and Antigravity IDE. Everything below about `agy` was
checked against `agy` 1.5.20 (the installed build): its built-in customization
docs, `agy plugin validate --strict`, the strings of its binary, and live
logging probes (hooks and a stdio MCP server) run under `agy -p` including a
subagent invocation.

This is outside the P4/P11 gates. `ctx setup --harness both` continues to mean
Claude Code and Codex; `ctx setup --harness all` now includes `agy` alongside
Claude Code, Codex, and OpenCode.

## 1. What Antigravity (`agy`) offers

- **Native plugin bundle.** Antigravity discovers project plugins under
  `<project>/.agents/plugins/<name>/` (and user plugins under
  `~/.gemini/config/plugins/<name>/`). A native plugin places three files at
  its root:
  - `plugin.json` (`{"name": "contextdb", "version": "<version>", "description": "..."}`),
    validated cleanly by `agy plugin validate --strict`;
  - `mcp_config.json` (`{"mcpServers": {"contextdb": {"command": ..., "args": [...]}}}`);
  - `hooks.json`, a JSON object keyed by hook name (`"contextdb"`) mapping to
    lifecycle event arrays.
- **Lifecycle hook events:**
  - `SessionStart` (flat handler list): fires once when a conversation starts.
  - `PreInvocation` (flat handler list): fires before every model call.
  - `PostInvocation` (flat handler list): fires after tool calls finish.
  - `PreToolUse` (grouped `{matcher, hooks}` list): fires before a matched tool
    runs.
  - `PostToolUse` (grouped `{matcher, hooks}` list): fires after a matched tool
    completes.
  - `Stop` (flat handler list): fires when the execution loop terminates.
  - Antigravity has no `UserPromptSubmit`, `SubagentStart`, `SubagentStop`,
    `PreCompact`, or `SessionEnd` hooks.
- **Hook execution and stdin (protojson camelCase):**
  - Handlers run via `sh -c <command>` with the process cwd set to the plugin
    directory containing `hooks.json`.
  - Every event sends common camelCase metadata on stdin: `conversationId`,
    `cwd` (the agent's working directory), `hookEventName`, `transcriptPath`,
    `artifactDirectoryPath`, `workspacePaths`, `modelName`, `lastUserInput`.
  - `PreToolUse` and `PostToolUse` add `stepIdx` and
    `toolCall: {id, name, args}`; `PostToolUse` also carries `error` (`""` on
    success, non-empty string on failure).
  - `PreInvocation` adds `invocationNum` and `initialNumSteps`.
  - `Stop` adds `executionNum`, `terminationReason`, `error`, `fullyIdle`, and
    `continuationActive`.
- **Hook stdout contract:**
  - `PreToolUse`:
    - Empty stdout means no hook decision (defers to Antigravity's normal
      permission policy without bypassing user approval prompts).
    - An empty JSON object `{}` is **rejected** (treated as a denial because
      `decision` is required when JSON is emitted).
    - `{"decision": "deny", "reason": "..."}` hard-blocks execution and returns
      `tool call denied by pre-tool hook: <reason>` to the model.
    - `{"decision": "allow", "reason": "..."}` bypasses permission prompts and
      does **not** show `reason` to the model. Warnings therefore must not emit
      `allow`.
  - `SessionStart` and `PreInvocation`:
    - `{"injectSteps": [{"systemMessage": {"systemMessage": "..."}}]}` injects
      a `<SYSTEM_MESSAGE>` step into the conversation that the model reads.
    - Empty stdout injects nothing.
  - `PostToolUse`: empty stdout (or `{}`).
  - `Stop`: `{"decision": "continue", "reason": "..."}` forces another loop
    iteration; empty stdout lets the agent stop normally.
- **Built-in tools:**
  - Observed in `agy` 1.5.20 CLI:
    - `edit_file {Path, Target, Replacement}`
    - `write_file {Path, Content, Overwrite?, Append?}`
    - `run_command {CommandLine, ...}`
  - Shared Antigravity 2.0 / IDE tools present in the `agy` binary:
    - `replace_file_content {TargetFile, ...}`
    - `multi_replace_file_content {TargetFile, ...}`
    - `write_to_file {TargetFile, ...}`
    - `edit_notebook {AbsolutePath | NotebookPath | TargetFile | Path, ...}`
    - `shell_exec {CommandLine | command, ...}`
  - MCP tool calls invoke `call_mcp_tool {ServerName, ToolName, Arguments}`.
- **MCP `tools/call` metadata:**
  - Every `tools/call` carries `_meta` with:
    - `antigravity.google/conversation_id` (this conversation's UUID),
    - `antigravity.google/root_conversation_id` (root conversation UUID),
    - `antigravity.google/parent_conversation_id` (present for subagents),
    - `antigravity.google/artifacts_dir`.

## 2. Session binding

- **Hook events** bind by `conversationId` (`harness = "agy"`,
  `harness_session = conversationId`, `agent = None`).
- **MCP calls** bind by `_meta["antigravity.google/conversation_id"]` to
  `Binding::Key { harness: "agy", harness_session, agent: None }`. No
  PreToolUse claim is needed.
- **Subagents** run in their own child conversation. Empirically, a subagent's
  hooks receive only its own `conversationId` (never `rootConversationId`),
  while its MCP calls carry `conversation_id = <child>` alongside
  `root_conversation_id = <parent>`. Binding both hooks and MCP by
  `conversation_id` keeps every subagent's reads and gates aligned in its own
  ContextDB session, matching OpenCode 2.0's model (ADR 0014 §2): conservative
  (never a false allow) without requiring a daemon-side alias.

## 3. Hook adapter, notices, and renderer

- **`ctx-hook agy <event>`** parses Antigravity's camelCase stdin directly
  (no wrapper script or JS plugin needed):
  - `session_id` ← `conversationId`, `cwd` ← `cwd`, `transcript` ←
    `transcriptPath`, `hook_event_name` ← `hookEventName`.
  - For `PreToolUse` and `PostToolUse`, `tool_name` ← `toolCall.name`,
    `tool_input` ← `toolCall.args`, `tool_use_id` ← `toolCall.id`.
  - `PostToolUse` records `ok = error.is_empty()` in `Fact::Action`, so a
    failed edit does not falsely declare the path as modified.
- **Events installed in `hooks.json`:**

| Antigravity event | `ctx-hook` event | Behavior and output |
|---|---|---|
| `SessionStart` | `session-start` | Takes git baseline once, fetches briefing, delivers outbox; emits `injectSteps` with the briefing (plus any unavailable/gating notice) |
| `PreInvocation` | `pre-invocation` | Drains any queued `agy` warnings/drift notices and fetches unacked `Updates`; emits `injectSteps` if non-empty, else nothing |
| `PreToolUse` | `pre-tool-use` | Matched on the 8 edit/write/notebook/shell tools. Allow → empty stdout; Deny → `{"decision":"deny","reason":...}` (≤ 480 bytes); Warn or fail-open unavailable → queues notice in `StreamState.pending_notices` and emits empty stdout |
| `PostToolUse` | `post-tool-use` | Matched on the same 8 tools. Appends `Fact::Action { action, ok }` and delivers briefly; emits nothing |
| `Stop` | `stop` | Computes and delivers `Fact::Drift`. If new drift is found, queues the notice in `StreamState.pending_notices` for the next `PreInvocation` and emits nothing (never forces `decision: "continue"`) |

- **Pending notice queue.** Because Antigravity has neither a `PreToolUse`
  non-blocking warning channel (`additionalContext`) nor a non-looping `Stop`
  notice channel, `StreamState` gains a backward-compatible trailing field
  `pending_notices: Vec<String>` (old `.state` files decode with an empty
  vector). The field is written only when non-empty, so a state without
  queued notices keeps the 0.4.x layout and an older `ctx-hook` or `ctxd`
  still reads it. Warnings from `PreToolUse` and drift notices from `Stop` are
  appended (deduplicated, capped at 8 entries) and drained on the next
  `PreInvocation`, where Antigravity injects them before the very next model
  call. The injection is limited to 2,000 characters: the context updates
  come first (their token is acked by the next call, so they are never the
  part that is cut), then notices in order while the message still fits; the
  rest stay queued for the following `PreInvocation`.
- **Harness version.** Written to `<data dir>/agy.version` by
  `ctx hooks install --harness agy` from `agy --version`, matching Codex and
  OpenCode.

## 4. Setup and hooks installation

- **`ctx hooks install --harness agy [--project ROOT]`** writes
  `<ROOT>/.agents/plugins/contextdb/` (or `~/.gemini/config/plugins/contextdb/`
  without `--project`):
  - creates `plugin.json` if absent (with `name: "contextdb"` and the crate's
    `version`);
  - writes/merges only the `"contextdb"` key inside `hooks.json`, preserving
    any other named hooks;
  - refuses to touch a foreign `plugin.json` whose `"name"` is not
    `"contextdb"`.
- **`ctx hooks uninstall --harness agy`** strips `"contextdb"` from
  `hooks.json` (removing `hooks.json` if empty, and removing the plugin
  directory if only ContextDB's `plugin.json` remains with no `mcp_config.json`
  or other user files).
- **`ctx setup --harness agy`** (and `all`):
  - writes `plugin.json` and `mcp_config.json` (`mcpServers.contextdb`) in
    `.agents/plugins/contextdb/`;
  - runs `ctx hooks install --harness agy`;
  - excludes `.agents/plugins/contextdb/` via `.git/info/exclude`, since
    `mcp_config.json` and `hooks.json` contain machine-specific absolute paths.

## 5. Limits

- Subagent sessions are separate ContextDB sessions (§2).
- Because Antigravity has no `SessionEnd` hook, a session ends when its idle
  timeout or daemon sweep expires, rather than on immediate window close.
- In `warn` mode, a `PreToolUse` warning is delivered on the immediately
  following `PreInvocation` (right after the warned tool finishes and before
  the model's next decision) rather than synchronously inside the tool call's
  return value. In `enforce` mode, `PreToolUse` denies synchronously before
  the tool runs and delivers the reason immediately.
- In a single-turn non-interactive `agy -p` run, a `Stop` drift notice is
  still delivered to `ctxd` telemetry, while the model-visible notice waits
  for a subsequent turn's `PreInvocation`.
- `on_unavailable = "closed"` holds while `ctx-hook` runs to completion. If
  Antigravity kills the hook at its timeout (2 s for `PreToolUse`) before the
  deny is printed, it sees empty stdout and falls back to its own permission
  policy; Antigravity has no equivalent of Claude Code's
  `"onFailure": "block"` that we could find. Codex has the same limit. Keep
  `timeout_ms` well under the hook timeout when relying on fail-closed.
- An input `ctx-hook` cannot parse is reported only through a deny
  (`on_unavailable = "closed"`). In `open` mode Antigravity's `PreToolUse` has
  no non-blocking channel and the input has no usable session to queue a
  notice on, so the model is not told. The repository is found from the
  input's `cwd` when it has one, since Antigravity runs hooks in the plugin
  directory.

## 6. Verification

- **Adapter & renderer:** unit tests for `agy` camelCase parsing, all 8 tools
  (`edit_file`, `write_file`, `replace_file_content`,
  `multi_replace_file_content`, `write_to_file`, `edit_notebook`,
  `run_command`, `shell_exec`), `PostToolUse` `error` → `ok`, non-gated tools
  (`read_file`, `call_mcp_tool`, `invoke_subagent`), `PreToolUse` deny/allow,
  and `SessionStart`/`PreInvocation` `injectSteps` rendering.
- **MCP binding:** unit tests for `antigravity.google/conversation_id` (both
  root and subagent payloads, empty string ignored) and end-to-end session
  isolation in `contextdb-mcp`.
- **End to end (`contextdb-hooks/tests/e2e.rs`):** T38 (fresh allow → empty
  stdout, stale warn → queued and delivered on `PreInvocation`, enforce deny →
  `{"decision":"deny","reason":...}` ≤ 480 bytes, re-read clears), T39
  (unavailable fail-open queued / fail-closed deny), and drift queued from
  `Stop` to `PreInvocation`.
- **Install & setup (`contextdb-cli`):** unit tests for `agy_mcp`,
  `ctx hooks install/uninstall --harness agy` and foreign plugin refusal.
  `agy plugin validate --strict` on the generated plugin directory was run by
  hand in the live check below; no automated test runs it (CI has no `agy`).
- **Live `agy` 1.5.20 in a scratch repository:** verified with real `ctx`,
  `ctxd`, `ctx-mcp`, and `ctx-hook`:
  - `ctx setup --harness agy --no-service` generated `.agents/plugins/contextdb/`
    (`plugin.json`, `mcp_config.json`, `hooks.json`), recorded `agy.version`
    (`1.5.20`), and excluded `.agents/plugins/contextdb/` in `.git/info/exclude`;
  - `agy plugin validate --strict` passed (`hooks 1 · mcpServers 1`);
  - Turn 1: the model received `<contextdb_briefing epoch=0>` from
    `SessionStart`, called `ctx_record` and `ctx_read` through `ctx-mcp` with
    `"binding": "harness"`, and edited `a.txt` with fresh certified reads;
  - Turn 2 (after superseding `db` from another session and enabling
    `mode = "enforce"`): `PreInvocation` injected both `<context_update epoch=2>`
    and the queued `Stop` drift notice, and `PreToolUse` synchronously denied
    `edit_file` with `ContextDB Invalid: db: read r0, now r1 CERTIFIED…`.
