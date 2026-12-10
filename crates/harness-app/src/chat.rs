//! A chat in the app (M13): the daemon's chat entries turned into what the page draws, and
//! the live link that follows a chat. The page gets patches: only the rows that changed
//! since the last one (by key and rev), the order of the rows when it changed, and the
//! small parts (header numbers, question cards, the box) every time.

use crate::markdown;
use harness_client::{ChatStart, Client};
use harness_core::chat::{
    ask_view, context_label, cost_label, mode_label, rows, AskKind, AskView, ChatItem, ChatMeta,
    ChatUpdate, ModelChoice, Row, SlashCommand, ToolDetail, MAX_ITEMS, MODES,
};
use serde::Serialize;
use std::collections::HashMap;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// One row as the page gets it: the row, and for an answer its Markdown as safe HTML.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RowOut {
    #[serde(flatten)]
    pub row: Row,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
}

/// The numbers next to the chat's header.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct HeadView {
    pub working: bool,
    /// The agent's process is running.
    pub live: bool,
    /// `12k / 200k (6%)` (empty before the first answer).
    pub context: String,
    /// `$0.42` (empty while nothing was spent).
    pub cost: String,
}

/// A question card above the box.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AskCard {
    #[serde(flatten)]
    pub view: AskView,
    /// A plan, as HTML.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueuedChip {
    pub n: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModeChoice {
    pub value: String,
    pub label: String,
}

/// The message box and what's under it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BoxView {
    pub placeholder: String,
    /// Messages sent while the agent works; they go in when the step ends.
    pub queued: Vec<QueuedChip>,
    /// `/` commands.
    pub commands: Vec<SlashCommand>,
    pub models: Vec<ModelChoice>,
    /// The model picked (`default`: the tool's own).
    pub model: String,
    pub modes: Vec<ModeChoice>,
    pub mode: String,
    /// Stop is offered.
    pub can_stop: bool,
}

/// A change to a chat view.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatPatch {
    /// Start again from nothing (the first patch).
    pub reset: bool,
    /// Every row's key, in order, when rows came, went or moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<Vec<String>>,
    /// The rows that are new or changed.
    pub rows: Vec<RowOut>,
    pub head: HeadView,
    pub asks: Vec<AskCard>,
    #[serde(rename = "box")]
    pub composer: BoxView,
    /// The chat's folder (for `@` files).
    pub cwd: String,
    /// What the agent is called (`Claude`).
    pub agent: String,
    /// In the session list (a past chat isn't until something is typed into it).
    pub listed: bool,
}

/// A chat as the page last saw it.
pub struct ChatDoc {
    items: Vec<ChatItem>,
    meta: ChatMeta,
    cwd: PathBuf,
    agent: String,
    listed: bool,
    /// The rev of each row the page has.
    sent: HashMap<String, u64>,
    order: Vec<String>,
    started: bool,
}

impl ChatDoc {
    pub fn new(start: ChatStart) -> Self {
        let mut items = start.items;
        items.sort_by_key(|i| i.n);
        Self {
            items,
            meta: start.meta,
            cwd: start.cwd,
            agent: start.agent,
            listed: start.live,
            sent: HashMap::new(),
            order: Vec::new(),
            started: false,
        }
    }

    /// Take in the daemon's changes.
    pub fn apply(&mut self, u: ChatUpdate) {
        for it in u.items {
            match self.items.binary_search_by_key(&it.n, |i| i.n) {
                Ok(at) => self.items[at] = it,
                Err(at) => self.items.insert(at, it),
            }
        }
        if self.items.len() > MAX_ITEMS {
            let drop = self.items.len() - MAX_ITEMS;
            self.items.drain(..drop);
        }
        self.meta = u.meta;
    }

    pub fn meta(&self) -> &ChatMeta {
        &self.meta
    }

    /// What changed since the last patch.
    pub fn patch(&mut self) -> ChatPatch {
        let reset = !self.started;
        self.started = true;
        let all = rows(&self.items, &self.cwd);
        let order: Vec<String> = all.iter().map(|r| r.key().to_string()).collect();
        let mut out = Vec::new();
        for row in all {
            let key = row.key().to_string();
            if self.sent.get(&key) == Some(&row.rev()) {
                continue;
            }
            self.sent.insert(key, row.rev());
            let html = match &row {
                Row::Answer { text, .. } => Some(markdown::to_html(text)),
                _ => None,
            };
            out.push(RowOut { row, html });
        }
        self.sent.retain(|k, _| order.contains(k));
        let order = (reset || order != self.order).then(|| {
            self.order = order.clone();
            order
        });
        ChatPatch {
            reset,
            order,
            rows: out,
            head: self.head(),
            asks: self.asks(),
            composer: self.composer(),
            cwd: self.cwd.display().to_string(),
            agent: self.agent.clone(),
            listed: self.listed,
        }
    }

