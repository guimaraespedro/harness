//! M4 end-to-end tests: the new-session dialog, worktree sessions, rename, kill, filter,
//! auto-titles and notifications, through the real binary with the fake agent.

mod common;

use common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn session(env: &TestEnv, id: &str) -> Option<Value> {
    env.sessions().into_iter().find(|s| s["id"] == id)
}

fn name_of(env: &TestEnv, id: &str) -> String {
    session(env, id).expect("session")["name"]
        .as_str()
        .unwrap()
        .to_string()
}

fn by_name(env: &TestEnv, name: &str) -> Option<Value> {
    env.sessions().into_iter().find(|s| s["name"] == name)
}

fn new_detached(env: &TestEnv, cwd: &Path, args: &[&str]) -> String {
    let mut all = vec!["new"];
    all.extend(args);
    all.push("--detach");
    let out = env.cmd_in(cwd, &all);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A git repository with one commit, at `<workdir>/<name>`.
fn repo(env: &TestEnv, name: &str) -> PathBuf {
    let dir = env.workdir.path().join(name);
    std::fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.email", "t@example.com"]);
    git(&dir, &["config", "user.name", "t"]);
    std::fs::write(dir.join("README.md"), "hi\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "init"]);
    dir.canonicalize().unwrap()
}

#[test]
fn new_session_dialog_starts_sessions_and_titles_them() {
    let env = TestEnv::with_fake_tools();
    let mut t = env.terminal_sized(&[], 30, 100);
    t.wait_for("No sessions yet");

    // n → dialog; Tab three times to the prompt; Enter starts it. With a first prompt the
    // session is named after it and the dashboard stays put.
    t.type_text("n");
    t.wait_for("New session");
    t.wait_for("claude  codex");
    t.type_text("\t\t\t");
    t.type_text("fix the login bug");
    t.wait_for("fix the login bug");
    t.type_text("\r");
    t.wait_for("started fix the login bug");
    t.wait_for("● fix the login bug");
    let s = by_name(&env, "fix the login bug").expect("titled from the prompt");
    assert_eq!(s["tool"], "claude");
    assert_eq!(s["auto_title"], false);

    // A name typed in the dialog is kept: the first prompt doesn't replace it.
    t.type_text("n");
    t.wait_for("from the first prompt");
    t.type_text("\t");
    t.type_text("my-name");
    t.type_text("\t\t");
    t.type_text("tidy the readme");
    t.wait_for("tidy the readme");
    t.type_text("\r");
    t.wait_for("started my-name");
    let s = by_name(&env, "my-name").expect("named in the dialog");
    assert_eq!(s["auto_title"], false);
    assert!(by_name(&env, "tidy the readme").is_none());

    // Without a prompt: you type into it right away, in the pane; the first prompt typed
    // names it (reported by Claude's UserPromptSubmit hook).
    t.type_text("n");
    t.wait_for("New session");
    t.type_text("\r");
    wait_until("typing into the new session", || {
        let v = t.visible();
        v.contains("✎ TYPING") && v.contains("fakeagent ready")
    });
    t.type_text("add tests for the auth module\r");
    t.wait_for("echo: add tests for the auth module");
    t.type_text("\x1d");
    t.wait_for("add tests for the auth module");
    let s = by_name(&env, "add tests for the auth module").expect("titled from typing");
    assert_eq!(s["auto_title"], false);

    // A later prompt doesn't rename it again.
    let id = s["id"].as_str().unwrap().to_string();
    let mut a = env.terminal(&["attach", &id]);
    a.wait_for("> ");
    a.type_text("something else entirely\r");
    a.wait_for("echo: something else");
    a.type_text("\x1d");
    assert!(a.wait_exit().success());
    assert_eq!(name_of(&env, &id), "add tests for the auth module");

    // Picking another tool and a model; an error (unknown folder) keeps the dialog open.
    t.type_text("n");
    t.wait_for("New session");
    t.type_text("\x1b[C"); // → codex
    t.type_text("\t\t");
    t.type_text("gpt-5.5");
    t.type_text("\t\t\t");
    t.type_text("\x15/no/such/folder");
    t.type_text("\r");
    t.wait_for("does not exist");
    t.type_text("\x1b");
    wait_until("dialog closed", || !t.visible().contains("New session"));
    t.type_text("q");
    assert!(t.wait_exit().success());
}

#[test]
fn typed_first_line_titles_tools_without_prompt_hooks() {
    let env = TestEnv::new();
    let wd = env.workdir.path();
    let folder = wd.file_name().unwrap().to_string_lossy().into_owned();
    let id = new_detached(&env, wd, &["fakeagent"]);
    assert_eq!(
        name_of(&env, &id),
        folder,
        "placeholder until the first prompt"
    );
    assert_eq!(session(&env, &id).unwrap()["auto_title"], true);

    let mut t = env.terminal(&["attach", &id]);
    t.wait_for("> ");
    // Answers that aren't real prompts (like `y`) don't count; edits are applied.
    t.type_text("y\r");
    t.wait_for("echo: y");
    t.type_text("refactor teh\x7f\x7fhe api\r");
    t.wait_for("echo: refactor the api");
    wait_until("titled", || name_of(&env, &id) == "refactor the api");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());

    // Named sessions keep their name.
    let named = new_detached(&env, wd, &["fakeagent", "--name", "mine"]);
    let mut t = env.terminal(&["attach", &named]);
    t.wait_for("> ");
    t.type_text("do the thing\r");
    t.wait_for("echo: do the thing");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
    assert_eq!(name_of(&env, &named), "mine");

    // `--prompt` titles at once (the fake agent's custom tool has no prompt_args, so use
    // Claude's adapter through the fake agent).
    let env2 = TestEnv::with_fake_tools();
    let p = new_detached(
        &env2,
        env2.workdir.path(),
        &["claude", "-p", "write the docs\nplease"],
    );
    assert_eq!(name_of(&env2, &p), "write the docs");
}

#[test]
fn rename_kill_and_filter_from_the_dashboard_and_cli() {
    let env = TestEnv::new();
    let wd = env.workdir.path();
    let a = new_detached(&env, wd, &["fakeagent", "--name", "alpha"]);
    let b = new_detached(&env, wd, &["fakeagent", "--name", "beta"]);
    let c = new_detached(&env, wd, &["fakeagent", "--name", "gamma"]);

    let mut t = env.terminal_sized(&[], 24, 100);
    t.wait_for("○ gamma");

    // `/` filters as you type; Enter keeps the filter; Esc clears it.
    t.type_text("/");
    t.wait_for("/ filter:");
    t.type_text("bet");
    wait_until("filtered", || {
        let v = t.visible();
        v.contains("○ beta") && !v.contains("○ alpha") && !v.contains("○ gamma")
    });
    t.wait_for("PREVIEW: beta");
    t.type_text("\r");
    t.wait_for("SESSIONS  /bet");

    // `r` renames the selected (filtered) session.
    t.type_text("r");
    t.wait_for("Rename session");
    t.type_text("\x15better name\r");
    wait_until("renamed", || name_of(&env, &b) == "better name");
    t.wait_for("○ better name"); // still matches `bet`
    t.type_text("\x1b");
    t.wait_for("○ better name");
    t.wait_for("○ alpha");

    // `x` asks first; `n` keeps it; `y` kills it and takes it off the list.
    t.type_text("/alpha\r");
    t.wait_for("PREVIEW: alpha");
    t.type_text("x");
    t.wait_for("Stop alpha and remove it from the list?");
    t.type_text("n");
    wait_until("dialog closed", || !t.visible().contains("Kill session"));
    assert!(session(&env, &a).is_some());
    t.type_text("x");
    t.wait_for("Kill session");
    t.type_text("y");
    wait_until("alpha removed", || session(&env, &a).is_none());
    t.wait_for("No session matches");
    t.type_text("\x1b");
    t.wait_for("○ gamma");
    assert!(!t.visible().contains("alpha"));
    t.type_text("q");
    assert!(t.wait_exit().success());

    // The CLI does the same.
    let out = env.cmd(&["rename", &c, "  "]);
    assert!(!out.status.success(), "empty names are refused");
    assert!(env.cmd(&["rename", &c, "gamma ray"]).status.success());
    assert!(env.cmd(&["kill", "gamma ray"]).status.success());
    assert!(session(&env, &c).is_none());

    // Renames and removals survive a daemon restart.
    assert!(env.cmd(&["daemon", "--stop"]).status.success());
    let names: Vec<String> = env
        .sessions()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["better name"]);

    // A stopped session can be removed too (nothing to kill).
    assert!(env.cmd(&["kill", &b]).status.success());
    assert!(env.sessions().is_empty());
}

