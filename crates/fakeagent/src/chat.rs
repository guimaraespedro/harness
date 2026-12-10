//! The fake agent as a Claude Code chat (M13): `-p --input-format stream-json
//! --output-format stream-json`. Speaks the same JSON lines as Claude Code (see
//! `harness-adapters/src/claude_chat.rs`).
//!
//! Each user message is a list of steps separated by `; `:
//! - `edit <file>`  write `changed` into `<file>` in its folder (asks first unless the
//!   permission mode is `acceptEdits` or `auto`)
//! - `run <cmd>`    "run" a command (asks first; in `auto` mode only `rm …`); its output is
//!   `ran: <cmd>`
//! - `read`         read two files and search for a word (no asking)
//! - `ask`          ask a multiple-choice question (`Which color?`: Red / Blue)
//! - `plan`         present a plan to approve
//! - `work N`       write a word every 100 ms for N seconds (stopped by an interrupt)
//! - `exit C`       exit right away with code C, after printing `boom` on stderr
//! - anything else  answered with `echo: <text>`, written in two pieces
//!
//! `$FAKEAGENT_CHAT_LOG`: a file it appends its arguments (first) and every line it reads
//! to.

use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Chat {
    session_id: String,
    model: String,
    mode: String,
    started: bool,
    turns: u64,
    next_tool: u64,
    next_req: u64,
    rx: mpsc::Receiver<Value>,
    /// User messages that arrived while a turn was running.
    pending: Vec<Value>,
}

