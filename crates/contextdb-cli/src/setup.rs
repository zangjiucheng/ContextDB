//! `ctx setup` and `ctx service`: one-command onboarding of a repository and a
//! per-data-dir user service that keeps `ctxd` running. Operational only: no
//! semantic change, and an existing `ctxd` that speaks another protocol is
//! never touched (e.g. a long-running dogfood daemon).
use contextdb_proto::{lease, proto::PROTOCOL_VERSION};
use serde_json::{Value, json};
use std::{
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}
/// `ctxd`, `ctx-mcp` and `ctx-hook` installed next to this `ctx`.
fn sibling(name: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = exe.with_file_name(name);
    if path.is_file() {
        path.canonicalize().map_err(|e| e.to_string())
    } else {
        Err(format!(
            "{name} not found next to {}: install all four binaries together (scripts/install.sh)",
            exe.display()
        ))
    }
}
fn utf8(p: &Path) -> Result<&str, String> {
    p.to_str()
        .ok_or_else(|| format!("non-UTF8 path {}", p.display()))
}
/// Replace a file whole (tmp + rename), so an interrupted write never leaves
/// a truncated harness config behind.
fn replace(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("ctx-tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// A live `ctxd` for `dir` speaking this build's protocol, started detached
/// (own process group, output to `<dir>/ctxd.log`) if none is running.
fn ensure_daemon(dir: &Path, ctxd: &Path) -> Result<&'static str, String> {
    let live = || lease::read_lease(&dir.join("ctxd.lease")).filter(lease::Lease::is_live);
    if let Some(l) = live() {
        return if l.protocol == PROTOCOL_VERSION {
            Ok("already running")
        } else {
            Err(format!(
                "the ctxd serving {} speaks protocol {}, this ctx {}: stop it and start the matching build (not changed)",
                dir.display(),
                l.protocol,
                PROTOCOL_VERSION
            ))
        };
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("ctxd.log"))
        .map_err(|e| e.to_string())?;
    Command::new(ctxd)
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("start ctxd: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if live().is_some_and(|l| l.protocol == PROTOCOL_VERSION) {
            return Ok("started");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!(
        "ctxd did not come up within 10 s; see {}",
        dir.join("ctxd.log").display()
    ))
}

/// The repository's `.git/info/exclude` (local, never committed); None
/// outside a Git repository.
fn exclude_file(project: &Path) -> Result<Option<PathBuf>, String> {
    let out = Command::new("git")
        .current_dir(project)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Ok(None);
    }
    let file = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    Ok(Some(if file.is_absolute() {
        file
    } else {
        project.join(file)
    }))
}
/// Keep the data dir out of Git when it lives inside the repository.
fn exclude(project: &Path, dir: &Path) -> Result<Option<String>, String> {
    let Ok(rel) = dir.strip_prefix(project) else {
        return Ok(None);
    };
    let Some(file) = exclude_file(project)? else {
        return Ok(None); // not a Git repository
    };
    append_pattern(&file, &format!("/{}/", utf8(rel)?))
}
/// The files `ctx setup` writes hold machine-specific absolute paths, so they
/// are kept out of Git: untracked ones are added to `.git/info/exclude`
/// (returned first); tracked ones cannot be excluded and are returned second
/// so the caller can warn.
fn exclude_generated(project: &Path, files: &[&str]) -> Result<(Vec<String>, Vec<String>), String> {
    let Some(exclude) = exclude_file(project)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    let (mut added, mut tracked) = (Vec::new(), Vec::new());
    for f in files {
        let is_tracked = Command::new("git")
            .current_dir(project)
            .args(["ls-files", "--error-unmatch", "--", f])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?
            .success();
        if is_tracked {
            tracked.push((*f).to_owned());
        } else if let Some(p) = append_pattern(&exclude, &format!("/{f}"))? {
            added.push(p);
        }
    }
    Ok((added, tracked))
}
fn append_pattern(file: &Path, pattern: &str) -> Result<Option<String>, String> {
    let pattern = pattern.to_owned();
    let text = std::fs::read_to_string(file).unwrap_or_default();
    if text.lines().any(|l| l.trim() == pattern) {
        return Ok(None);
    }
    let mut text = text;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&pattern);
    text.push('\n');
    replace(file, &text)?;
    Ok(Some(pattern))
}

