//! Claude Code as a chat (M13): `claude -p` with JSON lines in and out, the protocol its
//! own SDK and IDE plugins use. Checked against Claude Code 2.1.341.
//!
//! - Started with `-p --input-format stream-json --output-format stream-json --verbose
//!   --include-partial-messages --permission-prompt-tool stdio` (plus `--resume <id>` to
//!   continue a conversation). It reads one message per line on stdin until stdin closes.
//! - We write: user messages (`{"type":"user","message":{"role":"user","content":…}}`),
//!   and control requests (`initialize`, `interrupt`, `set_model`,
//!   `set_permission_mode`), and answers to its own control requests.
//! - It writes: `system`/`init` (conversation id, model, permission mode, slash commands),
//!   `stream_event` (pieces of text as they're written), `assistant` (finished text and
//!   tool calls), `user` (tool results), `result` (end of a turn: cost, context window,
//!   error), and `control_request`/`can_use_tool` when it needs a permission, an answer to
//!   its own question (`AskUserQuestion`) or a plan approved (`ExitPlanMode`). We answer
//!   with `{"behavior":"allow","updatedInput":…}` or `{"behavior":"deny","message":…}`;
//!   question answers go in `updatedInput.answers` (question → label).
//! - "Always allow" passes back Claude's own suggestion with its destination set to
//!   `session`, so it's remembered for this session only and no settings file is written.

use harness_core::chat::{
    answered_input, ChatAnswer, ChatAsk, ChatCommand, ChatEvent, ModelChoice, SlashCommand,
};
use harness_core::{ChatCodec, ChatProtocol, LaunchOpts, SpawnSpec};
use serde_json::{json, Value};

pub struct ClaudeChat;

const INIT_ID: &str = "harness-init";

impl ChatProtocol for ClaudeChat {
    fn spawn(&self, opts: &LaunchOpts, resume: Option<&str>) -> anyhow::Result<SpawnSpec> {
        let mut args: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
        ]
        .map(String::from)
        .to_vec();
        if let Some(id) = resume {
            args.extend(["--resume".into(), id.into()]);
        }
        if let Some(m) = &opts.model {
            args.extend(["--model".into(), m.clone()]);
        }
        args.extend(opts.args.iter().cloned());
        Ok(SpawnSpec {
            program: crate::claude::program(),
            args,
            cwd: opts.cwd.clone(),
            ..Default::default()
        })
    }

    fn codec(&self) -> Box<dyn ChatCodec> {
        Box::new(Codec::default())
    }

    fn agent_name(&self) -> &str {
        "Claude"
    }
}

#[derive(Default)]
struct Codec {
    next: u64,
    /// The message being streamed (stream events of older CLIs don't name it).
    current_msg: String,
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A tool result's text (a string, or a list of text blocks).
fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| match str_of(p, "type") {
                "text" => Some(str_of(p, "text").to_string()),
                "image" => Some("[image]".to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn context_of(usage: &Value) -> u64 {
    [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "output_tokens",
    ]
    .iter()
    .filter_map(|k| usage.get(*k).and_then(Value::as_u64))
    .sum()
}

fn humanize(subtype: &str) -> String {
    match subtype {
        "error_max_turns" => "Stopped: it reached the maximum number of turns.".into(),
        "error_during_execution" => "The turn ended with an error.".into(),
        other => other.replace('_', " "),
    }
}

impl Codec {
    fn request(&mut self, request: Value) -> String {
        self.next += 1;
        json!({
            "type": "control_request",
            "request_id": format!("harness-{}", self.next),
            "request": request,
        })
        .to_string()
    }

    fn answer(ask: &ChatAsk, answer: &ChatAnswer) -> String {
        let response = match answer {
            ChatAnswer::Allow => json!({"behavior": "allow", "updatedInput": ask.input}),
            ChatAnswer::AllowAlways => {
                let session_only: Vec<Value> = ask
                    .suggestions
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|s| {
                        let mut s = s.clone();
                        if let Some(o) = s.as_object_mut() {
                            o.insert("destination".into(), json!("session"));
                        }
                        s
                    })
                    .collect();
                let mut r = json!({"behavior": "allow", "updatedInput": ask.input});
                if !session_only.is_empty() {
                    r["updatedPermissions"] = json!(session_only);
                }
                r
            }
            ChatAnswer::Deny { reason } => {
                let message = if !reason.trim().is_empty() {
                    reason.trim().to_string()
                } else if ask.tool == "ExitPlanMode" {
                    "The user wants to keep planning.".to_string()
                } else {
                    "The user said no.".to_string()
                };
                json!({"behavior": "deny", "message": message})
            }
            ChatAnswer::Answers { answers } => {
                json!({"behavior": "allow", "updatedInput": answered_input(ask, answers)})
            }
        };
        json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": ask.id, "response": response},
        })
        .to_string()
    }
}

