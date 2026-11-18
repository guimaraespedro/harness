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
