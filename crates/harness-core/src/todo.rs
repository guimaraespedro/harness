//! Per-project to-do lists (M9): what clients know about a to-do, and the rules for its
//! state and order. Shared by the daemon, the terminal dashboard, the Mac app and
//! `harness todo`, so they can't disagree.

use crate::session::{SessionInfo, SessionState, Status};
use crate::title::title_from_prompt;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One to-do. Stored in harness's database, never in the repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub id: i64,
    /// The project it belongs to (its root folder, see [`crate::listing::project_root`]).
    pub project: PathBuf,
    pub text: String,
    /// Order within the project (lower first).
    pub position: i64,
    /// Ticked off.
    pub done: bool,
    /// Unix time (seconds).
    pub created_at: u64,
    #[serde(default)]
    pub done_at: Option<u64>,
    /// The session started for it ("Start"). Cleared when that session is killed before
    /// the to-do is ticked.
    #[serde(default)]
    pub session: Option<String>,
}

/// Where a to-do stands, shown next to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoState {
    /// Not started (or its session was killed): can be started.
    Open,
    /// Its session is working, or waiting for the user.
    InProgress,
    /// Its session finished: look at what it did, then tick it.
    ToReview,
    /// Ticked off.
    Done,
}

impl TodoState {
    pub fn label(self) -> &'static str {
        match self {
            TodoState::Open => "open",
            TodoState::InProgress => "in progress",
            TodoState::ToReview => "to review",
            TodoState::Done => "done",
        }
    }

    /// The mark in front of it in lists.
    pub fn glyph(self) -> &'static str {
        match self {
            TodoState::Open => "○",
            TodoState::InProgress => "●",
            TodoState::ToReview => "◐",
            TodoState::Done => "✓",
        }
    }
}

/// The session a to-do was started in, if it's still around.
pub fn linked_session<'a>(t: &Todo, sessions: &'a [SessionInfo]) -> Option<&'a SessionInfo> {
    let id = t.session.as_deref()?;
    sessions.iter().find(|s| s.id == id)
}

/// The state of a to-do, from its linked session:
/// - ticked → *done* (whatever its session does);
/// - no session (never started, or killed) → *open*;
/// - its session is working or waiting for the user → *in progress*;
/// - its session finished its turn (unread or already seen), or isn't running any more
///   (ended, or stopped by a daemon restart) → *to review*.
///
/// A session that has just started and not finished anything yet counts as working.
pub fn todo_state(t: &Todo, sessions: &[SessionInfo]) -> TodoState {
    if t.done {
        return TodoState::Done;
    }
    let Some(s) = linked_session(t, sessions) else {
        return TodoState::Open;
    };
    match (&s.state, s.status) {
        (SessionState::Running, Status::Running | Status::Waiting) => TodoState::InProgress,
        (SessionState::Running, Status::Done) => TodoState::ToReview,
        (SessionState::Running, Status::Idle) if s.finished_turn => TodoState::ToReview,
        (SessionState::Running, Status::Idle) => TodoState::InProgress,
        (SessionState::Exited { .. } | SessionState::Stopped, _) => TodoState::ToReview,
    }
}

/// "Start" is offered only for open to-dos (a started one already has its session).
pub fn can_start(t: &Todo, sessions: &[SessionInfo]) -> bool {
    todo_state(t, sessions) == TodoState::Open
}

/// A project's to-dos as shown: the ones not done yet (in their order), then the done
/// ones (most recently ticked first).
pub fn project_todos<'a>(todos: &'a [Todo], project: &Path) -> (Vec<&'a Todo>, Vec<&'a Todo>) {
    let (mut done, mut open): (Vec<&Todo>, Vec<&Todo>) = todos
        .iter()
        .filter(|t| t.project == project)
        .partition(|t| t.done);
    open.sort_by_key(|t| (t.position, t.id));
    done.sort_by_key(|t| (std::cmp::Reverse(t.done_at.unwrap_or(0)), t.id));
    (open, done)
}

/// Projects that have to-dos, in order of their oldest one.
pub fn todo_projects(todos: &[Todo]) -> Vec<PathBuf> {
    let mut by_age: Vec<&Todo> = todos.iter().collect();
    by_age.sort_by_key(|t| (t.created_at, t.id));
    let mut out: Vec<PathBuf> = Vec::new();
    for t in by_age {
        if !out.contains(&t.project) {
            out.push(t.project.clone());
        }
    }
    out
}

/// `ids` (in order) with `id` moved to index `to` (clamped to the end).
pub fn reorder(ids: &[i64], id: i64, to: usize) -> Vec<i64> {
    let mut out: Vec<i64> = ids.iter().copied().filter(|x| *x != id).collect();
    if out.len() == ids.len() {
        return out; // not in the list
    }
    out.insert(to.min(out.len()), id);
    out
}

/// What a session started for a to-do is called: a short title from its text.
pub fn session_name(text: &str) -> String {
    title_from_prompt(text).unwrap_or_else(|| {
        let t: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() {
            "to-do".into()
        } else {
            t
        }
    })
}

