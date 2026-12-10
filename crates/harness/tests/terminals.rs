//! M6 end-to-end tests: plain terminals (`harness new shell`), through the real binary.
//!
//! They run a clean `/bin/sh` instead of the user's login shell (`HARNESS_SHELL_BIN`), with
//! `ENV` pointing at a file that sets a plain `$ ` prompt, so nothing depends on the
//! machine's shell setup. Commands print computed values (`echo hi-$((6*7))` → `hi-42`) so
//! waiting for the output never matches the typed command itself.

mod common;

use common::*;
use serde_json::Value;
use std::path::PathBuf;

/// The NEW_SHELL_MARKER line a restarted terminal shows below its old output.
const MARKER: &str = "── new shell ──";

/// A test home whose terminals run `/bin/sh` with a `$ ` prompt.
fn shell_env() -> TestEnv {
    let mut env = TestEnv::new();
    let rc = env.home.path().join("shrc");
    std::fs::write(&rc, "PS1='$ '\n").unwrap();
    env.env.push(("HARNESS_SHELL_BIN".into(), "/bin/sh".into()));
    env.env
        .push(("ENV".into(), rc.to_string_lossy().into_owned()));
    env
}

fn session(env: &TestEnv, id: &str) -> Option<Value> {
    env.sessions().into_iter().find(|s| s["id"] == id)
}

/// The number printed by `echo "pid-$$"` (not the typed command itself).
fn shell_pid(text: &str) -> Option<u32> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("pid-")?.parse().ok())
}

fn ls_text(env: &TestEnv) -> String {
    let out = env.cmd(&["ls"]);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn terminal_opens_types_detaches_and_reattaches() {
    let env = shell_env();
    let folder = env
        .workdir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // `harness new shell` starts a terminal in this folder and attaches to it.
    let mut t = env.terminal(&["new", "shell"]);
    t.wait_for("$ ");
    t.type_text("echo hi-$((6*7))\r");
    t.wait_for("hi-42");
    // Terminals get no session id or hook token (an agent started inside must not
    // report its status as the terminal's).
    t.type_text("echo \"id=[$HARNESS_SESSION_ID$HARNESS_HOOK_TOKEN]\"-$((1+1))\r");
    t.wait_for("id=[]-2");

    // Listed as a terminal, named after the folder, alive.
    let s = only_session(&env);
    assert_eq!(s["kind"], "terminal");
    assert_eq!(s["tool"], "shell");
    assert_eq!(s["name"], folder.as_str());
    assert_eq!(s["auto_title"], false);
    assert_eq!(s["state"]["state"], "running");
    assert_eq!(s["command"][0], "/bin/sh");
    assert_eq!(s["command"][1], "-l");
    assert!(ls_text(&env).contains("alive"), "{}", ls_text(&env));
    let id = s["id"].as_str().unwrap().to_string();

    // Ctrl-] detaches; the shell keeps running.
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
    assert!(t.raw_text().contains("detached from"), "{}", t.raw_text());
    assert_eq!(only_session(&env)["state"]["state"], "running");

    // A command that's still running while nobody watches finishes on its own.
    let mut t = env.terminal(&["attach", &id]);
    t.wait_for("hi-42");
    t.type_text("sleep 1; echo slept-$((5*5))\r");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());

    // Reattach: the history is there, and the shell answers.
    let mut t = env.terminal(&["attach", &id]);
    t.wait_for("slept-25");
    let all = t.everything();
    assert!(all.contains("hi-42"), "history lost:\n{all}");
    t.type_text("echo again-$((1+1))\r");
    t.wait_for("again-2");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());

    // The name can be changed; it's still a terminal.
    assert!(env.cmd(&["rename", &id, "dev-server"]).status.success());
    let s = session(&env, &id).unwrap();
    assert_eq!(s["name"], "dev-server");
    assert_eq!(s["kind"], "terminal");
}

