//! A project's checkouts (M13): its main folder and every git worktree of it, with what's
//! changed in each, and the past chats that ran there.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One checkout of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkout {
    pub path: PathBuf,
    /// `None`: a detached HEAD.
    pub branch: Option<String>,
    /// The repository's main folder (vs. a worktree).
    pub main: bool,
    /// Lines added / removed: for the main folder, uncommitted changes; for a worktree,
    /// everything since it branched off the main folder's branch (committed or not).
    pub added: u64,
    pub removed: u64,
    /// Commits not pushed anywhere yet (for a repo without remotes: a worktree's commits
    /// since it branched off).
    pub ahead: u64,
    /// Has uncommitted changes (untracked files included).
    pub dirty: bool,
}

impl Checkout {
    /// `main`, `fix-login`, or the folder's name for a detached HEAD.
    pub fn label(&self) -> String {
        self.branch.clone().unwrap_or_else(|| {
            self.path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.path.display().to_string())
        })
    }

    /// `+42 −7` (empty when nothing changed).
    pub fn changes(&self) -> String {
        if self.added == 0 && self.removed == 0 {
            String::new()
        } else {
            format!("+{} −{}", self.added, self.removed)
        }
    }
}

/// A project's checkouts (empty if it isn't a git repository).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCheckouts {
    pub root: PathBuf,
    pub checkouts: Vec<Checkout>,
}

/// A chat (or terminal-view agent session) that ended or was closed: kept so it can be
/// read and continued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastChat {
    pub id: String,
    pub name: String,
    pub tool: String,
    pub cwd: PathBuf,
    /// The project (repository main folder) it belonged to.
    pub project: PathBuf,
    /// The tool's own conversation id (to continue it).
    pub native_id: Option<String>,
    /// It was a chat (vs. the tool's terminal view).
    pub chat: bool,
    pub model: Option<String>,
    /// When it ended (Unix seconds).
    pub ended_at: u64,
}

/// `git worktree list --porcelain`: (folder, branch) of each checkout that still exists on
/// disk, the main folder first.
pub fn parse_worktree_list(porcelain: &str) -> Vec<(PathBuf, Option<String>)> {
    let mut out = Vec::new();
    for block in porcelain.split("\n\n") {
        let mut path = None;
        let mut branch = None;
        let mut skip = false;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if line == "bare" || line.starts_with("prunable") {
                skip = true;
            }
        }
        if let Some(p) = path.filter(|_| !skip) {
            out.push((p, branch));
        }
    }
    out
}

/// `git diff --shortstat`: (lines added, lines removed).
pub fn parse_shortstat(s: &str) -> (u64, u64) {
    let mut added = 0;
    let mut removed = 0;
    for part in s.split(',') {
        let part = part.trim();
        let n = part
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        if part.contains("insertion") {
            added = n;
        } else if part.contains("deletion") {
            removed = n;
        }
    }
    (added, removed)
}

/// The checkout a folder is in (the deepest one containing it).
pub fn checkout_of<'a>(cwd: &Path, checkouts: &'a [Checkout]) -> Option<&'a Checkout> {
    checkouts
        .iter()
        .filter(|c| cwd.starts_with(&c.path))
        .max_by_key(|c| c.path.components().count())
}

/// Index of the checkout a session or past chat in `cwd` is listed under: the one it's in,
/// else the main folder (its worktree is gone).
pub fn listed_under(cwd: &Path, checkouts: &[Checkout]) -> Option<usize> {
    let best = checkouts
        .iter()
        .enumerate()
        .filter(|(_, c)| cwd.starts_with(&c.path))
        .max_by_key(|(_, c)| c.path.components().count())
        .map(|(i, _)| i);
    best.or_else(|| checkouts.iter().position(|c| c.main))
}

/// Whether a past chat folds under "Older".
pub fn is_older(p: &PastChat, now: u64) -> bool {
    now.saturating_sub(p.ended_at) > crate::chat::OLDER_AFTER_SECS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn co(path: &str, main: bool) -> Checkout {
        Checkout {
            path: path.into(),
            branch: Some("b".into()),
            main,
            added: 0,
            removed: 0,
            ahead: 0,
            dirty: false,
        }
    }

    #[test]
    fn worktree_list() {
        let out = "worktree /r/hevy\nHEAD abc\nbranch refs/heads/main\n\n\
                   worktree /w/fix\nHEAD def\nbranch refs/heads/fix/login\n\n\
                   worktree /w/det\nHEAD 123\ndetached\n\n\
                   worktree /w/gone\nHEAD 456\nbranch refs/heads/gone\nprunable gitdir file points to non-existent location\n";
        assert_eq!(
            parse_worktree_list(out),
            vec![
                (PathBuf::from("/r/hevy"), Some("main".into())),
                (PathBuf::from("/w/fix"), Some("fix/login".into())),
                (PathBuf::from("/w/det"), None),
            ]
        );
    }

    #[test]
    fn shortstat() {
        assert_eq!(
            parse_shortstat(" 3 files changed, 42 insertions(+), 7 deletions(-)"),
            (42, 7)
        );
        assert_eq!(parse_shortstat(" 1 file changed, 1 insertion(+)"), (1, 0));
        assert_eq!(parse_shortstat(""), (0, 0));
    }

    #[test]
    fn where_things_are_listed() {
        let list = vec![
            co("/r/hevy", true),
            co("/r/hevy/.wt/fix", false),
            co("/w/x", false),
        ];
        assert_eq!(listed_under(Path::new("/r/hevy/src"), &list), Some(0));
        assert_eq!(
            listed_under(Path::new("/r/hevy/.wt/fix/app"), &list),
            Some(1)
        );
        assert_eq!(listed_under(Path::new("/w/x"), &list), Some(2));
        assert_eq!(
            listed_under(Path::new("/gone/worktree"), &list),
            Some(0),
            "a worktree that's gone: the main folder"
        );
        assert!(checkout_of(Path::new("/gone"), &list).is_none());
        let mut c = co("/w/det", false);
        c.branch = None;
        assert_eq!(c.label(), "det");
        c.added = 3;
        assert_eq!(c.changes(), "+3 −0");
    }
}
