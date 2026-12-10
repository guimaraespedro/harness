//! M12 end-to-end tests: PR reviews through the real daemon, with a fake `gh` (canned PR
//! lists; records what would be posted) and the fake agent as the reviewing CLI (Claude
//! Code's adapter, headless). The "GitHub" repos are throwaway bare repos in a temp folder,
//! reached through git's `insteadOf`, so nothing ever touches the network.

mod common;

use common::*;
use harness_client::Client;
use harness_core::paths::Paths;
use harness_core::review::{PrGroup, ReviewState, ReviewsReport, Severity, Verdict};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn fakegh_bin() -> PathBuf {
    let path = fakeagent_bin().with_file_name("fakegh");
    assert!(path.exists(), "fakegh wasn't built");
    path
}

/// A "GitHub" repo (a bare repo) with `main`, and a local clone of it whose `origin` says
/// `https://github.com/<repo>.git` (rewritten to the bare repo by `insteadOf`).
struct Remote {
    bare: PathBuf,
    /// A scratch clone used to make commits for PRs.
    work: PathBuf,
}

impl Remote {
    fn new(root: &Path, name: &str) -> Self {
        let bare = root.join(format!("{name}.git"));
        let work = root.join(format!("{name}-work"));
        git(
            root,
            &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
        );
        git(root, &["init", "-q", "-b", "main", work.to_str().unwrap()]);
        for args in [
            &["config", "user.email", "t@example.com"][..],
            &["config", "user.name", "t"],
            &["remote", "add", "origin", bare.to_str().unwrap()],
        ] {
            git(&work, args);
        }
        std::fs::create_dir_all(work.join("src")).unwrap();
        std::fs::write(work.join("src/app.txt"), "one\ntwo\nthree\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "init"]);
        git(&work, &["push", "-q", "origin", "main"]);
        Self { bare, work }
    }

    /// A PR: a commit on top of `main` changing `file`, published as `refs/pull/<n>/head`.
    /// Returns its head commit.
    fn pr(&self, n: u64, file: &str, content: &str) -> String {
        git(
            &self.work,
            &["checkout", "-q", "-B", &format!("pr{n}"), "main"],
        );
        let path = self.work.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        git(&self.work, &["add", "."]);
        git(&self.work, &["commit", "-q", "-m", &format!("pr {n}")]);
        git(
            &self.work,
            &[
                "push",
                "-q",
                "-f",
                "origin",
                &format!("HEAD:refs/pull/{n}/head"),
            ],
        );
        git(&self.work, &["rev-parse", "HEAD"])
    }

    /// Another commit on PR `n`.
    fn push_more(&self, n: u64, file: &str, content: &str) -> String {
        git(&self.work, &["checkout", "-q", &format!("pr{n}")]);
        std::fs::write(self.work.join(file), content).unwrap();
        git(&self.work, &["commit", "-q", "-am", "more"]);
        git(
            &self.work,
            &[
                "push",
                "-q",
                "-f",
                "origin",
                &format!("HEAD:refs/pull/{n}/head"),
            ],
        );
        git(&self.work, &["rev-parse", "HEAD"])
    }

    /// The user's own clone, at `dir`, pretending to come from github.com/`repo`.
    fn clone_as(&self, dir: &Path, repo: &str) {
        let url = format!("https://github.com/{repo}.git");
        git(
            dir.parent().unwrap(),
            &[
                "clone",
                "-q",
                self.bare.to_str().unwrap(),
                dir.to_str().unwrap(),
            ],
        );
        git(dir, &["remote", "set-url", "origin", &url]);
        git(
            dir,
            &[
                "config",
                &format!("url.{}.insteadOf", self.bare.display()),
                &url,
            ],
        );
    }
}

fn node(repo: &str, n: u64, title: &str, author: &str, head: &str, updated: &str) -> Value {
    json!({
        "number": n, "title": title, "url": format!("https://github.com/{repo}/pull/{n}"),
        "isDraft": false, "headRefOid": head, "baseRefName": "main",
        "headRefName": format!("feature/{n}"), "body": format!("Body of {n}"),
        "updatedAt": updated, "author": {"login": author},
        "repository": {"nameWithOwner": repo}
    })
}

struct Gh {
    dir: PathBuf,
}

impl Gh {
    fn set_prs(&self, requested: &[Value], mine: &[Value]) {
        let answer = json!({"data": {
            "viewer": {"login": "me"},
            "requested": {"nodes": requested},
            "assigned": {"nodes": []},
            "mine": {"nodes": mine},
        }});
        std::fs::write(self.dir.join("search.json"), answer.to_string()).unwrap();
    }