fn out(v: Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

/// The text of a user message's content (a string, or text blocks; images are counted).
fn message_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|p| match p["type"].as_str() {
                Some("text") => p["text"].as_str().unwrap_or("").to_string(),
                Some("image") => "[image]".into(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

enum Waited {
    Answer(Value),
    Interrupted,
    Gone,
}

impl Chat {
    /// Handle a control request from harness (not a user message). Returns true for an
    /// interrupt.
    fn control(&mut self, m: &Value) -> bool {
        let id = m["request_id"].clone();
        let req = &m["request"];
        let ok = |response: Value| {
            out(json!({"type": "control_response",
                "response": {"subtype": "success", "request_id": id, "response": response}}))
        };
        match req["subtype"].as_str() {
            Some("initialize") => ok(json!({
                "commands": [
                    {"name": "compact", "description": "Compact the conversation", "argumentHint": ""},
                    {"name": "config", "description": "Settings", "argumentHint": ""},
                    {"name": "fake-skill", "description": "A skill (user)", "argumentHint": "<what>"},
                ],
                "models": [
                    {"value": "default", "displayName": "Default", "description": "the usual"},
                    {"value": "opus", "displayName": "Opus", "description": "big"},
                    {"value": "haiku", "displayName": "Haiku", "description": "small"},
                ],
                "current_permission_mode": self.mode,
            })),
            Some("set_permission_mode") => {
                self.mode = req["mode"].as_str().unwrap_or("default").to_string();
                ok(json!({"mode": self.mode}));
                out(json!({"type": "system", "subtype": "status", "permissionMode": self.mode}));
            }
            Some("set_model") => {
                self.model = req["model"].as_str().unwrap_or("default").to_string();
                ok(json!({}));
            }
            Some("interrupt") => {
                ok(json!({}));
                return true;
            }
            _ => ok(json!({})),
        }
        false
    }

    fn next_line(&mut self, timeout: Duration) -> Option<Result<Value, ()>> {
        match self.rx.recv_timeout(timeout) {
            Ok(v) => Some(Ok(v)),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Err(())),
        }
    }

    /// Wait for the answer to control request `req` (handling anything else meanwhile).
    fn wait_answer(&mut self, req: &str) -> Waited {
        loop {
            match self.next_line(Duration::from_secs(3600)) {
                None => continue,
                Some(Err(())) => return Waited::Gone,
                Some(Ok(m)) => match m["type"].as_str() {
                    Some("control_response") if m["response"]["request_id"] == req => {
                        return Waited::Answer(m["response"]["response"].clone())
                    }
                    Some("control_request") => {
                        if self.control(&m) {
                            out(json!({"type": "control_cancel_request", "request_id": req}));
                            return Waited::Interrupted;
                        }
                    }
                    Some("user") => self.pending.push(m),
                    _ => {}
                },
            }
        }
    }

    /// Sleep `d`, handling control requests; true if interrupted.
    fn pause(&mut self, d: Duration) -> Result<bool, ()> {
        let until = Instant::now() + d;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            match self.next_line(left) {
                None => return Ok(false),
                Some(Err(())) => return Err(()),
                Some(Ok(m)) => match m["type"].as_str() {
                    Some("control_request") => {
                        if self.control(&m) {
                            return Ok(true);
                        }
                    }
                    Some("user") => self.pending.push(m),
                    _ => {}
                },
            }
        }
    }

    fn msg_id(&self) -> String {
        format!("msg_{}_{}", self.turns, self.next_tool)
    }

    fn usage(&self) -> Value {
        json!({"input_tokens": 10, "cache_creation_input_tokens": 1000 * self.turns,
            "cache_read_input_tokens": 0, "output_tokens": 20})
    }

    fn text(&mut self, text: &str) {
        self.next_tool += 1;
        let id = self.msg_id();
        out(json!({"type": "stream_event", "parent_tool_use_id": null,
            "event": {"type": "message_start", "message": {"id": id}}}));
        let half = text.len() / 2;
        let half = (half..=text.len())
            .find(|i| text.is_char_boundary(*i))
            .unwrap_or(text.len());
        for piece in [&text[..half], &text[half..]] {
            out(
                json!({"type": "stream_event", "parent_tool_use_id": null, "api_message_id": id,
                "event": {"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": piece}}}),
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        out(
            json!({"type": "assistant", "parent_tool_use_id": null, "session_id": self.session_id,
            "message": {"id": id, "role": "assistant", "content": [{"type": "text", "text": text}],
                "usage": self.usage()}}),
        );
    }

    fn tool_use(&mut self, name: &str, input: Value) -> String {
        self.next_tool += 1;
        let tid = format!("toolu_{}_{}", self.turns, self.next_tool);
        let id = self.msg_id();
        out(
            json!({"type": "assistant", "parent_tool_use_id": null, "session_id": self.session_id,
            "message": {"id": id, "role": "assistant",
                "content": [{"type": "tool_use", "id": tid, "name": name, "input": input}],
                "usage": self.usage()}}),
        );
        tid
    }

    fn tool_result(&self, tid: &str, content: &str, error: bool) {
        out(
            json!({"type": "user", "parent_tool_use_id": null, "session_id": self.session_id,
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid,
                "content": content, "is_error": error}]}}),
        );
    }

    /// Ask harness for permission; `Ok(Some(answer))` if allowed (`None`: denied).
    fn permission(&mut self, tid: &str, name: &str, input: &Value) -> Result<Option<Value>, ()> {
        self.next_req += 1;
        let req = format!("req-{}", self.next_req);
        out(
            json!({"type": "control_request", "request_id": req, "request": {
            "subtype": "can_use_tool", "tool_name": name, "input": input, "tool_use_id": tid,
            "permission_suggestions": if name == "Bash" {
                json!([{"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": input["command"]}],
                    "behavior": "allow", "destination": "localSettings"}])
            } else { json!([]) }}}),
        );
        match self.wait_answer(&req) {
            Waited::Answer(a) if a["behavior"] == "allow" => Ok(Some(a)),
            Waited::Answer(_) => Ok(None),
            Waited::Interrupted => Err(()),
            Waited::Gone => std::process::exit(0),
        }
    }

    /// One step of a turn. `Err` = interrupted.
    fn step(&mut self, step: &str) -> Result<(), ()> {
        let mut words = step.split_whitespace();
        let cwd = std::env::current_dir().unwrap_or_default();
        match (words.next(), words.next()) {
            (Some("edit"), Some(file)) => {
                let path = cwd.join(file);
                let old = std::fs::read_to_string(&path).unwrap_or_default();
                let input = json!({"file_path": path.to_string_lossy(), "old_string": old, "new_string": "changed\n"});
                let tid = self.tool_use("Edit", input.clone());
                let allowed = if self.mode == "acceptEdits" || self.mode == "auto" {
                    Some(json!({}))
                } else {
                    self.permission(&tid, "Edit", &input)?
                };
                match allowed {
                    Some(_) => {
                        let _ = std::fs::write(&path, "changed\n");
                        self.tool_result(
                            &tid,
                            &format!("The file {file} has been updated."),
                            false,
                        );
                    }
                    None => self.tool_result(&tid, "The user doesn't want to proceed.", true),
                }
            }
            (Some("run"), Some(_)) => {
                let cmd = step["run ".len()..].trim().to_string();
                let input = json!({"command": cmd, "description": "Run it"});
                let tid = self.tool_use("Bash", input.clone());
                // Auto mode: only what looks risky (here: `rm`) is asked about.
                let safe = self.mode == "auto" && !cmd.starts_with("rm");
                let allowed = if safe {
                    Some(json!({}))
                } else {
                    self.permission(&tid, "Bash", &input)?
                };
                match allowed {
                    Some(_) => self.tool_result(&tid, &format!("ran: {cmd}"), false),
                    None => self.tool_result(&tid, "The user doesn't want to proceed.", true),
                }
            }
            (Some("read"), _) => {
                for f in ["src/a.rs", "src/b.rs"] {
                    let tid =
                        self.tool_use("Read", json!({"file_path": cwd.join(f).to_string_lossy()}));
                    self.tool_result(&tid, "fn main() {}", false);
                }
                let tid = self.tool_use("Grep", json!({"pattern": "expired"}));
                self.tool_result(&tid, "src/a.rs:3", false);
            }
            (Some("ask"), _) => {
                let input = json!({"questions": [{"question": "Which color?", "header": "Color",
                    "multiSelect": false, "options": [{"label": "Red", "description": "warm"},
                    {"label": "Blue", "description": "cool"}]}]});
                let tid = self.tool_use("AskUserQuestion", input.clone());
                match self.permission(&tid, "AskUserQuestion", &input)? {
                    Some(a) => {
                        let chosen = a["updatedInput"]["answers"]["Which color?"]
                            .as_str()
                            .unwrap_or("nothing")
                            .to_string();
                        self.tool_result(&tid, &format!("The user answered: {chosen}"), false);
                        self.text(&format!("You chose {chosen}."));
                    }
                    None => self.tool_result(&tid, "The user declined to answer.", true),
                }
            }
            (Some("plan"), _) => {
                let input = json!({"plan": "1. Change the file\n2. Run the tests"});
                let tid = self.tool_use("ExitPlanMode", input.clone());
                match self.permission(&tid, "ExitPlanMode", &input)? {
                    Some(_) => {
                        self.tool_result(&tid, "Plan approved.", false);
                        self.text("Plan approved, starting.");
                    }
                    None => {
                        self.tool_result(&tid, "Keep planning.", true);
                        self.text("OK, still planning.");
                    }
                }
            }
            (Some("work"), n) => {
                let secs: u64 = n.and_then(|n| n.parse().ok()).unwrap_or(1);
                self.next_tool += 1;
                let id = self.msg_id();
                out(json!({"type": "stream_event", "parent_tool_use_id": null,
                    "event": {"type": "message_start", "message": {"id": id}}}));
                let until = Instant::now() + Duration::from_secs(secs);
                let mut i = 0;
                while Instant::now() < until {
                    i += 1;
                    out(
                        json!({"type": "stream_event", "parent_tool_use_id": null, "api_message_id": id,
                        "event": {"type": "content_block_delta", "index": 0,
                            "delta": {"type": "text_delta", "text": format!("w{i} ")}}}),
                    );
                    if self.pause(Duration::from_millis(100))? {
                        return Err(());
                    }
                }
                out(json!({"type": "assistant", "parent_tool_use_id": null,
                    "message": {"id": id, "content": [{"type": "text", "text": format!("worked {secs}s")}],
                        "usage": self.usage()}}));
            }
            (Some("exit"), code) => {
                eprintln!("boom");
                std::process::exit(code.and_then(|c| c.parse().ok()).unwrap_or(1));
            }
            _ => self.text(&format!("echo: {step}")),
        }
        Ok(())
    }

    fn turn(&mut self, m: &Value) {
        let text = message_text(&m["message"]["content"]);
        if !self.started {
            self.started = true;
            out(
                json!({"type": "system", "subtype": "init", "session_id": self.session_id,
                "model": self.model, "permissionMode": self.mode,
                "slash_commands": ["compact", "config", "fake-skill"], "tools": ["Bash", "Edit", "Read"]}),
            );
        }
        self.turns += 1;
        let mut interrupted = false;
        for step in text.split("; ") {
            if self.step(step.trim()).is_err() {
                interrupted = true;
                break;
            }
        }
        let cost = 0.01 * self.turns as f64;
        if interrupted {
            out(
                json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                "total_cost_usd": cost, "session_id": self.session_id}),
            );
        } else {
            out(
                json!({"type": "result", "subtype": "success", "is_error": false, "result": "",
                "total_cost_usd": cost, "session_id": self.session_id,
                "modelUsage": {"fake": {"contextWindow": 200000}}}),
            );
        }
    }
}

