//! M9 end-to-end tests: the to-do list through the real binary, daemon and dashboard, with
//! the fake agent standing in for Claude Code. A started to-do goes open → in progress → to
//! review → done; killing its session puts it back to open.

mod common;

use common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A git repository with one commit (so worktrees can be made from it).
fn repo(env: &TestEnv, name: &str) -> PathBuf {
    let repo = env.workdir.path().join(name);
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo.canonicalize().unwrap()
}

/// `harness todo ls --json` in `dir`.
fn todos(env: &TestEnv, dir: &Path) -> Vec<Value> {
    let out = env.cmd_in(dir, &["todo", "ls", "--json"]);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn todo_named(env: &TestEnv, dir: &Path, text: &str) -> Value {
    todos(env, dir)
        .into_iter()
        .find(|t| t["text"] == text)
        .unwrap_or_else(|| panic!("no to-do {text:?}"))
}

fn wait_for_state(env: &TestEnv, dir: &Path, text: &str, state: &str) {
    wait_until(&format!("{text:?} to be {state}"), || {
        todo_named(env, dir, text)["state"] == state
    });
}

#[test]
fn todo_command_line() {
    let env = TestEnv::new();
    let dir = repo(&env, "app");
    let sub = dir.join("src");
    std::fs::create_dir(&sub).unwrap();
    let out = env.cmd_in(&dir, &["todo", "ls"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("No to-dos in app"));
    // From any folder of the project: the same list.
    let out = env.cmd_in(&sub, &["todo", "add", "first", "thing"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "1. first thing (in app)\n"
    );
    env.cmd_in(&dir, &["todo", "add", "second thing"]);
    env.cmd_in(&dir, &["todo", "add", "third thing"]);
    assert!(!env.cmd_in(&dir, &["todo", "add", "  "]).status.success());
    // Several at once, by the numbers `ls` shows.
    let out = env.cmd_in(&dir, &["todo", "done", "3", "1"]);
    assert!(out.status.success(), "{out:?}");
    let out = env.cmd_in(&dir, &["todo", "ls"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.starts_with("app — to do (1)\n  1. ○ second thing\ndone (2)\n"),
        "{text}"
    );
    let out = env.cmd_in(&dir, &["todo", "done", "5"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no to-do number 5"));
    // Another project has its own list.
    let other = repo(&env, "other");
    assert!(todos(&env, &other).is_empty());
}

#[test]
fn a_started_todo_goes_through_every_state() {
    let env = TestEnv::with_fake_tools();
    let dir = repo(&env, "shop");
    env.cmd_in(&dir, &["todo", "add", "work 3"]);
    env.cmd_in(&dir, &["todo", "add", "echo later"]);
    // A session so the dashboard opens on this project's tab.
    let out = env.cmd_in(&dir, &["new", "shell", "--detach"]);
    assert!(out.status.success(), "{out:?}");

    let mut t = env.terminal_sized(&[], 30, 110);
    t.wait_for("T to do (2)");
    t.type_text("T");
    t.wait_for("TO DO (2)");
    t.wait_for("○ work 3");
    // Enter: the new-session dialog, filled in from the to-do; Enter again starts it.
    t.type_text("\r");
    t.wait_for("Start the to-do");
    t.wait_for("Prompt   work 3");
    t.type_text("\r");
    // The fake agent works for 3 seconds: in progress, linked to its session.
    t.wait_for("in progress");
    let todo = todo_named(&env, &dir, "work 3");
    assert_eq!(todo["state"], "in_progress");
    let sid = todo["session"].as_str().unwrap().to_string();
    let session = env
        .sessions()
        .into_iter()
        .find(|s| s["id"] == sid.as_str())
        .unwrap();
    assert_eq!(session["name"], "work 3");
    // It finishes: to review (here and on the command line).
    t.wait_for("to review");
    wait_for_state(&env, &dir, "work 3", "to_review");
    // Enter on it jumps to its session in the list.
    t.type_text("\r");
    t.wait_for("PREVIEW: work 3");
    // Back on the list, Space ticks it off: done.
    t.type_text("T");
    t.wait_for("TO DO (2)");
    t.type_text(" ");
    t.wait_for("DONE (1)");
    wait_for_state(&env, &dir, "work 3", "done");
    // Killing the session of a done to-do leaves it done.
    assert!(env.cmd(&["kill", &sid]).status.success());
    wait_for_state(&env, &dir, "work 3", "done");

    // The other one, in a worktree (`w`); killing its session puts it back to open.
    t.wait_for("○ echo later");
    t.type_text("w");
    t.wait_for("Start the to-do in a git worktree");
    t.type_text("\r");
    wait_until("started", || {
        todo_named(&env, &dir, "echo later")["session"].is_string()
    });
    let todo = todo_named(&env, &dir, "echo later");
    let sid = todo["session"].as_str().unwrap().to_string();
    let session = env
        .sessions()
        .into_iter()
        .find(|s| s["id"] == sid.as_str())
        .unwrap();
    assert!(session["worktree"]["branch"].is_string(), "{session}");
    // The fake agent echoes and finishes at once.
    wait_for_state(&env, &dir, "echo later", "to_review");
    assert!(env.cmd(&["kill", &sid]).status.success());
    wait_for_state(&env, &dir, "echo later", "open");
    assert!(todo_named(&env, &dir, "echo later")["session"].is_null());
    t.wait_for("○ echo later");

    // Added from the command line: shows up in the open dashboard.
    env.cmd_in(&dir, &["todo", "add", "from the cli"]);
    t.wait_for("○ from the cli");
    // q: back to the sessions; q again quits.
    t.type_text("q");
    t.wait_for("SESSIONS");
    t.type_text("q");
    assert!(t.wait_exit().success());
}
