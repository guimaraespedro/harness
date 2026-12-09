//! PR reviews (M12): the list of my open PRs (from `gh`), each review's progress, and the
//! git work a review needs (a worktree of the local clone at the PR's latest commit, and
//! its diff). The daemon (`server.rs`) decides when, and runs the reviewing CLI.

use crate::store::Store;
use harness_core::review::{self, PrReview, PullRequest, ReviewState, ReviewsReport};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// A reviewer that hasn't answered by then is stopped.
pub const TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Longest review kept.
pub const MAX_REVIEW_CHARS: usize = 20_000;
/// `gh` and `git fetch` calls that take longer than this are given up on.
const GH_TIMEOUT: Duration = Duration::from_secs(90);

/// A review in progress (or that failed).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Job {
    Waiting,
    Working,
    Failed(String),
}

/// The reviews started together by "Review all" (or one by one while those run): a
/// notification when the last one is done.
#[derive(Debug, Default)]
struct Batch {
    pending: BTreeSet<String>,
    reviewed: usize,
    with_issues: usize,
    failed: usize,
}

#[derive(Default)]
struct Inner {
    login: Option<String>,
    problem: Option<String>,
    checked_at: u64,
    checking: bool,
    prs: Vec<PullRequest>,
    jobs: HashMap<String, Job>,
    batch: Option<Batch>,
}

/// Everything about PR reviews the daemon keeps in memory (reviews themselves are in the
/// database).
#[derive(Default)]
pub struct Reviews {
    inner: Mutex<Inner>,
    /// One fetch / worktree change at a time per local clone.
    clone_locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
}

impl Reviews {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The Reviews tab as it is now. `alive`: whether a session id is still in the list.
    pub fn report(&self, store: &Store, alive: impl Fn(&str) -> bool) -> ReviewsReport {
        let saved = store.pr_reviews().unwrap_or_else(|e| {
            tracing::warn!("reading saved reviews failed: {e:#}");
            BTreeMap::new()
        });
        let folders = store.review_folders().unwrap_or_default();
        let inner = self.inner();
        let prs = inner
            .prs
            .iter()
            .map(|pr| {
                let key = pr.key();
                let s = saved.get(&key);
                let job = inner.jobs.get(&key);
                let state = match job {
                    Some(Job::Waiting) => ReviewState::Waiting,
                    Some(Job::Working) => ReviewState::Working,
                    Some(Job::Failed(_)) => ReviewState::Failed,
                    None if s.is_some() => ReviewState::Ready,
                    None => ReviewState::None,
                };
                PrReview {
                    pr: pr.clone(),
                    state,
                    text: s.map(|s| s.text.clone()),
                    review: s.map(|s| review::parse(&s.text)),
                    reviewed_sha: s.map(|s| s.sha.clone()),
                    at: s.map(|s| s.at).unwrap_or(0),
                    error: match job {
                        Some(Job::Failed(e)) => Some(e.clone()),
                        _ => None,
                    },
                    folder: folders.get(&pr.repo).cloned(),
                    session: s.and_then(|s| s.session.clone()).filter(|id| alive(id)),
                    posted_at: s.and_then(|s| s.posted_at),
                }
            })
            .collect();
        ReviewsReport {
            login: inner.login.clone(),
            problem: inner.problem.clone(),
            checked_at: inner.checked_at,
            checking: inner.checking,
            prs,
        }
    }

    /// Whether the list should be fetched again (asked to, or it's old), marking it as
    /// being fetched if so.
    pub fn begin_check(&self, force: bool, now: u64) -> bool {
        let mut inner = self.inner();
        if inner.checking {
            return false;
        }
        let stale = now.saturating_sub(inner.checked_at) >= review::REFRESH_SECS;
        if force || stale {
            inner.checking = true;
            true
        } else {
            false
        }
    }

    /// The list was fetched (or couldn't be).
    pub fn finish_check(&self, result: Result<(String, Vec<PullRequest>), String>, now: u64) {
        let mut inner = self.inner();
        inner.checking = false;
        inner.checked_at = now;
        match result {
            Ok((login, prs)) => {
                inner.login = Some(login).filter(|l| !l.is_empty());
                inner.problem = None;
                // A PR that's gone takes its failure with it.
                let keys: BTreeSet<String> = prs.iter().map(PullRequest::key).collect();
                inner
                    .jobs
                    .retain(|k, j| keys.contains(k) || !matches!(j, Job::Failed(_)));
                inner.prs = prs;
            }
            Err(why) => inner.problem = Some(why),
        }
    }

    pub fn pr(&self, key: &str) -> Option<PullRequest> {
        self.inner().prs.iter().find(|p| p.key() == key).cloned()
    }

