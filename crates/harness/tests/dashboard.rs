//! M1 end-to-end tests: Claude Code status via hooks, the dashboard, and sessions that
//! survive a daemon restart. `harness new claude` runs the fake agent through the real
//! Claude adapter (hooks included), via `HARNESS_CLAUDE_BIN`.

mod common;

use common::*;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

fn session(env: &TestEnv, id: &str) -> Value {
    env.sessions()
        .into_iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no session {id}"))
}

fn status(env: &TestEnv, id: &str) -> String {
    session(env, id)["status"].as_str().unwrap().to_string()
}

fn wait_status(env: &TestEnv, id: &str, want: &str) {
    wait_until(&format!("{id} is {want} (now {})", status(env, id)), || {
        status(env, id) == want
    });
}

fn new_detached(env: &TestEnv, cwd: &Path, name: &str) -> String {
    let out = env.cmd_in(cwd, &["new", "claude", "--detach", "--name", name]);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Attach in a fresh terminal, type each line, wait for its expected output, detach.
fn drive(env: &TestEnv, id: &str, steps: &[(&str, &str)]) {
    let mut t = env.terminal(&["attach", id]);
    t.wait_for("> ");
    for (input, expect) in steps {
        t.type_text(input);
        t.wait_for(expect);
    }
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
}

fn settings_file(dir: &Path) -> std::path::PathBuf {
    dir.join(".claude").join("settings.local.json")
}

fn daemon_pid(env: &TestEnv) -> i32 {
    let mut s = UnixStream::connect(env.home.path().join("harness.sock")).unwrap();
    s.write_all(b"{\"type\":\"ping\"}\n").unwrap();
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    v["pid"].as_i64().unwrap() as i32
}

#[test]
fn claude_hooks_drive_status_and_leave_settings_as_they_were() {
    let env = TestEnv::with_fake_claude();
    let wd = env.workdir.path();
    std::fs::create_dir(wd.join(".claude")).unwrap();
    let original = r#"{"permissions":{"allow":["Bash(ls)"]}}"#;
    std::fs::write(settings_file(wd), original).unwrap();

    let id = new_detached(&env, wd, "one");
    // Hooks are installed next to the user's own settings.
    let text = std::fs::read_to_string(settings_file(wd)).unwrap();
    assert!(
        text.contains("hook-event") && text.contains("Bash(ls)"),
        "{text}"
    );

    // SessionStart: idle, and Claude's own session id is captured (for resume).
    wait_until("native id captured", || {
        session(&env, &id)["native_id"]
            .as_str()
            .is_some_and(|n| n.starts_with("fake-"))
    });
    assert_eq!(status(&env, &id), "idle");

    // Working while nobody watches: running, then done (unread).
    let mut t = env.terminal(&["attach", &id]);
    t.wait_for("> ");
    t.type_text("work 2\r");
    t.wait_for("working 1/2");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
    assert_eq!(status(&env, &id), "running");
    wait_status(&env, &id, "done");

    // Attaching marks it seen.
    let mut t = env.terminal(&["attach", &id]);
    t.wait_for("done");
    wait_status(&env, &id, "idle");
    // A permission prompt: waiting for me, and it stays that way after detaching.
    t.type_text("ask\r");
    t.wait_for("Allow? (y/n)");
    wait_status(&env, &id, "waiting");
    t.type_text("\x1d");
    assert!(t.wait_exit().success());
    assert_eq!(status(&env, &id), "waiting");

    // Approving: the tool runs, Claude finishes while I watch -> idle (seen).
    drive(&env, &id, &[("y\r", "Allow? (y/n) y\ndone\n> ")]);
    wait_status(&env, &id, "idle");

    // Claude's "waiting for your input" idle reminder is not "waiting for me".
    drive(&env, &id, &[("idle\r", "idle notified\n> ")]);
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(status(&env, &id), "idle");

    // When the session ends the hooks go, and the file is exactly as it was.
    let mut t = env.terminal(&["attach", &id]);
    t.wait_for("> ");
    t.type_text("exit\r");
    assert!(t.wait_exit().success());
    wait_until("hooks removed", || {
        std::fs::read_to_string(settings_file(wd)).unwrap() == original
    });
}

#[test]
fn hooks_are_shared_per_folder_and_never_show_up_in_git() {
    let env = TestEnv::with_fake_claude();
    let repo = env.workdir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap()
    };
    assert!(git(&["init", "-q"]).status.success());

    let a = new_detached(&env, &repo, "a");
    let b = new_detached(&env, &repo, "b");
    assert!(settings_file(&repo).exists());
    let porcelain = git(&["status", "--porcelain"]);
    assert_eq!(
        String::from_utf8_lossy(&porcelain.stdout),
        "",
        "harness files show in git"
    );

    // Each session gets its own status even though they share one settings file.
    drive(&env, &a, &[("ask\r", "Allow?")]);
    wait_status(&env, &a, "waiting");
    assert_eq!(status(&env, &b), "idle");

    // First session ends: hooks stay for the second. Second ends: all gone.
    drive(&env, &a, &[("y\r", "done")]);
    let mut t = env.terminal(&["attach", &a]);
    t.wait_for("> ");
    t.type_text("exit\r");
    assert!(t.wait_exit().success());
    wait_until("a exited", || {
        session(&env, &a)["state"]["state"] == "exited"
    });
    assert!(settings_file(&repo).exists());
    let mut t = env.terminal(&["attach", &b]);
    t.wait_for("> ");
    t.type_text("exit\r");
    assert!(t.wait_exit().success());
    wait_until("settings removed", || !repo.join(".claude").exists());
}

