//! Chat sessions (M13): an agent run without a terminal, whose messages, tool calls and
//! questions arrive as data and are drawn as a chat.
//!
//! The CLI-specific part (how to start it, what its lines mean, how to answer it) is a
//! [`crate::adapter::ChatProtocol`] in `harness-adapters`. Everything here is neutral:
//! - [`ChatEvent`] / [`ChatCommand`]: what an agent tells us / what we tell it;
//! - [`ChatState`]: the conversation so far, pending questions, queued messages, and what
//!   each event means for the session's status;
//! - [`rows`] / [`ask_view`]: how the app draws it (actions folded into one-line rows);
//! - [`text_lines`] / [`terminal_frame`]: the same chat as text, for the terminal dashboard.

use crate::adapter::StatusEvent;
use crate::session::Status;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

/// Output kept per tool call (head and tail of longer output).
pub const MAX_OUTPUT_CHARS: usize = 20_000;
/// Longest string kept in a tool call's input (a file written whole, say).
pub const MAX_INPUT_CHARS: usize = 60_000;
/// Entries kept in a chat's history (the oldest go first).
pub const MAX_ITEMS: usize = 3_000;
/// Past chats older than this fold under "Older".
pub const OLDER_AFTER_SECS: u64 = 30 * 86_400;

/// One entry in a chat. `n` is its place (stable); `rev` changes whenever it does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatItem {
    pub n: u64,
    pub rev: u64,
    #[serde(flatten)]
    pub body: ChatBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatBody {
    /// Something I sent.
    User {
        text: String,
        #[serde(default)]
        images: usize,
    },
    /// The agent's text (Markdown). `done` is false while it's still being written.
    Answer {
        text: String,
        done: bool,
        /// Which streamed block this is (to add the next piece to the right one).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        key: String,
    },
    /// Something the agent did.
    Tool {
        id: String,
        name: String,
        input: Value,
        /// Started by a sub-agent: the id of the call that started it.
        #[serde(default)]
        parent: Option<String>,
        state: ToolState,
        #[serde(default)]
        output: String,
    },
    /// A line from harness itself: stopped, ended, continued in the terminal…
    Note { text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    Running,
    Ok,
    Error,
    /// The turn ended (stopped, or the agent exited) before it finished.
    Stopped,
}

/// A question the agent is waiting on: permission for a tool call, its own
/// multiple-choice questions (`AskUserQuestion`), or a plan to approve (`ExitPlanMode`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatAsk {
    /// The agent's id for the request (the answer must carry it).
    pub id: String,
    pub tool: String,
    pub input: Value,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// How the agent would remember an "always allow" (passed back as is, for the session
    /// only).
    #[serde(default)]
    pub suggestions: Value,
}

impl ChatAsk {
    pub fn kind(&self) -> AskKind {
        match self.tool.as_str() {
            "AskUserQuestion" => AskKind::Questions,
            "ExitPlanMode" => AskKind::Plan,
            _ => AskKind::Permission,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    Permission,
    Questions,
    Plan,
}

/// My answer to a [`ChatAsk`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatAnswer {
    /// Allow once / approve the plan.
    Allow,
    /// Allow, and don't ask again for the same thing in this session.
    AllowAlways,
    /// Deny / keep planning, with an optional reason the agent is told.
    Deny {
        #[serde(default)]
        reason: String,
    },
    /// Answers to multiple-choice questions: question → chosen label(s) or my own text.
    Answers { answers: BTreeMap<String, String> },
}

/// An image attached to a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatImage {
    /// `image/png`, `image/jpeg`…
    pub media_type: String,
    /// Base64.
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub hint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    /// What to ask for (`opus`, `default`…).
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// What the agent tells us, in neutral terms (parsed by its [`ChatProtocol`]).
///
/// [`ChatProtocol`]: crate::adapter::ChatProtocol
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// The agent is up: its conversation id, model, permission mode, slash commands.
    Started {
        native_id: String,
        model: Option<String>,
        mode: Option<String>,
        commands: Vec<String>,
    },
    /// Slash commands with descriptions, and the models one can switch to.
    Choices {
        commands: Vec<SlashCommand>,
        models: Vec<ModelChoice>,
    },
    /// A piece of text being written (`key` names the block).
    TextDelta {
        key: String,
        text: String,
    },
    /// A finished block of text from message `msg`.
    Text {
        msg: String,
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
        parent: Option<String>,
    },
    ToolResult {
        id: String,
        output: String,
        error: bool,
    },
    Ask(ChatAsk),
    /// The agent no longer waits for this question (it was answered elsewhere, or the turn
    /// ended).
    AskGone {
        id: String,
    },
    /// How much of the context window the conversation uses (tokens).
    Usage {
        context: u64,
    },
    /// The turn ended. `cost_usd`: what this process has cost so far; `error`: why it
    /// failed, if it did.
    TurnEnd {
        cost_usd: Option<f64>,
        context_max: Option<u64>,
        error: Option<String>,
    },
    Mode {
        mode: String,
    },
    Note {
        text: String,
    },
}

/// What we tell the agent (encoded by its [`ChatProtocol`]).
///
/// [`ChatProtocol`]: crate::adapter::ChatProtocol
#[derive(Debug, Clone, PartialEq)]
pub enum ChatCommand {
    Send {
        text: String,
        images: Vec<ChatImage>,
    },
    Answer {
        ask: ChatAsk,
        answer: ChatAnswer,
    },
    /// Stop the current step (like Esc).
    Interrupt,
    SetModel(Option<String>),
    SetMode(String),
}

/// A message waiting for the current step to end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queued {
    pub n: u64,
    pub text: String,
    #[serde(skip)]
    pub images: Vec<ChatImage>,
}

/// Everything about a chat except its entries: sent to clients with every update.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatMeta {
    /// The agent is working on a turn.
    pub working: bool,
    /// Its process is running (false: a past chat, or not resumed yet).
    pub live: bool,
    pub model: Option<String>,
    /// Permission mode (`default`, `acceptEdits`, `plan`…).
    pub mode: String,
    pub cost_usd: f64,
    pub context: u64,
    pub context_max: u64,
    pub asks: Vec<ChatAsk>,
    pub queued: Vec<Queued>,
    pub commands: Vec<SlashCommand>,
    pub models: Vec<ModelChoice>,
    /// Bumped on every change.
    pub rev: u64,
}

/// What changed in a chat, sent to clients following it (`Request::ChatOpen`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatUpdate {
    /// New and changed entries.
    pub items: Vec<ChatItem>,
    pub meta: ChatMeta,
}

/// What a chat keeps between runs of its process (and daemon restarts).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedChat {
    pub items: Vec<ChatItem>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub context: u64,
    #[serde(default)]
    pub context_max: u64,
}

/// What handling something means for the agent and the session.
#[derive(Debug, Default, PartialEq)]
pub struct Effects {
    /// Write these to the agent now.
    pub send: Vec<ChatCommand>,
    /// Apply to the session's status (as a hook event would be).
    pub status: Option<StatusEvent>,
    /// Anything changed (clients need an update).
    pub changed: bool,
}

impl Effects {
    pub fn merge(&mut self, other: Effects) {
        self.send.extend(other.send);
        if other.status.is_some() {
            self.status = other.status;
        }
        self.changed |= other.changed;
    }
}

/// A conversation: its entries, what it's waiting on, and the queue.
#[derive(Debug, Default)]
pub struct ChatState {
    items: Vec<ChatItem>,
    next_n: u64,
    rev: u64,
    asks: Vec<ChatAsk>,
    queue: VecDeque<Queued>,
    working: bool,
    live: bool,
    /// We asked it to stop: the end of this turn is "Stopped", not an error.
    stopping: bool,
    model: Option<String>,
    mode: String,
    /// Cost of earlier runs of the process, and what this one reported so far.
    cost_before: f64,
    cost_now: f64,
    context: u64,
    context_max: u64,
    commands: Vec<SlashCommand>,
    models: Vec<ModelChoice>,
    /// Things allowed with "always allow" that the agent can't remember itself
    /// (tool, input).
    always: Vec<(String, Value)>,
}