    fn posted(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("posted.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

fn setup() -> (TestEnv, Gh) {
    let mut env = TestEnv::with_fake_tools();
    let gh_dir = env.home.path().join("fakegh");
    std::fs::create_dir_all(&gh_dir).unwrap();
    let home = env.home.path().to_path_buf();
    env.env.extend([
        ("HARNESS_GH_BIN".into(), fakegh_bin().display().to_string()),
        ("FAKEGH_DIR".into(), gh_dir.display().to_string()),
        (
            "FAKEAGENT_HEADLESS_LOG".into(),
            home.join("headless.log").display().to_string(),
        ),
        (
            "FAKEAGENT_HEADLESS_ARGS".into(),
            home.join("headless-args.log").display().to_string(),
        ),
        ("FAKEAGENT_HEADLESS_MS".into(), "100".into()),
    ]);
    (env, Gh { dir: gh_dir })
}

/// A client that starts the daemon (with the test's environment) when it isn't running.
fn client(env: &TestEnv) -> Client {
    let c = Client::new(Paths::at(env.home.path()))
        .with_daemon_exe(harness_bin())
        .with_daemon_env(env.env.clone());
    c.request(&harness_core::Request::Ping, true).unwrap();
    c
}

fn client_env(env: &TestEnv) -> BTreeMap<String, String> {
    let mut vars: BTreeMap<String, String> = std::env::vars().collect();
    vars.extend(env.env.iter().cloned());
    vars
}

fn report(env: &TestEnv) -> ReviewsReport {
    client(env).reviews(false, client_env(env)).unwrap()
}

/// Fetch the list again and wait for it (and the folder search after it).
fn refresh(env: &TestEnv) -> ReviewsReport {
    let before = report(env).checked_at;
    client(env).reviews(true, client_env(env)).unwrap();
    let mut last = ReviewsReport::default();
    wait_until("the PR list to be fetched", || {
        last = report(env);
        !last.checking && (last.checked_at != before || last.problem.is_some())
    });
    // Folders are looked for (and closed PRs cleaned up) right after.
    std::thread::sleep(Duration::from_millis(500));
    report(env)
}

fn wait_reviews(env: &TestEnv) -> ReviewsReport {
    let mut last = ReviewsReport::default();
    wait_until("the reviews to finish", || {
        last = report(env);
        last.busy() == 0
    });
    last
}

fn reviewer_runs(env: &TestEnv) -> usize {
    std::fs::read_to_string(env.home.path().join("headless.log"))
        .unwrap_or_default()
        .lines()
        .count()
}

#[test]
fn review_all_then_only_changed_ones_discuss_post_and_cleanup() {
    let (env, gh) = setup();
    let root = env.workdir.path().to_path_buf();
    let app = Remote::new(&root, "app");
    let bug = app.pr(1, "src/feature.txt", "fine\nBUG here\n");
    let clean = app.pr(2, "src/app.txt", "one\ntwo\nthree\nfour\n");
    let failing = app.pr(4, "src/other.txt", "x\n");
    let mine_folder = root.join("my-app");
    app.clone_as(&mine_folder, "acme/app");
    let user_head = git(&mine_folder, &["rev-parse", "HEAD"]);
    let user_branches = git(&mine_folder, &["branch", "--list"]);

    gh.set_prs(
        &[
            node(
                "acme/app",
                1,
                "Add the feature",
                "ana",
                &bug,
                "2026-12-05T10:00:00Z",
            ),
            node(
                "acme/api",
                3,
                "Rate-limit login",
                "joao",
                "abc",
                "2026-12-04T10:00:00Z",
            ),
            node(
                "acme/app",
                4,
                "review-fail please",
                "ana",
                &failing,
                "2026-12-01T10:00:00Z",
            ),
        ],
        &[node(
            "acme/app",
            2,
            "Count to four",
            "me",
            &clean,
            "2026-12-03T10:00:00Z",
        )],
    );

    // A session in my clone: that's how harness knows where acme/app lives.
    let out = env.cmd_in(&mine_folder, &["new", "claude", "--detach"]);
    assert!(out.status.success(), "{out:?}");

    let r = refresh(&env);
    assert_eq!(r.problem, None);
    assert_eq!(r.login.as_deref(), Some("me"));
    let keys: Vec<(String, PrGroup)> = r.prs.iter().map(|p| (p.pr.key(), p.pr.group)).collect();
    assert_eq!(
        keys,
        [
            ("acme/app#1".to_string(), PrGroup::ToReview),
            ("acme/api#3".to_string(), PrGroup::ToReview),
            ("acme/app#4".to_string(), PrGroup::ToReview),
            ("acme/app#2".to_string(), PrGroup::Mine),
        ]
    );
    let app_pr = r.find("acme/app#1").unwrap();
    assert!(
        app_pr.folder.is_some(),
        "found the clone through the session"
    );
    let api_pr = r.find("acme/api#3").unwrap();
    assert_eq!(api_pr.folder, None);
    assert!(api_pr.status().1.contains("Choose folder"));
    assert_eq!(r.to_review(), 3, "not the one without a folder");

    // A folder that isn't a clone of the repo is refused.
    let err = client(&env)
        .review_folder("acme/api", &mine_folder)
        .unwrap_err()
        .to_string();
    assert!(err.contains("isn't a clone of acme/api"), "{err}");

    // Review all.
    client(&env).review(&[], true, client_env(&env)).unwrap();
    let r = wait_reviews(&env);
    assert_eq!(reviewer_runs(&env), 3);

    let one = r.find("acme/app#1").unwrap();
    assert_eq!(one.state, ReviewState::Ready);
    let review = one.review.as_ref().unwrap();
    assert_eq!(review.verdict, Some(Verdict::HasIssues));
    assert_eq!(review.findings.len(), 1);
    assert_eq!(review.findings[0].severity, Severity::Bug);
    assert_eq!(
        review.findings[0].place().as_deref(),
        Some("src/feature.txt:2")
    );
    assert!(
        review.what.contains(&bug[..7]),
        "reviewed at the PR's head: {}",
        review.what
    );
    assert_eq!(one.reviewed_sha.as_deref(), Some(bug.as_str()));
    assert_eq!(one.status(), ("✓", "1 issue".into()));

    let two = r.find("acme/app#2").unwrap();
    assert_eq!(
        two.review.as_ref().unwrap().verdict,
        Some(Verdict::LooksGood)
    );
    assert!(two.review.as_ref().unwrap().what.contains("src/app.txt"));

    let four = r.find("acme/app#4").unwrap();
    assert_eq!(four.state, ReviewState::Failed);
    assert!(
        four.error.as_deref().unwrap().contains("failed on purpose"),
        "{:?}",
        four.error
    );
    assert_eq!(r.find("acme/api#3").unwrap().state, ReviewState::None);

    // The reviewer ran read-only, in the review's own worktree, with a saved conversation.
    let runs: Vec<Value> = std::fs::read_to_string(env.home.path().join("headless-args.log"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let wt1 = env.home.path().join("reviews/acme-app-1");
    let run1 = runs
        .iter()
        .find(|r| Path::new(r["cwd"].as_str().unwrap()).ends_with("reviews/acme-app-1"))
        .expect("a run in the PR's worktree");
    let args: Vec<&str> = run1["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert!(
        args.windows(2)
            .any(|w| w == ["--permission-mode", "dontAsk"]),
        "{args:?}"
    );
    assert!(args.contains(&"--session-id"));
    assert_eq!(git(&wt1, &["rev-parse", "HEAD"]), bug);

    // My clone wasn't touched: same checkout, same branches, nothing changed.
    assert_eq!(git(&mine_folder, &["rev-parse", "HEAD"]), user_head);
    assert_eq!(git(&mine_folder, &["branch", "--list"]), user_branches);
    assert_eq!(git(&mine_folder, &["status", "--porcelain"]), "");

    // One notification when they're all done.
    wait_until("the notification", || {
        env.notifications()
            .iter()
            .any(|n| n.contains("2 PRs reviewed — 1 has issues, 1 failed"))
    });

    // Pressing it again right away reviews nothing new (only the failed one is retried).
    client(&env).review(&[], true, client_env(&env)).unwrap();
    wait_reviews(&env);
    assert_eq!(reviewer_runs(&env), 4);

    // A new commit on my PR: only that one is reviewed again.
    let clean2 = app.push_more(2, "src/app.txt", "one\ntwo\nthree\nfour\nfive\n");
    gh.set_prs(
        &[
            node(
                "acme/app",
                1,
                "Add the feature",
                "ana",
                &bug,
                "2026-12-05T10:00:00Z",
            ),
            node(
                "acme/api",
                3,
                "Rate-limit login",
                "joao",
                "abc",
                "2026-12-04T10:00:00Z",
            ),
        ],
        &[node(
            "acme/app",
            2,
            "Count to four",
            "me",
            &clean2,
            "2026-12-06T10:00:00Z",
        )],
    );
    let r = refresh(&env);
    let two = r.find("acme/app#2").unwrap();
    assert!(two.outdated());
    assert_eq!(two.status().0, "↻");
    assert!(!r.find("acme/app#1").unwrap().needs_review());
    client(&env).review(&[], true, client_env(&env)).unwrap();
    let r = wait_reviews(&env);
    assert_eq!(reviewer_runs(&env), 5);
    assert_eq!(
        r.find("acme/app#2").unwrap().reviewed_sha.as_deref(),
        Some(clean2.as_str())
    );
    assert_eq!(
        git(
            &env.home.path().join("reviews/acme-app-2"),
            &["rev-parse", "HEAD"]
        ),
        clean2
    );

    // Discuss: a session in the review's worktree, continuing the reviewer's
    // conversation; asking again gives the same session.
    let s = client(&env)
        .review_discuss("acme/app#1", 80, 24, client_env(&env))
        .unwrap();
    assert_eq!(s.name, "Review app#1");
    assert!(s.cwd.ends_with("reviews/acme-app-1"), "{:?}", s.cwd);
    assert!(s.command.iter().any(|a| a == "--resume"), "{:?}", s.command);
    let again = client(&env)
        .review_discuss("acme/app#1", 80, 24, client_env(&env))
        .unwrap();
    assert_eq!(again.id, s.id);
    assert_eq!(
        report(&env).find("acme/app#1").unwrap().session.as_deref(),
        Some(s.id.as_str())
    );
    // It opens as a chat (M13), continuing the reviewer's own conversation.
    assert!(s.chat);
    let mut term = env.terminal(&["attach", &s.id]);
    term.wait_for("type a message");
    term.type_text("why is that a bug?\r");
    term.wait_for("echo: why is that a bug?");
    term.type_text("\x1d");
    term.wait_exit();

    // Post: only when asked, as a comment.
    assert!(gh.posted().is_empty(), "nothing posted by itself");
    client(&env)
        .review_post("acme/app#1", "**Verdict:** has issues\n", client_env(&env))
        .unwrap();
    let posted = gh.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0]["url"], "https://github.com/acme/app/pull/1");
    assert_eq!(posted[0]["body"], "**Verdict:** has issues\n");
    let args: Vec<&str> = posted[0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert!(args.contains(&"--comment") && !args.contains(&"--approve"));
    assert!(report(&env).find("acme/app#1").unwrap().posted_at.is_some());

    // PR 2 is merged: it leaves the list, and its review and worktree go. PR 1 left the
    // list too but is still open: it's kept.
    std::fs::write(gh.dir.join("closed"), "acme/app#2\n").unwrap();
    gh.set_prs(
        &[node(
            "acme/api",
            3,
            "Rate-limit login",
            "joao",
            "abc",
            "2026-12-04T10:00:00Z",
        )],
        &[],
    );
    refresh(&env);
    let wt2 = env.home.path().join("reviews/acme-app-2");
    wait_until("the merged PR's worktree to go", || !wt2.exists());
    assert!(wt1.exists(), "PR 1 is still open");
    assert!(!git(&mine_folder, &["worktree", "list"]).contains("acme-app-2"));
}

#[test]
fn not_logged_in_says_what_to_do() {
    let (env, gh) = setup();
    std::fs::write(gh.dir.join("logged_out"), "").unwrap();
    let r = refresh(&env);
    let problem = r.problem.expect("a problem");
    assert!(problem.contains("gh auth login"), "{problem}");
    assert!(r.prs.is_empty());

    // Not installed.
    let mut env2 = TestEnv::with_fake_tools();
    env2.env
        .push(("HARNESS_GH_BIN".into(), "/nonexistent/gh".into()));
    let r = refresh(&env2);
    assert!(r.problem.unwrap().contains("brew install gh"));
}

#[test]
fn choose_folder_for_a_repo() {
    let (env, gh) = setup();
    let root = env.workdir.path().to_path_buf();
    let api = Remote::new(&root, "api");
    let head = api.pr(3, "src/limit.txt", "limit\n");
    gh.set_prs(
        &[node(
            "acme/api",
            3,
            "Rate-limit login",
            "joao",
            &head,
            "2026-12-04T10:00:00Z",
        )],
        &[],
    );
    let r = refresh(&env);
    assert_eq!(r.find("acme/api#3").unwrap().folder, None);
    let folder = root.join("api-clone");
    api.clone_as(&folder, "acme/api");
    // A subfolder is fine: its clone's top folder is remembered.
    let r = client(&env)
        .review_folder("acme/api", &folder.join("src"))
        .unwrap();
    let got = r.find("acme/api#3").unwrap().folder.clone().unwrap();
    assert_eq!(got.canonicalize().unwrap(), folder.canonicalize().unwrap());
    client(&env)
        .review(&["acme/api#3".to_string()], false, client_env(&env))
        .unwrap();
    let r = wait_reviews(&env);
    assert_eq!(
        r.find("acme/api#3")
            .unwrap()
            .review
            .as_ref()
            .unwrap()
            .verdict,
        Some(Verdict::LooksGood)
    );
    // Remembered across a daemon restart.
    let out = env.cmd(&["daemon", "--stop"]);
    assert!(out.status.success());
    let r = refresh(&env);
    let pr = r.find("acme/api#3").unwrap();
    assert!(pr.folder.is_some());
    assert_eq!(pr.state, ReviewState::Ready, "the review is kept");
}

/// The dashboard's Reviews screen (`P`): the list, Review all, then the review itself.
#[test]
fn dashboard_reviews_screen() {
    let (env, gh) = setup();
    let root = env.workdir.path().to_path_buf();
    let app = Remote::new(&root, "app");
    let bug = app.pr(1, "src/feature.txt", "fine\nBUG here\n");
    let mine_folder = root.join("my-app");
    app.clone_as(&mine_folder, "acme/app");
    gh.set_prs(
        &[node(
            "acme/app",
            1,
            "Add the feature",
            "ana",
            &bug,
            "2026-12-05T10:00:00Z",
        )],
        &[],
    );
    // A session in the clone, so harness knows where acme/app lives.
    let out = env.cmd_in(&mine_folder, &["new", "claude", "--detach"]);
    assert!(out.status.success(), "{out:?}");

    let mut t = env.terminal_sized(&[], 30, 120);
    t.wait_for("SESSIONS");
    t.type_text("P");
    t.wait_for("Add the feature");
    t.wait_for("not reviewed yet");
    t.type_text("a");
    t.wait_for("1 issue");
    t.type_text("\r");
    t.wait_for("src/feature.txt:2");
    t.wait_for("has issues");
    t.type_text("\x1b");
    t.wait_for("review all (0)");
    t.type_text("q");
    t.wait_for("SESSIONS");
}
