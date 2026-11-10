//! A tiny stand-in for an AI agent CLI, used only by tests.
//!
//! Prints a banner and a `> ` prompt, then reads lines:
//! - `work N`   pretend to work for N seconds (prints progress), then `done`
//! - `lines N`  print N numbered lines (`line 0001` …) to fill scrollback
//! - `ask`      ask for permission (`Allow? (y/n)`); `y` then does the work and prints `done`
//! - `idle`     send Claude's "waiting for your input" idle notification
//! - `exit [C]` exit with code C (default 0)
//! - `keyboard` switch on the extended keyboard modes Claude Code uses (kitty protocol
//!   flags 5, modifyOtherKeys 2, focus reporting)
//! - anything else is echoed back as `echo: <text>`
//!
//! Flags: `--resume <id>` prints `resumed <id>` instead of a fresh banner.
//!
//! Hooks: like Claude Code, if `.claude/settings.local.json` exists in the working folder,
//! its hook commands run (via `sh -c`, hook JSON on stdin) for `SessionStart`,
//! `UserPromptSubmit`, `Notification`, `PostToolUse` and `Stop`.

use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

struct Hooks {
    settings: Value,
    session_id: String,
    cwd: String,
}

impl Hooks {
    fn load(session_id: String) -> Self {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let settings = std::fs::read_to_string(".claude/settings.local.json")
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        Self {
            settings,
            session_id,
            cwd,
        }
    }

    /// Run every command hook registered for `event`, waiting for each (as Claude does).
    fn fire(&self, event: &str, extra: Value) {
        let Some(groups) = self.settings["hooks"][event].as_array() else {
            return;
        };
        let mut payload = json!({
            "session_id": self.session_id,
            "transcript_path": "",
            "cwd": self.cwd,
            "hook_event_name": event,
        });
        if let (Some(p), Some(e)) = (payload.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        let payload = payload.to_string();
        for group in groups {
            let matcher = group["matcher"].as_str().unwrap_or("");
            if !matches!(matcher, "" | "*" | "Bash") {
                continue;
            }
            for hook in group["hooks"].as_array().into_iter().flatten() {
                let Some(cmd) = hook["command"].as_str() else {
                    continue;
                };
                let child = Command::new("sh")
                    .args(["-c", cmd])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                if let Ok(mut child) = child {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(payload.as_bytes());
                    }
                    let _ = child.wait();
                }
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let resume = args
        .iter()
        .position(|a| a == "--resume")
        .and_then(|i| args.get(i + 1).cloned());

    let session_id = resume
        .clone()
        .unwrap_or_else(|| format!("fake-{}", std::process::id()));
    let hooks = Hooks::load(session_id);

    let mut out = std::io::stdout();
    match &resume {
        Some(id) => println!("fakeagent resumed {id}"),
        None => println!("fakeagent ready"),
    }
    hooks.fire(
        "SessionStart",
        json!({ "source": if resume.is_some() { "resume" } else { "startup" } }),
    );
    let _ = write!(out, "> ");
    let _ = out.flush();

    let mut asking = false;
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if asking {
            asking = false;
            if line == "y" {
                hooks.fire("PostToolUse", json!({ "tool_name": "Bash" }));
                println!("done");
            } else {
                println!("denied");
            }
            hooks.fire("Stop", json!({ "stop_hook_active": false }));
            let _ = write!(out, "> ");
            let _ = out.flush();
            continue;
        }
        let mut parts = line.split_whitespace();
        let cmd = parts.next();
        if cmd.is_some() && cmd != Some("exit") {
            hooks.fire("UserPromptSubmit", json!({ "prompt": line }));
        }
        match (cmd, parts.next()) {
            (Some("exit"), code) => {
                let code = code.and_then(|c| c.parse().ok()).unwrap_or(0);
                println!("bye");
                std::process::exit(code);
            }
            (Some("work"), n) => {
                let secs: u64 = n.and_then(|n| n.parse().ok()).unwrap_or(1);
                for i in 1..=secs {
                    println!("working {i}/{secs}");
                    std::thread::sleep(Duration::from_secs(1));
                }
                println!("done");
            }
            (Some("ask"), _) => {
                println!("Bash(rm -rf build)");
                hooks.fire(
                    "Notification",
                    json!({
                        "message": "Claude needs your permission to use Bash",
                        "notification_type": "permission_prompt",
                    }),
                );
                let _ = write!(out, "Allow? (y/n) ");
                let _ = out.flush();
                asking = true;
                continue;
            }
            (Some("idle"), _) => {
                hooks.fire(
                    "Notification",
                    json!({
                        "message": "Claude is waiting for your input",
                        "notification_type": "idle_prompt",
                    }),
                );
                println!("idle notified");
            }
            (Some("keyboard"), _) => {
                print!("\x1b[>5u\x1b[>4;2m\x1b[?1004h");
                println!("keyboard modes on");
            }
            (Some("lines"), n) => {
                let count: u32 = n.and_then(|n| n.parse().ok()).unwrap_or(10);
                for i in 1..=count {
                    println!("line {i:04}");
                }
            }
            _ => println!("echo: {line}"),
        }
        if cmd.is_some() {
            hooks.fire("Stop", json!({ "stop_hook_active": false }));
        }
        let _ = write!(out, "> ");
        let _ = out.flush();
    }
}