impl ChatState {
    pub fn new(model: Option<String>) -> Self {
        Self {
            model,
            mode: "default".into(),
            ..Default::default()
        }
    }

    /// A chat continued from its saved history.
    pub fn restore(saved: SavedChat) -> Self {
        let next_n = saved.items.iter().map(|i| i.n + 1).max().unwrap_or(0);
        let rev = saved.items.iter().map(|i| i.rev).max().unwrap_or(0);
        let mut items = saved.items;
        // Anything still "running" or "being written" was cut off.
        for it in &mut items {
            match &mut it.body {
                ChatBody::Tool { state, .. } if *state == ToolState::Running => {
                    *state = ToolState::Stopped
                }
                ChatBody::Answer { done, .. } => *done = true,
                _ => {}
            }
        }
        Self {
            items,
            next_n,
            rev,
            model: saved.model,
            mode: if saved.mode.is_empty() {
                "default".into()
            } else {
                saved.mode
            },
            cost_before: saved.cost_usd,
            context: saved.context,
            context_max: saved.context_max,
            ..Default::default()
        }
    }

    pub fn saved(&self) -> SavedChat {
        SavedChat {
            items: self.items.clone(),
            model: self.model.clone(),
            mode: self.mode.clone(),
            cost_usd: self.cost_before + self.cost_now,
            context: self.context,
            context_max: self.context_max,
        }
    }

    pub fn items(&self) -> &[ChatItem] {
        &self.items
    }

