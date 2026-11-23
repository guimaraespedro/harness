//! Git worktrees for sessions (`w` in the dashboard, `harness new --worktree`), so agents
//! working on the same repository in parallel don't edit the same files.
//!
//! Worktrees live in `~/.harness/worktrees/<repo>-<hash>/<branch>`, on a new branch
//! (`harness/<session id>` unless the user names one) started from the repository's
//! current `HEAD`.

use harness_core::WorktreeInfo;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Created {
    /// Where the session should start: the worktree, or the same subfolder in it that the
    /// session was asked to start in.
    pub cwd: PathBuf,
    /// The worktree's top folder.
    pub path: PathBuf,
    pub info: WorktreeInfo,
    /// We created the branch (vs. checking out one that already existed).
    pub new_branch: bool,
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| anyhow::anyhow!("could not run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let err = err.strip_prefix("fatal: ").unwrap_or(&err).to_string();
        anyhow::bail!("{err}");
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Folder-name-safe version of a branch name.
fn slug(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches(|c| c == '-' || c == '.')
        .to_string()
}

/// Short, stable tag for a path (so two repos with the same folder name don't share a
/// worktree folder).
fn short_hash(p: &Path) -> String {
    // FNV-1a: tiny and stable across Rust versions (unlike `DefaultHasher`).
    let mut h: u32 = 0x811c_9dc5;
    for b in p.to_string_lossy().bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{:04x}", h & 0xffff)
}

/// The repository `cwd` is in: (main folder, top folder of the checkout `cwd` is in).
/// For a folder inside an existing worktree, the main folder is the original repository.
fn repo_of(cwd: &Path) -> anyhow::Result<(PathBuf, PathBuf)> {
    let top = git(cwd, &["rev-parse", "--show-toplevel"]).map_err(|_| {
        anyhow::anyhow!(
            "{} is not in a git repository, so it can't have worktrees",
            cwd.display()
        )
    })?;
    let top = PathBuf::from(top);
    let common = git(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = PathBuf::from(common);
    let main = match common.file_name() {
        Some(n) if n == ".git" => common
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or(top.clone()),
        _ => top.clone(),
    };
    Ok((main, top))
}

/// Create a worktree of the repository `cwd` is in, for session `session_id`, under
/// `base` (`~/.harness/worktrees`).
pub fn create(
    cwd: &Path,
    branch: Option<&str>,
    session_id: &str,
    base: &Path,
) -> anyhow::Result<Created> {
    let (repo, top) = repo_of(cwd)?;
    let branch = match branch.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => b.to_string(),
        None => format!("harness/{session_id}"),
    };
    git(&repo, &["check-ref-format", "--branch", &branch])
        .map_err(|_| anyhow::anyhow!("`{branch}` isn't a valid branch name"))?;
    let repo_name = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    let dir = base.join(format!("{}-{}", slug(&repo_name), short_hash(&repo)));
    let path = dir.join(slug(&branch));
    if path.exists() {
        anyhow::bail!(
            "{} already exists; pick another branch name",
            path.display()
        );
    }
    std::fs::create_dir_all(&dir)?;
    let exists = git(
        &repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok();
    let path_s = path.to_string_lossy().into_owned();
    let res = if exists {
        git(&repo, &["worktree", "add", &path_s, &branch])
    } else {
        git(&repo, &["worktree", "add", "-b", &branch, &path_s, "HEAD"])
    };
    if let Err(e) = res {
        let _ = std::fs::remove_dir(&dir); // only if empty
        anyhow::bail!("creating a git worktree failed: {e}");
    }
    // Start in the same subfolder the user was in, if the branch has it.
    let rel = cwd.strip_prefix(&top).unwrap_or(Path::new(""));
    let sub = path.join(rel);
    let cwd = if sub.is_dir() { sub } else { path.clone() };
    Ok(Created {
        cwd,
        path,
        info: WorktreeInfo { repo, branch },
        new_branch: !exists,
    })
}

/// The top folder of the worktree `cwd` is in.
pub fn top_of(cwd: &Path) -> anyhow::Result<PathBuf> {
    Ok(PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?))
}

/// Remove a worktree. Refuses ("it has uncommitted changes") if it has changes or
/// untracked files, so no work is lost. The branch is kept.
pub fn remove(info: &WorktreeInfo, path: &Path) -> anyhow::Result<()> {
    if !path.exists() {
        let _ = git(&info.repo, &["worktree", "prune"]);
        return Ok(());
    }
    // Say it plainly (git's own message suggests `--force`, which would lose the work).
    if !git(path, &["status", "--porcelain"])?.trim().is_empty() {
        anyhow::bail!("it has uncommitted changes");
    }
    let path_s = path.to_string_lossy().into_owned();
    git(&info.repo, &["worktree", "remove", &path_s])?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir(parent); // only if empty
    }
    Ok(())
}

/// Undo [`create`] after the session failed to start.
pub fn discard(c: &Created) {
    let path_s = c.path.to_string_lossy().into_owned();
    let _ = git(&c.info.repo, &["worktree", "remove", "--force", &path_s]);
    if c.new_branch {
        let _ = git(&c.info.repo, &["branch", "-D", &c.info.branch]);
    }
    if let Some(parent) = c.path.parent() {
        let _ = std::fs::remove_dir(parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "t@example.com"],
            &["config", "user.name", "t"],
        ] {
            git(p, args).unwrap();
        }
        std::fs::create_dir(p.join("src")).unwrap();
        std::fs::write(p.join("src/a.txt"), "a").unwrap();
        git(p, &["add", "."]).unwrap();
        git(p, &["commit", "-q", "-m", "init"]).unwrap();
        dir
    }

    #[test]
    fn create_and_remove() {
        let r = repo();
        let base = tempfile::tempdir().unwrap();
        let root = r.path().canonicalize().unwrap();
        let c = create(&root.join("src"), None, "abc123", base.path()).unwrap();
        assert_eq!(c.info.branch, "harness/abc123");
        assert_eq!(c.info.repo, root);
        assert!(c.path.join("src/a.txt").exists());
        assert_eq!(c.cwd, c.path.join("src"), "starts in the same subfolder");
        assert!(c.path.starts_with(base.path()));

        // A worktree made from inside another worktree belongs to the same repository.
        let c2 = create(&c.cwd, Some("feature/x"), "def456", base.path()).unwrap();
        assert_eq!(c2.info.repo, root);
        assert!(c2.path.ends_with("feature-x"));
        assert!(create(&root, Some("feature/x"), "zzz", base.path()).is_err());

        // Uncommitted work keeps it from being removed.
        std::fs::write(c.path.join("new.txt"), "work").unwrap();
        let err = remove(&c.info, &c.path).unwrap_err().to_string();
        assert_eq!(err, "it has uncommitted changes");
        std::fs::remove_file(c.path.join("new.txt")).unwrap();
        remove(&c.info, &c.path).unwrap();
        assert!(!c.path.exists());
        // The branch stays.
        git(&root, &["rev-parse", "--verify", "harness/abc123"]).unwrap();

        discard(&c2);
        assert!(!c2.path.exists());
        assert!(git(
            &root,
            &["rev-parse", "--verify", "--quiet", "refs/heads/feature/x"]
        )
        .is_err());
    }

    #[test]
    fn not_a_repo_and_bad_branch() {
        let d = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let err = create(d.path(), None, "a", base.path())
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("not in a git repository"), "{err}");
        let r = repo();
        let err = create(r.path(), Some("bad..name"), "a", base.path())
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("valid branch"), "{err}");
    }
}
