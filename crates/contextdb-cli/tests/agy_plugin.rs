//! Antigravity (`agy`) plugin installation tests (ADR 0020 §4):
//! `ctx hooks install|uninstall --harness agy`, preserving other named hooks
//! in `hooks.json`, refusing foreign `plugin.json`, and clean directory removal.
use serde_json::Value;
use std::{path::PathBuf, process::Command};

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("ctx-agy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn agy_hooks_install_uninstall_preserves_other_hooks_and_refuses_foreign_plugin() {
    let dir = temp("install");
    let project = dir.join("proj");
    let data = dir.join("data");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let fake = dir.join("ctx-hook");
    std::fs::write(&fake, "#!/bin/sh\n").unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ctx"))
            .args(args)
            .output()
            .unwrap()
    };

    let p = project.to_string_lossy().into_owned();
    let d = data.to_string_lossy().into_owned();
    let f = fake.to_string_lossy().into_owned();
    let out = run(&[
        "hooks",
        "install",
        "--harness",
        "agy",
        "--project",
        &p,
        "--dir",
        &d,
        "--ctx-hook",
        &f,
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let plugin = project.join(".agents/plugins/contextdb");
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(plugin.join("plugin.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["name"], "contextdb");
    let hooks: Value =
        serde_json::from_str(&std::fs::read_to_string(plugin.join("hooks.json")).unwrap()).unwrap();
    let cdb = &hooks["contextdb"];
    assert!(
        cdb["SessionStart"][0]["command"]
            .as_str()
            .unwrap()
            .contains(" agy session-start")
    );
    assert!(
        cdb["PreInvocation"][0]["command"]
            .as_str()
            .unwrap()
            .contains(" agy pre-invocation")
    );
    assert!(
        cdb["PreToolUse"][0]["matcher"]
            .as_str()
            .unwrap()
            .contains("edit_file")
    );
    assert!(
        cdb["PreToolUse"][0]["matcher"]
            .as_str()
            .unwrap()
            .contains("replace_file_content")
    );
    assert!(
        cdb["PreToolUse"][0]["matcher"]
            .as_str()
            .unwrap()
            .contains("run_command")
    );
    assert!(
        cdb["PostToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains(" agy post-tool-use")
    );
    assert!(
        cdb["Stop"][0]["command"]
            .as_str()
            .unwrap()
            .contains(" agy stop")
    );

    // Another named hook in hooks.json survives reinstall and uninstall.
    let mut mixed = hooks.clone();
    mixed["other"] = serde_json::json!({ "Stop": [{ "type": "command", "command": "true" }] });
    std::fs::write(
        plugin.join("hooks.json"),
        serde_json::to_string_pretty(&mixed).unwrap(),
    )
    .unwrap();
    assert!(
        run(&[
            "hooks",
            "install",
            "--harness",
            "agy",
            "--project",
            &p,
            "--ctx-hook",
            &f,
        ])
        .status
        .success()
    );
    let after_reinstall: Value =
        serde_json::from_str(&std::fs::read_to_string(plugin.join("hooks.json")).unwrap()).unwrap();
    assert!(after_reinstall.get("other").is_some());
    assert!(after_reinstall.get("contextdb").is_some());

    assert!(
        run(&[
            "hooks",
            "uninstall",
            "--harness",
            "agy",
            "--project",
            &p,
            "--ctx-hook",
            &f,
        ])
        .status
        .success()
    );
    let after_uninstall: Value =
        serde_json::from_str(&std::fs::read_to_string(plugin.join("hooks.json")).unwrap()).unwrap();
    assert!(after_uninstall.get("other").is_some());
    assert!(after_uninstall.get("contextdb").is_none());

    // When contextdb is the only hook and no mcp_config.json exists, uninstall
    // removes the plugin directory cleanly.
    std::fs::remove_file(plugin.join("hooks.json")).unwrap();
    assert!(
        run(&[
            "hooks",
            "install",
            "--harness",
            "agy",
            "--project",
            &p,
            "--ctx-hook",
            &f,
        ])
        .status
        .success()
    );
    assert!(
        run(&[
            "hooks",
            "uninstall",
            "--harness",
            "agy",
            "--project",
            &p,
            "--ctx-hook",
            &f,
        ])
        .status
        .success()
    );
    assert!(!plugin.exists(), "empty contextdb plugin directory removed");

    // Foreign plugin.json is never overwritten.
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(plugin.join("plugin.json"), r#"{"name":"custom"}"#).unwrap();
    let refused = run(&[
        "hooks",
        "install",
        "--harness",
        "agy",
        "--project",
        &p,
        "--ctx-hook",
        &f,
    ]);
    assert!(!refused.status.success(), "foreign plugin must be refused");
    assert_eq!(
        std::fs::read_to_string(plugin.join("plugin.json")).unwrap(),
        r#"{"name":"custom"}"#
    );

    let _ = std::fs::remove_dir_all(&dir);
}