    /// Entries changed after `rev`.
    pub fn changed_since(&self, rev: u64) -> Vec<ChatItem> {
        self.items.iter().filter(|i| i.rev > rev).cloned().collect()
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn is_working(&self) -> bool {
        self.working
    }

    pub fn is_live(&self) -> bool {
        self.live
    }

    pub fn asks(&self) -> &[ChatAsk] {
        &self.asks
    }

    pub fn meta(&self) -> ChatMeta {
        ChatMeta {
            working: self.working,
            live: self.live,
            model: self.model.clone(),
            mode: self.mode.clone(),
            cost_usd: self.cost_before + self.cost_now,
            context: self.context,
            context_max: self.context_max,
            asks: self.asks.clone(),
            queued: self.queue.iter().cloned().collect(),
            commands: self.commands.clone(),
            models: self.models.clone(),
            rev: self.rev,
        }
    }

    fn bump(&mut self) -> u64 {
        self.rev += 1;
        self.rev
    }

    fn push(&mut self, body: ChatBody) {
        let rev = self.bump();
        let n = self.next_n;
        self.next_n += 1;
        self.items.push(ChatItem { n, rev, body });
        if self.items.len() > MAX_ITEMS {
            let drop = self.items.len() - MAX_ITEMS;
            self.items.drain(..drop);
        }
    }

    /// Change the entry at `idx` (bumping its rev).
    fn touch(&mut self, idx: usize) -> Option<&mut ChatBody> {
        let rev = self.bump();
        let it = self.items.get_mut(idx)?;
        it.rev = rev;
        Some(&mut it.body)
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.push(ChatBody::Note { text: text.into() });
    }

    /// Its process started (or was started again to continue it).
    pub fn started(&mut self) {
        self.live = true;
        self.working = false;
        self.stopping = false;
        self.cost_before += self.cost_now;
        self.cost_now = 0.0;
        self.bump();
    }

    /// I sent a message: sent now, or queued if the agent is working.
    pub fn send(&mut self, text: &str, images: Vec<ChatImage>) -> Effects {
        let text = text.trim_end().to_string();
        if self.working {
            let n = self.next_n;
            self.next_n += 1;
            self.queue.push_back(Queued { n, text, images });
            self.bump();
            return Effects {
                changed: true,
                ..Default::default()
            };
        }
        self.deliver(text, images)
    }

    fn deliver(&mut self, text: String, images: Vec<ChatImage>) -> Effects {
        self.push(ChatBody::User {
            text: text.clone(),
            images: images.len(),
        });
        self.working = true;
        self.stopping = false;
        Effects {
            status: Some(StatusEvent::status(Status::Running).with_prompt(Some(&text))),
            send: vec![ChatCommand::Send { text, images }],
            changed: true,
        }
    }

    /// Take a queued message back before it's sent. Returns it.
    pub fn unqueue(&mut self, n: u64) -> Option<String> {
        let idx = self.queue.iter().position(|q| q.n == n)?;
        let q = self.queue.remove(idx)?;
        self.bump();
        Some(q.text)
    }

    /// Stop the current step. Queued messages are taken back (returned) rather than sent.
    pub fn stop(&mut self) -> (Effects, Vec<String>) {
        let taken: Vec<String> = self.queue.drain(..).map(|q| q.text).collect();
        self.bump();
        if !self.working {
            return (
                Effects {
                    changed: true,
                    ..Default::default()
                },
                taken,
            );
        }
        self.stopping = true;
        (
            Effects {
                send: vec![ChatCommand::Interrupt],
                changed: true,
                ..Default::default()
            },
            taken,
        )
    }

    /// Answer question `id`. `None` if it isn't waiting any more.
    pub fn answer(&mut self, id: &str, answer: ChatAnswer) -> Option<Effects> {
        let idx = self.asks.iter().position(|a| a.id == id)?;
        let ask = self.asks.remove(idx);
        self.bump();
        let mut fx = Effects {
            changed: true,
            ..Default::default()
        };
        if answer == ChatAnswer::AllowAlways && !has_suggestions(&ask) {
            self.always.push((ask.tool.clone(), ask.input.clone()));
        }
        // Approving a plan leaves plan mode (asking before edits again).
        let leave_plan = ask.kind() == AskKind::Plan && answer == ChatAnswer::Allow;
        if self.asks.is_empty() {
            fx.status = Some(StatusEvent::resumed_after_waiting());
        }
        fx.send.push(ChatCommand::Answer { ask, answer });
        if leave_plan {
            self.mode = "default".into();
            fx.send.push(ChatCommand::SetMode("default".into()));
        }
        Some(fx)
    }

    pub fn set_mode(&mut self, mode: &str) -> Effects {
        self.mode = mode.to_string();
        self.bump();
        Effects {
            send: vec![ChatCommand::SetMode(mode.to_string())],
            changed: true,
            ..Default::default()
        }
    }

    pub fn set_model(&mut self, model: Option<String>) -> Effects {
        self.model = model.clone();
        self.bump();
        Effects {
            send: vec![ChatCommand::SetModel(model)],
            changed: true,
            ..Default::default()
        }
    }

    /// Its process ended. `expected`: we stopped it (killed, or switched views).
    pub fn ended(&mut self, code: Option<i32>, expected: bool, detail: &str) -> Effects {
        let was_working = self.working;
        self.live = false;
        self.working = false;
        self.asks.clear();
        self.queue.clear();
        self.cut_off();
        if !expected {
            let mut text = match code {
                Some(0) | None => "The agent's process ended.".to_string(),
                Some(c) => format!("The agent's process ended (exit code {c})."),
            };
            if !detail.trim().is_empty() {
                text.push(' ');
                text.push_str(detail.trim());
            }
            self.note(text);
        }
        self.bump();
        Effects {
            changed: true,
            status: was_working.then(|| StatusEvent::status(Status::Idle)),
            ..Default::default()
        }
    }

    /// Tools still running and text still being written are cut off where they are.
    fn cut_off(&mut self) {
        for idx in 0..self.items.len() {
            let stale = matches!(
                &self.items[idx].body,
                ChatBody::Tool {
                    state: ToolState::Running,
                    ..
                } | ChatBody::Answer { done: false, .. }
            );
            if stale {
                match self.touch(idx) {
                    Some(ChatBody::Tool { state, .. }) => *state = ToolState::Stopped,
                    Some(ChatBody::Answer { done, .. }) => *done = true,
                    _ => {}
                }
            }
        }
    }

    /// Handle what the agent said.
    pub fn apply(&mut self, ev: ChatEvent) -> Effects {
        let changed = Effects {
            changed: true,
            ..Default::default()
        };
        match ev {
            ChatEvent::Started {
                native_id: _,
                model,
                mode,
                commands,
            } => {
                if model.is_some() && self.model.is_none() {
                    self.model = model;
                }
                if let Some(m) = mode {
                    self.mode = m;
                }
                if self.commands.is_empty() {
                    self.commands = commands
                        .into_iter()
                        .filter(|c| chat_command_ok(c))
                        .map(|name| SlashCommand {
                            name,
                            description: String::new(),
                            hint: String::new(),
                        })
                        .collect();
                }
                self.bump();
                changed
            }
            ChatEvent::Choices { commands, models } => {
                self.commands = commands
                    .into_iter()
                    .filter(|c| chat_command_ok(&c.name))
                    .collect();
                self.models = models;
                self.bump();
                changed
            }
            ChatEvent::TextDelta { key, text } => {
                let found = self.items.iter().rposition(|i| {
                    matches!(&i.body, ChatBody::Answer { key: k, done: false, .. } if *k == key)
                });
                match found {
                    Some(idx) => {
                        if let Some(ChatBody::Answer { text: t, .. }) = self.touch(idx) {
                            t.push_str(&text);
                        }
                    }
                    None => self.push(ChatBody::Answer {
                        text,
                        done: false,
                        key,
                    }),
                }
                self.working_again()
            }
            ChatEvent::Text { msg, text } => {
                let prefix = format!("{msg}:");
                let found = self.items.iter().position(|i| {
                    matches!(&i.body, ChatBody::Answer { key, done: false, .. }
                        if key.starts_with(&prefix) || *key == msg)
                });
                match found {
                    Some(idx) => {
                        if let Some(ChatBody::Answer { text: t, done, .. }) = self.touch(idx) {
                            *t = text;
                            *done = true;
                        }
                    }
                    None if text.trim().is_empty() => {}
                    None => self.push(ChatBody::Answer {
                        text,
                        done: true,
                        key: String::new(),
                    }),
                }
                self.working_again()
            }
            ChatEvent::ToolUse {
                id,
                name,
                input,
                parent,
            } => {
                let input = clip_input(input);
                match self.find_tool(&id) {
                    Some(idx) => {
                        if let Some(ChatBody::Tool { input: i, .. }) = self.touch(idx) {
                            *i = input;
                        }
                    }
                    None => self.push(ChatBody::Tool {
                        id,
                        name,
                        input,
                        parent,
                        state: ToolState::Running,
                        output: String::new(),
                    }),
                }
                self.working_again()
            }
            ChatEvent::ToolResult { id, output, error } => {
                if let Some(idx) = self.find_tool(&id) {
                    if let Some(ChatBody::Tool {
                        state, output: o, ..
                    }) = self.touch(idx)
                    {
                        *state = if error {
                            ToolState::Error
                        } else {
                            ToolState::Ok
                        };
                        *o = clip_output(&output);
                    }
                }
                // A question answered (or a permission refused) is no longer pending.
                self.asks.retain(|a| a.tool_use_id.as_deref() != Some(&id));
                changed
            }
            ChatEvent::Ask(ask) => {
                if self
                    .always
                    .iter()
                    .any(|(t, i)| *t == ask.tool && *i == ask.input)
                {
                    return Effects {
                        send: vec![ChatCommand::Answer {
                            ask,
                            answer: ChatAnswer::Allow,
                        }],
                        ..Default::default()
                    };
                }
                self.asks.retain(|a| a.id != ask.id);
                self.asks.push(ask);
                self.bump();
                Effects {
                    status: Some(StatusEvent::status(Status::Waiting)),
                    changed: true,
                    ..Default::default()
                }
            }
            ChatEvent::AskGone { id } => {
                let before = self.asks.len();
                self.asks.retain(|a| a.id != id);
                if self.asks.len() == before {
                    return Effects::default();
                }
                self.bump();
                Effects {
                    status: self
                        .asks
                        .is_empty()
                        .then(StatusEvent::resumed_after_waiting),
                    changed: true,
                    ..Default::default()
                }
            }
            ChatEvent::Usage { context } => {
                if context > 0 && context != self.context {
                    self.context = context;
                    self.bump();
                    return changed;
                }
                Effects::default()
            }
            ChatEvent::TurnEnd {
                cost_usd,
                context_max,
                error,
            } => {
                if let Some(c) = cost_usd {
                    self.cost_now = c;
                }
                if let Some(m) = context_max {
                    self.context_max = m;
                }
                let stopped = std::mem::take(&mut self.stopping);
                self.asks.clear();
                self.cut_off();
                if stopped {
                    self.note("Stopped.");
                } else if let Some(e) = error.filter(|e| !e.trim().is_empty()) {
                    self.note(e);
                }
                self.working = false;
                self.bump();
                let mut fx = Effects {
                    changed: true,
                    status: Some(StatusEvent::status(Status::Done)),
                    ..Default::default()
                };
                if let Some(q) = self.queue.pop_front() {
                    fx.merge(self.deliver(q.text, q.images));
                }
                fx
            }
            ChatEvent::Mode { mode } => {
                if mode == self.mode {
                    return Effects::default();
                }
                self.mode = mode;
                self.bump();
                changed
            }
            ChatEvent::Note { text } => {
                self.note(text);
                changed
            }
        }
    }

    /// Output from the agent while it's not marked working (e.g. it continued by itself
    /// after a resume): it's working.
    fn working_again(&mut self) -> Effects {
        if self.working {
            return Effects {
                changed: true,
                ..Default::default()
            };
        }
        self.working = true;
        Effects {
            changed: true,
            status: Some(StatusEvent::status(Status::Running)),
            ..Default::default()
        }
    }

    fn find_tool(&self, id: &str) -> Option<usize> {
        self.items
            .iter()
            .rposition(|i| matches!(&i.body, ChatBody::Tool { id: t, .. } if t == id))
    }
}

fn has_suggestions(ask: &ChatAsk) -> bool {
    ask.suggestions.as_array().is_some_and(|a| !a.is_empty())
}

/// Built-in slash commands that only make sense in the agent's own terminal UI (menus,
/// login, settings screens): not offered in a chat.
const TERMINAL_ONLY_COMMANDS: &[&str] = &[
    "agents",
    "auto-mode-setup",
    "bug",
    "color",
    "config",
    "doctor",
    "exit",
    "export",
    "feedback",
    "focus",
    "heapdump",
    "help",
    "hooks",
    "ide",
    "install-github-app",
    "login",
    "logout",
    "mcp",
    "memory",
    "model",
    "output-style",
    "permissions",
    "plugin",
    "privacy-settings",
    "release-notes",
    "reload-plugins",
    "reload-skills",
    "rename",
    "resume",
    "status",
    "statusline",
    "terminal-setup",
    "theme",
    "upgrade",
    "vim",
    "__remote-workflow",
    "workflow-launch-exec",
];

/// Whether `/name` is offered in a chat.
pub fn chat_command_ok(name: &str) -> bool {
    !name.starts_with("__") && !TERMINAL_ONLY_COMMANDS.contains(&name)
}

fn clip_output(s: &str) -> String {
    clip_middle(s, MAX_OUTPUT_CHARS)
}

/// Keep the start and the end of a long text.
pub fn clip_middle(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max / 2).collect();
    let tail: String = s.chars().skip(count - max / 2).collect();
    format!("{head}\n… ({} characters left out) …\n{tail}", count - max)
}