    fn head(&self) -> HeadView {
        let m = &self.meta;
        HeadView {
            working: m.working,
            live: m.live,
            context: context_label(m.context, m.context_max),
            cost: cost_label(m.cost_usd),
        }
    }

    fn asks(&self) -> Vec<AskCard> {
        self.meta
            .asks
            .iter()
            .map(|a| {
                let view = ask_view(a, &self.agent, &self.cwd);
                let html = match (&view.kind, &view.detail) {
                    (AskKind::Plan, ToolDetail::Output { text }) => Some(markdown::to_html(text)),
                    _ => None,
                };
                AskCard { view, html }
            })
            .collect()
    }

    fn composer(&self) -> BoxView {
        let m = &self.meta;
        let placeholder = if !self.listed || !m.live && !m.working {
            "Type to continue this chat…"
        } else if m.working {
            "Send another message: it goes in when this step ends…"
        } else {
            "Ask, plan or build…"
        };
        let model = m.model.clone().unwrap_or_else(|| "default".into());
        let mut models = m.models.clone();
        if models.is_empty() {
            models.push(ModelChoice {
                value: "default".into(),
                label: "Default".into(),
                description: String::new(),
            });
        }
        if !models.iter().any(|c| c.value == model) {
            models.push(ModelChoice {
                value: model.clone(),
                label: model.clone(),
                description: String::new(),
            });
        }
        let mut modes: Vec<ModeChoice> = MODES
            .iter()
            .map(|v| ModeChoice {
                value: v.to_string(),
                label: mode_label(v),
            })
            .collect();
        let mode = if m.mode.is_empty() {
            "default".to_string()
        } else {
            m.mode.clone()
        };
        if !modes.iter().any(|c| c.value == mode) {
            modes.push(ModeChoice {
                value: mode.clone(),
                label: mode_label(&mode),
            });
        }
        BoxView {
            placeholder: placeholder.into(),
            queued: m
                .queued
                .iter()
                .map(|q| QueuedChip {
                    n: q.n,
                    text: q.text.clone(),
                })
                .collect(),
            commands: m.commands.clone(),
            models,
            model,
            modes,
            mode,
            can_stop: m.working,
        }
    }
}

/// A chat followed live: every change goes to `on_patch` until it's dropped.
pub struct ChatBridge {
    stream: UnixStream,
    closing: Arc<AtomicBool>,
}

impl ChatBridge {
    /// Open chat `id`. The first patch (everything so far) goes to `on_patch` before this
    /// returns. A chat in the session list is then followed (the bridge is returned);
    /// a past chat isn't (`None`). `on_end` runs once if the link ends by itself.
    pub fn open(
        client: &Client,
        id: &str,
        mut on_patch: impl FnMut(ChatPatch) + Send + 'static,
        on_end: impl FnOnce() + Send + 'static,
    ) -> anyhow::Result<Option<ChatBridge>> {
        let (start, mut stream) = client.chat_open(id)?;
        let listed = start.live;
        let mut doc = ChatDoc::new(start);
        on_patch(doc.patch());
        if !listed {
            return Ok(None);
        }
        let closing = Arc::new(AtomicBool::new(false));
        let handle = stream.stream().try_clone()?;
        let stop = Arc::clone(&closing);
        std::thread::Builder::new()
            .name(format!("chat-{id}"))
            .spawn(move || {
                while let Ok(u) = stream.next_update() {
                    doc.apply(u);
                    on_patch(doc.patch());
                }
                if !stop.load(Ordering::SeqCst) {
                    on_end();
                }
            })?;
        Ok(Some(ChatBridge {
            stream: handle,
            closing,
        }))
    }
}

impl Drop for ChatBridge {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::chat::{ChatAsk, ChatBody, Queued, ToolState};
    use serde_json::json;

    fn item(n: u64, rev: u64, body: ChatBody) -> ChatItem {
        ChatItem { n, rev, body }
    }

    fn user(text: &str) -> ChatBody {
        ChatBody::User {
            text: text.into(),
            images: 0,
        }
    }

    fn answer(text: &str, done: bool) -> ChatBody {
        ChatBody::Answer {
            text: text.into(),
            done,
            key: String::new(),
        }
    }

    fn read(path: &str) -> ChatBody {
        ChatBody::Tool {
            id: format!("t-{path}"),
            name: "Read".into(),
            input: json!({ "file_path": path }),
            parent: None,
            state: ToolState::Ok,
            output: String::new(),
        }
    }

    fn start(items: Vec<ChatItem>, meta: ChatMeta) -> ChatStart {
        ChatStart {
            items,
            meta,
            cwd: "/p".into(),
            agent: "Claude".into(),
            live: true,
        }
    }

