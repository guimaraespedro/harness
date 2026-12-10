//! A project's checkouts (M13): its main folder and its git worktrees, with their branch,
//! changed lines and unpushed commits. Read-only git commands only.

use harness_core::checkout::{parse_shortstat, parse_worktree_list, Checkout};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Answers are reused this long (the app asks every few seconds).
const FRESH: Duration = Duration::from_secs(4);

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Every checkout of the repository whose main folder is `root` (empty if it isn't a git
/// repository).
pub fn list(root: &Path) -> Vec<Checkout> {
    let Some(porcelain) = git(root, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let entries = parse_worktree_list(&porcelain);
    let base = entries.first().and_then(|(_, b)| b.clone());
    let has_remote = git(root, &["remote"]).is_some_and(|r| !r.is_empty());
    entries
        .into_iter()
        .enumerate()
        .filter(|(_, (path, _))| path.is_dir())
        .map(|(i, (path, branch))| {
            let main = i == 0;
            let fork = if main {
                None
            } else {
                base.as_deref()
                    .and_then(|b| git(&path, &["merge-base", "HEAD", b]))
            };
            let since = fork.clone().unwrap_or_else(|| "HEAD".into());
            let (added, removed) = git(&path, &["diff", "--shortstat", &since])
                .map(|s| parse_shortstat(&s))
                .unwrap_or((0, 0));
            let ahead = if has_remote {
                git(
                    &path,
                    &["rev-list", "--count", "HEAD", "--not", "--remotes"],
                )
            } else {
                fork.as_deref()
                    .and_then(|f| git(&path, &["rev-list", "--count", &format!("{f}..HEAD")]))
            }
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
            let dirty = git(&path, &["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
            Checkout {
                path,
                branch,
                main,
                added,
                removed,
                ahead,
                dirty,
            }
        })
        .collect()
}

/// [`list`], remembered for a few seconds per project.
/// The main folder of the repository `dir` is in (`None`: not in a git repository).
pub fn main_folder(dir: &Path) -> Option<PathBuf> {
    let porcelain = git(dir, &["worktree", "list", "--porcelain"])?;
    let (path, _) = parse_worktree_list(&porcelain).into_iter().next()?;
    Some(path.canonicalize().unwrap_or(path))
}

/// The checkout has uncommitted changes or new files.
pub fn is_dirty(dir: &Path) -> bool {
    git(dir, &["status", "--porcelain"]).is_some_and(|s| !s.is_empty())
}

/// Remove the worktree `path` of the repository whose main folder is `main`. The branch is
/// kept. With `force`, uncommitted changes in it are thrown away.
pub fn remove(main: &Path, path: &Path, force: bool) -> anyhow::Result<()> {
    let path_s = path.to_string_lossy().into_owned();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&path_s);
    let out = Command::new("git")
        .arg("-C")
        .arg(main)
        .args(&args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("modified or untracked") {
            anyhow::bail!("it has uncommitted changes");
        }
        anyhow::bail!("git couldn't remove it: {}", err.trim());
    }
    // harness's own worktrees sit one level down in ~/.harness/worktrees/<repo>/.
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir(parent); // only if empty
    }
    Ok(())
}

#[derive(Default)]
pub struct Cache {
    known: Mutex<HashMap<PathBuf, (Instant, Vec<Checkout>)>>,
}

impl Cache {
    pub fn get(&self, root: &Path) -> Vec<Checkout> {
        if let Some((at, list)) = self
            .known
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(root)
        {
            if at.elapsed() < FRESH {
                return list.clone();
            }
        }
        let fresh = list(root);
        self.known
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(root.to_path_buf(), (Instant::now(), fresh.clone()));
        fresh
    }

    /// Something changed (a worktree was made): look again next time.
    pub fn forget(&self, root: &Path) {
        self.known
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn main_folder_and_worktrees_with_their_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-qm", "first"]);
        let wt = tmp.path().join("wt");
        run(
            &repo,
            &["worktree", "add", "-q", "-b", "fix", wt.to_str().unwrap()],
        );
        std::fs::write(wt.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        run(&wt, &["commit", "-qam", "fix it"]);
        std::fs::write(wt.join("b.txt"), "new\n").unwrap();
        run(&wt, &["add", "b.txt"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();

        let repo = repo.canonicalize().unwrap();
        let list = list(&repo);
        assert_eq!(list.len(), 2, "{list:?}");
        assert!(list[0].main);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert_eq!((list[0].added, list[0].removed), (0, 1), "uncommitted only");
        assert!(list[0].dirty);
        assert_eq!(list[0].ahead, 0);
        assert_eq!(list[1].branch.as_deref(), Some("fix"));
        assert_eq!(
            (list[1].added, list[1].removed),
            (3, 1),
            "committed and staged since it branched off"
        );
        assert_eq!(list[1].ahead, 1, "no remote: its own commits");
        assert!(super::list(tmp.path()).is_empty(), "not a repository");
    }
}