fn clip_input(v: Value) -> Value {
    match v {
        Value::String(s) if s.chars().count() > MAX_INPUT_CHARS => {
            Value::String(clip_middle(&s, MAX_INPUT_CHARS))
        }
        Value::Array(a) => Value::Array(a.into_iter().map(clip_input).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, clip_input(v))).collect()),
        v => v,
    }
}

// ---------------------------------------------------------------------------------------
// How a tool call looks.

/// What kind of action a tool call is (the app picks its icon by it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Edit,
    Command,
    /// Reading or searching files (these fold together).
    Read,
    Web,
    Agent,
    Todo,
    Question,
    Plan,
    Other,
}

/// A coloured diff of one edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diff {
    pub added: usize,
    pub removed: usize,
    /// `+`, `-` or ` ` and the line; `…` lines separate hunks.
    pub lines: Vec<(char, String)>,
}

/// What opening a tool line shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolDetail {
    None,
    Diff { diff: Diff },
    Output { text: String },
    List { items: Vec<String> },
}

/// One tool call as a line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolView {
    pub kind: ToolKind,
    /// `Edit`, `Run`, `Read`…
    pub verb: String,
    /// The file, command, pattern… (shortened).
    pub target: String,
    /// `+24 −0`, `exit 1`…
    pub stat: String,
    pub state: ToolState,
    pub detail: ToolDetail,
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `path` relative to `cwd` when it's inside it.
pub fn short_path(path: &str, cwd: &Path) -> String {
    let rel = |base: &Path| {
        Path::new(path)
            .strip_prefix(base)
            .ok()
            .map(|p| p.display().to_string())
            .filter(|p| !p.is_empty())
    };
    // The agent may name files by the folder's real path (`/private/var/…` for `/var/…`).
    rel(cwd)
        .or_else(|| cwd.canonicalize().ok().and_then(|real| rel(&real)))
        .unwrap_or_else(|| path.to_string())
}

fn first_line(s: &str, max: usize) -> String {
    let line = s
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let more = s.trim().lines().count() > 1;
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max || more {
        out.push('…');
    }
    out
}

/// The diff from `old` to `new`, with a few lines of context.
pub fn diff(old: &str, new: &str) -> Diff {
    use similar::{ChangeTag, TextDiff};
    let td = TextDiff::from_lines(old, new);
    let mut lines = Vec::new();
    let (mut added, mut removed) = (0, 0);
    for (i, group) in td.grouped_ops(3).iter().enumerate() {
        if i > 0 {
            lines.push(('…', String::new()));
        }
        for op in group {
            for change in td.iter_changes(op) {
                let tag = match change.tag() {
                    ChangeTag::Insert => {
                        added += 1;
                        '+'
                    }
                    ChangeTag::Delete => {
                        removed += 1;
                        '-'
                    }
                    ChangeTag::Equal => ' ',
                };
                let text = change.value().trim_end_matches(['\n', '\r']).to_string();
                lines.push((tag, text));
            }
        }
    }
    Diff {
        added,
        removed,
        lines,
    }
}

fn edit_diff(name: &str, input: &Value) -> Diff {
    match name {
        "Write" => diff("", s(input, "content")),
        "MultiEdit" => {
            let mut all = Diff {
                added: 0,
                removed: 0,
                lines: Vec::new(),
            };
            for e in input
                .get("edits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let d = diff(s(e, "old_string"), s(e, "new_string"));
                if !all.lines.is_empty() {
                    all.lines.push(('…', String::new()));
                }
                all.added += d.added;
                all.removed += d.removed;
                all.lines.extend(d.lines);
            }
            all
        }
        "NotebookEdit" => diff("", s(input, "new_source")),
        _ => diff(s(input, "old_string"), s(input, "new_string")),
    }
}

/// How a tool call is shown.
pub fn tool_view(
    name: &str,
    input: &Value,
    output: &str,
    state: ToolState,
    cwd: &Path,
) -> ToolView {
    let out = |text: &str| {
        if text.trim().is_empty() {
            ToolDetail::None
        } else {
            ToolDetail::Output {
                text: text.to_string(),
            }
        }
    };
    let path = |key: &str| short_path(s(input, key), cwd);
    let (kind, verb, target, stat, detail) = match name {
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
            let key = if name == "NotebookEdit" {
                "notebook_path"
            } else {
                "file_path"
            };
            let d = edit_diff(name, input);
            let verb = if name == "Write" { "Write" } else { "Edit" };
            let detail = if state == ToolState::Error {
                out(output)
            } else {
                ToolDetail::Diff { diff: d.clone() }
            };
            (
                ToolKind::Edit,
                verb,
                path(key),
                format!("+{} −{}", d.added, d.removed),
                detail,
            )
        }
        "Bash" => {
            let stat = match state {
                ToolState::Error => "failed".to_string(),
                _ => String::new(),
            };
            (
                ToolKind::Command,
                "Run",
                first_line(s(input, "command"), 80),
                stat,
                ToolDetail::Output {
                    text: format!("$ {}\n{}", s(input, "command"), output)
                        .trim_end()
                        .to_string(),
                },
            )
        }
        "BashOutput" | "KillShell" | "KillBash" | "Monitor" => (
            ToolKind::Command,
            "Check",
            "a background command".to_string(),
            String::new(),
            out(output),
        ),
        "Read" => (
            ToolKind::Read,
            "Read",
            path("file_path"),
            String::new(),
            ToolDetail::None,
        ),
        "Grep" => (
            ToolKind::Read,
            "Search",
            format!("\"{}\"", first_line(s(input, "pattern"), 60)),
            String::new(),
            out(output),
        ),
        "Glob" => (
            ToolKind::Read,
            "Find",
            first_line(s(input, "pattern"), 60),
            String::new(),
            out(output),
        ),
        "LS" => (
            ToolKind::Read,
            "List",
            path("path"),
            String::new(),
            out(output),
        ),
        "WebFetch" => (
            ToolKind::Web,
            "Fetch",
            first_line(s(input, "url"), 80),
            String::new(),
            out(output),
        ),
        "WebSearch" => (
            ToolKind::Web,
            "Search the web",
            format!("\"{}\"", first_line(s(input, "query"), 60)),
            String::new(),
            out(output),
        ),
        "Task" | "Agent" => {
            let what = [s(input, "description"), s(input, "subagent_type")]
                .into_iter()
                .find(|t| !t.is_empty())
                .unwrap_or("a sub-agent");
            (
                ToolKind::Agent,
                "Agent",
                first_line(what, 80),
                String::new(),
                out(output),
            )
        }
        "TodoWrite" => {
            let items: Vec<String> = input
                .get("todos")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|t| {
                    let mark = match s(t, "status") {
                        "completed" => "✓",
                        "in_progress" => "▸",
                        _ => "○",
                    };
                    format!("{mark} {}", s(t, "content"))
                })
                .collect();
            let done = items.iter().filter(|i| i.starts_with('✓')).count();
            (
                ToolKind::Todo,
                "Update the to-do list",
                String::new(),
                format!("{done}/{}", items.len()),
                ToolDetail::List { items },
            )
        }
        "AskUserQuestion" => {
            let q = input
                .get("questions")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .map(|q| s(q, "question"))
                .unwrap_or("");
            (
                ToolKind::Question,
                "Asked",
                first_line(q, 80),
                String::new(),
                out(output),
            )
        }
        "ExitPlanMode" => (
            ToolKind::Plan,
            "Plan",
            first_line(s(input, "plan"), 80),
            match state {
                ToolState::Ok => "approved".into(),
                ToolState::Error => "not approved".into(),
                _ => String::new(),
            },
            ToolDetail::Output {
                text: s(input, "plan").to_string(),
            },
        ),
        other => {
            let label = other
                .strip_prefix("mcp__")
                .map(|r| r.replacen("__", " · ", 1))
                .unwrap_or_else(|| other.to_string());
            let target = input
                .as_object()
                .and_then(|o| o.values().find_map(Value::as_str))
                .map(|v| first_line(v, 60))
                .unwrap_or_default();
            return ToolView {
                kind: ToolKind::Other,
                verb: label,
                target,
                stat: if state == ToolState::Error {
                    "failed".into()
                } else {
                    String::new()
                },
                state,
                detail: out(output),
            };
        }
    };
    ToolView {
        kind,
        verb: verb.to_string(),
        target,
        stat,
        state,
        detail,
    }
}

