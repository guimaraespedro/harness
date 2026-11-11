//! A tiny stand-in for an AI agent CLI, used only by tests.
//!
//! Prints a banner and a `> ` prompt, then reads lines:
//! - `work N`   pretend to work for N seconds (prints progress), then `done`
//! - `lines N`  print N numbered lines (`line 0001` …) to fill scrollback
//! - `ask [N]`  ask for permission (`Allow? (y/n)`), after N seconds (default 0); `y` then
//!   does the work and prints `done`
//! - `idle`     send Claude's "waiting for your input" idle notification
//! - `exit [C]` exit with code C (default 0)
//! - `keyboard` switch on the extended keyboard modes Claude Code uses (kitty protocol
//!   flags 5, modifyOtherKeys 2, focus reporting)
//! - `args`     print the command-line arguments it was started with, one per line
//! - anything else is echoed back as `echo: <text>`
//!
//! It fires the same hooks, through the same channel, as the CLI it imitates. Which one is
//! decided the way the real CLIs would see their hooks:
//! - **Gemini CLI**: `GEMINI_CLI_SYSTEM_DEFAULTS_PATH` is set → hooks from that file
//!   (`SessionStart`, `BeforeAgent`, `Notification`/`ToolPermission`, `AfterTool`,
//!   `AfterAgent`), JSON on stdin. Resume: `--resume <id>`.
//! - **OpenCode**: `OPENCODE_CONFIG_CONTENT` is set → each plugin listed there is loaded
//!   with `node` and sent OpenCode events (`session.status`, `permission.asked`, …).
//!   Resume: `--session <id>`.
//! - **Codex**: a `-c hooks={…}` argument → those hooks (`SessionStart`,
//!   `UserPromptSubmit`, `PermissionRequest`, `PostToolUse`, `Stop`), JSON on stdin; hooks
//!   without a matching `hooks.state` trusted hash are ignored, like Codex's "continue
//!   without trusting". Resume: `resume <id>`.
//! - **Claude Code** otherwise: hooks from `.claude/settings.local.json` in the working
//!   folder (`SessionStart`, `UserPromptSubmit`, `Notification`, `PostToolUse`, `Stop`).
//!   Resume: `--resume <id>`.

use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Moments in a conversation that CLIs report through hooks.
#[derive(Clone, Copy)]
enum Moment {
    Start,
    Prompt,
    Ask,
    Approved,
    TurnEnd,
    IdleReminder,
}

enum Flavor {
    Claude(Value),
    Codex(Value),
    Gemini(Value),
    OpenCode(Vec<String>),
}

struct Hooks {
    flavor: Flavor,
    session_id: String,
    cwd: String,
    /// The line being answered (sent as the prompt in prompt-submit hooks).
    prompt: std::cell::RefCell<String>,
}

fn read_json(path: &str) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
}

/// Codex: the `hooks` table from `-c hooks={…}`, keeping only trusted handlers.
fn codex_hooks(args: &[String]) -> Option<Value> {
    let raw = args
        .windows(2)
        .find(|w| w[0] == "-c" && w[1].starts_with("hooks="))
        .map(|w| w[1].clone())?;
    let table: toml::Table = toml::from_str(&raw).ok()?;
    let hooks = serde_json::to_value(table.get("hooks")?).ok()?;
    let state = hooks.get("state").cloned().unwrap_or(Value::Null);
    let mut trusted = serde_json::Map::new();
    for (event, groups) in hooks.as_object()? {
        if event == "state" {
            continue;
        }
        let label = codex_label(event);
        let key = format!("/<session-flags>/config.toml:{label}:0:0");
        // The real check compares hashes; the adapter's hashing is tested separately.
        if state[&key]["trusted_hash"]
            .as_str()
            .is_some_and(|h| h.starts_with("sha256:"))
        {
            trusted.insert(event.clone(), groups.clone());
        }
    }
    Some(json!({ "hooks": trusted }))
}

