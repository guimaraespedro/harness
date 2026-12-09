//! Daemon ⇄ client protocol: newline-delimited JSON over a Unix socket.
//!
//! Every connection starts with one [`Request`] line and gets one [`Response`] line.
//! After a successful `Attach`, the connection switches to a raw byte stream in both
//! directions: bytes from the client are typed into the agent, bytes from the daemon are
//! the agent's terminal output. Resizes for an attached session are sent on a separate
//! connection as a `Resize` request.

use crate::mcp::McpReport;
use crate::review::ReviewsReport;
use crate::session::{ScreenSnapshot, SessionInfo};
use crate::summary::SessionSummary;
use crate::todo::{Todo, TodoOp};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Ping,
    New {
        tool: String,
        #[serde(default)]
        args: Vec<String>,
        cwd: PathBuf,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
        /// The client's environment; the agent is started with it.
        #[serde(default)]
        env: BTreeMap<String, String>,
        cols: u16,
        rows: u16,
        /// Start it in a fresh git worktree of the repository `cwd` is in.
        #[serde(default)]
        worktree: bool,
        /// Branch to create for the worktree (default: `harness/<session id>`).
        #[serde(default)]
        branch: Option<String>,
        /// Started from this card ("Start"): the session is linked to it.
        #[serde(default)]
        todo: Option<i64>,
    },
    List,
    /// Every card on the board.
    Todos,
    /// Change the board. Answers `Response::Todo` with the card added or changed, or
    /// `Response::Ok` (`Delete`, `ClearDone`).
    Todo {
        op: TodoOp,
    },
    /// Attach to a session. A session that isn't running (stopped by a daemon restart, or
    /// exited) is resumed first, with the tool's own resume command, in `env`.
    Attach {
        id: String,
        cols: u16,
        rows: u16,
        #[serde(default)]
        env: BTreeMap<String, String>,
        /// Don't slip a bell into the stream when another session needs you (the
        /// dashboard's pane rings its own).
        #[serde(default)]
        quiet: bool,
    },
    Resize {
        id: String,
        cols: u16,
        rows: u16,
    },
    /// Kill a session (if it's running) and remove it from the list.
    Kill {
        id: String,
        /// Also remove the git worktree harness created for it (refused if it has
        /// uncommitted changes).
        #[serde(default)]
        delete_worktree: bool,
    },
    Rename {
        id: String,
        name: String,
    },
    /// The tools sessions can be started with.
    Tools,
    /// The visible screen of a session (for the dashboard preview), or the screen
    /// `scroll` lines up in its scrollback.
    Screen {
        id: String,
        #[serde(default)]
        scroll: usize,
    },
    /// Forwarded by `harness hook-event` from an agent CLI's hook.
    HookEvent {
        session: String,
        /// Per-boot token the daemon gave the agent; proves the event came from one of
        /// its agents.
        token: String,
        /// The hook's stdin, as the CLI wrote it.
        payload: String,
    },
    /// MCP servers configured for sessions' folders plus `folders`, with their health.
    /// Servers not checked yet get checked in the background.
    Mcp {
        #[serde(default)]
        folders: Vec<PathBuf>,
        /// Re-run every health check now.
        #[serde(default)]
        refresh: bool,
    },
    /// Session summaries (M10). With `start`, (re)write the ones that are missing or whose
    /// session printed something since, in the background with the summarizing CLI (in
    /// `env`); unchanged ones are answered from the cache. Without, just report where each
    /// is. Answers `Response::Summaries`, one per id found.
    Summarize {
        ids: Vec<String>,
        #[serde(default)]
        start: bool,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    /// The Reviews tab (M12): my open PRs and their reviews. With `refresh`, or when the
    /// list is older than ten minutes, `gh` (in `env`) is asked again in the background.
    /// Answers `Response::Reviews`.
    Reviews {
        #[serde(default)]
        refresh: bool,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    /// Review PRs (`owner/name#n` keys) with the reviewing CLI, in the background; with
    /// `all`, every PR that needs it (no review of its latest commit). Answers
    /// `Response::Reviews`.
    Review {
        #[serde(default)]
        prs: Vec<String>,
        #[serde(default)]
        all: bool,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    /// The local clone of a GitHub repo (`owner/name`), remembered for its PRs.
    ReviewFolder {
        repo: String,
        folder: PathBuf,
    },
    /// Open a PR's review as a normal session, continuing the reviewer's conversation when
    /// the CLI can. Answers `Response::Created` (the session already open, if there is one).
    ReviewDiscuss {
        pr: String,
        #[serde(default)]
        env: BTreeMap<String, String>,
        cols: u16,
        rows: u16,
    },
    /// Post `body` on the PR as one review comment (never an approval or "request
    /// changes"), with `gh`.
    ReviewPost {
        pr: String,
        body: String,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    /// Keep the connection open and receive [`Event`] lines (after a `Response::Ok`).
    /// With `notifications`, this client shows "needs you" notifications itself (the Mac
    /// app): the daemon doesn't show its own while such a watch is open.
    Watch {
        #[serde(default)]
        notifications: bool,
    },
    Shutdown,
}

/// Things the daemon tells watching clients as they happen (`Request::Watch`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // a few events a minute; not worth a Box
pub enum Event {
    /// A session started waiting for the user, or finished a turn. Sent whether or not a
    /// client is attached to it (`session.attached` says how many are).
    NeedsYou {
        session: SessionInfo,
        status: crate::session::Status,
    },
    /// Every review "Review all" started is done (`text`: `5 PRs reviewed — 2 have
    /// issues`).
    ReviewsDone { text: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Mcp {
        report: McpReport,
    },
    Pong {
        version: String,
        pid: u32,
    },
    Created {
        session: SessionInfo,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    Tools {
        tools: Vec<String>,
    },
    Todos {
        todos: Vec<Todo>,
    },
    /// The to-do that was added or changed.
    Todo {
        todo: Todo,
    },
    /// Sent right before the connection switches to raw attach mode.
    Attached {
        session: SessionInfo,
    },
    Screen {
        screen: ScreenSnapshot,
    },
    Summaries {
        summaries: Vec<SessionSummary>,
    },
    Reviews {
        report: ReviewsReport,
    },
    Ok,
    Error {
        message: String,
    },
}

/// Encode a message as one JSON line (with trailing newline).
pub fn encode_line<T: Serialize>(msg: &T) -> anyhow::Result<Vec<u8>> {
    let mut v = serde_json::to_vec(msg)?;
    v.push(b'\n');
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip() {
        let r = Request::Attach {
            id: "abc".into(),
            cols: 80,
            rows: 24,
            env: BTreeMap::new(),
            quiet: false,
        };
        let line = encode_line(&r).unwrap();
        assert_eq!(*line.last().unwrap(), b'\n');
        let back: Request = serde_json::from_slice(&line).unwrap();
        assert!(matches!(back, Request::Attach { id, cols: 80, rows: 24, .. } if id == "abc"));
    }
}
