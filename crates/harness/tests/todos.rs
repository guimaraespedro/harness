//! M9 end-to-end tests: the board through the real binary, daemon and dashboard, with the
//! fake agent standing in for Claude Code. A card started on an agent moves to "In progress",
//! then to "To review" when the agent finishes; killing its agent puts it back in "To do".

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
fn cards(env: &TestEnv, dir: &Path) -> Vec<Value> {
    let out = env.cmd_in(dir, &["todo", "ls", "--json"]);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn card_named(env: &TestEnv, dir: &Path, text: &str) -> Value {
    cards(env, dir)
        .into_iter()
        .find(|t| t["text"] == text)
        .unwrap_or_else(|| panic!("no card {text:?}"))
}

fn wait_for_column(env: &TestEnv, dir: &Path, text: &str, column: &str) {
    wait_until(&format!("{text:?} to be in {column}"), || {
        card_named(env, dir, text)["column"] == column
    });
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn todo_command_line() {
    let env = TestEnv::new();
    let dir = repo(&env, "app");
    let sub = dir.join("src");
    std::fs::create_dir(&sub).unwrap();
    assert!(stdout(&env.cmd_in(&dir, &["todo", "ls"])).contains("The board is empty"));
    // From any folder of the project: tagged with it.
    let out = env.cmd_in(&sub, &["todo", "add", "first", "thing"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), "#1 first thing [app] → To do\n");
    // A card for yourself, and one with notes.
    let out = env.cmd_in(&dir, &["todo", "add", "--personal", "buy milk"]);
    assert_eq!(stdout(&out), "#2 buy milk → To do\n");
    env.cmd_in(&dir, &["todo", "add", "--notes", "only the form", "third"]);
    assert!(!env.cmd_in(&dir, &["todo", "add", "  "]).status.success());
    // Move one, and several to "Done" at once (by their number).
    let out = env.cmd_in(&dir, &["todo", "move", "3", "review"]);
    assert_eq!(stdout(&out), "#3 third → To review\n");
    assert!(env
        .cmd_in(&dir, &["todo", "done", "1", "2"])
        .status
        .success());
    let text = stdout(&env.cmd_in(&dir, &["todo", "ls"]));
    assert!(
        text.starts_with("TO DO (0)\nIN PROGRESS (0)\nTO REVIEW (1)\n  #3 third        app\nDONE (2)\n  #2 buy milk\n  #1 first thing  app\n"),
        "{text}"
    );
    let out = env.cmd_in(&dir, &["todo", "done", "5"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no card #5"));
    assert!(!env
        .cmd_in(&dir, &["todo", "move", "3", "later"])
        .status
        .success());
    let third = card_named(&env, &dir, "third");
    assert_eq!(third["notes"], "only the form");
    assert_eq!(third["column"], "review");
    assert_eq!(third["project"], dir.display().to_string());
    // `--here`: only this folder's project.
    let other = repo(&env, "other");
    let text = stdout(&env.cmd_in(&other, &["todo", "ls", "--here"]));
    assert!(text.contains("No cards for other"), "{text}");
    assert_eq!(cards(&env, &other).len(), 3);
}

#[test]
fn a_started_card_moves_along_with_its_agent() {
    let env = TestEnv::with_fake_tools();
    let dir = repo(&env, "shop");
    env.cmd_in(&dir, &["todo", "add", "work 3"]);
    env.cmd_in(&dir, &["todo", "add", "echo later"]);
    // A session so the dashboard opens on this project's tab.
    let out = env.cmd_in(&dir, &["new", "shell", "--detach"]);
    assert!(out.status.success(), "{out:?}");

    let mut t = env.terminal_sized(&[], 30, 110);
    t.wait_for("T board (2)");
    t.type_text("T");
    t.wait_for("TO DO (2)");
    t.wait_for("○ work 3");
    // Enter: the new-session dialog, filled in from the card; Enter again starts it.
    t.type_text("\r");
    t.wait_for("Start an agent on the card");
    t.wait_for("Prompt   work 3");
    t.type_text("\r");
    // The fake agent works for 3 seconds: in progress, linked to its session.
    t.wait_for("IN PROGRESS (1)");
    let card = card_named(&env, &dir, "work 3");
    assert_eq!(card["column"], "doing");
    assert_eq!(card["agent"], "working");
    let sid = card["session"].as_str().unwrap().to_string();
    let session = env
        .sessions()
        .into_iter()
        .find(|s| s["id"] == sid.as_str())
        .unwrap();
    assert_eq!(session["name"], "work 3");
    // It finishes: to review (here and on the command line).
    t.wait_for("TO REVIEW (1)");
    wait_for_column(&env, &dir, "work 3", "review");
    // → → to it; Enter jumps to its agent in the list.
    t.type_text("\x1b[C");
    t.type_text("\x1b[C");
    t.type_text("\r");
    t.wait_for("PREVIEW: work 3");
    // Back on the board, Space: done.
    t.type_text("T");
    t.wait_for("TO REVIEW (1)");
    t.type_text(" ");
    t.wait_for("DONE (1)");
    wait_for_column(&env, &dir, "work 3", "done");
    // Killing the agent of a done card leaves it done.
    assert!(env.cmd(&["kill", &sid]).status.success());
    wait_for_column(&env, &dir, "work 3", "done");

    // The other one, in a worktree (`w`); killing its agent puts it back in "To do".
    t.type_text("h");
    t.type_text("h");
    t.type_text("w");
    t.wait_for("Start an agent on the card, in a git worktree");
    t.type_text("\r");
    wait_until("started", || {
        card_named(&env, &dir, "echo later")["session"].is_string()
    });
    let card = card_named(&env, &dir, "echo later");
    let sid = card["session"].as_str().unwrap().to_string();
    let session = env
        .sessions()
        .into_iter()
        .find(|s| s["id"] == sid.as_str())
        .unwrap();
    assert!(session["worktree"]["branch"].is_string(), "{session}");
    // The fake agent echoes and finishes at once.
    wait_for_column(&env, &dir, "echo later", "review");
    assert!(env.cmd(&["kill", &sid]).status.success());
    wait_for_column(&env, &dir, "echo later", "todo");
    assert!(card_named(&env, &dir, "echo later")["session"].is_null());
    t.wait_for("TO DO (1)");

    // Cards without an agent move by hand: L to the next column, H back.
    t.type_text("L");
    wait_for_column(&env, &dir, "echo later", "doing");
    t.type_text("H");
    wait_for_column(&env, &dir, "echo later", "todo");

    // Added from the command line: shows up in the open dashboard.
    env.cmd_in(&dir, &["todo", "add", "from the cli"]);
    t.wait_for("○ from the cli");
    // a: a card of your own (no project).
    t.type_text("a");
    t.wait_for("Add a card");
    t.type_text("call the bank\r");
    t.wait_for("○ call the bank");
    assert!(card_named(&env, &dir, "call the bank")["project"].is_null());
    // q: back to the sessions; q again quits.
    t.type_text("q");
    t.wait_for("SESSIONS");
    t.type_text("q");
    assert!(t.wait_exit().success());
}