    fn keys(p: &ChatPatch) -> Vec<&str> {
        p.rows.iter().map(|r| r.row.key()).collect()
    }

    #[test]
    fn sends_only_what_changed() {
        let mut doc = ChatDoc::new(start(
            vec![item(1, 1, user("hi")), item(2, 2, answer("**Hel", false))],
            ChatMeta {
                live: true,
                working: true,
                ..Default::default()
            },
        ));
        let p = doc.patch();
        assert!(p.reset);
        assert_eq!(p.order.as_deref().unwrap(), ["i1", "i2"]);
        assert_eq!(keys(&p), ["i1", "i2"]);
        assert!(p.rows[1].html.as_deref().unwrap().contains("**Hel"));
        assert!(p.composer.can_stop);
        assert!(p.composer.placeholder.starts_with("Send another message"));

        // Nothing new: no rows, no order.
        let p = doc.patch();
        assert!(!p.reset && p.order.is_none() && p.rows.is_empty());

        // The answer grows: just it, the order stays.
        doc.apply(ChatUpdate {
            items: vec![item(2, 5, answer("**Hello**", true))],
            meta: ChatMeta {
                live: true,
                rev: 5,
                ..Default::default()
            },
        });
        let p = doc.patch();
        assert!(p.order.is_none());
        assert_eq!(keys(&p), ["i2"]);
        assert_eq!(
            p.rows[0].html.as_deref(),
            Some("<p><strong>Hello</strong></p>\n")
        );
        assert_eq!(p.composer.placeholder, "Ask, plan or build…");
        assert!(!p.composer.can_stop);

        // Two reads fold into one row; the order changes.
        doc.apply(ChatUpdate {
            items: vec![item(3, 6, read("/p/a.rs")), item(4, 7, read("/p/b.rs"))],
            meta: ChatMeta {
                live: true,
                rev: 7,
                ..Default::default()
            },
        });
        let p = doc.patch();
        assert_eq!(p.order.as_deref().unwrap(), ["i1", "i2", "g3"]);
        assert_eq!(keys(&p), ["g3"]);
        match &p.rows[0].row {
            Row::Group { summary, tools, .. } => {
                assert_eq!(summary, "Read 2 files");
                assert_eq!(tools[1].target, "b.rs");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cards_box_and_numbers() {
        let ask = |id: &str, tool: &str, input: serde_json::Value| ChatAsk {
            id: id.into(),
            tool: tool.into(),
            input,
            tool_use_id: None,
            suggestions: json!([]),
        };
        let meta = ChatMeta {
            live: true,
            working: true,
            model: Some("claude-opus-4-1".into()),
            mode: "plan".into(),
            cost_usd: 0.4234,
            context: 12_000,
            context_max: 200_000,
            asks: vec![
                ask("r1", "Bash", json!({ "command": "npm test" })),
                ask(
                    "r2",
                    "ExitPlanMode",
                    json!({ "plan": "1. do <b>it</b>\n2. done" }),
                ),
            ],
            queued: vec![Queued {
                n: 3,
                text: "and then this".into(),
                images: Vec::new(),
            }],
            models: vec![ModelChoice {
                value: "default".into(),
                label: "Default".into(),
                description: String::new(),
            }],
            ..Default::default()
        };
        let mut doc = ChatDoc::new(start(Vec::new(), meta));
        let p = doc.patch();
        assert_eq!(p.head.context, "12k / 200k (6%)");
        assert_eq!(p.head.cost, "$0.42");
        assert_eq!(p.asks.len(), 2);
        assert_eq!(p.asks[0].view.title, "Claude wants to run npm test");
        assert!(p.asks[0].html.is_none());
        let plan = p.asks[1].html.as_deref().unwrap();
        assert!(
            plan.contains("<ol>") && plan.contains("&lt;b&gt;"),
            "{plan}"
        );
        assert_eq!(p.composer.queued[0].text, "and then this");
        // A model that isn't in the list is offered as itself.
        assert_eq!(p.composer.model, "claude-opus-4-1");
        assert!(p
            .composer
            .models
            .iter()
            .any(|m| m.value == "claude-opus-4-1"));
        assert_eq!(p.composer.mode, "plan");
        let labels: Vec<&str> = p.composer.modes.iter().map(|m| m.label.as_str()).collect();
        assert_eq!(labels, ["Ask before edits", "Auto", "Accept edits", "Plan"]);
        // A past chat.
        let mut doc = ChatDoc::new(ChatStart {
            live: false,
            ..start(Vec::new(), ChatMeta::default())
        });
        let p = doc.patch();
        assert!(!p.listed);
        assert_eq!(p.composer.placeholder, "Type to continue this chat…");
        assert_eq!(p.composer.model, "default");
    }
}
