//! M8 end-to-end tests: killing several sessions at once (dashboard marks and `harness
//! kill a b c`), "Clean up", and worktrees in a bulk kill, through the real binary with the
//! fake agent.

mod common;

use common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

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

/// Type a line into a session through `harness attach`, then detach (unless the line
/// ends the session).
fn type_into(env: &TestEnv, id: &str, line: &str) {
    let mut a = env.terminal(&["attach", id]);
    a.wait_for("> ");
    a.type_text(&format!("{line}\r"));
    if !line.starts_with("exit") {
        a.wait_for(line);
        a.type_text("\x1d");
    }
    a.wait_exit();
}

fn state(s: &Value) -> &str {
    s["state"]["state"].as_str().unwrap_or("")
}

#[test]
fn clean_up_and_kill_several_from_the_dashboard() {
    let mut env = TestEnv::with_fake_tools();
    // Terminals run a clean `/bin/sh` with a `$ ` prompt, not the user's login shell.
    let rc = env.home.path().join("shrc");
    std::fs::write(&rc, "PS1='$ '\n").unwrap();
    env.env.push(("HARNESS_SHELL_BIN".into(), "/bin/sh".into()));
    env.env
        .push(("ENV".into(), rc.to_string_lossy().into_owned()));
    let dir = env.workdir.path().join("tidy");
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    for (name, line) in [
        ("busy-one", "work 120"),
        ("busy-two", "work 120"),
        ("ended-one", "exit 3"),
    ] {
        let id = new_detached(&env, &dir, &["claude", "--name", name]);
        type_into(&env, &id, line);
    }
    new_detached(&env, &dir, &["claude", "--name", "idle-one"]);
    let term = new_detached(&env, &dir, &["shell", "--name", "term-one"]);
    // The terminal's shell exits.
    let mut a = env.terminal(&["attach", &term]);
    a.wait_for("$");
    a.type_text("exit\r");
    a.wait_exit();
    let settled = || {
        let s = |n: &str| by_name(&env, n).unwrap();
        s("busy-one")["status"] == "running"
            && s("busy-two")["status"] == "running"
            && state(&s("ended-one")) == "exited"
            && state(&s("term-one")) == "exited"
            && s("idle-one")["status"] == "idle"
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !settled() {
        let now: Vec<String> = env
            .sessions()
            .iter()
            .map(|s| format!("{} {} {}", s["name"], state(s), s["status"]))
            .collect();
        assert!(std::time::Instant::now() < deadline, "statuses: {now:#?}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let mut t = env.terminal_sized(&[], 30, 110);
    t.wait_for("busy-one");

    // C: everything not in use is proposed, ticked; the busy ones aren't.
    t.type_text("C");
    t.wait_for("Clean up tidy");
    let v = t.visible();
    for name in ["[x] idle-one", "[x] ended-one", "[x] term-one"] {
        assert!(v.contains(name), "{name} missing:\n{v}");
    }
    assert!(!v.contains("[x] busy"), "{v}");
    // Untick the first (idle-one) and confirm.
    t.type_text(" ");
    t.wait_for("[ ] idle-one");
    t.type_text("\r");
    t.wait_for("removed 2 sessions");
    assert!(by_name(&env, "ended-one").is_none());
    assert!(by_name(&env, "term-one").is_none());
    assert!(by_name(&env, "idle-one").is_some());

    // Mark both busy sessions with space; x kills them with one confirm.
    t.type_text("/busy\r");
    t.wait_for("/busy");
    t.type_text(" ");
    t.type_text("j");
    t.type_text(" ");
    t.wait_for("2 marked");
    t.type_text("x");
    t.wait_for("Kill 2 sessions");
    t.type_text("\r");
    t.wait_for("removed 2 sessions");
    assert!(by_name(&env, "busy-one").is_none());
    assert!(by_name(&env, "busy-two").is_none());
    assert!(by_name(&env, "idle-one").is_some());
    t.type_text("\x1bq");
    assert!(t.wait_exit().success());
}

#[test]
fn kill_several_from_the_cli_keeps_worktrees_with_changes() {
    let env = TestEnv::with_fake_tools();
    let repo = env.workdir.path().join("shop");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let repo = repo.canonicalize().unwrap();

    let a = new_detached(&env, &repo, &["claude", "--name", "a"]);
    let b = new_detached(&env, &repo, &["claude", "--name", "b"]);
    // Several ids at once.
    let out = env.cmd(&["kill", &a, &b]);
    assert!(out.status.success(), "{out:?}");
    assert!(env.sessions().is_empty());

    // One unknown id: the others still go, and it says which one failed.
    let c = new_detached(&env, &repo, &["claude", "--name", "c"]);
    let out = env.cmd(&["kill", &c, "no-such-session"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no-such-session"));
    assert!(env.sessions().is_empty());

    // Two worktrees, one with uncommitted work: that one is kept, the other is deleted,
    // both sessions go, and both branches stay.
    let clean = new_detached(&env, &repo, &["claude", "--worktree", "clean-wt"]);
    let dirty = new_detached(&env, &repo, &["claude", "--worktree", "dirty-wt"]);
    let dir_of = |id: &str| -> PathBuf {
        let s = env.sessions().into_iter().find(|s| s["id"] == id).unwrap();
        PathBuf::from(s["cwd"].as_str().unwrap())
    };
    let (clean_dir, dirty_dir) = (dir_of(&clean), dir_of(&dirty));
    std::fs::write(dirty_dir.join("work.txt"), "unsaved").unwrap();
    let out = env.cmd(&["kill", &clean, &dirty, "--delete-worktree"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&dirty) && err.contains("worktree was kept"),
        "{err}"
    );
    assert!(!err.contains(&clean), "{err}");
    assert!(env.sessions().is_empty());
    wait_until("clean worktree deleted", || !clean_dir.exists());
    assert!(dirty_dir.join("work.txt").exists());
    let branches = git(&repo, &["branch", "--list"]);
    assert!(
        branches.contains("clean-wt") && branches.contains("dirty-wt"),
        "{branches}"
    );
}