/// Claude Code project MCP config: only the `contextdb` server is written.
fn claude_mcp(project: &Path, mcp: &Path, dir: &Path) -> Result<&'static str, String> {
    let file = project.join(".mcp.json");
    let mut config: Value = match std::fs::read_to_string(&file) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: {e}", file.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let entry = json!({ "command": utf8(mcp)?, "args": [utf8(dir)?] });
    let servers = config
        .as_object_mut()
        .ok_or(".mcp.json is not an object")?
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or(".mcp.json mcpServers is not an object")?;
    if servers.get("contextdb") == Some(&entry) {
        return Ok("unchanged");
    }
    let verb = if servers.contains_key("contextdb") {
        "updated"
    } else {
        "added"
    };
    servers.insert("contextdb".into(), entry);
    replace(
        &file,
        &(serde_json::to_string_pretty(&config).map_err(|e| e.to_string())? + "\n"),
    )?;
    Ok(verb)
}

/// OpenCode project config (ADR 0014 §4): `mcp.contextdb` as a local server
/// in `opencode.json`. A JSONC config is not rewritten (comments would be
/// lost); the entry to add is printed instead.
fn opencode_mcp(project: &Path, mcp: &Path, dir: &Path) -> Result<&'static str, String> {
    let entry = json!({ "type": "local", "command": [utf8(mcp)?, utf8(dir)?], "enabled": true });
    let file = project.join("opencode.json");
    if !file.exists() && project.join("opencode.jsonc").exists() {
        return Err(format!(
            "{} is JSONC and is not rewritten: add \"mcp\": {{\"contextdb\": {entry}}} to it, then run ctx setup --harness opencode again",
            project.join("opencode.jsonc").display()
        ));
    }
    let mut config: Value = match std::fs::read_to_string(&file) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: {e}", file.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            json!({ "$schema": "https://opencode.ai/config.json" })
        }
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let servers = config
        .as_object_mut()
        .ok_or("opencode.json is not an object")?
        .entry("mcp")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("opencode.json mcp is not an object")?;
    if servers.get("contextdb") == Some(&entry) {
        return Ok("unchanged");
    }
    let verb = if servers.contains_key("contextdb") {
        "updated"
    } else {
        "added"
    };
    servers.insert("contextdb".into(), entry);
    replace(
        &file,
        &(serde_json::to_string_pretty(&config).map_err(|e| e.to_string())? + "\n"),
    )?;
    Ok(verb)
}

/// Codex project MCP config: the `[mcp_servers.contextdb]` table is added or
/// rewritten in place; every other line (comments included) is kept.
fn codex_mcp(project: &Path, mcp: &Path, dir: &Path) -> Result<&'static str, String> {
    let file = project.join(".codex/config.toml");
    let text = match std::fs::read_to_string(&file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    text.parse::<toml::Table>()
        .map_err(|e| format!("{}: {e}", file.display()))?;
    let quote = |s: &str| serde_json::to_string(s).map_err(|e| e.to_string());
    let section = format!(
        "[mcp_servers.contextdb]\ncommand = {}\nargs = [{}]\n",
        quote(utf8(mcp)?)?,
        quote(utf8(dir)?)?
    );
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim() == "[mcp_servers.contextdb]");
    let out = match start {
        None => {
            let mut out = text.clone();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out + &section
        }
        Some(i) => {
            let end = lines[i + 1..]
                .iter()
                .position(|l| l.trim_start().starts_with('['))
                .map_or(lines.len(), |k| i + 1 + k);
            let old = lines[i..end].join("\n");
            if old.trim_end() == section.trim_end() {
                return Ok("unchanged");
            }
            let mut out: Vec<String> = lines[..i].iter().map(|l| l.to_string()).collect();
            out.push(section.trim_end().to_owned());
            if end < lines.len() {
                out.push(String::new());
            }
            out.extend(lines[end..].iter().map(|l| l.to_string()));
            out.join("\n") + "\n"
        }
    };
    out.parse::<toml::Table>()
        .map_err(|e| format!("generated .codex/config.toml does not parse: {e}"))?;
    replace(&file, &out)?;
    Ok(if start.is_some() { "updated" } else { "added" })
}