#[test]
fn worktree_sessions() {
    let env = TestEnv::with_fake_tools();
    let repo = repo(&env, "shop");
    let main_id = new_detached(&env, &repo, &["claude", "--name", "main-work"]);

    // CLI: a worktree on a new branch, in ~/.harness/worktrees.
    let wt_id = new_detached(&env, &repo, &["claude", "--worktree"]);
    let s = session(&env, &wt_id).unwrap();
    let branch = format!("harness/{wt_id}");
    assert_eq!(s["worktree"]["branch"], branch.as_str());
    assert_eq!(s["worktree"]["repo"], repo.to_str().unwrap());
    let wt_dir = PathBuf::from(s["cwd"].as_str().unwrap());
    assert!(
        wt_dir.starts_with(env.home.path().join("worktrees")),
        "{wt_dir:?}"
    );
    assert!(wt_dir.join("README.md").exists());
    assert!(git(&repo, &["worktree", "list"]).contains(&branch));
    assert_eq!(
        s["name"],
        branch.as_str(),
        "placeholder until the first prompt"
    );

    // Dashboard: both sessions share the repository's tab; `w` makes another worktree.
    let mut t = env.terminal_sized(&[], 30, 110);
    t.wait_for("○ main-work");
    t.wait_for(&format!("○ {branch}"));
    let tabs = t.visible().lines().next().unwrap().to_string();
    assert_eq!(tabs.matches("[shop").count(), 1, "{tabs}");
    t.type_text("w");
    t.wait_for("New session in a git worktree");
    t.wait_for("shop  other folder"); // its project is preset
    t.type_text("\t\t\t\t\t\t");
    t.type_text("feature/cart");
    t.type_text("\r");
    wait_until("typing into the worktree session", || {
        let v = t.visible();
        v.contains("✎ TYPING") && v.contains("fakeagent ready")
    });
    t.type_text("\x1d");
    t.wait_for("○ feature/cart");
    assert!(git(&repo, &["branch", "--list", "feature/cart"]).contains("feature/cart"));
    let cart = by_name(&env, "feature/cart").unwrap();
    let cart_dir = PathBuf::from(cart["cwd"].as_str().unwrap());
    assert!(cart_dir.ends_with("feature-cart"));

    // `x` then `d`: kill it and delete its worktree (the branch stays).
    t.type_text("/cart\r");
    t.wait_for("PREVIEW: feature/cart");
    t.type_text("x");
    t.wait_for("It has its own worktree (feature/cart)");
    t.type_text("d");
    wait_until("worktree deleted", || !cart_dir.exists());
    assert!(by_name(&env, "feature/cart").is_none());
    assert!(!git(&repo, &["worktree", "list"]).contains("feature-cart"));
    assert!(git(&repo, &["branch", "--list", "feature/cart"]).contains("feature/cart"));
    t.type_text("\x1bq");
    assert!(t.wait_exit().success());

    // A worktree with uncommitted work is kept (the session still goes).
    std::fs::write(wt_dir.join("work.txt"), "unsaved").unwrap();
    let out = env.cmd(&["kill", &wt_id, "--delete-worktree"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("worktree was kept"), "{err}");
    assert!(wt_dir.join("work.txt").exists());
    assert!(session(&env, &wt_id).is_none());

    // Not a git repository: a clear error.
    let out = env.cmd(&["new", "claude", "--worktree", "--detach"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not in a git repository"));

    // The main checkout is untouched by all this.
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert!(session(&env, &main_id).is_some());
}

#[test]
fn notifications_and_bells_only_when_not_watching() {
    let env = TestEnv::with_fake_claude();
    let wd = env.workdir.path();
    let a = new_detached(&env, wd, &["claude", "--name", "alpha"]);
    let b = new_detached(&env, wd, &["claude", "--name", "beta"]);
    wait_until("hooks up", || {
        [&a, &b]
            .iter()
            .all(|id| session(&env, id).unwrap()["native_id"].is_string())
    });

    // beta asks for permission while I'm attached to it: no notification.
    let mut t = env.terminal(&["attach", &b]);
    t.wait_for("> ");
    t.type_text("ask\r");
    t.wait_for("Allow? (y/n)");
    wait_until("waiting", || {
        session(&env, &b).unwrap()["status"] == "waiting"
    });
    t.type_text("y\r");
    t.wait_for("done");
    // The turn ends (Stop hook) while I'm still watching: seen, so idle.
    wait_until("idle", || session(&env, &b).unwrap()["status"] == "idle");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
    assert!(env.notifications().is_empty(), "{:?}", env.notifications());

    // beta finishes while I'm attached to alpha: OS notification, and a bell in alpha.
    let mut t = env.terminal(&["attach", &b]);
    t.wait_for("> ");
    t.type_text("work 1\r");
    t.wait_for("working 1/1");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
    let mut watching = env.terminal(&["attach", &a]);
    watching.wait_for("> ");
    wait_until("notified", || !env.notifications().is_empty());
    let n = env.notifications();
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(n[0].contains("beta (claude) is done"), "{n:?}");
    wait_until("bell rang in alpha", || {
        watching.raw_text().contains('\x07')
    });

    // alpha asks while nobody watches: "waiting for you".
    watching.type_text("\x1d");
    assert!(watching.wait_exit().success());
    let mut t = env.terminal(&["attach", &a]);
    t.wait_for("> ");
    t.type_text("ask 1\r\x1d"); // asks a second after I've detached
    assert!(t.wait_exit().success());
    wait_until("notified again", || env.notifications().len() == 2);
    let n = env.notifications();
    assert!(n[1].contains("alpha (claude) is waiting for you"), "{n:?}");
    let mut t = env.terminal(&["attach", &a]);
    t.wait_for("Allow? (y/n)");
    t.type_text("y\r");
    t.wait_for("done");
    wait_until("idle", || session(&env, &a).unwrap()["status"] == "idle");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());

    // Switched off in config.json: nothing.
    env.set_config(serde_json::json!({"notifications": {"os": false, "bell": false}}));
    let mut t = env.terminal(&["attach", &b]);
    t.wait_for("> ");
    t.type_text("work 1\r");
    t.wait_for("working 1/1");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
    let mut watching = env.terminal(&["attach", &a]);
    watching.wait_for("> ");
    wait_until("beta done", || {
        session(&env, &b).unwrap()["status"] == "done"
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!watching.raw_text().contains('\x07'));
    watching.type_text("\x1d");
    assert!(watching.wait_exit().success());
    assert_eq!(env.notifications().len(), 2, "{:?}", env.notifications());
}
