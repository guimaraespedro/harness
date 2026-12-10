use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Lifecycle state of a session's agent process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionState {
    Running,
    Exited {
        code: Option<i32>,
    },
    /// The agent was still running when the harness daemon stopped (or crashed). Its saved
    /// screen can still be viewed.
    Stopped,
}

/// What the agent is doing, from the user's point of view. Only meaningful while the
/// session's process is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Working on something.
    Running,
    /// Finished a turn the user hasn't looked at yet.
    Done,
    /// Nothing happening, and the user has seen the latest result.
    #[default]
    Idle,
    /// Blocked on the user (e.g. a permission prompt).
    Waiting,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Done => "done",
            Status::Idle => "idle",
            Status::Waiting => "waiting",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "running" => Status::Running,
            "done" => Status::Done,
            "idle" => Status::Idle,
            "waiting" => Status::Waiting,
            _ => return None,
        })
    }
}

/// What a session runs: an AI agent, or a plain shell (a "terminal", M6). Terminals have
/// no status hooks, no notifications, no MCP servers and no resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    #[default]
    Agent,
    Terminal,
}

impl SessionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionKind::Agent => "agent",
            SessionKind::Terminal => "terminal",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "agent" => SessionKind::Agent,
            "terminal" => SessionKind::Terminal,
            _ => return None,
        })
    }
}

/// What clients know about a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub name: String,
    pub tool: String,
    pub cwd: PathBuf,
    pub command: Vec<String>,
    /// Unix timestamp (seconds) when the session was started.
    pub created_at: u64,
    pub state: SessionState,
    /// Number of clients currently attached.
    pub attached: usize,
    #[serde(default)]
    pub status: Status,
    /// Unix timestamp (seconds) of the last status change.
    #[serde(default)]
    pub status_since: u64,
    /// The tool's own conversation id (e.g. Claude Code's `session_id`), used to resume.
    #[serde(default)]
    pub native_id: Option<String>,
    /// Model asked for when the session was started (`None` = the tool's default).
    #[serde(default)]
    pub model: Option<String>,
    /// Extra arguments the tool was started with (passed again when resuming).
    #[serde(default)]
    pub args: Vec<String>,
    /// The name is a placeholder (the folder name) that the first prompt will replace.
    #[serde(default)]
    pub auto_title: bool,
    /// Set when harness created a git worktree for this session.
    #[serde(default)]
    pub worktree: Option<WorktreeInfo>,
    /// Agent or plain terminal.
    #[serde(default)]
    pub kind: SessionKind,
    /// The agent has finished a turn since it (re)started (so "idle" means "finished and
    /// seen", not "hasn't begun").
    #[serde(default)]
    pub finished_turn: bool,
    /// Runs as a chat (M13) rather than in the tool's own terminal view.
    #[serde(default)]
    pub chat: bool,
}

/// A git worktree harness created for a session (`w` / `harness new --worktree`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    /// The repository it was created from (its main folder).
    pub repo: PathBuf,
    pub branch: String,
}

impl SessionInfo {
    pub fn is_running(&self) -> bool {
        self.state == SessionState::Running
    }

    pub fn is_terminal(&self) -> bool {
        self.kind == SessionKind::Terminal
    }

    /// The program it runs, without its folder (e.g. `zsh` for a terminal).
    pub fn program(&self) -> String {
        self.command
            .first()
            .map(|p| {
                std::path::Path::new(p)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.clone())
            })
            .unwrap_or_else(|| self.tool.clone())
    }

    /// Short human status: `running`, `done`, `idle`, `waiting`, `exited (1)`, `killed`,
    /// `stopped`; `alive` for a terminal whose shell is running.
    pub fn status_label(&self) -> String {
        match &self.state {
            SessionState::Running if self.is_terminal() => "alive".to_string(),
            SessionState::Running => self.status.as_str().to_string(),
            SessionState::Exited { code: Some(c) } => format!("exited ({c})"),
            SessionState::Exited { code: None } => "killed".to_string(),
            SessionState::Stopped => "stopped".to_string(),
        }
    }
}

/// A snapshot of a session's visible screen, for previews.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenSnapshot {
    pub rows: u16,
    pub cols: u16,
    /// Escape sequences that draw the screen (with colours) on a blank terminal of
    /// `rows` x `cols`.
    pub formatted: String,
    /// Cursor (row, col).
    pub cursor: (u16, u16),
    /// How many lines up in the scrollback this view is (0 = the live screen).
    #[serde(default)]
    pub scrolled: usize,
}

/// Compact age: `42s`, `5m`, `3h`, `2d`.
pub fn format_age(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}
