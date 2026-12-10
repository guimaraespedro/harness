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
//! - `kitty N`  push kitty keyboard flags N; `mok N` set xterm modifyOtherKeys to N;
//!   `plain` turn all of those off again
//! - `mouse`    turn on mouse reporting (button events + motion, SGR encoding)
//! - `keys`     raw mode: print every chunk of input it receives, escaped
//!   (`key: \x1b[A`), until a lone `.`
//! - `size`     print the terminal size (`size: COLSxROWS`)
//! - `colors`   print coloured text and wide characters
//! - `cpr`      ask the terminal where the cursor is (`ESC [ 6 n`) and print the answer
//! - `args`     print the command-line arguments it was started with, one per line
//! - anything else is echoed back as `echo: <text>`
//!
//! As Claude Code (only), a prompt given as the last argument (`fakeagent [--model M] "work 2"`)
//! is handled as the first line typed. As Claude Code with `$CLAUDE_CONFIG_DIR` set, it also
//! saves the conversation where Claude does (`projects/<folder>/<session id>.jsonl`).
//!
//! **Headless** (`-p` / `--print` among the arguments, like `claude -p`): reads stdin to the
//! end and prints a summary of it in harness's summary format (`Asked:`, `Did:`, `Now:`,
//! `Needs you:`), then exits. Input containing `summary-fail` makes it fail (exit 3).
//! Input starting with `Pull request:` (a PR review, M12) gets a review in harness's review
//! format instead: a `[bug]` finding for every added line containing `BUG` (with its file
//! and line), `Verdict: has issues` if there are any, else `looks good`; `What it does`
//! names the changed files and the commit checked out in its folder. Input containing
//! `review-fail` makes it fail (exit 3).
//! `$FAKEAGENT_HEADLESS_LOG`: a file it appends one line to per run.
//! `$FAKEAGENT_HEADLESS_ARGS`: a file it appends `{"cwd": …, "args": […]}` to per run.
//! `$FAKEAGENT_HEADLESS_MS`: how long it "thinks" first (default 300).
//!
//! **Chat** (`--input-format stream-json`, like Claude Code run by an SDK): see `chat.rs`.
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
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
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
    /// Claude only: where the conversation is saved (`$CLAUDE_CONFIG_DIR` set).
    transcript: Option<PathBuf>,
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
        let transcript = match (&flavor, env("CLAUDE_CONFIG_DIR")) {
            (Flavor::Claude(_), Some(dir)) => {
                let folder: String = cwd
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect();
                Some(
                    PathBuf::from(dir)
                        .join("projects")
                        .join(folder)
                        .join(format!("{session_id}.jsonl")),
                )
            }
            _ => None,
        };
        (
            Self {
                flavor,
                session_id,
                cwd,
                prompt: Default::default(),
                transcript,
            },
            resume,
        )
    }

    /// Save a message to the conversation file, the way Claude Code does.
    fn record(&self, role: &str, text: &str) {
        let Some(path) = &self.transcript else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let message = match role {
            "user" => json!({ "role": "user", "content": text }),
            _ => json!({ "role": "assistant", "content": [{ "type": "text", "text": text }] }),
        };
        let line = json!({ "type": role, "sessionId": self.session_id, "message": message });
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{line}");
        }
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

/// Printable ASCII as is, everything else as `\xNN`.
fn escaped(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x20..=0x7e if b != b'\\' => (b as char).to_string(),
            _ => format!("\\x{b:02x}"),
        })
        .collect()
}

/// The terminal in raw mode while this lives.
struct Raw(Option<libc::termios>);

impl Raw {
    fn enter() -> Self {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return Raw(None);
            }
            let saved = t;
            libc::cfmakeraw(&mut t);
            // Keep output post-processing so `\n` still returns the carriage.
            t.c_oflag |= libc::OPOST;
            libc::tcsetattr(0, libc::TCSANOW, &t);
            Raw(Some(saved))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, t) };
        }
    }
}