pub fn run(args: &[String]) {
    let resume = args
        .iter()
        .position(|a| a == "--resume")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let model = args
        .iter()
        .position(|a| a == "--model")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| "fake-model".into());
    let mut log = std::env::var("FAKEAGENT_CHAT_LOG").ok().and_then(|p| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
    });
    if let Some(f) = log.as_mut() {
        let cwd = std::env::current_dir().unwrap_or_default();
        let _ = writeln!(f, "{}", json!({"args": args, "cwd": cwd}));
    }
    let (tx, rx) = mpsc::channel::<Value>();
    let (raw_tx, raw_rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let _ = raw_tx.send(line.clone());
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let mut chat = Chat {
        session_id: resume.unwrap_or_else(|| {
            format!(
                "fake-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            )
        }),
        model,
        mode: "default".into(),
        started: false,
        turns: 0,
        next_tool: 0,
        next_req: 0,
        rx,
        pending: Vec::new(),
    };
    // The log gets every line read (from a thread of its own, so it's in order).
    std::thread::spawn(move || {
        while let Ok(line) = raw_rx.recv() {
            if let Some(f) = log.as_mut() {
                let _ = writeln!(f, "{line}");
                let _ = f.flush();
            }
        }
    });
    loop {
        let m = if chat.pending.is_empty() {
            match chat.rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            }
        } else {
            chat.pending.remove(0)
        };
        match m["type"].as_str() {
            Some("control_request") => {
                chat.control(&m);
            }
            Some("user") => chat.turn(&m),
            _ => {}
        }
    }
}