/// Antigravity (`agy`) project plugin MCP config (ADR 0020 §4): writes
/// `.agents/plugins/contextdb/plugin.json` and `mcpServers.contextdb` in
/// `.agents/plugins/contextdb/mcp_config.json`.
fn agy_mcp(project: &Path, mcp: &Path, dir: &Path) -> Result<&'static str, String> {
    let plugin = crate::p4::agy_plugin_dir(Some(project))?;
    crate::p4::ensure_agy_plugin_manifest(&plugin)?;
    let file = plugin.join("mcp_config.json");
    let mut config: Value = match std::fs::read_to_string(&file) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: {e}", file.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let entry = json!({ "command": utf8(mcp)?, "args": [utf8(dir)?] });
    let servers = config
        .as_object_mut()
        .ok_or("mcp_config.json is not an object")?
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("mcp_config.json mcpServers is not an object")?;
    if servers.get("contextdb") == Some(&entry) {
        return Ok("unchanged");
    }
    let verb = if servers.contains_key("contextdb") {
        "updated"
    } else {
        "added"
    };
    servers.insert("contextdb".into(), entry);
    replace(
        &file,
        &(serde_json::to_string_pretty(&config).map_err(|e| e.to_string())? + "\n"),
    )?;
    Ok(verb)
}

const SETUP_USAGE: &str = "usage: ctx setup [--project ROOT] [--dir DATA] [--harness claude|codex|opencode|agy|both|all] [--no-service] [--no-start]\n  both = claude and codex; all = claude, codex, opencode and agy";