#[test]
fn dashboard_shows_who_is_waiting_and_attaches_and_detaches() {
    let env = TestEnv::with_fake_claude();
    let wd = env.workdir.path();
    let alpha = new_detached(&env, wd, "alpha");
    let beta = new_detached(&env, wd, "beta");
    let gamma = new_detached(&env, wd, "gamma");
    wait_until("all started", || {
        [&alpha, &beta, &gamma]
            .iter()
            .all(|id| session(&env, id)["native_id"].is_string())
    });
    drive(&env, &beta, &[("ask\r", "Allow? (y/n)")]);
    drive(&env, &gamma, &[("work 1\r", "working 1/1")]);
    wait_status(&env, &beta, "waiting");
    wait_status(&env, &gamma, "done");

    let mut t = env.terminal_sized(&[], 30, 100);
    t.wait_for("SESSIONS");
    t.wait_for("! beta");
    t.wait_for("◐ gamma");
    t.wait_for("○ alpha");
    // Needs-me first: waiting, then done, then the rest.
    let screen = t.visible();
    let pos = |name: &str| screen.find(&format!(" {name} ")).unwrap();
    assert!(
        pos("beta") < pos("gamma") && pos("gamma") < pos("alpha"),
        "{screen}"
    );
    // The waiting session is selected and its screen is previewed.
    t.wait_for("PREVIEW: beta");
    t.wait_for("Allow? (y/n)");

    // `f` attaches full screen: the whole terminal is the agent.
    t.type_text("f");
    wait_until("attached to beta", || {
        let v = t.visible();
        !v.contains("SESSIONS") && v.contains("Allow? (y/n)")
    });
    t.type_text("y\r");
    t.wait_for("done");
    wait_status(&env, &beta, "idle");
    // Ctrl-] (as sent with the kitty keyboard protocol) comes back to the dashboard.
    t.type_text("\x1b[93;5u");
    t.wait_for("SESSIONS");
    t.wait_for("○ beta");

    // gamma (done, unread) now sorts first; the selection stayed on beta. Go up and type
    // into it (Enter): done -> seen.
    t.wait_for("◐ gamma");
    t.type_text("kkk");
    t.wait_for("PREVIEW: gamma");
    t.type_text("\r");
    t.wait_for("✎ TYPING");
    wait_status(&env, &gamma, "idle");
    t.type_text("\x1d");
    t.wait_for("○ gamma");

    // q quits the dashboard; agents keep running.
    t.type_text("q");
    assert!(t.wait_exit().success());
    for id in [&alpha, &beta, &gamma] {
        assert_eq!(session(&env, id)["state"]["state"], "running");
    }
}