// ---------------------------------------------------------------------------------------
// The chat as rows (the app).

/// One row of the chat as the app draws it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Row {
    User {
        key: String,
        rev: u64,
        text: String,
        images: usize,
    },
    Answer {
        key: String,
        rev: u64,
        /// Markdown.
        text: String,
        streaming: bool,
    },
    Tool {
        key: String,
        rev: u64,
        tool: ToolView,
        /// A sub-agent's own steps.
        children: Vec<ToolView>,
    },
    /// Reads and searches in a row, as one line ("Read 3 files · searched …").
    Group {
        key: String,
        rev: u64,
        summary: String,
        running: bool,
        tools: Vec<ToolView>,
    },
    Note {
        key: String,
        rev: u64,
        text: String,
    },
}

impl Row {
    pub fn key(&self) -> &str {
        match self {
            Row::User { key, .. }
            | Row::Answer { key, .. }
            | Row::Tool { key, .. }
            | Row::Group { key, .. }
            | Row::Note { key, .. } => key,
        }
    }

    pub fn rev(&self) -> u64 {
        match self {
            Row::User { rev, .. }
            | Row::Answer { rev, .. }
            | Row::Tool { rev, .. }
            | Row::Group { rev, .. }
            | Row::Note { rev, .. } => *rev,
        }
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// "Read 3 files · searched "x" · found "*.rs"".
pub fn group_summary(tools: &[ToolView]) -> String {
    let reads = tools.iter().filter(|t| t.verb == "Read").count();
    let mut parts = Vec::new();
    if reads > 0 {
        parts.push(format!("Read {}", plural(reads, "file", "files")));
    }
    for t in tools.iter().filter(|t| t.verb != "Read") {
        let verb = t.verb.to_lowercase();
        let verb = match verb.as_str() {
            "search" => "searched".to_string(),
            "find" => "found".to_string(),
            "list" => "listed".to_string(),
            v => v.to_string(),
        };
        parts.push(format!("{verb} {}", t.target));
    }
    let mut text = parts.join(" · ");
    if let Some(first) = text.get(..1) {
        text = first.to_uppercase() + &text[1..];
    }
    text
}

/// The chat as rows: one per message, one per action, with runs of reads and searches
/// folded into one row and a sub-agent's steps inside its own row.
pub fn rows(items: &[ChatItem], cwd: &Path) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    // Where each sub-agent's row is, by its call id.
    let mut agents: BTreeMap<String, usize> = BTreeMap::new();
    for it in items {
        let key = format!("i{}", it.n);
        match &it.body {
            ChatBody::User { text, images } => out.push(Row::User {
                key,
                rev: it.rev,
                text: text.clone(),
                images: *images,
            }),
            ChatBody::Answer { text, done, .. } => {
                if text.trim().is_empty() {
                    continue;
                }
                out.push(Row::Answer {
                    key,
                    rev: it.rev,
                    text: text.clone(),
                    streaming: !done,
                })
            }
            ChatBody::Note { text } => out.push(Row::Note {
                key,
                rev: it.rev,
                text: text.clone(),
            }),
            ChatBody::Tool {
                id,
                name,
                input,
                parent,
                state,
                output,
            } => {
                let view = tool_view(name, input, output, *state, cwd);
                if let Some(at) = parent.as_ref().and_then(|p| agents.get(p)) {
                    if let Some(Row::Tool { rev, children, .. }) = out.get_mut(*at) {
                        *rev = (*rev).max(it.rev);
                        children.push(view);
                        continue;
                    }
                }
                if view.kind == ToolKind::Read {
                    if let Some(Row::Group {
                        rev,
                        tools,
                        running,
                        summary,
                        ..
                    }) = out.last_mut()
                    {
                        *rev = (*rev).max(it.rev);
                        *running |= view.state == ToolState::Running;
                        tools.push(view);
                        *summary = group_summary(tools);
                        continue;
                    }
                    out.push(Row::Group {
                        key: format!("g{}", it.n),
                        rev: it.rev,
                        summary: group_summary(std::slice::from_ref(&view)),
                        running: view.state == ToolState::Running,
                        tools: vec![view],
                    });
                    continue;
                }
                if view.kind == ToolKind::Agent {
                    agents.insert(id.clone(), out.len());
                }
                out.push(Row::Tool {
                    key,
                    rev: it.rev,
                    tool: view,
                    children: Vec::new(),
                });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------
// Questions.

/// One multiple-choice question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuestionView {
    pub question: String,
    pub header: String,
    pub multi: bool,
    /// (label, description).
    pub options: Vec<(String, String)>,
}

/// How a question is shown (a card above the box).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AskView {
    pub id: String,
    pub kind: AskKind,
    /// `Claude wants to run npm test`.
    pub title: String,
    /// The command, the file's diff, the plan…
    pub detail: ToolDetail,
    pub questions: Vec<QuestionView>,
}

/// The card for a question. `agent`: what to call the agent (`Claude`).
pub fn ask_view(ask: &ChatAsk, agent: &str, cwd: &Path) -> AskView {
    let input = &ask.input;
    let view = tool_view(&ask.tool, input, "", ToolState::Running, cwd);
    let (title, detail) = match ask.kind() {
        AskKind::Questions => (format!("{agent} has a question"), ToolDetail::None),
        AskKind::Plan => (
            format!("{agent}'s plan is ready"),
            ToolDetail::Output {
                text: s(input, "plan").to_string(),
            },
        ),
        AskKind::Permission => {
            let what = match view.kind {
                ToolKind::Edit => format!("{} {}", view.verb.to_lowercase(), view.target),
                ToolKind::Command => format!("run {}", view.target),
                ToolKind::Read => format!("{} {}", view.verb.to_lowercase(), view.target),
                ToolKind::Web => format!("{} {}", view.verb.to_lowercase(), view.target),
                _ if view.target.is_empty() => format!("use {}", view.verb),
                _ => format!("use {} ({})", view.verb, view.target),
            };
            let detail = match &view.detail {
                ToolDetail::Output { .. } if view.kind == ToolKind::Command => ToolDetail::Output {
                    text: s(input, "command").to_string(),
                },
                d @ ToolDetail::Diff { .. } => d.clone(),
                _ => ToolDetail::None,
            };
            (format!("{agent} wants to {what}"), detail)
        }
    };
    let questions = input
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|q| QuestionView {
            question: s(q, "question").to_string(),
            header: s(q, "header").to_string(),
            multi: q
                .get("multiSelect")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            options: q
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|o| (s(o, "label").to_string(), s(o, "description").to_string()))
                .collect(),
        })
        .collect();
    AskView {
        id: ask.id.clone(),
        kind: ask.kind(),
        title,
        detail,
        questions,
    }
}

/// The input to send back when allowing `ask` with `answers` (multiple-choice questions
/// get them added).
pub fn answered_input(ask: &ChatAsk, answers: &BTreeMap<String, String>) -> Value {
    let mut input = ask.input.clone();
    if let Some(o) = input.as_object_mut() {
        o.insert("answers".into(), json!(answers));
    }
    input
}

/// Display name of a permission mode.
pub fn mode_label(mode: &str) -> String {
    match mode {
        "default" | "manual" | "" => "Ask before edits".into(),
        "auto" => "Auto".into(),
        "acceptEdits" => "Accept edits".into(),
        "plan" => "Plan".into(),
        "bypassPermissions" => "Allow everything".into(),
        other => other.to_string(),
    }
}

/// The modes offered under the box. `auto`: Claude Code decides what's safe to run by
/// itself (its classifier, with the user's `autoMode` rules) and asks about the rest.
pub const MODES: &[&str] = &["default", "auto", "acceptEdits", "plan"];

/// `12k / 200k (6%)`.
pub fn context_label(used: u64, max: u64) -> String {
    let k = |n: u64| {
        if n >= 1_000_000 {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        } else if n >= 1000 {
            format!("{}k", n / 1000)
        } else {
            n.to_string()
        }
    };
    if used == 0 {
        return String::new();
    }
    if max == 0 {
        return format!("{} tokens", k(used));
    }
    let pct = (used as f64 / max as f64 * 100.0).round() as u64;
    format!("{} / {} ({pct}%)", k(used), k(max))
}

/// `$0.42`.
pub fn cost_label(usd: f64) -> String {
    if usd <= 0.0 {
        String::new()
    } else if usd < 0.01 {
        "<$0.01".into()
    } else {
        format!("${usd:.2}")
    }
}

// ---------------------------------------------------------------------------------------
// The chat as text (the terminal dashboard).

const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const CYAN: &str = "\x1b[36m";
const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const RESET: &str = "\x1b[0m";

fn width_of(s: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(s)
}

/// Wrap plain text to `width` columns.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut out = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for word in line.split_inclusive(' ') {
            if width_of(&cur) + width_of(word.trim_end()) > width && !cur.is_empty() {
                out.push(cur.trim_end().to_string());
                cur = String::new();
            }
            // A word longer than the line: cut it.
            let mut w = word.to_string();
            while width_of(&w) > width {
                let mut head = String::new();
                for c in w.chars() {
                    if width_of(&head) + unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
                        > width
                    {
                        break;
                    }
                    head.push(c);
                }
                let rest = w[head.len()..].to_string();
                out.push(head);
                w = rest;
            }
            cur.push_str(&w);
        }
        out.push(cur.trim_end().to_string());
    }
    out
}