    /// Mark `key` as waiting to be reviewed, in the current batch. False if it's already
    /// being reviewed (or isn't in the list).
    pub fn begin(&self, key: &str) -> bool {
        let mut inner = self.inner();
        if !inner.prs.iter().any(|p| p.key() == key) {
            return false;
        }
        if matches!(inner.jobs.get(key), Some(Job::Waiting | Job::Working)) {
            return false;
        }
        inner.jobs.insert(key.to_string(), Job::Waiting);
        inner
            .batch
            .get_or_insert_with(Batch::default)
            .pending
            .insert(key.to_string());
        true
    }

    pub fn working(&self, key: &str) {
        self.inner().jobs.insert(key.to_string(), Job::Working);
    }

    /// A review is done. Returns the batch's notification if it was the last one.
    pub fn finish(&self, key: &str, outcome: Result<bool, String>) -> Option<String> {
        let mut inner = self.inner();
        match &outcome {
            Ok(_) => {
                inner.jobs.remove(key);
            }
            Err(why) => {
                inner.jobs.insert(key.to_string(), Job::Failed(why.clone()));
            }
        }
        let batch = inner.batch.as_mut()?;
        if !batch.pending.remove(key) {
            return None;
        }
        match outcome {
            Ok(issues) => {
                batch.reviewed += 1;
                batch.with_issues += usize::from(issues);
            }
            Err(_) => batch.failed += 1,
        }
        if !batch.pending.is_empty() {
            return None;
        }
        let b = inner.batch.take()?;
        if b.reviewed == 0 {
            return Some(format!(
                "{} review{} failed",
                b.failed,
                if b.failed == 1 { "" } else { "s" }
            ));
        }
        Some(review::done_message(b.reviewed, b.with_issues, b.failed))
    }

    /// The lock that keeps two reviews from fetching into the same clone at once.
    pub fn clone_lock(&self, folder: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.clone_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(locks.entry(folder.to_path_buf()).or_default())
    }

    /// Saved reviews of PRs that aren't in the list any more.
    pub fn vanished(&self, store: &Store) -> Vec<String> {
        let inner = self.inner();
        let listed: BTreeSet<String> = inner.prs.iter().map(PullRequest::key).collect();
        store
            .pr_reviews()
            .unwrap_or_default()
            .into_keys()
            .filter(|k| !listed.contains(k))
            .collect()
    }
}

// ---------------------------------------------------------------------------------------
// Running gh and git

/// The `gh` program: `$HARNESS_GH_BIN` (tests use a fake), else `gh`.
pub fn gh_program() -> String {
    harness_core::program_override("gh", "gh")
}

/// Run a command with `env` (the client's environment, if given) and optional stdin; its
/// stdout, or a readable reason.
async fn run(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
    stdin: Option<String>,
) -> Result<String, RunError> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    if !env.is_empty() {
        cmd.env_clear();
        cmd.envs(env);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .env_remove(harness_core::SESSION_ID_ENV)
        .env_remove(harness_core::HOOK_TOKEN_ENV);
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => RunError::Missing,
        _ => RunError::Failed(format!("couldn't start {program}: {e}")),
    })?;
    if let (Some(input), Some(mut w)) = (stdin, child.stdin.take()) {
        tokio::spawn(async move {
            let _ = w.write_all(input.as_bytes()).await;
        });
    }
    let out = match tokio::time::timeout(GH_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Err(RunError::Failed(e.to_string())),
        Err(_) => {
            return Err(RunError::Failed(format!(
                "no answer within {} seconds",
                GH_TIMEOUT.as_secs()
            )))
        }
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let err = if err.is_empty() {
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        } else {
            err
        };
        return Err(RunError::Failed(err));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Debug)]
enum RunError {
    /// The program isn't installed (or not on the PATH).
    Missing,
    Failed(String),
}

/// What a `gh` failure means to the user.
fn gh_error(e: RunError) -> String {
    match e {
        RunError::Missing => "GitHub's command-line tool `gh` isn't installed (or isn't on the \
            PATH harness uses). Install it with `brew install gh`, then run `gh auth login`."
            .into(),
        RunError::Failed(err) => {
            let lower = err.to_ascii_lowercase();
            if lower.contains("gh auth login") || lower.contains("not logged in") {
                "`gh` isn't logged in to GitHub. Run `gh auth login` in a terminal.".into()
            } else if lower.contains("could not resolve host")
                || lower.contains("network is unreachable")
                || lower.contains("connection refused")
            {
                format!("couldn't reach GitHub: {}", one_line(&err))
            } else {
                format!("`gh` failed: {}", one_line(&err))
            }
        }
    }
}

fn one_line(s: &str) -> String {
    let lines: Vec<&str> = s.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let from = lines.len().saturating_sub(3);
    harness_core::summary::clip(&lines[from..].join(" "), 300)
}