/// Read what's available on stdin within `ms` milliseconds.
fn read_some(ms: i32) -> Option<Vec<u8>> {
    let mut pfd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    if unsafe { libc::poll(&mut pfd, 1, ms) } <= 0 {
        return None;
    }
    let mut buf = [0u8; 4096];
    let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
    (n > 0).then(|| buf[..n as usize].to_vec())
}

fn report_keys(out: &mut std::io::Stdout) {
    let _raw = Raw::enter();
    println!("keys> (a lone . ends)");
    let _ = out.flush();
    while let Some(chunk) = read_some(-1) {
        if chunk == b"." {
            break;
        }
        println!("key: {}", escaped(&chunk));
        let _ = out.flush();
    }
    drop(_raw);
    println!("keys done");
}

fn cursor_report(out: &mut std::io::Stdout) {
    let raw = Raw::enter();
    let _ = write!(out, "\x1b[6n");
    let _ = out.flush();
    let mut reply = Vec::new();
    while !reply.ends_with(b"R") {
        match read_some(3000) {
            Some(c) => reply.extend(c),
            None => break,
        }
    }
    drop(raw);
    if reply.is_empty() {
        println!("cpr: no answer");
    } else {
        println!("cpr: {}", escaped(&reply));
    }
}

/// Claude Code's positional first prompt: the last argument, unless it's a flag or a
/// flag's value.
fn first_prompt(args: &[String], resumed: bool) -> Option<String> {
    let last = args.last()?;
    let before = args.len().checked_sub(2).map(|i| args[i].as_str());
    let takes_value = |f: &str| matches!(f, "--model" | "--resume" | "--session" | "-c");
    let codex_resume = args.first().map(String::as_str) == Some("resume");
    if resumed || codex_resume || last.starts_with('-') || before.is_some_and(takes_value) {
        return None;
    }
    Some(last.clone())
}

/// `-p`: summarize stdin like `claude -p` would, in harness's summary format.
fn headless() {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    if let Ok(log) = std::env::var("FAKEAGENT_HEADLESS_LOG") {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
        {
            let _ = writeln!(f, "{}", input.lines().next().unwrap_or(""));
        }
    }
    let ms = std::env::var("FAKEAGENT_HEADLESS_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    if let Ok(log) = std::env::var("FAKEAGENT_HEADLESS_ARGS") {
        let cwd = std::env::current_dir().unwrap_or_default();
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
        {
            let _ = writeln!(f, "{}", json!({ "cwd": cwd, "args": args }));
        }
    }
    std::thread::sleep(Duration::from_millis(ms));
    if input.starts_with("Pull request:") {
        review(&input);
        return;
    }
    if input.contains("summary-fail") {
        eprintln!("fakeagent: failed on purpose");
        std::process::exit(3);
    }
    let (history, screen) = input
        .split_once("--- Its screen right now ---")
        .unwrap_or((input.as_str(), ""));
    let status = input
        .lines()
        .find_map(|l| l.strip_prefix("Status: "))
        .unwrap_or("unknown");
    let from = if history.contains("--- Its conversation") {
        "its conversation"
    } else {
        "its terminal"
    };
    // The first prompt: `User: …` in a conversation, `> …` / `$ …` on a terminal.
    let asked = history
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            l.strip_prefix("User: ")
                .or_else(|| l.strip_prefix("> "))
                .or_else(|| l.split_once("$ ").map(|(_, r)| r))
        })
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("nothing yet");
    let last = screen
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("");
    let lines = history.lines().filter(|l| !l.trim().is_empty()).count();
    let needs = if status.starts_with("waiting") {
        format!("yes, answer its question: {last}")
    } else {
        "no".to_string()
    };
    if input.starts_with("Terminal:") {
        println!("Ran: {asked}");
        println!("Result: read {from} ({lines} lines)");
    } else {
        println!("Asked: {asked}");
        println!("Did: read {from} ({lines} lines)");
    }
    println!("Now: {status}; the screen ends with \"{last}\"");
    println!("Needs you: {needs}");
}