#[test]
fn shell_exit_ends_the_terminal_and_kill_removes_it() {
    let env = shell_env();
    let mut t = env.terminal(&["new", "shell"]);
    t.wait_for("$ ");
    t.type_text("echo first-$((2+2))\r");
    t.wait_for("first-4");
    let id = only_session(&env)["id"].as_str().unwrap().to_string();

    // `exit` ends the shell: the client says so and exits, the session is marked ended.
    t.type_text("exit\r");
    assert!(t.wait_exit().success());
    assert!(t.raw_text().contains("ended"), "{}", t.raw_text());
    wait_until("terminal marked ended", || {
        session(&env, &id).unwrap()["state"]["state"] == "exited"
    });
    assert!(ls_text(&env).contains("exited (0)"), "{}", ls_text(&env));

    // Attaching to an ended terminal starts a fresh shell below the old output.
    let mut t = env.terminal(&["attach", &id]);
    t.wait_for(MARKER);
    t.type_text("echo second-$((3+3))\r");
    t.wait_for("second-6");
    let all = t.everything();
    let (first, marker, second) = (
        all.find("first-4").expect("old output kept"),
        all.find(MARKER).unwrap(),
        all.find("second-6").unwrap(),
    );
    assert!(first < marker && marker < second, "{all}");
    assert_eq!(session(&env, &id).unwrap()["state"]["state"], "running");
    t.type_text("exit 3\r");
    assert!(t.wait_exit().success());
    wait_until("ended again", || {
        session(&env, &id).unwrap()["state"]["code"] == 3
    });

    // `harness kill` removes it (nothing left to stop).
    assert!(env.cmd(&["kill", &id]).status.success());
    assert!(env.sessions().is_empty());
}

#[test]
fn terminal_comes_back_as_a_fresh_shell_after_daemon_restart() {
    let env = shell_env();
    let work = env.workdir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let out = env.cmd_in(&work, &["new", "shell", "--detach"]);
    assert!(out.status.success(), "{out:?}");
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let cwd = PathBuf::from(session(&env, &id).unwrap()["cwd"].as_str().unwrap());
    assert_eq!(cwd, work.canonicalize().unwrap());

    // Some output, and wander off to another folder.
    let mut t = env.terminal_sized(&["attach", &id], 24, 160);
    t.wait_for("$ ");
    t.type_text("echo before-$((2*3)); echo \"pid-$$\"; cd /\r");
    t.wait_for("before-6");
    wait_until("pid printed", || shell_pid(&t.visible()).is_some());
    let old_pid = shell_pid(&t.visible()).unwrap();
    t.type_text("\x1d");
    assert!(t.wait_exit().success());

    // Stop the daemon; any client command starts it again, and the terminal is back
    // right away (a shell has no resume: a fresh one, in the session's folder).
    assert!(env.cmd(&["daemon", "--stop"]).status.success());
    wait_until("terminal restarted", || {
        session(&env, &id).is_some_and(|s| s["state"]["state"] == "running")
    });
    let s = only_session(&env);
    assert_eq!(s["kind"], "terminal");
    assert_eq!(s["cwd"], cwd.to_str().unwrap());

    let mut t = env.terminal_sized(&["attach", &id], 24, 160);
    t.wait_for(MARKER);
    t.type_text("echo after-$((3*3)); echo \"pid-$$\"; pwd -P\r");
    t.wait_for("after-9");
    t.wait_for(cwd.to_str().unwrap());
    let all = t.everything();
    let (before, marker, after) = (
        all.find("before-6").expect("old output kept"),
        all.find(MARKER).unwrap(),
        all.find("after-9").unwrap(),
    );
    assert!(before < marker && marker < after, "{all}");
    let new_pid = shell_pid(&all[after..]).expect("new pid");
    assert_ne!(old_pid, new_pid, "a fresh shell");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
}

/// The app starts terminals in the home folder (they belong to no project): those are
/// called "Terminal", not after the user's name.
#[test]
fn a_terminal_in_the_home_folder_is_called_terminal() {
    let mut env = shell_env();
    let home = env
        .workdir
        .path()
        .join("me")
        .canonicalize()
        .unwrap_or_else(|_| {
            let h = env.workdir.path().join("me");
            std::fs::create_dir(&h).unwrap();
            h.canonicalize().unwrap()
        });
    env.env.push(("HOME".into(), home.display().to_string()));
    let out = env.cmd_in(&home, &["new", "shell", "--detach"]);
    assert!(out.status.success(), "{out:?}");
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert_eq!(session(&env, &id).unwrap()["name"], "Terminal");
}