fn tool_text(t: &ToolView) -> String {
    let icon = match t.kind {
        ToolKind::Edit => "✎",
        ToolKind::Command => "$",
        ToolKind::Read => "▸",
        ToolKind::Web => "◍",
        ToolKind::Agent => "⑂",
        ToolKind::Todo => "☐",
        ToolKind::Question => "?",
        ToolKind::Plan => "▤",
        ToolKind::Other => "⚙",
    };
    let state = match t.state {
        ToolState::Running => format!(" {YELLOW}…{RESET}"),
        ToolState::Error => format!(" {RED}✗{RESET}"),
        ToolState::Stopped => format!(" {DIM}(stopped){RESET}"),
        ToolState::Ok if t.kind == ToolKind::Command => format!(" {GREEN}✓{RESET}"),
        ToolState::Ok => String::new(),
    };
    let stat = if t.stat.is_empty() {
        String::new()
    } else {
        format!("  {DIM}{}{RESET}", t.stat)
    };
    let target = if t.target.is_empty() {
        String::new()
    } else {
        format!(" {}", t.target)
    };
    format!("{DIM}{icon}{RESET} {}{target}{stat}{state}", t.verb)
}

/// The chat as coloured text lines (ANSI), `width` columns wide.
pub fn text_lines(items: &[ChatItem], cwd: &Path, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let width = width.max(10);
    for row in rows(items, cwd) {
        if !out.is_empty() {
            out.push(String::new());
        }
        match &row {
            Row::User { text, images, .. } => {
                let mut t = text.clone();
                if *images > 0 {
                    t.push_str(&format!(" [{}]", plural(*images, "image", "images")));
                }
                for (i, l) in wrap(&t, width - 2).into_iter().enumerate() {
                    let mark = if i == 0 { "›" } else { " " };
                    out.push(format!("{CYAN}{BOLD}{mark}{RESET} {BOLD}{l}{RESET}"));
                }
            }
            Row::Answer { text, .. } => out.extend(wrap(text, width)),
            Row::Note { text, .. } => out.extend(
                wrap(text, width)
                    .into_iter()
                    .map(|l| format!("{DIM}{l}{RESET}")),
            ),
            Row::Tool { tool, children, .. } => {
                out.push(tool_text(tool));
                for c in children.iter().rev().take(3).rev() {
                    out.push(format!("  {}", tool_text(c)));
                }
            }
            Row::Group {
                summary, running, ..
            } => {
                let state = if *running {
                    format!(" {YELLOW}…{RESET}")
                } else {
                    String::new()
                };
                out.push(format!("{DIM}▸{RESET} {summary}{state}"));
            }
        }
    }
    out
}

/// The lines under the chat: pending questions and how to answer them, or what's queued.
pub fn footer_lines(meta: &ChatMeta, agent: &str, cwd: &Path, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ask) = meta.asks.first() {
        let v = ask_view(ask, agent, cwd);
        out.push(format!("{YELLOW}{BOLD}{}{RESET}", v.title));
        match v.kind {
            AskKind::Questions => {
                if let Some(q) = v.questions.first() {
                    out.extend(wrap(&q.question, width));
                    let opts: Vec<String> = q
                        .options
                        .iter()
                        .enumerate()
                        .map(|(i, (l, _))| format!("{BOLD}{}{RESET} {l}", i + 1))
                        .collect();
                    out.push(opts.join("  "));
                }
            }
            AskKind::Plan => out.push(format!(
                "{BOLD}1{RESET} approve  {BOLD}3{RESET} keep planning"
            )),
            AskKind::Permission => out.push(format!(
                "{BOLD}1{RESET} allow once  {BOLD}2{RESET} always allow  {BOLD}3{RESET} deny"
            )),
        }
    } else if !meta.queued.is_empty() {
        out.push(format!(
            "{DIM}{} queued{RESET}",
            plural(meta.queued.len(), "message", "messages")
        ));
    }
    out
}