/// A PR review of the diff on stdin, in harness's review format.
fn review(input: &str) {
    if input.contains("review-fail") {
        eprintln!("fakeagent: review failed on purpose");
        std::process::exit(3);
    }
    let files: Vec<&str> = input
        .split_once("--- Files changed ---")
        .map(|(_, rest)| rest)
        .unwrap_or("")
        .lines()
        .take_while(|l| !l.starts_with("--- Diff ---"))
        .filter_map(|l| l.split_once(" | ").map(|(f, _)| f.trim()))
        .collect();
    // `+` lines with BUG in them, with their place in the new file.
    let mut bugs = Vec::new();
    let (mut file, mut line) = (String::new(), 0u32);
    let diff = input
        .split_once("--- Diff ---")
        .map(|(_, d)| d)
        .unwrap_or("");
    for l in diff.lines() {
        if let Some(f) = l.strip_prefix("+++ b/") {
            file = f.to_string();
        } else if let Some(h) = l.strip_prefix("@@ ") {
            // @@ -a,b +c,d @@
            line = h
                .split_whitespace()
                .find_map(|p| p.strip_prefix('+'))
                .and_then(|p| p.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
        } else if l.starts_with("+++") || l.starts_with("---") {
        } else if let Some(added) = l.strip_prefix('+') {
            if added.contains("BUG") {
                bugs.push(format!(
                    "- [bug] {file}:{line} — adds a BUG marker. It would ship broken. Remove it."
                ));
            }
            line += 1;
        } else if !l.starts_with('-') {
            line += 1;
        }
    }
    let head = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!(
        "Verdict: {}",
        if bugs.is_empty() {
            "looks good"
        } else {
            "has issues"
        }
    );
    println!(
        "What it does: Changes {} file(s): {}. Checked out at {head}.",
        files.len(),
        files.join(", ")
    );
    if bugs.is_empty() {
        println!("Findings: none");
    } else {
        println!("Findings:");
        for b in bugs {
            println!("{b}");
        }
    }
}

mod chat;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .windows(2)
        .any(|w| w[0] == "--input-format" && w[1] == "stream-json")
    {
        chat::run(&args);
        return;
    }
    if args.iter().any(|a| a == "-p" || a == "--print") {
        headless();
        return;
    }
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
    let claude = matches!(hooks.flavor, Flavor::Claude(_));
    let first = first_prompt(&args, resume.is_some() || !claude).map(|p| {
        println!("{p}");
        Ok(p)
    });
    for line in first.into_iter().chain(stdin.lock().lines()) {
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
            hooks.record("user", line);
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
            (Some("kitty"), n) => {
                let n = n.unwrap_or("1");
                print!("\x1b[>{n}u");
                println!("kitty {n} on");
            }
            (Some("mok"), n) => {
                let n = n.unwrap_or("2");
                print!("\x1b[>4;{n}m");
                println!("modifyOtherKeys {n} on");
            }
            (Some("plain"), _) => {
                print!("\x1b[<99u\x1b[>4;0m\x1b[?1004l\x1b[?1002l\x1b[?1006l");
                println!("keyboard plain");
            }
            (Some("mouse"), _) => {
                print!("\x1b[?1002h\x1b[?1006h");
                println!("mouse on");
            }
            (Some("keys"), _) => report_keys(&mut out),
            (Some("size"), _) => {
                let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
                unsafe { libc::ioctl(0, libc::TIOCGWINSZ, &mut ws) };
                println!("size: {}x{}", ws.ws_col, ws.ws_row);
            }
            (Some("colors"), _) => {
                println!(
                    "\x1b[31mred\x1b[0m \x1b[1;32mbold green\x1b[0m 漢字 \x1b[44mblue bg\x1b[0m end"
                );
            }
            (Some("cpr"), _) => cursor_report(&mut out),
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
            hooks.record("assistant", &format!("Handled `{line}`."));
            hooks.fire(Moment::TurnEnd);
        }
        let _ = write!(out, "> ");
        let _ = out.flush();
    }
}