/// My open PRs, from GitHub.
pub async fn fetch_list(
    env: &BTreeMap<String, String>,
) -> Result<(String, Vec<PullRequest>), String> {
    let args = vec![
        "api".to_string(),
        "graphql".into(),
        "-f".into(),
        format!("query={}", review::search_query()),
    ];
    let out = run(&gh_program(), &args, None, env, None)
        .await
        .map_err(gh_error)?;
    review::parse_search(&out).map_err(|e| format!("{e:#}"))
}

/// Which of `keys` (PRs no longer in the list) are merged or closed.
pub async fn closed(
    keys: &[String],
    env: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let args = vec![
        "api".to_string(),
        "graphql".into(),
        "-f".into(),
        format!("query={}", review::state_query(keys)),
    ];
    let out = match run(&gh_program(), &args, None, env, None).await {
        Ok(out) => out,
        // GitHub answers with partial data (and an exit code) for PRs it can't find.
        Err(RunError::Failed(e)) if e.trim_start().starts_with('{') => e,
        Err(e) => return Err(gh_error(e)),
    };
    review::closed_from(&out, keys).map_err(|e| format!("{e:#}"))
}

/// Post `body` on the PR at `url` as one review comment.
pub async fn post(url: &str, body: &str, env: &BTreeMap<String, String>) -> Result<(), String> {
    let args = vec![
        "pr".to_string(),
        "review".into(),
        url.to_string(),
        "--comment".into(),
        "--body-file".into(),
        "-".into(),
    ];
    run(&gh_program(), &args, None, env, Some(body.to_string()))
        .await
        .map(|_| ())
        .map_err(gh_error)
}

async fn git(dir: &Path, args: &[&str], env: &BTreeMap<String, String>) -> Result<String, String> {
    let mut all = vec!["-C".to_string(), dir.to_string_lossy().into_owned()];
    all.extend(args.iter().map(|a| a.to_string()));
    run("git", &all, None, env, None)
        .await
        .map_err(|e| match e {
            RunError::Missing => "git isn't installed".to_string(),
            RunError::Failed(err) => {
                let err = one_line(&err);
                err.strip_prefix("fatal: ").unwrap_or(&err).to_string()
            }
        })
}

/// The GitHub repos (`owner/name`) a local clone's remotes point at: (remote, repo).
pub async fn remotes_of(folder: &Path, env: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let Ok(out) = git(
        folder,
        &["config", "--get-regexp", r"^remote\..*\.url$"],
        env,
    )
    .await
    else {
        return Vec::new();
    };
    out.lines()
        .filter_map(|l| {
            let (key, url) = l.split_once(' ')?;
            let remote = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            Some((remote.to_string(), review::github_repo(url)?))
        })
        .collect()
}

/// The top folder of the git checkout `folder` is in.
pub async fn top_of(folder: &Path, env: &BTreeMap<String, String>) -> Result<PathBuf, String> {
    git(folder, &["rev-parse", "--show-toplevel"], env)
        .await
        .map(|t| PathBuf::from(t.trim()))
        .map_err(|_| format!("{} isn't in a git repository", folder.display()))
}

/// Check that `folder` is a clone of `repo`; answers its top folder.
pub async fn check_folder(
    repo: &str,
    folder: &Path,
    env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    if !folder.is_dir() {
        return Err(format!("{} doesn't exist", folder.display()));
    }
    let top = top_of(folder, env).await?;
    if remotes_of(&top, env).await.iter().any(|(_, r)| r == repo) {
        Ok(top)
    } else {
        Err(format!(
            "{} isn't a clone of {repo} (none of its remotes is github.com/{repo})",
            top.display()
        ))
    }
}

/// What a review is made from: the commit reviewed, the files changed and the diff.
pub struct Prepared {
    pub sha: String,
    pub stat: String,
    pub diff: String,
}