/// A to-do's text, cleaned up: one line, trimmed. `None` if nothing is left.
pub fn clean_text(text: &str) -> Option<String> {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!t.is_empty()).then_some(t)
}

/// What can be done to the to-do list (`Request::Todo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TodoOp {
    /// Add at the end of the project's list.
    Add {
        project: PathBuf,
        text: String,
    },
    Edit {
        id: i64,
        text: String,
    },
    /// Tick (or untick) it.
    Done {
        id: i64,
        done: bool,
    },
    /// Move it to index `to` among its project's to-dos that aren't done.
    Move {
        id: i64,
        to: usize,
    },
    /// Delete it (no confirm).
    Delete {
        id: i64,
    },
    /// Delete every done to-do of the project.
    ClearDone {
        project: PathBuf,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionKind;

    fn todo(id: i64, pos: i64, done: bool, session: Option<&str>) -> Todo {
        Todo {
            id,
            project: PathBuf::from("/p"),
            text: format!("t{id}"),
            position: pos,
            done,
            created_at: id as u64,
            done_at: done.then_some(100 + id as u64),
            session: session.map(String::from),
        }
    }

    fn session(state: SessionState, status: Status, finished_turn: bool) -> SessionInfo {
        SessionInfo {
            id: "s1".into(),
            name: "fix-login".into(),
            tool: "claude".into(),
            cwd: PathBuf::from("/p"),
            command: vec!["claude".into()],
            created_at: 0,
            state,
            attached: 0,
            status,
            status_since: 0,
            native_id: None,
            model: None,
            args: Vec::new(),
            auto_title: false,
            worktree: None,
            kind: SessionKind::Agent,
            finished_turn,
        }
    }

    #[test]
    fn state_follows_the_linked_session() {
        use SessionState::*;
        use Status as S;
        let t = todo(1, 0, false, Some("s1"));
        let st = |state, status, fin| todo_state(&t, &[session(state, status, fin)]);
        // Just started with its prompt: working.
        assert_eq!(st(Running, S::Idle, false), TodoState::InProgress);
        assert_eq!(st(Running, S::Running, false), TodoState::InProgress);
        assert_eq!(st(Running, S::Waiting, true), TodoState::InProgress);
        // Finished: unread, or already looked at.
        assert_eq!(st(Running, S::Done, true), TodoState::ToReview);
        assert_eq!(st(Running, S::Idle, true), TodoState::ToReview);
        // Asked to do more: working again.
        assert_eq!(st(Running, S::Running, true), TodoState::InProgress);
        // Not running any more.
        assert_eq!(
            st(Exited { code: Some(0) }, S::Idle, false),
            TodoState::ToReview
        );
        assert_eq!(st(Stopped, S::Running, false), TodoState::ToReview);
        // Its session was killed (gone from the list): open again.
        assert_eq!(todo_state(&t, &[]), TodoState::Open);
        assert!(can_start(&t, &[]));
        assert!(!can_start(&t, &[session(Running, S::Running, false)]));
        // Never started.
        assert_eq!(todo_state(&todo(2, 0, false, None), &[]), TodoState::Open);
        // Ticked: done, whatever the session does.
        let d = todo(3, 0, true, Some("s1"));
        assert_eq!(
            todo_state(&d, &[session(Running, S::Running, false)]),
            TodoState::Done
        );
        assert!(!can_start(&d, &[]));
    }

    #[test]
    fn open_ones_in_order_then_done_ones_latest_first() {
        let mut other = todo(9, 0, false, None);
        other.project = PathBuf::from("/q");
        let todos = vec![
            todo(1, 2, false, None),
            todo(2, 0, false, None),
            todo(3, 1, true, None),
            todo(4, 5, true, None),
            other,
        ];
        let (open, done) = project_todos(&todos, Path::new("/p"));
        let ids = |v: &[&Todo]| v.iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(ids(&open), [2, 1]);
        assert_eq!(ids(&done), [4, 3]);
        assert_eq!(todo_projects(&todos), [PathBuf::from("/p"), "/q".into()]);
    }

    #[test]
    fn reordering() {
        assert_eq!(reorder(&[1, 2, 3], 3, 0), [3, 1, 2]);
        assert_eq!(reorder(&[1, 2, 3], 1, 1), [2, 1, 3]);
        assert_eq!(reorder(&[1, 2, 3], 1, 99), [2, 3, 1]);
        assert_eq!(reorder(&[1, 2, 3], 7, 0), [1, 2, 3]);
    }

    #[test]
    fn names_and_text() {
        assert_eq!(session_name("fix login redirect"), "fix login redirect");
        assert_eq!(
            session_name("make the login page redirect to the dashboard after signing in"),
            "make the login page redirect to the…"
        );
        assert_eq!(session_name("??"), "??");
        assert_eq!(clean_text("  two\n lines "), Some("two lines".into()));
        assert_eq!(clean_text(" \n "), None);
    }
}
