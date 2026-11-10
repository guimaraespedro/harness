use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Lifecycle state of a session's agent process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionState {
    Running,
    Exited { code: Option<i32> },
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
}