/// Get PR `pr` into the local clone `folder` and check its latest commit out in `worktree`
/// (made if needed, moved there if it exists). The clone's own checkout and branches are
/// never touched: only objects and `FETCH_HEAD` are added to it.
pub async fn prepare(
    folder: &Path,
    pr: &PullRequest,
    worktree: &Path,
    env: &BTreeMap<String, String>,
) -> Result<Prepared, String> {
    let remote = remotes_of(folder, env)
        .await
        .into_iter()
        .find(|(_, r)| *r == pr.repo)
        .map(|(remote, _)| remote)
        .ok_or_else(|| format!("{} has no remote for {}", folder.display(), pr.repo))?;
    let fetch = |refspec: String| {
        let remote = remote.clone();
        async move {
            git(
                folder,
                &["fetch", "--no-tags", "--quiet", &remote, &refspec],
                env,
            )
            .await
            .map_err(|e| format!("fetching {refspec} from {remote} failed: {e}"))?;
            git(folder, &["rev-parse", "FETCH_HEAD"], env)
                .await
                .map(|s| s.trim().to_string())
        }
    };
    let head = fetch(format!("refs/pull/{}/head", pr.number)).await?;
    let base = if pr.base_ref.is_empty() {
        None
    } else {
        Some(fetch(format!("refs/heads/{}", pr.base_ref)).await?)
    };

    // The worktree, at `head`.
    let path_s = worktree.to_string_lossy().into_owned();
    let moved = worktree.is_dir()
        && git(
            worktree,
            &["checkout", "--quiet", "--detach", "--force", &head],
            env,
        )
        .await
        .is_ok();
    if !moved {
        if worktree.exists() {
            let _ = std::fs::remove_dir_all(worktree);
        }
        let _ = git(folder, &["worktree", "prune"], env).await;
        if let Some(parent) = worktree.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        git(
            folder,
            &["worktree", "add", "--quiet", "--detach", &path_s, &head],
            env,
        )
        .await
        .map_err(|e| format!("making a worktree for the review failed: {e}"))?;
    }

    // The PR's changes: from where it left its base branch.
    let from = match &base {
        Some(b) => git(folder, &["merge-base", b, &head], env)
            .await
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| b.clone()),
        None => format!("{head}~1"),
    };
    let stat = git(
        folder,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--stat=200",
            &from,
            &head,
        ],
        env,
    )
    .await?;
    let diff = git(
        folder,
        &["diff", "--no-color", "--no-ext-diff", &from, &head],
        env,
    )
    .await?;
    Ok(Prepared {
        sha: head,
        stat,
        diff,
    })
}

/// Remove a review's worktree (and the folder it was in).
pub async fn remove_worktree(
    folder: Option<&Path>,
    worktree: &Path,
    env: &BTreeMap<String, String>,
) {
    let path_s = worktree.to_string_lossy().into_owned();
    if let Some(folder) = folder {
        let _ = git(folder, &["worktree", "remove", "--force", &path_s], env).await;
    }
    if worktree.exists() {
        let _ = std::fs::remove_dir_all(worktree);
    }
    if let Some(folder) = folder {
        let _ = git(folder, &["worktree", "prune"], env).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(n: u64) -> PullRequest {
        PullRequest {
            repo: "acme/app".into(),
            number: n,
            head_sha: format!("h{n}"),
            ..Default::default()
        }
    }

    #[test]
    fn batches_notify_once_at_the_end() {
        let r = Reviews::default();
        assert!(r.begin_check(false, 1_000_000));
        assert!(!r.begin_check(true, 1_000_000), "already checking");
        r.finish_check(Ok(("me".into(), vec![pr(1), pr(2)])), 1_000_000);
        assert!(!r.begin_check(false, 1_000_100), "fresh");
        assert!(r.begin_check(false, 1_000_000 + review::REFRESH_SECS));
        r.finish_check(Err("offline".into()), 1_000_700);
        assert!(r.begin("acme/app#1"));
        assert!(!r.begin("acme/app#1"), "already waiting");
        assert!(!r.begin("acme/app#9"), "not listed");
        assert!(r.begin("acme/app#2"));
        r.working("acme/app#1");
        assert_eq!(r.finish("acme/app#1", Ok(true)), None);
        assert_eq!(
            r.finish("acme/app#2", Err("boom".into())).as_deref(),
            Some("1 PR reviewed — 1 has issues, 1 failed")
        );
        let store = Store::in_memory().unwrap();
        let report = r.report(&store, |_| true);
        assert_eq!(report.problem.as_deref(), Some("offline"));
        assert_eq!(report.login.as_deref(), Some("me"));
        assert_eq!(report.prs[0].state, ReviewState::None);
        assert_eq!(report.prs[1].state, ReviewState::Failed);
        assert_eq!(report.prs[1].error.as_deref(), Some("boom"));
        // Gone from the list: its failure goes too.
        r.finish_check(Ok(("me".into(), vec![pr(1)])), 1_000_800);
        assert_eq!(r.report(&store, |_| true).prs.len(), 1);
        assert!(r.inner().jobs.is_empty());
    }

    #[test]
    fn gh_errors_say_what_to_do() {
        assert!(gh_error(RunError::Missing).contains("brew install gh"));
        assert!(gh_error(RunError::Failed(
            "To get started with GitHub CLI, please run:  gh auth login".into()
        ))
        .contains("isn't logged in"));
        assert_eq!(
            gh_error(RunError::Failed("HTTP 502".into())),
            "`gh` failed: HTTP 502"
        );
    }
}
