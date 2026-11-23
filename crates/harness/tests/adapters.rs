//! M2 end-to-end tests: every built-in adapter drives status through its CLI's own hook
//! mechanism, with the fake agent standing in for each CLI (`HARNESS_<TOOL>_BIN`), plus
//! custom tools from config.json.

mod common;

use common::*;
use serde_json::Value;
use std::path::Path;

fn session(env: &TestEnv, id: &str) -> Value {
    env.sessions()
        .into_iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no session {id}"))
}

fn status(env: &TestEnv, id: &str) -> String {
    session(env, id)["status"].as_str().unwrap().to_string()
}

fn wait_status(env: &TestEnv, id: &str, want: &str) {
    wait_until(&format!("{id} is {want} (now {})", status(env, id)), || {
        status(env, id) == want
    });
}

fn new_detached(env: &TestEnv, cwd: &Path, tool: &str, extra: &[&str]) -> String {
    let mut args = vec!["new", tool, "--detach", "--name", tool];
    args.extend_from_slice(extra);
    let out = env.cmd_in(cwd, &args);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Attach in a fresh terminal, type each line, wait for its expected output, detach.
fn drive(env: &TestEnv, id: &str, steps: &[(&str, &str)]) {
    let mut t = env.terminal(&["attach", id]);
    t.wait_for("> ");
    for (input, expect) in steps {
        t.type_text(input);
        t.wait_for(expect);
    }
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
}

fn exit_session(env: &TestEnv, id: &str) {
    let mut t = env.terminal(&["attach", id]);
    t.wait_for("> ");
    t.type_text("exit\r");
    assert!(t.wait_exit().success());
    wait_until("session exited", || {
        session(env, id)["state"]["state"] == "exited"
    });
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The whole status cycle for one hook-driven tool: idle with the tool's own session id
/// captured → running → done (unread) → waiting → running again after approving → idle.
fn status_cycle(env: &TestEnv, id: &str, native_prefix: &str) {
    wait_until("native id captured", || {
        session(env, id)["native_id"]
            .as_str()
            .is_some_and(|n| n.starts_with(native_prefix))
    });
    assert_eq!(status(env, id), "idle");

    // Working while nobody watches: running, then done (unread).
    let mut t = env.terminal(&["attach", id]);
    t.wait_for("> ");
    t.type_text("work 2\r");
    t.wait_for("working 1/2");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
    assert_eq!(status(env, id), "running");
    wait_status(env, id, "done");

    // A permission prompt: waiting for me, even after detaching.
    drive(env, id, &[("ask\r", "Allow? (y/n)")]);
    wait_status(env, id, "waiting");

    // Approving while attached: running again, finishing while watched -> idle.
    drive(env, id, &[("y\r", "Allow? (y/n) y\ndone\n> ")]);
    wait_status(env, id, "idle");
}

/// The M2 acceptance check: one Claude and one Codex session side by side, each with the
/// right status at the same time.
#[test]
fn claude_and_codex_side_by_side() {
    let env = TestEnv::with_fake_tools();
    let wd = env.workdir.path();
    let claude = new_detached(&env, wd, "claude", &[]);
    let codex = new_detached(&env, wd, "codex", &[]);
    for id in [&claude, &codex] {
        wait_until("native ids captured", || {
            session(&env, id)["native_id"].is_string()
        });
    }

    // Claude asks for permission while Codex works.
    drive(&env, &claude, &[("ask\r", "Allow? (y/n)")]);
    drive(&env, &codex, &[("work 2\r", "working 1/2")]);
    wait_status(&env, &claude, "waiting");
    assert_eq!(status(&env, &codex), "running");
    wait_status(&env, &codex, "done");
    assert_eq!(status(&env, &claude), "waiting");

    // Now the other way round.
    drive(&env, &codex, &[("ask\r", "Allow? (y/n)")]);
    drive(
        &env,
        &claude,
        &[("y\r", "done\n> "), ("work 2\r", "working 1/2")],
    );
    wait_status(&env, &codex, "waiting");
    // Claude finished its first turn while attached (seen), then started another.
    assert_eq!(status(&env, &claude), "running");
    wait_status(&env, &claude, "done");

    let ls = env.cmd(&["ls"]);
    let text = String::from_utf8_lossy(&ls.stdout);
    assert!(
        text.lines()
            .any(|l| l.contains("codex") && l.contains("waiting")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l.contains("claude") && l.contains("done")),
        "{text}"
    );
}

#[test]
fn codex_status_via_launch_time_hooks_without_touching_files() {
    let env = TestEnv::with_fake_tools();
    let wd = env.workdir.path();
    let id = new_detached(&env, wd, "codex", &[]);
    status_cycle(&env, &id, "fake-");
    // The hooks went in on the command line (with their trust hashes); nothing was
    // written to the project folder.
    let cmd = session(&env, &id)["command"].to_string();
    assert!(cmd.contains("hooks={SessionStart="), "{cmd}");
    assert!(cmd.contains("trusted_hash"), "{cmd}");
    assert!(files_in(wd).is_empty(), "{:?}", files_in(wd));
    exit_session(&env, &id);
}

#[test]
fn gemini_status_via_generated_system_defaults() {
    let env = TestEnv::with_fake_tools();
    let wd = env.workdir.path();
    let id = new_detached(&env, wd, "gemini", &[]);
    let run_dir = env.home.path().join("run").join(&id);
    assert!(run_dir.join("gemini-system-defaults.json").exists());
    status_cycle(&env, &id, "fake-");
    assert!(files_in(wd).is_empty(), "{:?}", files_in(wd));
    // The generated file is removed with the session.
    exit_session(&env, &id);
    wait_until("run dir removed", || !run_dir.exists());
}

#[test]
fn opencode_status_via_generated_plugin() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipping: node is needed to run the OpenCode plugin");
        return;
    }
    let env = TestEnv::with_fake_tools();
    let wd = env.workdir.path();
    let id = new_detached(&env, wd, "opencode", &[]);
    let run_dir = env.home.path().join("run").join(&id);
    assert!(run_dir.join("harness-opencode-plugin.js").exists());
    // The fake agent loads the real generated plugin in node and feeds it OpenCode
    // events (including a sub-agent session going idle, which must be ignored).
    drive(&env, &id, &[("hello\r", "echo: hello\n> ")]);
    status_cycle(&env, &id, "ses_");
    assert!(files_in(wd).is_empty(), "{:?}", files_in(wd));
    exit_session(&env, &id);
    wait_until("run dir removed", || !run_dir.exists());
}