fn codex_label(event: &str) -> String {
    let mut out = String::new();
    for (i, c) in event.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

impl Hooks {
    fn load(args: &[String]) -> (Self, Option<String>) {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (flavor, resume) = if let Some(path) = env("GEMINI_CLI_SYSTEM_DEFAULTS_PATH") {
            (
                Flavor::Gemini(read_json(&path)),
                arg_after(args, "--resume"),
            )
        } else if let Some(content) = env("OPENCODE_CONFIG_CONTENT") {
            let cfg: Value = serde_json::from_str(&content).unwrap_or(Value::Null);
            let plugins = cfg["plugin"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str())
                .filter(|p| p.starts_with("file://"))
                .map(String::from)
                .collect();
            (Flavor::OpenCode(plugins), arg_after(args, "--session"))
        } else if let Some(hooks) = codex_hooks(args) {
            let resume = (args.first().map(String::as_str) == Some("resume"))
                .then(|| args.last())
                .flatten();
            (Flavor::Codex(hooks), resume)
        } else {
            (
                Flavor::Claude(read_json(".claude/settings.local.json")),
                arg_after(args, "--resume"),
            )
        };
        let resume = resume.cloned();
        let session_id = resume.clone().unwrap_or_else(|| match flavor {
            Flavor::OpenCode(_) => format!("ses_fake{}", std::process::id()),
            _ => format!("fake-{}", std::process::id()),
        });
        (
            Self {
                flavor,
                session_id,
                cwd,
                prompt: Default::default(),
            },
            resume,
        )
    }

    fn fire(&self, moment: Moment) {
        use Moment::*;
        let prompt = self.prompt.borrow().clone();
        match &self.flavor {
            Flavor::Claude(settings) => {
                let (event, extra) = match moment {
                    Start => ("SessionStart", json!({ "source": "startup" })),
                    Prompt => ("UserPromptSubmit", json!({ "prompt": prompt })),
                    Ask => (
                        "Notification",
                        json!({
                            "message": "Claude needs your permission to use Bash",
                            "notification_type": "permission_prompt",
                        }),
                    ),
                    Approved => ("PostToolUse", json!({ "tool_name": "Bash" })),
                    TurnEnd => ("Stop", json!({ "stop_hook_active": false })),
                    IdleReminder => (
                        "Notification",
                        json!({
                            "message": "Claude is waiting for your input",
                            "notification_type": "idle_prompt",
                        }),
                    ),
                };
                self.run_command_hooks(settings, event, extra);
            }
            Flavor::Codex(settings) => {
                let (event, extra) = match moment {
                    Start => ("SessionStart", json!({ "source": "startup" })),
                    Prompt => (
                        "UserPromptSubmit",
                        json!({ "prompt": prompt, "turn_id": "1" }),
                    ),
                    Ask => (
                        "PermissionRequest",
                        json!({ "tool_name": "Bash", "tool_input": { "command": "rm -rf build" } }),
                    ),
                    Approved => ("PostToolUse", json!({ "tool_name": "Bash" })),
                    TurnEnd => ("Stop", json!({ "stop_hook_active": false })),
                    IdleReminder => return,
                };
                self.run_command_hooks(settings, event, extra);
            }
            Flavor::Gemini(settings) => {
                let (event, extra) = match moment {
                    Start => ("SessionStart", json!({ "source": "startup" })),
                    Prompt => ("BeforeAgent", json!({ "prompt": prompt })),
                    Ask => (
                        "Notification",
                        json!({ "notification_type": "ToolPermission", "message": "Allow?", "details": {} }),
                    ),
                    Approved => ("AfterTool", json!({ "tool_name": "run_shell_command" })),
                    TurnEnd => (
                        "AfterAgent",
                        json!({ "prompt": "x", "prompt_response": "ok" }),
                    ),
                    IdleReminder => return,
                };
                self.run_command_hooks(settings, event, extra);
            }
            Flavor::OpenCode(plugins) => {
                let sid = &self.session_id;
                let events = match moment {
                    Start => vec![
                        json!({"type": "session.created", "properties": {"info": {"id": sid}}}),
                    ],
                    Prompt => vec![
                        json!({"type": "session.status", "properties": {"sessionID": sid, "status": {"type": "busy"}}}),
                        // A sub-agent session finishing must not mark the session done.
                        json!({"type": "session.created", "properties": {"info": {"id": "ses_child", "parentID": sid}}}),
                        json!({"type": "session.status", "properties": {"sessionID": "ses_child", "status": {"type": "busy"}}}),
                        json!({"type": "session.status", "properties": {"sessionID": "ses_child", "status": {"type": "idle"}}}),
                    ],
                    Ask => vec![
                        json!({"type": "permission.asked", "properties": {"id": "per_1", "sessionID": sid, "permission": "bash", "patterns": [], "metadata": {}, "always": []}}),
                    ],
                    Approved => vec![
                        json!({"type": "permission.replied", "properties": {"sessionID": sid, "requestID": "per_1", "reply": "once"}}),
                    ],
                    TurnEnd => vec![
                        json!({"type": "session.status", "properties": {"sessionID": sid, "status": {"type": "idle"}}}),
                        json!({"type": "session.idle", "properties": {"sessionID": sid}}),
                    ],
                    IdleReminder => return,
                };
                for plugin in plugins {
                    run_opencode_plugin(plugin, &events);
                }
            }
        }
    }

    /// Run every command hook registered for `event`, waiting for each (as the CLIs do).
    fn run_command_hooks(&self, settings: &Value, event: &str, extra: Value) {
        let Some(groups) = settings["hooks"][event].as_array() else {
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

/// Load an OpenCode plugin module in `node` and pass it `events` (in order), the way
/// OpenCode calls a plugin's `event` hook. Waits until the plugin's work is finished.
fn run_opencode_plugin(url: &str, events: &[Value]) {
    let script = format!(
        r#"const mod = await import({url});
for (const init of Object.values(mod)) {{
  const hooks = await init({{ directory: process.cwd(), worktree: process.cwd() }});
  for (const event of {events}) await hooks.event?.({{ event }});
}}"#,
        url = Value::String(url.into()),
        events = Value::from(events.to_vec()),
    );
    let _ = Command::new("node")
        .args(["--input-type=module", "-e", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (hooks, resume) = Hooks::load(&args);

    let mut out = std::io::stdout();
    match &resume {
        Some(id) => println!("fakeagent resumed {id}"),
        None => println!("fakeagent ready"),
    }
    hooks.fire(Moment::Start);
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
                hooks.fire(Moment::Approved);
                println!("done");
            } else {
                println!("denied");
            }
            hooks.fire(Moment::TurnEnd);
            let _ = write!(out, "> ");
            let _ = out.flush();
            continue;
        }
        let mut parts = line.split_whitespace();
        let cmd = parts.next();
        if cmd.is_some() && cmd != Some("exit") {
            *hooks.prompt.borrow_mut() = line.to_string();
            hooks.fire(Moment::Prompt);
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
            (Some("ask"), n) => {
                let secs: u64 = n.and_then(|n| n.parse().ok()).unwrap_or(0);
                std::thread::sleep(Duration::from_secs(secs));
                println!("Bash(rm -rf build)");
                hooks.fire(Moment::Ask);
                let _ = write!(out, "Allow? (y/n) ");
                let _ = out.flush();
                asking = true;
                continue;
            }
            (Some("idle"), _) => {
                hooks.fire(Moment::IdleReminder);
                println!("idle notified");
            }
            (Some("keyboard"), _) => {
                print!("\x1b[>5u\x1b[>4;2m\x1b[?1004h");
                println!("keyboard modes on");
            }
            (Some("args"), _) => {
                for a in &args {
                    println!("arg: {a}");
                }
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
            hooks.fire(Moment::TurnEnd);
        }
        let _ = write!(out, "> ");
        let _ = out.flush();
    }
}