/// A full redraw of a terminal `rows` x `cols` showing the chat (newest at the bottom),
/// its pending question and a one-line message box holding `input`.
pub fn terminal_frame(
    items: &[ChatItem],
    meta: &ChatMeta,
    agent: &str,
    cwd: &Path,
    input: &str,
    (rows, cols): (u16, u16),
) -> Vec<u8> {
    let (rows, cols) = (rows.max(3) as usize, cols.max(10) as usize);
    let mut bottom = footer_lines(meta, agent, cwd, cols);
    let status = if !meta.live {
        format!("{DIM}type a message to continue this chat{RESET}")
    } else if meta.working {
        format!("{DIM}working… (Esc stops){RESET}")
    } else {
        format!("{DIM}type a message · Enter sends{RESET}")
    };
    if !status.is_empty() && meta.asks.is_empty() {
        bottom.push(status);
    }
    // The box: the end of what's typed if it's longer than the line.
    let room = cols.saturating_sub(3);
    let shown: String = {
        let chars: Vec<char> = input.chars().collect();
        let mut start = chars.len();
        let mut w = 0;
        while start > 0 {
            let cw = unicode_width::UnicodeWidthChar::width(chars[start - 1]).unwrap_or(0);
            if w + cw > room {
                break;
            }
            w += cw;
            start -= 1;
        }
        chars[start..].iter().collect()
    };
    bottom.push(format!("{CYAN}›{RESET} {shown}"));
    let body_rows = rows.saturating_sub(bottom.len() + 1);
    let lines = text_lines(items, cwd, cols);
    let start = lines.len().saturating_sub(body_rows);
    let mut out = String::from("\x1b[?25l\x1b[H\x1b[2J");
    for (i, l) in lines[start..].iter().enumerate() {
        out.push_str(&format!("\x1b[{};1H{l}{RESET}", i + 1));
    }
    let first = rows - bottom.len() + 1;
    out.push_str(&format!(
        "\x1b[{};1H{DIM}{}{RESET}",
        first - 1,
        "─".repeat(cols)
    ));
    for (i, l) in bottom.iter().enumerate() {
        out.push_str(&format!("\x1b[{};1H{l}{RESET}", first + i));
    }
    let cursor_col = 3 + width_of(&shown);
    out.push_str(&format!("\x1b[{rows};{cursor_col}H\x1b[?25h"));
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tool(id: &str, name: &str, input: Value) -> ChatEvent {
        ChatEvent::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
            parent: None,
        }
    }

    fn done(id: &str, output: &str) -> ChatEvent {
        ChatEvent::ToolResult {
            id: id.into(),
            output: output.into(),
            error: false,
        }
    }

    fn turn_end() -> ChatEvent {
        ChatEvent::TurnEnd {
            cost_usd: Some(0.5),
            context_max: Some(200_000),
            error: None,
        }
    }

    fn ask(id: &str, tool: &str, input: Value) -> ChatAsk {
        ChatAsk {
            id: id.into(),
            tool: tool.into(),
            input,
            tool_use_id: Some(format!("t-{id}")),
            suggestions: Value::Null,
        }
    }

    #[test]
    fn a_turn_sends_streams_and_ends() {
        let mut c = ChatState::new(None);
        c.started();
        let fx = c.send("add a test", vec![]);
        assert_eq!(fx.send.len(), 1);
        assert_eq!(
            fx.status.as_ref().and_then(|s| s.status),
            Some(Status::Running)
        );
        assert_eq!(
            fx.status.and_then(|s| s.prompt).as_deref(),
            Some("add a test")
        );
        assert!(c.is_working());

        c.apply(ChatEvent::TextDelta {
            key: "m1:0".into(),
            text: "I'll ".into(),
        });
        c.apply(ChatEvent::TextDelta {
            key: "m1:0".into(),
            text: "look.".into(),
        });
        let rows_now = rows(c.items(), Path::new("/"));
        assert!(
            matches!(&rows_now[1], Row::Answer { text, streaming: true, .. } if text == "I'll look.")
        );
        c.apply(ChatEvent::Text {
            msg: "m1".into(),
            text: "I'll look.".into(),
        });
        let rows_now = rows(c.items(), Path::new("/"));
        assert!(matches!(
            &rows_now[1],
            Row::Answer {
                streaming: false,
                ..
            }
        ));
        assert_eq!(
            rows_now.len(),
            2,
            "the final text replaces the streamed one"
        );

        let fx = c.apply(turn_end());
        assert_eq!(fx.status.and_then(|s| s.status), Some(Status::Done));
        assert!(!c.is_working());
        assert_eq!(c.meta().cost_usd, 0.5);
        assert_eq!(c.meta().context_max, 200_000);
    }

    #[test]
    fn messages_sent_while_working_wait_their_turn() {
        let mut c = ChatState::new(None);
        c.started();
        c.send("first", vec![]);
        let fx = c.send("second", vec![]);
        assert!(fx.send.is_empty(), "queued, not sent");
        assert_eq!(c.meta().queued.len(), 1);
        let third = c.send("third", vec![]);
        assert!(third.send.is_empty());
        let n = c.meta().queued[1].n;
        assert_eq!(c.unqueue(n).as_deref(), Some("third"));

        let fx = c.apply(turn_end());
        assert!(matches!(&fx.send[..], [ChatCommand::Send { text, .. }] if text == "second"));
        assert_eq!(fx.status.and_then(|s| s.status), Some(Status::Running));
        assert!(c.is_working());
        assert!(c.meta().queued.is_empty());
    }

    #[test]
    fn stop_interrupts_and_takes_the_queue_back() {
        let mut c = ChatState::new(None);
        c.started();
        c.send("work", vec![]);
        c.send("later", vec![]);
        c.apply(tool("t1", "Bash", json!({"command": "sleep 100"})));
        let (fx, taken) = c.stop();
        assert_eq!(fx.send, vec![ChatCommand::Interrupt]);
        assert_eq!(taken, vec!["later".to_string()]);
        let fx = c.apply(ChatEvent::TurnEnd {
            cost_usd: None,
            context_max: None,
            error: Some("error_during_execution".into()),
        });
        assert!(fx.send.is_empty());
        let r = rows(c.items(), Path::new("/"));
        assert!(matches!(&r[1], Row::Tool { tool, .. } if tool.state == ToolState::Stopped));
        assert!(matches!(r.last(), Some(Row::Note { text, .. }) if text == "Stopped."));
    }

    #[test]
    fn permission_questions_wait_for_me() {
        let mut c = ChatState::new(None);
        c.started();
        c.send("edit it", vec![]);
        c.apply(tool("t-a1", "Bash", json!({"command": "rm -rf build"})));
        let fx = c.apply(ChatEvent::Ask(ask(
            "a1",
            "Bash",
            json!({"command": "rm -rf build"}),
        )));
        assert_eq!(fx.status.and_then(|s| s.status), Some(Status::Waiting));
        assert_eq!(c.asks().len(), 1);
        assert!(c.answer("nope", ChatAnswer::Allow).is_none());
        let fx = c.answer("a1", ChatAnswer::AllowAlways).unwrap();
        assert_eq!(fx.status, Some(StatusEvent::resumed_after_waiting()));
        assert!(matches!(
            &fx.send[..],
            [ChatCommand::Answer {
                answer: ChatAnswer::AllowAlways,
                ..
            }]
        ));
        assert!(c.asks().is_empty());
        // The same thing again is allowed without asking (no suggestion to pass on).
        let fx = c.apply(ChatEvent::Ask(ask(
            "a2",
            "Bash",
            json!({"command": "rm -rf build"}),
        )));
        assert!(matches!(
            &fx.send[..],
            [ChatCommand::Answer {
                answer: ChatAnswer::Allow,
                ..
            }]
        ));
        assert!(c.asks().is_empty());
        // Something else still asks.
        c.apply(ChatEvent::Ask(ask(
            "a3",
            "Bash",
            json!({"command": "rm -rf /"}),
        )));
        assert_eq!(c.asks().len(), 1);
        // The turn ending drops it.
        c.apply(turn_end());
        assert!(c.asks().is_empty());
    }

    #[test]
    fn approving_a_plan_leaves_plan_mode() {
        let mut c = ChatState::new(None);
        c.started();
        c.set_mode("plan");
        c.send("plan it", vec![]);
        c.apply(ChatEvent::Ask(ask(
            "p",
            "ExitPlanMode",
            json!({"plan": "1. do it"}),
        )));
        let fx = c.answer("p", ChatAnswer::Allow).unwrap();
        assert_eq!(
            fx.send.last(),
            Some(&ChatCommand::SetMode("default".into()))
        );
        assert_eq!(c.meta().mode, "default");
    }

    #[test]
    fn reads_fold_into_one_row_and_edits_show_their_diff() {
        let mut c = ChatState::new(None);
        let cwd = PathBuf::from("/repo");
        c.started();
        c.send("go", vec![]);
        c.apply(tool("r1", "Read", json!({"file_path": "/repo/src/a.rs"})));
        c.apply(done("r1", "..."));
        c.apply(tool("r2", "Read", json!({"file_path": "/repo/src/b.rs"})));
        c.apply(tool("g1", "Grep", json!({"pattern": "expired"})));
        c.apply(done("g1", "src/a.rs:3"));
        c.apply(tool(
            "e1",
            "Edit",
            json!({"file_path": "/repo/src/a.rs", "old_string": "a\nb\n", "new_string": "a\nc\nd\n"}),
        ));
        c.apply(done("e1", "ok"));
        c.apply(tool("b1", "Bash", json!({"command": "npm test -- login"})));
        c.apply(done("b1", "42 passed"));
        let r = rows(c.items(), &cwd);
        assert_eq!(r.len(), 4, "{r:#?}");
        match &r[1] {
            Row::Group {
                summary,
                tools,
                running,
                ..
            } => {
                assert_eq!(summary, "Read 2 files · searched \"expired\"");
                assert_eq!(tools.len(), 3);
                assert!(*running, "b.rs is still being read");
            }
            other => panic!("{other:?}"),
        }
        match &r[2] {
            Row::Tool { tool, .. } => {
                assert_eq!(tool.kind, ToolKind::Edit);
                assert_eq!(tool.target, "src/a.rs");
                assert_eq!(tool.stat, "+2 −1");
                let ToolDetail::Diff { diff } = &tool.detail else {
                    panic!()
                };
                assert_eq!(
                    diff.lines,
                    vec![
                        (' ', "a".to_string()),
                        ('-', "b".to_string()),
                        ('+', "c".to_string()),
                        ('+', "d".to_string())
                    ]
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(&r[3], Row::Tool { tool, .. } if tool.target == "npm test -- login" && tool.state == ToolState::Ok)
        );
    }

    #[test]
    fn sub_agent_steps_sit_inside_its_row() {
        let mut c = ChatState::new(None);
        c.started();
        c.send("go", vec![]);
        c.apply(tool("task", "Task", json!({"description": "look around"})));
        c.apply(ChatEvent::ToolUse {
            id: "inner".into(),
            name: "Read".into(),
            input: json!({"file_path": "/x"}),
            parent: Some("task".into()),
        });
        let r = rows(c.items(), Path::new("/"));
        assert_eq!(r.len(), 2);
        assert!(matches!(&r[1], Row::Tool { tool, children, .. }
            if tool.target == "look around" && children.len() == 1));
    }

    #[test]
    fn questions_and_their_answers() {
        let a = ask(
            "q",
            "AskUserQuestion",
            json!({"questions": [{"question": "Which color?", "header": "Color", "multiSelect": false,
                "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}]}]}),
        );
        let v = ask_view(&a, "Claude", Path::new("/"));
        assert_eq!(v.kind, AskKind::Questions);
        assert_eq!(v.questions[0].options[1], ("Blue".into(), "cool".into()));
        let mut answers = BTreeMap::new();
        answers.insert("Which color?".to_string(), "Blue".to_string());
        assert_eq!(
            answered_input(&a, &answers)["answers"]["Which color?"],
            "Blue"
        );

        let p = ask("p", "Bash", json!({"command": "npm test"}));
        let v = ask_view(&p, "Claude", Path::new("/"));
        assert_eq!(v.title, "Claude wants to run npm test");
        let e = ask(
            "e",
            "Edit",
            json!({"file_path": "/r/db/schema.sql", "old_string": "x", "new_string": "y"}),
        );
        let v = ask_view(&e, "Claude", Path::new("/r"));
        assert_eq!(v.title, "Claude wants to edit db/schema.sql");
        assert!(matches!(v.detail, ToolDetail::Diff { .. }));
    }

    #[test]
    fn saved_and_restored() {
        let mut c = ChatState::new(Some("opus".into()));
        c.started();
        c.send("hi", vec![]);
        c.apply(tool("t", "Bash", json!({"command": "sleep 9"})));
        c.apply(ChatEvent::TextDelta {
            key: "m:0".into(),
            text: "half".into(),
        });
        c.apply(ChatEvent::TurnEnd {
            cost_usd: Some(1.0),
            context_max: None,
            error: None,
        });
        let saved = serde_json::to_string(&c.saved()).unwrap();
        let mut back = ChatState::restore(serde_json::from_str(&saved).unwrap());
        assert_eq!(back.items().len(), 3);
        assert!(back.items().iter().all(|i| !matches!(
            i.body,
            ChatBody::Tool {
                state: ToolState::Running,
                ..
            }
        )));
        assert!(!back.is_live());
        back.started();
        back.apply(ChatEvent::TurnEnd {
            cost_usd: Some(0.25),
            context_max: None,
            error: None,
        });
        assert_eq!(back.meta().cost_usd, 1.25, "earlier runs' cost is kept");
        assert_eq!(back.meta().model.as_deref(), Some("opus"));
        // New entries continue after the old ones.
        back.send("again", vec![]);
        let ns: Vec<u64> = back.items().iter().map(|i| i.n).collect();
        assert!(ns.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn the_process_ending_cuts_things_off() {
        let mut c = ChatState::new(None);
        c.started();
        c.send("hi", vec![]);
        c.apply(ChatEvent::Ask(ask("a", "Bash", json!({"command": "x"}))));
        let fx = c.ended(Some(1), false, "boom");
        assert_eq!(fx.status.and_then(|s| s.status), Some(Status::Idle));
        assert!(!c.meta().live && c.asks().is_empty());
        assert!(matches!(&c.items().last().unwrap().body,
            ChatBody::Note { text } if text.contains("exit code 1") && text.contains("boom")));
        let before = c.items().len();
        c.started();
        c.ended(None, true, "");
        assert_eq!(
            c.items().len(),
            before,
            "stopping it on purpose adds no note"
        );
    }

    #[test]
    fn terminal_only_commands_are_left_out() {
        let mut c = ChatState::new(None);
        c.apply(ChatEvent::Started {
            native_id: "x".into(),
            model: Some("opus".into()),
            mode: Some("default".into()),
            commands: vec![
                "compact".into(),
                "config".into(),
                "my-skill".into(),
                "login".into(),
            ],
        });
        let names: Vec<String> = c.meta().commands.into_iter().map(|c| c.name).collect();
        assert_eq!(names, vec!["compact", "my-skill"]);
    }

    #[test]
    fn as_text_for_the_dashboard() {
        let mut c = ChatState::new(None);
        c.started();
        c.send("add a test for the expired-token case", vec![]);
        c.apply(tool("b", "Bash", json!({"command": "npm test"})));
        c.apply(done("b", "ok"));
        c.apply(ChatEvent::Text {
            msg: "m".into(),
            text: "Done. All tests pass.".into(),
        });
        c.apply(ChatEvent::Ask(ask(
            "a",
            "Bash",
            json!({"command": "git push"}),
        )));
        let plain = |v: Vec<String>| -> Vec<String> {
            v.into_iter()
                .map(|l| {
                    let mut out = String::new();
                    let mut esc = false;
                    for ch in l.chars() {
                        match (esc, ch) {
                            (false, '\x1b') => esc = true,
                            (true, 'm') => esc = false,
                            (true, _) => {}
                            (false, c) => out.push(c),
                        }
                    }
                    out
                })
                .collect()
        };
        let lines = plain(text_lines(c.items(), Path::new("/"), 30));
        assert_eq!(lines[0], "› add a test for the");
        assert_eq!(lines[1], "  expired-token case");
        assert!(lines.contains(&"$ Run npm test ✓".to_string()), "{lines:?}");
        assert_eq!(lines.last().unwrap(), "Done. All tests pass.");
        let foot = plain(footer_lines(&c.meta(), "Claude", Path::new("/"), 40));
        assert_eq!(foot[0], "Claude wants to run git push");
        assert_eq!(foot[1], "1 allow once  2 always allow  3 deny");
        let frame = String::from_utf8(terminal_frame(
            c.items(),
            &c.meta(),
            "Claude",
            Path::new("/"),
            "hello",
            (12, 40),
        ))
        .unwrap();
        assert!(frame.contains("hello"));
    }

    #[test]
    fn labels() {
        assert_eq!(context_label(12_345, 200_000), "12k / 200k (6%)");
        assert_eq!(context_label(0, 200_000), "");
        assert_eq!(cost_label(0.0), "");
        assert_eq!(cost_label(0.421), "$0.42");
        assert_eq!(mode_label("acceptEdits"), "Accept edits");
        assert_eq!(wrap("aaaa bbbb cccc", 9), vec!["aaaa bbbb", "cccc"]);
        assert_eq!(wrap("abcdefghijkl", 8), vec!["abcdefgh", "ijkl"]);
        assert_eq!(clip_middle("abcdefghij", 4).lines().next(), Some("ab"));
    }
}
