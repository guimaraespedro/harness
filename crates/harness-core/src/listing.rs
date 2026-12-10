//! How sessions are grouped and ordered in a list: shared by the terminal dashboard and
//! the Mac app so both show the same thing.

use crate::session::{SessionInfo, SessionState, Status};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// A project = the git repository a session's folder is in, or else the folder itself.
/// A git worktree counts as its main repository, so worktree sessions share its project.
pub fn project_root(cwd: &Path) -> PathBuf {
    for dir in cwd.ancestors() {
        let git = dir.join(".git");
        if git.is_dir() {
            return dir.to_path_buf();
        }
        if git.is_file() {
            // A worktree: `.git` says `gitdir: <repo>/.git/worktrees/<name>`.
            let main = std::fs::read_to_string(&git).ok().and_then(|t| {
                let gitdir = t.strip_prefix("gitdir:")?.trim().to_string();
                let (repo, _) = gitdir.rsplit_once("/.git/worktrees/")?;
                Some(PathBuf::from(repo))
            });
            return main.unwrap_or_else(|| dir.to_path_buf());
        }
    }
    cwd.to_path_buf()
}

/// A project's display name: its folder's name.
pub fn project_name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string())
}

/// Sort order: needs me first (waiting, then done), then the rest.
pub fn rank(s: &SessionInfo) -> u8 {
    match (&s.state, s.status) {
        (SessionState::Running, Status::Waiting) => 0,
        (SessionState::Running, Status::Done) => 1,
        (SessionState::Running, _) => 2,
        _ => 3,
    }
}

/// Display order within a project: agents ("needs me" first, then most recent activity),
/// then terminals (oldest first; they don't take part in "needs me" sorting).
pub fn display_order(a: &SessionInfo, b: &SessionInfo) -> Ordering {
    match (a.is_terminal(), b.is_terminal()) {
        (false, true) => Ordering::Less,
        (true, false) => Ordering::Greater,
        (true, true) => (a.created_at, &a.id).cmp(&(b.created_at, &b.id)),
        (false, false) => (rank(a), std::cmp::Reverse(a.status_since), &a.id).cmp(&(
            rank(b),
            std::cmp::Reverse(b.status_since),
            &b.id,
        )),
    }
}

/// Case-insensitive match on name, tool, id or worktree branch (and, for terminals, the
/// shell's name or the word "terminal"). `needle` is lowercase.
pub fn matches_filter(s: &SessionInfo, needle: &str) -> bool {
    s.name.to_lowercase().contains(needle)
        || s.tool.to_lowercase().contains(needle)
        || (s.is_terminal()
            && (s.program().to_lowercase().contains(needle) || "terminal".contains(needle)))
        || s.id.starts_with(needle)
        || s.worktree
            .as_ref()
            .is_some_and(|w| w.branch.to_lowercase().contains(needle))
}

/// The session is waiting for the user (an agent, running, blocked on them).
pub fn is_waiting(s: &SessionInfo) -> bool {
    s.is_running() && !s.is_terminal() && s.status == Status::Waiting
}

/// What "Clean up" proposes to remove: sessions that aren't running any more (ended or
/// stopped agents, exited terminals) and agents that are idle with nothing unread. Never a
/// session that's working, waiting for the user, or has an unread result, and never a live
/// terminal.
pub fn cleanup_candidate(s: &SessionInfo) -> bool {
    !s.is_running() || (!s.is_terminal() && s.status == Status::Idle)
}

/// Killing it asks first. Only a terminal whose shell has exited goes without a confirm
/// (there's nothing to lose).
pub fn kill_needs_confirm(s: &SessionInfo) -> bool {
    !(s.is_terminal() && !s.is_running())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionKind;

    fn s(state: SessionState, status: Status, kind: SessionKind) -> SessionInfo {
        SessionInfo {
            id: "a".into(),
            name: "a".into(),
            tool: "claude".into(),
            cwd: PathBuf::from("/x"),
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
            kind,
            finished_turn: false,
            chat: false,
        }
    }

    #[test]
    fn clean_up_proposes_only_what_is_not_in_use() {
        use SessionKind::*;
        let ended = SessionState::Exited { code: Some(0) };
        let run = SessionState::Running;
        assert!(cleanup_candidate(&s(ended.clone(), Status::Running, Agent)));
        assert!(cleanup_candidate(&s(
            SessionState::Stopped,
            Status::Waiting,
            Agent
        )));
        assert!(cleanup_candidate(&s(ended.clone(), Status::Idle, Terminal)));
        assert!(cleanup_candidate(&s(run.clone(), Status::Idle, Agent)));
        assert!(!cleanup_candidate(&s(run.clone(), Status::Running, Agent)));
        assert!(!cleanup_candidate(&s(run.clone(), Status::Waiting, Agent)));
        assert!(!cleanup_candidate(&s(run.clone(), Status::Done, Agent)));
        assert!(!cleanup_candidate(&s(run.clone(), Status::Idle, Terminal)));
    }

    #[test]
    fn only_exited_terminals_go_without_a_confirm() {
        use SessionKind::*;
        let ended = SessionState::Exited { code: Some(0) };
        assert!(!kill_needs_confirm(&s(
            ended.clone(),
            Status::Idle,
            Terminal
        )));
        assert!(kill_needs_confirm(&s(ended, Status::Idle, Agent)));
        assert!(kill_needs_confirm(&s(
            SessionState::Running,
            Status::Idle,
            Terminal
        )));
    }
}