#[test]
fn model_and_prompt_reach_each_cli_in_its_own_syntax() {
    let env = TestEnv::with_fake_tools();
    let wd = env.workdir.path();
    let cases = [
        ("claude", vec!["--model", "opus", "fix it"]),
        ("codex", vec!["-m", "gpt-5.5", "fix it"]),
        (
            "gemini",
            vec!["--model", "pro", "--prompt-interactive", "fix it"],
        ),
        (
            "opencode",
            vec!["--model", "anthropic/x", "--prompt", "fix it"],
        ),
    ];
    for (tool, expected) in cases {
        let model = expected[1];
        let id = new_detached(
            &env,
            wd,
            tool,
            &["--model", model, "--prompt", "fix it", "--", "--extra"],
        );
        let mut t = env.terminal(&["attach", &id]);
        t.wait_for("> ");
        if tool == "claude" {
            // Claude's prompt is its first message (the fake agent answers it first).
            t.wait_for("echo: fix it");
        }
        t.type_text("args\r");
        t.wait_for("arg: fix it");
        let screen = t.everything();
        let args: Vec<&str> = screen
            .lines()
            .filter_map(|l| l.trim_end().trim_start_matches("> ").strip_prefix("arg: "))
            .collect();
        // Codex gets its hooks first (`-c hooks=…`).
        let args: Vec<&str> = match tool {
            "codex" => args[2..].to_vec(),
            _ => args,
        };
        let mut want = expected[..2].to_vec();
        want.push("--extra");
        want.extend_from_slice(&expected[2..]);
        assert_eq!(args, want, "{tool}: {screen}");
        t.type_text("exit\r");
        assert!(t.wait_exit().success());
    }
}

#[test]
fn custom_tools_from_config_use_output_activity() {
    let env = TestEnv::new();
    let config = serde_json::json!({
        "tools": { "mytool": {
            "command": fakeagent_bin(),
            "args": ["--from-config"],
            "model_args": ["--use-model={model}"],
        }}
    });
    std::fs::write(env.home.path().join("config.json"), config.to_string()).unwrap();
    let wd = env.workdir.path();
    let id = new_detached(&env, wd, "mytool", &["--model", "m1"]);
    let command = session(&env, &id)["command"].as_array().unwrap().clone();
    assert_eq!(
        command[1..],
        [Value::from("--from-config"), Value::from("--use-model=m1")]
    );
    // No hooks: running while it prints, idle once it's quiet. Never done/waiting.
    drive(&env, &id, &[("work 4\r", "working 1/4")]);
    assert_eq!(status(&env, &id), "running");
    wait_status(&env, &id, "idle");

    // A prompt for a tool that can't take one is a clear error.
    let out = env.cmd(&["new", "mytool", "--detach", "--prompt", "hi"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("prompt_args"),
        "{out:?}"
    );
    // Unknown tools list what's available.
    let out = env.cmd(&["new", "nope", "--detach"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("claude, codex, gemini, opencode, shell, mytool"),
        "{err}"
    );
}