#[test]
fn sessions_come_back_after_a_daemon_restart() {
    let env = TestEnv::with_fake_claude();
    let wd = env.workdir.path();
    let id = new_detached(&env, wd, "keeper");
    drive(&env, &id, &[("hello\r", "echo: hello")]);
    let native = session(&env, &id)["native_id"].clone();
    assert!(native.is_string());

    let out = env.cmd(&["daemon", "--stop"]);
    assert!(out.status.success());
    wait_until("hooks removed on shutdown", || !wd.join(".claude").exists());

    // A new daemon (started by `ls`) knows the session, now stopped.
    let s = session(&env, &id);
    assert_eq!(s["state"]["state"], "stopped");
    assert_eq!(s["name"], "keeper");
    assert_eq!(s["native_id"], native);
    let ls = String::from_utf8_lossy(&env.cmd(&["ls"]).stdout).into_owned();
    assert!(ls.contains("keeper") && ls.contains("stopped"), "{ls}");

    // The dashboard lists it, with its last screen in the preview; Enter resumes it with
    // the tool's own resume command and the same conversation id.
    let mut t = env.terminal_sized(&[], 24, 100);
    t.wait_for("· keeper");
    t.wait_for("echo: hello");
    t.wait_for("⏎ resume");
    t.type_text("\r");
    t.wait_for(&format!("fakeagent resumed {}", native.as_str().unwrap()));
    wait_until("running again", || {
        session(&env, &id)["state"]["state"] == "running"
    });
    // Hooks are back too: status works again.
    t.type_text("ask\r");
    t.wait_for("Allow? (y/n)");
    wait_status(&env, &id, "waiting");
    t.type_text("y\r");
    t.wait_for("done");
    // It finished while we were typing into it: seen.
    wait_status(&env, &id, "idle");
    t.type_text("\x1d");
    t.wait_for("○ keeper");
    let s = session(&env, &id);
    assert_eq!(s["name"], "keeper");
    assert_eq!(s["native_id"], native);
    t.type_text("q");
    assert!(t.wait_exit().success());
}

#[test]
fn hooks_left_by_a_crashed_daemon_are_cleaned_up() {
    let env = TestEnv::with_fake_claude();
    let wd = env.workdir.path();
    new_detached(&env, wd, "doomed");
    assert!(settings_file(wd).exists());

    let pid = daemon_pid(&env);
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    wait_until("daemon gone", || unsafe { libc::kill(pid, 0) } != 0);
    assert!(
        settings_file(wd).exists(),
        "nothing cleaned up a crashed daemon's hooks"
    );

    // The next daemon start removes them.
    let sessions = env.sessions();
    assert_eq!(sessions[0]["state"]["state"], "stopped");
    assert!(!wd.join(".claude").exists());
}

#[test]
fn hook_events_need_the_daemons_token() {
    let env = TestEnv::with_fake_claude();
    let id = new_detached(&env, env.workdir.path(), "x");
    wait_until("started", || session(&env, &id)["native_id"].is_string());
    let payload = r#"{"hook_event_name":"Notification","message":"needs permission","notification_type":"permission_prompt"}"#;
    let run = |token: Option<&str>| {
        let mut cmd = std::process::Command::new(harness_bin());
        cmd.args(["hook-event", "--session", &id])
            .env("HARNESS_HOME", env.home.path())
            .env_remove("HARNESS_HOOK_TOKEN")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        if let Some(t) = token {
            cmd.env("HARNESS_HOOK_TOKEN", t);
        }
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        // Hooks never fail and never print (Claude would show it to the model).
        assert!(out.status.success());
        assert!(out.stdout.is_empty());
    };
    run(None);
    run(Some("forged"));
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(status(&env, &id), "idle");

    // With no daemon at all, the hook still exits quietly.
    let out = std::process::Command::new(harness_bin())
        .args(["hook-event", "--session", "nope"])
        .env("HARNESS_HOME", env.workdir.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
}
