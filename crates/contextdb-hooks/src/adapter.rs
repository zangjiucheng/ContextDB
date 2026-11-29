//! Harness adapters (ADR 0010 §3, ADR 0014, ADR 0020): hook stdin of Claude
//! Code 2.1.306, Codex CLI 0.163.0, the OpenCode 2.0 plugin (which sends
//! Claude-shaped stdin) and Antigravity (`agy` 1.5.20, camelCase protojson) →
//! one normalised event. Parsing is lenient (unknown fields are ignored, only
//! what an event needs is required); a missing required field is `Unparsed`,
//! which the binary treats like an unavailable daemon and always reports (§3.1).
use crate::patch;
use contextdb_model::{Action, ToolClass};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    Claude,
    Codex,
    OpenCode,
    Agy,
}
impl Harness {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "opencode" => Some(Self::OpenCode),
            "agy" => Some(Self::Agy),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Agy => "agy",
        }
    }
}
/// The hook events ContextDB installs (ADR 0010 §9, ADR 0020 §3), by CLI name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventName {
    SessionStart,
    UserPromptSubmit,
    PreInvocation,
    PreToolUse,
    PostToolUse,
    SubagentStart,
    SubagentStop,
    Stop,
    PreCompact,
    SessionEnd,
}
impl EventName {
    /// The nine Claude Code / Codex hook events (ADR 0010 §9).
    pub const ALL: [Self; 9] = [
        Self::SessionStart,
        Self::UserPromptSubmit,
        Self::PreToolUse,
        Self::PostToolUse,
        Self::SubagentStart,
        Self::SubagentStop,
        Self::Stop,
        Self::PreCompact,
        Self::SessionEnd,
    ];
    /// The CLI argument (`ctx-hook <harness> <event>`).
    pub fn arg(self) -> &'static str {
        match self {
            Self::SessionStart => "session-start",
            Self::UserPromptSubmit => "user-prompt-submit",
            Self::PreInvocation => "pre-invocation",
            Self::PreToolUse => "pre-tool-use",
            Self::PostToolUse => "post-tool-use",
            Self::SubagentStart => "subagent-start",
            Self::SubagentStop => "subagent-stop",
            Self::Stop => "stop",
            Self::PreCompact => "pre-compact",
            Self::SessionEnd => "session-end",
        }
    }
    /// The harness's `hook_event_name` / `hookEventName`.
    pub fn wire(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::PreInvocation => "PreInvocation",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::SubagentStart => "SubagentStart",
            Self::SubagentStop => "SubagentStop",
            Self::Stop => "Stop",
            Self::PreCompact => "PreCompact",
            Self::SessionEnd => "SessionEnd",
        }
    }
    pub fn from_arg(s: &str) -> Option<Self> {
        if s == "pre-invocation" {
            return Some(Self::PreInvocation);
        }
        Self::ALL.into_iter().find(|e| e.arg() == s)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    SessionStart {
        source: String,
    },
    UserPrompt,
    /// Antigravity `PreInvocation`: drains pending notices and fetches updates.
    PreInvocation,
    /// An edit, write, patch or shell action (gated, recorded).
    PreTool {
        action: Action,
    },
    PostTool {
        action: Action,
        ok: bool,
    },
    /// A call to an MCP tool (claimed when it is ContextDB's, §2.3).
    McpCall {
        tool: String,
    },
    /// Any other tool: neither gated nor recorded.
    OtherTool {
        tool: String,
    },
    SubagentStart,
    SubagentStop,
    Stop,
    PreCompact,
    SessionEnd {
        reason: String,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookEvent {
    pub harness: Harness,
    pub kind: Kind,
    pub session: String,
    pub agent_id: Option<String>,
    pub turn_id: Option<String>,
    pub tool_use_id: Option<String>,
    pub cwd: String,
    pub transcript: Option<String>,
}
/// Why stdin was not usable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unparsed(pub String);

fn str_field(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(Into::into)
}
fn need(v: &Value, k: &str) -> Result<String, Unparsed> {
    str_field(v, k).ok_or_else(|| Unparsed(format!("missing {k}")))
}
/// Classifies a tool call. Paths are as the harness gave them; the binary
/// normalises them against the repository root.
pub fn classify(harness: Harness, tool: &str, input: &Value) -> Kind {
    let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_owned);
    let action = |tool: ToolClass, paths: Vec<String>, command: Option<String>| Action {
        tool,
        paths,
        command,
    };
    if tool.starts_with("mcp__") {
        return Kind::McpCall { tool: tool.into() };
    }
    let a = match (harness, tool) {
        (Harness::Claude, "Edit" | "MultiEdit") => {
            action(ToolClass::Edit, s("file_path").into_iter().collect(), None)
        }
        (Harness::Claude, "Write") => {
            action(ToolClass::Write, s("file_path").into_iter().collect(), None)
        }
        (Harness::Claude, "NotebookEdit") => action(
            ToolClass::Notebook,
            s("notebook_path").into_iter().collect(),
            None,
        ),
        (Harness::Codex, "apply_patch") => {
            let text = s("command").unwrap_or_default();
            action(ToolClass::Patch, patch::paths(&text), None)
        }
        // OpenCode 2.0 built-in tools (ADR 0014 §3); 1.x plugins said filePath.
        (Harness::OpenCode, "edit") => action(
            ToolClass::Edit,
            s("path").or_else(|| s("filePath")).into_iter().collect(),
            None,
        ),
        (Harness::OpenCode, "write") => action(
            ToolClass::Write,
            s("path").or_else(|| s("filePath")).into_iter().collect(),
            None,
        ),
        (Harness::OpenCode, "patch" | "apply_patch") => {
            let text = s("patchText").unwrap_or_default();
            action(ToolClass::Patch, patch::paths(&text), None)
        }
        (Harness::OpenCode, "shell" | "bash") => action(ToolClass::Shell, Vec::new(), s("command")),
        (Harness::Claude, "Bash" | "PowerShell" | "Monitor") | (Harness::Codex, "Bash") => {
            let command = s("command");
            // Codex intercepts `apply_patch` heredocs run through the shell.
            match command.as_deref() {
                Some(c) if harness == Harness::Codex && patch::is_patch_command(c) => {
                    action(ToolClass::Patch, patch::paths(c), command)
                }
                _ => action(ToolClass::Shell, Vec::new(), command),
            }
        }
        // Antigravity (`agy` CLI, Antigravity 2.0 and IDE; ADR 0020 §1).
        (Harness::Agy, "edit_file") => {
            action(ToolClass::Edit, s("Path").into_iter().collect(), None)
        }
        (Harness::Agy, "write_file") => {
            action(ToolClass::Write, s("Path").into_iter().collect(), None)
        }
        (Harness::Agy, "replace_file_content" | "multi_replace_file_content") => {
            action(ToolClass::Edit, s("TargetFile").into_iter().collect(), None)
        }
        (Harness::Agy, "write_to_file") => action(
            ToolClass::Write,
            s("TargetFile").into_iter().collect(),
            None,
        ),
        (Harness::Agy, "edit_notebook") => action(
            ToolClass::Notebook,
            s("AbsolutePath")
                .or_else(|| s("NotebookPath"))
                .or_else(|| s("TargetFile"))
                .or_else(|| s("Path"))
                .into_iter()
                .collect(),
            None,
        ),
        (Harness::Agy, "run_command") => action(ToolClass::Shell, Vec::new(), s("CommandLine")),
        (Harness::Agy, "shell_exec") => action(
            ToolClass::Shell,
            Vec::new(),
            s("CommandLine").or_else(|| s("command")),
        ),
        _ => return Kind::OtherTool { tool: tool.into() },
    };
    Kind::PreTool { action: a }
}
/// Parses one Antigravity (`agy`) protojson camelCase hook stdin object
/// (ADR 0020 §1, §3).
fn parse_agy(event: EventName, v: &Value) -> Result<HookEvent, Unparsed> {
    if let Some(name) = v.get("hookEventName").and_then(Value::as_str)
        && name != event.wire()
    {
        return Err(Unparsed(format!(
            "hookEventName {name} for {}",
            event.wire()
        )));
    }
    let tool_call = || {
        let tc = v
            .get("toolCall")
            .filter(|x| x.is_object())
            .ok_or_else(|| Unparsed("missing toolCall".into()))?;
        let name = need(tc, "name")?;
        let args = tc.get("args").cloned().unwrap_or(Value::Null);
        let id = str_field(tc, "id");
        Ok((name, args, id))
    };
    let mut tool_use_id = None;
    let kind = match event {
        EventName::SessionStart => Kind::SessionStart {
            source: "startup".into(),
        },
        EventName::PreInvocation => Kind::PreInvocation,
        EventName::UserPromptSubmit => Kind::UserPrompt,
        EventName::PreToolUse => {
            let (name, args, id) = tool_call()?;
            tool_use_id = id;
            classify(Harness::Agy, &name, &args)
        }
        EventName::PostToolUse => {
            let (name, args, id) = tool_call()?;
            tool_use_id = id;
            let ok = str_field(v, "error").is_none();
            match classify(Harness::Agy, &name, &args) {
                Kind::PreTool { action } => Kind::PostTool { action, ok },
                other => other,
            }
        }
        EventName::Stop => Kind::Stop,
        EventName::PreCompact => Kind::PreCompact,
        EventName::SessionEnd => Kind::SessionEnd {
            reason: str_field(v, "terminationReason").unwrap_or_else(|| "other".into()),
        },
        EventName::SubagentStart | EventName::SubagentStop => {
            return Err(Unparsed(format!("unsupported agy event {}", event.wire())));
        }
    };
    Ok(HookEvent {
        harness: Harness::Agy,
        kind,
        session: need(v, "conversationId")?,
        agent_id: None,
        turn_id: None,
        tool_use_id,
        cwd: need(v, "cwd")?,
        transcript: str_field(v, "transcriptPath"),
    })
}
/// Parses one hook stdin object for `event`.
pub fn parse(harness: Harness, event: EventName, stdin: &str) -> Result<HookEvent, Unparsed> {
    let v: Value = serde_json::from_str(stdin).map_err(|e| Unparsed(format!("json: {e}")))?;
    if !v.is_object() {
        return Err(Unparsed("stdin is not a JSON object".into()));
    }
    if harness == Harness::Agy {
        return parse_agy(event, &v);
    }
    if let Some(name) = v.get("hook_event_name").and_then(Value::as_str)
        && name != event.wire()
    {
        return Err(Unparsed(format!(
            "hook_event_name {name} for {}",
            event.wire()
        )));
    }
    let tool = || need(&v, "tool_name");
    let input = v.get("tool_input").cloned().unwrap_or(Value::Null);
    let kind = match event {
        EventName::SessionStart => Kind::SessionStart {
            source: str_field(&v, "source").unwrap_or_else(|| "startup".into()),
        },
        EventName::UserPromptSubmit => Kind::UserPrompt,
        EventName::PreInvocation => Kind::PreInvocation,
        EventName::PreToolUse => classify(harness, &tool()?, &input),
        EventName::PostToolUse => match classify(harness, &tool()?, &input) {
            Kind::PreTool { action } => Kind::PostTool { action, ok: true },
            other => other,
        },
        EventName::SubagentStart => {
            need(&v, "agent_id")?;
            Kind::SubagentStart
        }
        EventName::SubagentStop => {
            need(&v, "agent_id")?;
            Kind::SubagentStop
        }
        EventName::Stop => Kind::Stop,
        EventName::PreCompact => Kind::PreCompact,
        EventName::SessionEnd => Kind::SessionEnd {
            reason: str_field(&v, "reason").unwrap_or_else(|| "other".into()),
        },
    };
    Ok(HookEvent {
        harness,
        kind,
        session: need(&v, "session_id")?,
        agent_id: str_field(&v, "agent_id"),
        turn_id: str_field(&v, "turn_id"),
        tool_use_id: str_field(&v, "tool_use_id"),
        cwd: need(&v, "cwd")?,
        transcript: str_field(&v, "transcript_path"),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn pre(h: Harness, tool: &str, input: Value) -> Kind {
        let stdin = json!({ "session_id": "s", "cwd": "/r", "hook_event_name": "PreToolUse",
            "tool_name": tool, "tool_input": input, "tool_use_id": "t1", "extra": [1, 2] });
        parse(h, EventName::PreToolUse, &stdin.to_string())
            .unwrap()
            .kind
    }
    #[test]
    fn tools_of_both_harnesses() {
        let edit = pre(
            Harness::Claude,
            "Edit",
            json!({ "file_path": "/r/a.rs", "old_string": "x" }),
        );
        assert_eq!(
            edit,
            Kind::PreTool {
                action: Action {
                    tool: ToolClass::Edit,
                    paths: vec!["/r/a.rs".into()],
                    command: None
                }
            }
        );
        assert!(matches!(
            pre(Harness::Claude, "NotebookEdit", json!({ "notebook_path": "/r/n.ipynb" })),
            Kind::PreTool { action } if action.tool == ToolClass::Notebook && action.paths == ["/r/n.ipynb"]
        ));
        assert!(matches!(
            pre(Harness::Claude, "Bash", json!({ "command": "ls" })),
            Kind::PreTool { action } if action.tool == ToolClass::Shell && action.command.as_deref() == Some("ls")
        ));
        let patch = "*** Begin Patch\n*** Update File: src/x.rs\n*** End Patch\n";
        assert!(matches!(
            pre(Harness::Codex, "apply_patch", json!({ "command": patch })),
            Kind::PreTool { action } if action.tool == ToolClass::Patch && action.paths == ["src/x.rs"]
        ));
        let heredoc = format!("apply_patch <<'EOF'\n{patch}EOF");
        assert!(matches!(
            pre(Harness::Codex, "Bash", json!({ "command": heredoc })),
            Kind::PreTool { action } if action.tool == ToolClass::Patch
        ));
        // A Claude tool name is not a Codex one, and vice versa.
        assert!(matches!(
            pre(Harness::Codex, "Edit", json!({})),
            Kind::OtherTool { .. }
        ));
        assert!(matches!(
            pre(Harness::Claude, "apply_patch", json!({})),
            Kind::OtherTool { .. }
        ));
        assert_eq!(
            pre(
                Harness::Claude,
                "mcp__contextdb__ctx_read",
                json!({ "target": "db" })
            ),
            Kind::McpCall {
                tool: "mcp__contextdb__ctx_read".into()
            }
        );
        assert!(matches!(
            pre(Harness::Claude, "Read", json!({})),
            Kind::OtherTool { .. }
        ));
    }
    #[test]
    fn opencode_tools() {
        let h = Harness::OpenCode;
        assert!(matches!(
            pre(h, "edit", json!({ "path": "src/a.rs", "oldString": "x", "newString": "y" })),
            Kind::PreTool { action } if action.tool == ToolClass::Edit && action.paths == ["src/a.rs"]
        ));
        assert!(matches!(
            pre(h, "write", json!({ "filePath": "/r/b.rs", "content": "" })),
            Kind::PreTool { action } if action.tool == ToolClass::Write && action.paths == ["/r/b.rs"]
        ));
        let patch = "*** Begin Patch\n*** Add File: src/c.rs\n+x\n*** End Patch\n";
        assert!(matches!(
            pre(h, "patch", json!({ "patchText": patch })),
            Kind::PreTool { action } if action.tool == ToolClass::Patch && action.paths == ["src/c.rs"]
        ));
        assert!(matches!(
            pre(h, "shell", json!({ "command": "cargo test", "workdir": "." })),
            Kind::PreTool { action } if action.tool == ToolClass::Shell && action.command.as_deref() == Some("cargo test")
        ));
        // Code mode and reads are neither gated nor recorded; MCP calls bind
        // through `_meta`, not through the hook.
        for tool in ["execute", "read", "grep", "subagent"] {
            assert!(
                matches!(pre(h, tool, json!({})), Kind::OtherTool { .. }),
                "{tool}"
            );
        }
        assert!(matches!(
            pre(Harness::Claude, "edit", json!({ "path": "a" })),
            Kind::OtherTool { .. }
        ));
        assert_eq!(Harness::parse("opencode"), Some(h));
    }
    #[test]
    fn agy_tools_and_camel_case_events() {
        let h = Harness::Agy;
        let agy_pre = |tool: &str, args: Value| -> HookEvent {
            let stdin = json!({
                "conversationId": "conv-1",
                "cwd": "/r",
                "hookEventName": "PreToolUse",
                "transcriptPath": "/home/u/.gemini/antigravity-cli/brain/conv-1/transcript_full.jsonl",
                "stepIdx": 4,
                "toolCall": { "id": "call_1", "name": tool, "args": args },
            });
            parse(h, EventName::PreToolUse, &stdin.to_string()).unwrap()
        };
        let ev = agy_pre(
            "edit_file",
            json!({ "Path": "/r/a.rs", "Target": "x", "Replacement": "y" }),
        );
        assert_eq!(ev.session, "conv-1");
        assert_eq!(ev.tool_use_id.as_deref(), Some("call_1"));
        assert!(matches!(
            ev.kind,
            Kind::PreTool { action } if action.tool == ToolClass::Edit && action.paths == ["/r/a.rs"]
        ));
        assert!(matches!(
            agy_pre("write_file", json!({ "Path": "/r/b.rs", "Content": "" })).kind,
            Kind::PreTool { action } if action.tool == ToolClass::Write && action.paths == ["/r/b.rs"]
        ));
        assert!(matches!(
            agy_pre("replace_file_content", json!({ "TargetFile": "/r/c.rs" })).kind,
            Kind::PreTool { action } if action.tool == ToolClass::Edit && action.paths == ["/r/c.rs"]
        ));
        assert!(matches!(
            agy_pre("multi_replace_file_content", json!({ "TargetFile": "/r/d.rs" })).kind,
            Kind::PreTool { action } if action.tool == ToolClass::Edit && action.paths == ["/r/d.rs"]
        ));
        assert!(matches!(
            agy_pre("write_to_file", json!({ "TargetFile": "/r/e.rs" })).kind,
            Kind::PreTool { action } if action.tool == ToolClass::Write && action.paths == ["/r/e.rs"]
        ));
        assert!(matches!(
            agy_pre("edit_notebook", json!({ "AbsolutePath": "/r/n.ipynb" })).kind,
            Kind::PreTool { action } if action.tool == ToolClass::Notebook && action.paths == ["/r/n.ipynb"]
        ));
        assert!(matches!(
            agy_pre("run_command", json!({ "CommandLine": "cargo test" })).kind,
            Kind::PreTool { action } if action.tool == ToolClass::Shell && action.command.as_deref() == Some("cargo test")
        ));
        assert!(matches!(
            agy_pre("shell_exec", json!({ "command": "ls" })).kind,
            Kind::PreTool { action } if action.tool == ToolClass::Shell && action.command.as_deref() == Some("ls")
        ));
        // Reads, planning, subagents, MCP calls, and Claude tool names stay ungated.
        for tool in [
            "read_file",
            "call_mcp_tool",
            "invoke_subagent",
            "update_steps",
            "Edit",
            "Bash",
        ] {
            assert!(
                matches!(agy_pre(tool, json!({})).kind, Kind::OtherTool { .. }),
                "{tool}"
            );
        }
        // PostToolUse reflects empty vs non-empty `error` in `ok`.
        let post = |err: &str| {
            let stdin = json!({
                "conversationId": "conv-1",
                "cwd": "/r",
                "hookEventName": "PostToolUse",
                "error": err,
                "toolCall": { "id": "call_1", "name": "edit_file", "args": { "Path": "/r/a.rs" } },
            });
            parse(h, EventName::PostToolUse, &stdin.to_string())
                .unwrap()
                .kind
        };
        assert!(matches!(post(""), Kind::PostTool { ok: true, .. }));
        assert!(matches!(
            post("target not found"),
            Kind::PostTool { ok: false, .. }
        ));
        // SessionStart, PreInvocation, Stop.
        let pre_inv = parse(
            h,
            EventName::PreInvocation,
            &json!({ "conversationId": "conv-1", "cwd": "/r", "hookEventName": "PreInvocation", "invocationNum": 1 }).to_string(),
        )
        .unwrap();
        assert_eq!(pre_inv.kind, Kind::PreInvocation);
        // Bad hookEventName or missing conversationId/toolCall fails cleanly.
        assert!(
            parse(
                h,
                EventName::PreInvocation,
                r#"{"conversationId":"c","cwd":"/r","hookEventName":"Stop"}"#
            )
            .is_err()
        );
        assert!(
            parse(
                h,
                EventName::PreToolUse,
                r#"{"conversationId":"c","cwd":"/r"}"#
            )
            .is_err()
        );
        assert!(parse(h, EventName::Stop, r#"{"cwd":"/r"}"#).is_err());
        assert_eq!(Harness::parse("agy"), Some(Harness::Agy));
        assert_eq!(
            EventName::from_arg("pre-invocation"),
            Some(EventName::PreInvocation)
        );
    }
    #[test]
    fn unparsed_inputs() {
        let bad = |s: &str, e| parse(Harness::Claude, e, s).unwrap_err();
        bad("not json", EventName::Stop);
        bad("[1]", EventName::Stop);
        bad(r#"{"cwd":"/r"}"#, EventName::Stop);
        bad(r#"{"session_id":"s","cwd":"/r"}"#, EventName::PreToolUse);
        bad(r#"{"session_id":"s","cwd":"/r"}"#, EventName::SubagentStart);
        bad(
            r#"{"session_id":"s","cwd":"/r","hook_event_name":"Stop"}"#,
            EventName::SessionEnd,
        );
        let ok = parse(
            Harness::Codex,
            EventName::SubagentStop,
            r#"{"session_id":"s","cwd":"/r","agent_id":"t2","turn_id":"7","transcript_path":null}"#,
        )
        .unwrap();
        assert_eq!(ok.agent_id.as_deref(), Some("t2"));
        assert_eq!(ok.turn_id.as_deref(), Some("7"));
        assert_eq!(ok.transcript, None);
        for e in EventName::ALL {
            assert_eq!(EventName::from_arg(e.arg()), Some(e));
        }
    }
}