/// `ctx setup`: data dir, daemon, MCP registration and hooks in one step.
pub fn setup(args: &[String]) -> Result<u8, String> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{SETUP_USAGE}");
        return Ok(0);
    }
    let project = match flag(args, "--project") {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    }
    .canonicalize()
    .map_err(|e| format!("project: {e}"))?;
    let harnesses: &[&str] = match flag(args, "--harness").unwrap_or("both") {
        "claude" => &["claude"],
        "codex" => &["codex"],
        "opencode" => &["opencode"],
        "agy" => &["agy"],
        "both" => &["claude", "codex"],
        "all" => &["claude", "codex", "opencode", "agy"],
        _ => return Err(SETUP_USAGE.into()),
    };
    let dir = flag(args, "--dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| project.join(".contextdb/db"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dir = dir.canonicalize().map_err(|e| e.to_string())?;
    let (ctxd, mcp, hook) = (sibling("ctxd")?, sibling("ctx-mcp")?, sibling("ctx-hook")?);
    println!("ContextDB setup for {}", project.display());
    println!("  data dir   {}", dir.display());
    if let Some(p) = exclude(&project, &dir)? {
        println!("  git        added {p} to .git/info/exclude");
    }
    // Whether ctxd still needs a login service afterwards (for the hint).
    let mut unmanaged = true;
    if args.iter().any(|a| a == "--no-start") {
        println!("  ctxd       not started (--no-start)");
    } else if args.iter().any(|a| a == "--no-service") {
        println!(
            "  ctxd       {} (--no-service)",
            ensure_daemon(&dir, &ctxd)?
        );
    } else {
        match ensure_service(&dir, &ctxd)? {
            Daemon::Service(how) => {
                unmanaged = false;
                println!("  ctxd       {how}");
            }
            Daemon::Detached(how) => println!("  ctxd       {how}"),
        }
    }
    // Excluded before any harness file is written: a later harness can
    // fail (a foreign agy plugin.json), and the files already written hold
    // machine-specific paths.
    let mut generated = vec![".contextdb/dir.wire"];
    if harnesses.contains(&"claude") {
        generated.extend([".mcp.json", ".claude/settings.local.json"]);
    }
    if harnesses.contains(&"codex") {
        generated.extend([".codex/config.toml", ".codex/hooks.json"]);
    }
    if harnesses.contains(&"opencode") {
        generated.extend(["opencode.json", ".opencode/plugins/contextdb/"]);
    }
    if harnesses.contains(&"agy") {
        generated.push(".agents/plugins/contextdb/");
    }
    let (added, tracked) = exclude_generated(&project, &generated)?;
    if !added.is_empty() {
        println!(
            "  git        added {} to .git/info/exclude",
            added.join(" ")
        );
    }
    for f in &tracked {
        println!(
            "  warning    {f} is tracked by Git and will hold machine-specific paths; do not commit those lines"
        );
    }
    for h in harnesses {
        let (verb, file) = match *h {
            "claude" => (claude_mcp(&project, &mcp, &dir)?, ".mcp.json"),
            "opencode" => (opencode_mcp(&project, &mcp, &dir)?, "opencode.json"),
            "agy" => (
                agy_mcp(&project, &mcp, &dir)?,
                ".agents/plugins/contextdb/mcp_config.json",
            ),
            _ => (codex_mcp(&project, &mcp, &dir)?, ".codex/config.toml"),
        };
        println!("  {h:10} MCP server contextdb {verb} in {file}");
        let install: Vec<String> = [
            "install",
            "--harness",
            h,
            "--project",
            utf8(&project)?,
            "--dir",
            utf8(&dir)?,
            "--ctx-hook",
            utf8(&hook)?,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        crate::p4::hooks(&install)?;
    }
    println!("\nNext:");
    if harnesses.contains(&"claude") {
        println!(
            "  - Claude Code: approve the project MCP server `contextdb` when asked on the next start."
        );
    }
    if harnesses.contains(&"codex") {
        println!("  - Codex: open /hooks (or accept the startup review) to trust the new hooks.");
    }
    if harnesses.contains(&"opencode") {
        println!(
            "  - OpenCode: restart it in this project so it loads the plugin and the MCP server."
        );
    }
    if harnesses.contains(&"agy") {
        println!(
            "  - Antigravity (agy): start a new session in this project so it loads the contextdb plugin (MCP server and hooks)."
        );
    }
    if unmanaged {
        println!(
            "  - Keep ctxd running across logins: ctx service install {}",
            dir.display()
        );
    }
    println!("  - Default gating is warn; see README (Hooks 与 action gating) to tune it.");
    Ok(0)
}

/// Stable per-data-dir service name.
fn label(dir: &Path) -> Result<String, String> {
    let hash = blake3::hash(utf8(dir)?.as_bytes());
    Ok(format!("com.contextdb.ctxd.{}", &hash.to_hex()[..12]))
}
fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".into())
}
fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
/// Unit file for this platform and where it goes.
/// The user-service unit running `ctxd <dir>`; `multi_user` adds
/// `--multi-user` (ADR 0017 §3).
fn unit(
    home: &Path,
    dir: &Path,
    ctxd: &Path,
    multi_user: bool,
) -> Result<(PathBuf, String), String> {
    let name = label(dir)?;
    let log = dir.join("ctxd.log");
    if cfg!(target_os = "macos") {
        // KeepAlive only after a failure: `ctx shutdown` (exit 0) stays down.
        let text = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{name}</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>{}</string>{}</array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>30</integer>
  <key>Umask</key><integer>63</integer>
  <key>StandardOutPath</key><string>{}</string>
  <key>StandardErrorPath</key><string>{}</string>
</dict>
</plist>
"#,
            xml(utf8(ctxd)?),
            xml(utf8(dir)?),
            if multi_user {
                "<string>--multi-user</string>"
            } else {
                ""
            },
            xml(utf8(&log)?),
            xml(utf8(&log)?)
        );
        Ok((
            home.join(format!("Library/LaunchAgents/{name}.plist")),
            text,
        ))
    } else {
        let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let text = format!(
            "[Unit]\nDescription=ContextDB daemon for {dir}\n\n[Service]\nExecStart={} {}{}\nUMask=0077\nRestart=on-failure\nRestartSec=30\nStandardOutput=append:{log}\nStandardError=append:{log}\n\n[Install]\nWantedBy=default.target\n",
            quote(utf8(ctxd)?),
            quote(utf8(dir)?),
            if multi_user { " --multi-user" } else { "" },
            dir = utf8(dir)?,
            log = utf8(&log)?
        );
        Ok((
            home.join(format!(".config/systemd/user/{name}.service")),
            text,
        ))
    }
}
fn run(cmd: &str, args: &[&str]) -> Result<bool, String> {
    Command::new(cmd)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .map_err(|e| format!("{cmd}: {e}"))
}
fn uid() -> Result<String, String> {
    let out = Command::new("id")
        .arg("-u")
        .output()
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

const SERVICE_USAGE: &str =
    "usage: ctx service install|uninstall|restart|status <dir> [--no-load] [--multi-user]";

/// Writes the user-service unit for `dir`; its path.
fn write_unit(dir: &Path, ctxd: &Path, multi_user: bool) -> Result<PathBuf, String> {
    let (file, text) = unit(&home()?, dir, ctxd, multi_user)?;
    replace(&file, &text)?;
    Ok(file)
}
/// Asks the service manager to (re)load the unit, which starts `ctxd`
/// (`RunAtLoad`, `enable --now`). False when the manager refuses; an error
/// when it is missing.
fn load_unit(dir: &Path, file: &Path) -> Result<bool, String> {
    let name = label(dir)?;
    if cfg!(target_os = "macos") {
        let domain = format!("gui/{}", uid()?);
        let job = format!("{domain}/{name}");
        let _ = run("launchctl", &["bootout", &job]);
        // bootout returns before launchd has removed the job, and a
        // bootstrap in that window fails with EIO.
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && run("launchctl", &["print", &job])? {
            std::thread::sleep(Duration::from_millis(100));
        }
        run("launchctl", &["bootstrap", &domain, utf8(file)?])
    } else {
        Ok(run("systemctl", &["--user", "daemon-reload"])?
            && run(
                "systemctl",
                &["--user", "enable", "--now", &format!("{name}.service")],
            )?)
    }
}
/// Waits until a `ctxd` speaking this protocol holds the lease of `dir`.
fn wait_live(dir: &Path, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if lease::read_lease(&dir.join("ctxd.lease"))
            .filter(lease::Lease::is_live)
            .is_some_and(|l| l.protocol == PROTOCOL_VERSION)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// What `ctx setup` did for the daemon.
enum Daemon {
    /// A service now runs `ctxd` (installed or reloaded here, or already).
    Service(String),
    /// A `ctxd` runs outside any service (started by hand, or the service
    /// manager was unavailable and setup started it detached).
    Detached(String),
}

/// `ctx setup`'s daemon step: by default the per-data-dir user service runs
/// `ctxd`, so it starts at login and restarts after a failure. A `ctxd`
/// already running is never stopped. Without a usable service manager (an
/// SSH session, CI, no `systemd --user`) setup starts `ctxd` detached and
/// says so.
fn ensure_service(dir: &Path, ctxd: &Path) -> Result<Daemon, String> {
    let name = label(dir)?;
    let (file, _) = unit(&home()?, dir, ctxd, false)?;
    if let Some(l) = lease::read_lease(&dir.join("ctxd.lease")).filter(lease::Lease::is_live) {
        if l.protocol != PROTOCOL_VERSION {
            return Err(format!(
                "the ctxd serving {} speaks protocol {}, this ctx {}: stop it and start the matching build (not changed)",
                dir.display(),
                l.protocol,
                PROTOCOL_VERSION
            ));
        }
        return Ok(if file.exists() {
            Daemon::Service(format!("running under service {name}"))
        } else {
            Daemon::Detached(format!(
                "already running (pid {}), started outside the login service; to hand it over: ctx shutdown {} && ctx setup",
                l.pid,
                dir.display()
            ))
        });
    }
    let file = write_unit(dir, ctxd, false)?;
    match load_unit(dir, &file) {
        Ok(true) if wait_live(dir, Duration::from_secs(10)) => Ok(Daemon::Service(format!(
            "started by service {name} (starts at login, restarts after a failure)"
        ))),
        Ok(true) => Err(format!(
            "service {name} loaded but ctxd did not come up within 10 s; see {}",
            dir.join("ctxd.log").display()
        )),
        loaded => {
            // No usable service manager: no unit left behind, ctxd detached.
            let why = match loaded {
                Err(e) => e,
                _ => "the service manager refused it".into(),
            };
            let _ = std::fs::remove_file(&file);
            let started = ensure_daemon(dir, ctxd)?;
            Ok(Daemon::Detached(format!(
                "{started} (detached: no login service, {why})"
            )))
        }
    }
}

/// `ctx service`: a user service (launchd on macOS, systemd --user elsewhere)
/// that starts `ctxd <dir>` at login and restarts it after a failure.
/// `--no-load` writes or removes the unit without asking the service manager.
pub fn service(args: &[String]) -> Result<u8, String> {
    let sub = args.first().map(String::as_str).ok_or(SERVICE_USAGE)?;
    let dir = PathBuf::from(args.get(1).ok_or(SERVICE_USAGE)?)
        .canonicalize()
        .map_err(|e| format!("data dir: {e}"))?;
    let load = !args.iter().any(|a| a == "--no-load");
    let name = label(&dir)?;
    let mac = cfg!(target_os = "macos");
    match sub {
        "install" => {
            let ctxd = sibling("ctxd")?;
            if let Some(l) =
                lease::read_lease(&dir.join("ctxd.lease")).filter(lease::Lease::is_live)
                && load
            {
                return Err(format!(
                    "a ctxd (pid {}) already serves {}: stop it first (ctx shutdown {}) so the service owns it",
                    l.pid,
                    dir.display(),
                    dir.display()
                ));
            }
            let multi_user = args.iter().any(|a| a == "--multi-user");
            let file = write_unit(&dir, &ctxd, multi_user)?;
            println!("wrote {}", file.display());
            if load {
                if !load_unit(&dir, &file)? {
                    return Err(format!("the service manager refused {name}"));
                }
                println!("loaded {name}; ctxd now starts at login and restarts after a failure");
            }
        }
        "uninstall" => {
            let (file, _) = unit(&home()?, &dir, Path::new("ctxd"), false)?;
            if load {
                if mac {
                    let _ = run("launchctl", &["bootout", &format!("gui/{}/{name}", uid()?)]);
                } else {
                    let _ = run(
                        "systemctl",
                        &["--user", "disable", "--now", &format!("{name}.service")],
                    );
                }
            }
            match std::fs::remove_file(&file) {
                Ok(()) => println!("removed {}", file.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    println!("no service for {}", dir.display())
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        "restart" => {
            // After an upgrade: the new ctxd binary is picked up by the
            // service manager; a ctxd not run by the service is left alone.
            let (file, _) = unit(&home()?, &dir, Path::new("ctxd"), false)?;
            if !file.exists() {
                return Err(format!(
                    "no service for {}: restart a manually started ctxd with ctx shutdown, then ctx setup",
                    dir.display()
                ));
            }
            // launchd keeps the code requirement of the binary it loaded, so
            // `kickstart` of an upgraded ctxd is killed (OS_REASON_CODESIGNING):
            // the job is loaded again instead.
            let ok = if mac {
                load_unit(&dir, &file)?
            } else {
                run(
                    "systemctl",
                    &["--user", "restart", &format!("{name}.service")],
                )?
            };
            if !ok {
                return Err(format!("the service manager could not restart {name}"));
            }
            if !wait_live(&dir, Duration::from_secs(10)) {
                return Err(format!(
                    "{name} restarted but ctxd is not serving {}; see {}/ctxd.log",
                    dir.display(),
                    dir.display()
                ));
            }
            println!("restarted {name}");
        }
        "status" => {
            let (file, _) = unit(&home()?, &dir, Path::new("ctxd"), false)?;
            let lease = lease::read_lease(&dir.join("ctxd.lease")).filter(lease::Lease::is_live);
            println!(
                "service {name}: {}",
                if file.exists() {
                    "installed"
                } else {
                    "not installed"
                }
            );
            match lease {
                Some(l) => println!(
                    "ctxd: running (pid {}, protocol {}{})",
                    l.pid,
                    l.protocol,
                    if l.protocol == PROTOCOL_VERSION {
                        ""
                    } else {
                        ", differs from this ctx"
                    }
                ),
                None => println!("ctxd: not running"),
            }
        }
        _ => return Err(SERVICE_USAGE.into()),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ctx-setup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }
    #[test]
    fn claude_mcp_adds_updates_and_keeps_other_servers() {
        let p = temp("claude");
        std::fs::write(
            p.join(".mcp.json"),
            r#"{"mcpServers":{"other":{"command":"x"}},"keep":1}"#,
        )
        .unwrap();
        let (mcp, dir) = (Path::new("/bin/ctx-mcp"), Path::new("/data"));
        assert_eq!(claude_mcp(&p, mcp, dir).unwrap(), "added");
        assert_eq!(claude_mcp(&p, mcp, dir).unwrap(), "unchanged");
        assert_eq!(claude_mcp(&p, mcp, Path::new("/data2")).unwrap(), "updated");
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(p.join(".mcp.json")).unwrap()).unwrap();
        assert_eq!(v["keep"], 1);
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["contextdb"]["args"][0], "/data2");
        std::fs::write(p.join(".mcp.json"), "[1]").unwrap();
        assert!(claude_mcp(&p, mcp, dir).is_err(), "not an object: refused");
        let _ = std::fs::remove_dir_all(p);
    }
    #[test]
    fn opencode_mcp_adds_a_local_server_and_leaves_jsonc_alone() {
        let p = temp("opencode");
        let (mcp, dir) = (Path::new("/bin/ctx-mcp"), Path::new("/data"));
        assert_eq!(opencode_mcp(&p, mcp, dir).unwrap(), "added");
        let read = || -> Value {
            serde_json::from_str(&std::fs::read_to_string(p.join("opencode.json")).unwrap())
                .unwrap()
        };
        let v = read();
        assert_eq!(v["$schema"], "https://opencode.ai/config.json");
        assert_eq!(
            v["mcp"]["contextdb"],
            json!({ "type": "local", "command": ["/bin/ctx-mcp", "/data"], "enabled": true })
        );
        assert_eq!(opencode_mcp(&p, mcp, dir).unwrap(), "unchanged");
        std::fs::write(
            p.join("opencode.json"),
            r#"{"mcp":{"other":{"type":"local","command":["x"]}},"theme":"t"}"#,
        )
        .unwrap();
        assert_eq!(opencode_mcp(&p, mcp, dir).unwrap(), "added");
        let v = read();
        assert_eq!(
            (v["theme"].clone(), v["mcp"]["other"]["command"][0].clone()),
            (json!("t"), json!("x"))
        );
        assert_eq!(
            opencode_mcp(&p, mcp, Path::new("/data2")).unwrap(),
            "updated"
        );
        // A JSONC config (and no opencode.json) is never rewritten.
        let q = temp("opencode-jsonc");
        std::fs::write(q.join("opencode.jsonc"), "// mine\n{}\n").unwrap();
        let e = opencode_mcp(&q, mcp, dir).unwrap_err();
        assert!(e.contains("JSONC") && e.contains("contextdb"), "{e}");
        assert_eq!(
            std::fs::read_to_string(q.join("opencode.jsonc")).unwrap(),
            "// mine\n{}\n"
        );
        assert!(!q.join("opencode.json").exists());
        let _ = std::fs::remove_dir_all(p);
        let _ = std::fs::remove_dir_all(q);
    }
    #[test]
    fn agy_mcp_writes_plugin_manifest_and_mcp_config() {
        let p = temp("agy");
        let (mcp, dir) = (Path::new("/bin/ctx-mcp"), Path::new("/data"));
        assert_eq!(agy_mcp(&p, mcp, dir).unwrap(), "added");
        assert_eq!(agy_mcp(&p, mcp, dir).unwrap(), "unchanged");
        let plugin = p.join(".agents/plugins/contextdb");
        let manifest: Value =
            serde_json::from_str(&std::fs::read_to_string(plugin.join("plugin.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["name"], "contextdb");
        assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
        let cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(plugin.join("mcp_config.json")).unwrap())
                .unwrap();
        assert_eq!(
            cfg["mcpServers"]["contextdb"],
            json!({ "command": "/bin/ctx-mcp", "args": ["/data"] })
        );
        // Preserves other servers and updates args.
        std::fs::write(
            plugin.join("mcp_config.json"),
            r#"{"mcpServers":{"other":{"command":"x"}}}"#,
        )
        .unwrap();
        assert_eq!(agy_mcp(&p, mcp, Path::new("/data2")).unwrap(), "added");
        assert_eq!(agy_mcp(&p, mcp, Path::new("/data3")).unwrap(), "updated");
        let cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(plugin.join("mcp_config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg["mcpServers"]["other"]["command"], "x");
        assert_eq!(cfg["mcpServers"]["contextdb"]["args"][0], "/data3");
        // Refuses a foreign plugin.json.
        std::fs::write(plugin.join("plugin.json"), r#"{"name":"someone-else"}"#).unwrap();
        assert!(agy_mcp(&p, mcp, dir).is_err());
        let _ = std::fs::remove_dir_all(p);
    }
    #[test]
    fn codex_mcp_rewrites_only_its_table_and_keeps_comments() {
        let p = temp("codex");
        std::fs::create_dir_all(p.join(".codex")).unwrap();
        let file = p.join(".codex/config.toml");
        std::fs::write(
            &file,
            "# mine\nmodel = \"o\"\n[mcp_servers.other]\ncommand = \"x\"\n",
        )
        .unwrap();
        let mcp = Path::new("/bin/ctx-mcp");
        assert_eq!(codex_mcp(&p, mcp, Path::new("/a \"q\"")).unwrap(), "added");
        assert_eq!(
            codex_mcp(&p, mcp, Path::new("/a \"q\"")).unwrap(),
            "unchanged"
        );
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("\n[profiles.x]\nmodel = \"y\"\n");
        std::fs::write(&file, text).unwrap();
        assert_eq!(codex_mcp(&p, mcp, Path::new("/b")).unwrap(), "updated");
        let text = std::fs::read_to_string(&file).unwrap();
        let t: toml::Table = text.parse().unwrap();
        assert_eq!(
            t["mcp_servers"]["contextdb"]["args"][0].as_str(),
            Some("/b")
        );
        assert_eq!(t["mcp_servers"]["other"]["command"].as_str(), Some("x"));
        assert_eq!(t["profiles"]["x"]["model"].as_str(), Some("y"));
        assert!(text.starts_with("# mine\n"));
        assert_eq!(text.matches("[mcp_servers.contextdb]").count(), 1);
        std::fs::write(&file, "not = [toml").unwrap();
        assert!(
            codex_mcp(&p, mcp, Path::new("/b")).is_err(),
            "invalid TOML untouched"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "not = [toml");
        let _ = std::fs::remove_dir_all(p);
    }
    #[test]
    fn exclude_adds_the_data_dir_once_and_only_inside_the_repo() {
        let p = temp("exclude");
        assert!(
            Command::new("git")
                .current_dir(&p)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        let dir = p.join(".contextdb/db");
        assert_eq!(
            exclude(&p, &dir).unwrap().as_deref(),
            Some("/.contextdb/db/")
        );
        assert_eq!(exclude(&p, &dir).unwrap(), None, "idempotent");
        assert_eq!(exclude(&p, Path::new("/elsewhere")).unwrap(), None);
        let text = std::fs::read_to_string(p.join(".git/info/exclude")).unwrap();
        assert_eq!(text.matches("/.contextdb/db/").count(), 1);
        let _ = std::fs::remove_dir_all(p);
    }
    #[test]
    fn generated_files_are_excluded_unless_tracked() {
        let p = temp("generated");
        assert!(
            Command::new("git")
                .current_dir(&p)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(p.join(".mcp.json"), "{}").unwrap();
        assert!(
            Command::new("git")
                .current_dir(&p)
                .args(["add", ".mcp.json"])
                .status()
                .unwrap()
                .success()
        );
        let (added, tracked) = exclude_generated(
            &p,
            &[".mcp.json", ".codex/hooks.json", ".contextdb/dir.wire"],
        )
        .unwrap();
        assert_eq!(added, vec!["/.codex/hooks.json", "/.contextdb/dir.wire"]);
        assert_eq!(
            tracked,
            vec![".mcp.json"],
            "a tracked file cannot be excluded"
        );
        let (again, _) = exclude_generated(&p, &[".codex/hooks.json"]).unwrap();
        assert!(again.is_empty(), "idempotent");
        let _ = std::fs::remove_dir_all(p);
    }
    #[test]
    fn service_unit_restarts_only_after_failures() {
        let home = temp("home");
        let (file, text) =
            unit(&home, Path::new("/data <x>"), Path::new("/bin/ctxd"), false).unwrap();
        assert!(file.starts_with(&home));
        assert!(!text.contains("--multi-user"));
        // `ctx service install --multi-user` (ADR 0017 §3).
        let (_, multi) = unit(&home, Path::new("/data <x>"), Path::new("/bin/ctxd"), true).unwrap();
        if cfg!(target_os = "macos") {
            assert!(
                multi.contains("<string>/data &lt;x&gt;</string><string>--multi-user</string>")
            );
        } else {
            assert!(multi.contains("\"/data <x>\" --multi-user"));
        }
        assert!(
            file.to_str()
                .unwrap()
                .contains(&label(Path::new("/data <x>")).unwrap())
        );
        if cfg!(target_os = "macos") {
            assert!(text.contains("<key>SuccessfulExit</key><false/>"));
            // The service log is created 0600 (ADR 0017 §3.2, N25).
            assert!(text.contains("<key>Umask</key><integer>63</integer>"));
            assert!(text.contains("/data &lt;x&gt;"), "XML-escaped");
        } else {
            assert!(text.contains("Restart=on-failure"));
            assert!(text.contains("UMask=0077"));
        }
        assert_ne!(
            label(Path::new("/a")).unwrap(),
            label(Path::new("/b")).unwrap()
        );
        let _ = std::fs::remove_dir_all(home);
    }
}