impl ChatCodec for Codec {
    fn hello(&mut self) -> Vec<String> {
        vec![json!({
            "type": "control_request",
            "request_id": INIT_ID,
            "request": {"subtype": "initialize", "hooks": null},
        })
        .to_string()]
    }

    fn parse(&mut self, line: &str) -> Vec<ChatEvent> {
        let Ok(m) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let parent = m
            .get("parent_tool_use_id")
            .and_then(Value::as_str)
            .map(String::from);
        match str_of(&m, "type") {
            "system" => match str_of(&m, "subtype") {
                "init" => vec![ChatEvent::Started {
                    native_id: str_of(&m, "session_id").to_string(),
                    model: m.get("model").and_then(Value::as_str).map(String::from),
                    mode: m
                        .get("permissionMode")
                        .and_then(Value::as_str)
                        .map(String::from),
                    commands: m
                        .get("slash_commands")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect(),
                }],
                "compact_boundary" => vec![ChatEvent::Note {
                    text: "The conversation was compacted.".into(),
                }],
                // The permission mode changed (asked by us, or by Claude: approving a
                // plan, a classifier fallback…).
                "status" => m
                    .get("permissionMode")
                    .and_then(Value::as_str)
                    .map(|mode| ChatEvent::Mode { mode: mode.into() })
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            },
            "control_response" => {
                let resp = &m["response"];
                if str_of(resp, "request_id") != INIT_ID {
                    return Vec::new();
                }
                let r = &resp["response"];
                let commands = r
                    .get("commands")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|c| SlashCommand {
                        name: str_of(c, "name").to_string(),
                        description: str_of(c, "description").to_string(),
                        hint: str_of(c, "argumentHint").to_string(),
                    })
                    .filter(|c| !c.name.is_empty())
                    .collect();
                let models = r
                    .get("models")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|c| ModelChoice {
                        value: str_of(c, "value").to_string(),
                        label: str_of(c, "displayName").to_string(),
                        description: str_of(c, "description").to_string(),
                    })
                    .filter(|c| !c.value.is_empty())
                    .collect();
                let mut out = vec![ChatEvent::Choices { commands, models }];
                if let Some(mode) = r.get("current_permission_mode").and_then(Value::as_str) {
                    out.push(ChatEvent::Mode { mode: mode.into() });
                }
                out
            }
            "stream_event" => {
                if parent.is_some() {
                    return Vec::new(); // a sub-agent's text: its result says it
                }
                let ev = &m["event"];
                if str_of(ev, "type") == "message_start" {
                    self.current_msg = str_of(&ev["message"], "id").to_string();
                    return Vec::new();
                }
                if str_of(ev, "type") != "content_block_delta"
                    || str_of(&ev["delta"], "type") != "text_delta"
                {
                    return Vec::new();
                }
                let msg = m
                    .get("api_message_id")
                    .and_then(Value::as_str)
                    .unwrap_or(&self.current_msg);
                let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0);
                vec![ChatEvent::TextDelta {
                    key: format!("{msg}:{index}"),
                    text: str_of(&ev["delta"], "text").to_string(),
                }]
            }
            "assistant" => {
                let msg = &m["message"];
                let id = str_of(msg, "id").to_string();
                let mut out = Vec::new();
                for block in msg
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    match str_of(block, "type") {
                        "text" if parent.is_none() => out.push(ChatEvent::Text {
                            msg: id.clone(),
                            text: str_of(block, "text").to_string(),
                        }),
                        "tool_use" => out.push(ChatEvent::ToolUse {
                            id: str_of(block, "id").to_string(),
                            name: str_of(block, "name").to_string(),
                            input: block.get("input").cloned().unwrap_or(Value::Null),
                            parent: parent.clone(),
                        }),
                        _ => {}
                    }
                }
                if parent.is_none() {
                    if let Some(u) = msg.get("usage") {
                        out.push(ChatEvent::Usage {
                            context: context_of(u),
                        });
                    }
                }
                out
            }
            "user" => m["message"]
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|b| str_of(b, "type") == "tool_result")
                .map(|b| ChatEvent::ToolResult {
                    id: str_of(b, "tool_use_id").to_string(),
                    output: result_text(&b["content"]),
                    error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                })
                .collect(),
            "control_request" => {
                let r = &m["request"];
                if str_of(r, "subtype") != "can_use_tool" {
                    return Vec::new();
                }
                vec![ChatEvent::Ask(ChatAsk {
                    id: str_of(&m, "request_id").to_string(),
                    tool: str_of(r, "tool_name").to_string(),
                    input: r.get("input").cloned().unwrap_or(Value::Null),
                    tool_use_id: r
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .map(String::from),
                    suggestions: r
                        .get("permission_suggestions")
                        .cloned()
                        .unwrap_or(Value::Null),
                })]
            }
            "control_cancel_request" => vec![ChatEvent::AskGone {
                id: str_of(&m, "request_id").to_string(),
            }],
            "result" => {
                let context_max = m
                    .get("modelUsage")
                    .and_then(Value::as_object)
                    .and_then(|o| {
                        o.values()
                            .filter_map(|u| u.get("contextWindow").and_then(Value::as_u64))
                            .max()
                    });
                let failed = m.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                    || str_of(&m, "subtype") != "success";
                let error = failed.then(|| {
                    let text = str_of(&m, "result");
                    if text.trim().is_empty() {
                        humanize(str_of(&m, "subtype"))
                    } else {
                        text.to_string()
                    }
                });
                vec![ChatEvent::TurnEnd {
                    cost_usd: m.get("total_cost_usd").and_then(Value::as_f64),
                    context_max,
                    error,
                }]
            }
            _ => Vec::new(),
        }
    }

    fn encode(&mut self, cmd: &ChatCommand) -> Vec<String> {
        let line = match cmd {
            ChatCommand::Send { text, images } => {
                let content = if images.is_empty() {
                    json!(text)
                } else {
                    let mut parts: Vec<Value> = images
                        .iter()
                        .map(|i| {
                            json!({"type": "image", "source": {
                                "type": "base64", "media_type": i.media_type, "data": i.data}})
                        })
                        .collect();
                    if !text.trim().is_empty() {
                        parts.push(json!({"type": "text", "text": text}));
                    }
                    json!(parts)
                };
                json!({
                    "type": "user",
                    "message": {"role": "user", "content": content},
                    "parent_tool_use_id": null,
                    "session_id": "",
                })
                .to_string()
            }
            ChatCommand::Answer { ask, answer } => Self::answer(ask, answer),
            ChatCommand::Interrupt => self.request(json!({"subtype": "interrupt"})),
            ChatCommand::SetModel(m) => self.request(json!({
                "subtype": "set_model",
                "model": m.clone().unwrap_or_else(|| "default".into()),
            })),
            ChatCommand::SetMode(mode) => self.request(json!({
                "subtype": "set_permission_mode",
                "mode": mode,
            })),
        };
        vec![line]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn parse(lines: &[Value]) -> Vec<ChatEvent> {
        let mut c = Codec::default();
        lines.iter().flat_map(|l| c.parse(&l.to_string())).collect()
    }

    /// Seen from Claude Code 2.1 after `set_permission_mode` (e.g. to `auto`).
    #[test]
    fn mode_changes_are_reported() {
        let ev = parse(&[json!({"type":"system","subtype":"status","permissionMode":"auto"})]);
        assert_eq!(
            ev,
            [ChatEvent::Mode {
                mode: "auto".into()
            }]
        );
        assert!(parse(&[json!({"type":"system","subtype":"status"})]).is_empty());
    }

    #[test]
    fn command_line() {
        let opts = LaunchOpts {
            cwd: "/p".into(),
            model: Some("opus".into()),
            args: vec!["--add-dir".into(), "/x".into()],
            ..Default::default()
        };
        let spec = ClaudeChat.spawn(&opts, Some("abc")).unwrap();
        let args = spec.args.join(" ");
        assert!(args.starts_with("-p --input-format stream-json --output-format stream-json"));
        assert!(args.contains("--permission-prompt-tool stdio"));
        assert!(args.ends_with("--resume abc --model opus --add-dir /x"));
    }

    /// Lines as Claude Code 2.1.341 printed them (trimmed).
    #[test]
    fn a_real_turn() {
        let ev = parse(&[
            json!({"type":"control_response","response":{"subtype":"success","request_id":"harness-init","response":{
                "commands":[{"name":"compact","description":"Compact","argumentHint":"<how>"}],
                "models":[{"value":"opus","displayName":"Opus 5.5","description":"best"}],
                "current_permission_mode":"default"}}}),
            json!({"type":"system","subtype":"init","session_id":"c9a3","model":"claude-haiku-5-5",
                "permissionMode":"default","slash_commands":["compact","config"]}),
            json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_1"}},"parent_tool_use_id":null}),
            json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,
                "delta":{"type":"text_delta","text":"do"}},"parent_tool_use_id":null,"api_message_id":"msg_1"}),
            json!({"type":"assistant","message":{"id":"msg_0","content":[{"type":"tool_use","id":"toolu_1","name":"Bash",
                "input":{"command":"echo hi"}}],"usage":{"input_tokens":2,"cache_creation_input_tokens":8573,
                "cache_read_input_tokens":0,"output_tokens":16}},"parent_tool_use_id":null}),
            json!({"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_1","type":"tool_result",
                "content":"hi","is_error":false}]}}),
            json!({"type":"control_request","request_id":"59ce","request":{"subtype":"can_use_tool",
                "tool_name":"Write","input":{"file_path":"/p/c.txt","content":"blue\n"},
                "permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}],
                "tool_use_id":"toolu_2"}}),
            json!({"type":"assistant","message":{"id":"msg_1","content":[{"type":"text","text":"done"}]},"parent_tool_use_id":null}),
            json!({"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.0022,
                "modelUsage":{"claude-haiku-5-5":{"contextWindow":1000000}}}),
        ]);
        assert!(matches!(&ev[0], ChatEvent::Choices { commands, models }
            if commands[0].hint == "<how>" && models[0].label == "Opus 5.5"));
        assert_eq!(
            ev[1],
            ChatEvent::Mode {
                mode: "default".into()
            }
        );
        assert!(
            matches!(&ev[2], ChatEvent::Started { native_id, commands, .. }
            if native_id == "c9a3" && commands.len() == 2)
        );
        assert_eq!(
            ev[3],
            ChatEvent::TextDelta {
                key: "msg_1:0".into(),
                text: "do".into()
            }
        );
        assert!(matches!(&ev[4], ChatEvent::ToolUse { name, parent: None, .. } if name == "Bash"));
        assert_eq!(ev[5], ChatEvent::Usage { context: 8591 });
        assert_eq!(
            ev[6],
            ChatEvent::ToolResult {
                id: "toolu_1".into(),
                output: "hi".into(),
                error: false
            }
        );
        assert!(
            matches!(&ev[7], ChatEvent::Ask(a) if a.id == "59ce" && a.tool == "Write"
            && a.tool_use_id.as_deref() == Some("toolu_2"))
        );
        assert_eq!(
            ev[8],
            ChatEvent::Text {
                msg: "msg_1".into(),
                text: "done".into()
            }
        );
        assert!(
            matches!(&ev[9], ChatEvent::TurnEnd { cost_usd: Some(c), context_max: Some(1_000_000), error: None }
            if (*c - 0.0022).abs() < 1e-9)
        );
    }

    #[test]
    fn sub_agent_text_is_left_out_but_its_steps_are_kept() {
        let ev = parse(&[
            json!({"type":"assistant","parent_tool_use_id":"task1","message":{"id":"m",
            "content":[{"type":"text","text":"thinking aloud"},
                       {"type":"tool_use","id":"t","name":"Read","input":{"file_path":"/a"}}]}}),
        ]);
        assert_eq!(ev.len(), 1);
        assert!(matches!(&ev[0], ChatEvent::ToolUse { parent: Some(p), .. } if p == "task1"));
    }

    #[test]
    fn failed_turns_say_why() {
        let ev = parse(
            &[json!({"type":"result","subtype":"success","is_error":true,
            "result":"There's an issue with the selected model"})],
        );
        assert!(
            matches!(&ev[0], ChatEvent::TurnEnd { error: Some(e), .. } if e.contains("selected model"))
        );
        let ev = parse(&[json!({"type":"result","subtype":"error_max_turns","is_error":true})]);
        assert!(
            matches!(&ev[0], ChatEvent::TurnEnd { error: Some(e), .. } if e.contains("maximum"))
        );
    }

    #[test]
    fn what_we_write() {
        let mut c = Codec::default();
        let hello: Value = serde_json::from_str(&c.hello()[0]).unwrap();
        assert_eq!(hello["request"]["subtype"], "initialize");

        let send =
            |c: &mut Codec, cmd| -> Value { serde_json::from_str(&c.encode(&cmd)[0]).unwrap() };
        let v = send(
            &mut c,
            ChatCommand::Send {
                text: "hi".into(),
                images: vec![],
            },
        );
        assert_eq!(v["message"]["content"], "hi");
        let v = send(
            &mut c,
            ChatCommand::Send {
                text: "look".into(),
                images: vec![harness_core::chat::ChatImage {
                    media_type: "image/png".into(),
                    data: "AAA".into(),
                }],
            },
        );
        assert_eq!(
            v["message"]["content"][0]["source"]["media_type"],
            "image/png"
        );
        assert_eq!(v["message"]["content"][1]["text"], "look");
        assert_eq!(
            send(&mut c, ChatCommand::Interrupt)["request"]["subtype"],
            "interrupt"
        );
        let v = send(&mut c, ChatCommand::SetMode("plan".into()));
        assert_eq!(v["request"]["mode"], "plan");
        assert_ne!(v["request_id"], hello["request_id"]);
        let v = send(&mut c, ChatCommand::SetModel(None));
        assert_eq!(v["request"]["model"], "default");

        let ask = ChatAsk {
            id: "r1".into(),
            tool: "Bash".into(),
            input: json!({"command": "npm test"}),
            tool_use_id: None,
            suggestions: json!([{"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "npm test:*"}],
                "behavior": "allow", "destination": "localSettings"}]),
        };
        let v = send(
            &mut c,
            ChatCommand::Answer {
                ask: ask.clone(),
                answer: ChatAnswer::AllowAlways,
            },
        );
        assert_eq!(v["response"]["request_id"], "r1");
        let r = &v["response"]["response"];
        assert_eq!(r["behavior"], "allow");
        assert_eq!(r["updatedInput"]["command"], "npm test");
        assert_eq!(
            r["updatedPermissions"][0]["destination"], "session",
            "never written to a settings file"
        );
        let v = send(
            &mut c,
            ChatCommand::Answer {
                ask: ask.clone(),
                answer: ChatAnswer::Deny {
                    reason: String::new(),
                },
            },
        );
        assert_eq!(v["response"]["response"]["behavior"], "deny");
        let mut answers = BTreeMap::new();
        answers.insert("Which?".to_string(), "Blue".to_string());
        let q = ChatAsk {
            tool: "AskUserQuestion".into(),
            input: json!({"questions": [{"question": "Which?"}]}),
            ..ask
        };
        let v = send(
            &mut c,
            ChatCommand::Answer {
                ask: q,
                answer: ChatAnswer::Answers { answers },
            },
        );
        assert_eq!(
            v["response"]["response"]["updatedInput"]["answers"]["Which?"],
            "Blue"
        );
    }
}
