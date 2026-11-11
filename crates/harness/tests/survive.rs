//! End-to-end tests: the real `harness` binary, driven through a pseudo-terminal exactly as
//! a user's terminal would, with the fake agent standing in for a real AI CLI.

mod common;

use common::*;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn session_survives_detach_client_exit_and_reattach() {
    let env = TestEnv::new();

    // `harness new` starts the daemon and attaches.
    let mut t1 = env.terminal(&["new", "fakeagent"]);
    t1.wait_for("fakeagent ready");
    t1.type_text("hello\r");
    t1.wait_for("echo: hello");
    t1.type_text("lines 60\r");
    t1.wait_for("line 0060");

    // Ctrl-] detaches; the client exits cleanly and the agent keeps running.
    t1.type_text("\x1d");
    assert!(t1.wait_exit().success());
    assert!(t1.raw_text().contains("detached from"), "{}", t1.raw_text());
    let s = only_session(&env);
    assert_eq!(s["state"]["state"], "running");
    let id = s["id"].as_str().unwrap().to_string();
    wait_until("no clients attached", || {
        only_session(&env)["attached"].as_u64() == Some(0)
    });

    // Attach again, then have that client die abruptly.
    let t2 = env.terminal(&["attach", &id]);
    t2.wait_for("line 0060");
    wait_until("client counted as attached", || {
        only_session(&env)["attached"].as_u64() == Some(1)
    });
    t2.kill_client();
    assert_eq!(only_session(&env)["state"]["state"], "running");

    // Reattach (by id prefix): screen and scrollback are intact, and the agent responds.
    let mut t3 = env.terminal(&["attach", &id[..4]]);
    t3.wait_for("line 0060");
    let visible = t3.visible();
    assert!(visible.contains("line 0040"), "screen:\n{visible}");
    assert!(
        visible.trim_end().ends_with('>'),
        "prompt missing:\n{visible}"
    );
    let all = t3.everything();
    assert!(all.contains("fakeagent ready"), "scrollback lost:\n{all}");
    assert!(all.contains("echo: hello"), "scrollback lost:\n{all}");
    assert!(all.contains("line 0001"), "scrollback lost:\n{all}");
    t3.type_text("still here\r");
    t3.wait_for("echo: still here");
    t3.type_text("\x1d");
    assert!(t3.wait_exit().success());
    assert_eq!(only_session(&env)["state"]["state"], "running");
}

/// Claude Code turns on the kitty keyboard protocol (flags 5 = report alternate keys) and
/// modifyOtherKeys, so terminals like iTerm2 send Ctrl-] as an escape sequence.
#[test]
fn detach_works_in_extended_keyboard_modes_and_modes_survive_reattach() {
    let env = TestEnv::new();
    for detach_key in ["\x1b[93::93;5u", "\x1b[93;5u", "\x1b[27;5;93~"] {
        let mut t = if env.sessions().is_empty() {
            env.terminal(&["new", "fakeagent"])
        } else {
            let id = only_session(&env)["id"].as_str().unwrap().to_string();
            env.terminal(&["attach", &id])
        };
        t.wait_for("> ");
        t.type_text("keyboard\r");
        t.wait_for("keyboard modes on");
        t.type_text(detach_key);
        assert!(t.wait_exit().success(), "{detach_key:?} did not detach");
        let raw = t.raw_text();
        assert!(raw.contains("detached from"), "{raw}");
        // Detaching hands the shell back a terminal in normal keyboard mode.
        let after = &raw[raw.rfind("keyboard modes on").unwrap()..];
        assert!(after.contains("\x1b[<99u") && after.contains("\x1b[>4;0m"));
    }

    // Reattach: the agent's keyboard modes are switched back on for the new terminal.
    let id = only_session(&env)["id"].as_str().unwrap().to_string();
    let mut t = env.terminal(&["attach", &id]);
    t.wait_for("keyboard modes on");
    let raw = t.raw_text();
    assert!(
        raw.contains("\x1b[>5u") && raw.contains("\x1b[>4;2m"),
        "{raw:?}"
    );
    t.type_text("\x1b[93::93;5u");
    assert!(t.wait_exit().success());
    assert_eq!(only_session(&env)["state"]["state"], "running");
}

#[test]
fn agent_keeps_running_when_terminal_window_closes() {
    let env = TestEnv::new();
    let mut t1 = env.terminal(&["new", "fakeagent"]);
    t1.wait_for("fakeagent ready");
    t1.type_text("work 3\r");
    t1.wait_for("working 1/3");
    t1.close_window();

    assert_eq!(only_session(&env)["state"]["state"], "running");
    let id = only_session(&env)["id"].as_str().unwrap().to_string();

    // A brand-new "terminal window": the work finished while nobody was watching.
    let mut t2 = env.terminal(&["attach", &id]);
    t2.wait_for("done");
    t2.type_text("after\r");
    t2.wait_for("echo: after");
    t2.type_text("\x1d");
    assert!(t2.wait_exit().success());
}

#[test]
fn exited_session_is_listed_and_starts_again_on_attach() {
    let env = TestEnv::new();
    let mut t1 = env.terminal(&["new", "fakeagent"]);
    t1.wait_for("fakeagent ready");
    t1.type_text("exit 3\r");
    assert!(t1.wait_exit().success());
    assert!(t1.raw_text().contains("ended"), "{}", t1.raw_text());

    wait_until("session marked exited", || {
        only_session(&env)["state"]["state"] == "exited"
    });
    let s = only_session(&env);
    assert_eq!(s["state"]["code"], 3);
    assert!(String::from_utf8_lossy(&env.cmd(&["ls"]).stdout).contains("exited (3)"));

    // Attaching starts it again (a custom tool without a conversation id: a fresh start),
    // keeping its id and name.
    let id = s["id"].as_str().unwrap().to_string();
    let mut t2 = env.terminal(&["attach", &id]);
    t2.wait_for("fakeagent ready");
    let again = only_session(&env);
    assert_eq!(again["id"], id.as_str());
    assert_eq!(again["name"], s["name"]);
    assert_eq!(again["state"]["state"], "running");
    t2.type_text("hi\r");
    t2.wait_for("echo: hi");
    t2.type_text("\x1d");
    assert!(t2.wait_exit().success());
}

#[test]
fn detached_new_and_helpful_errors() {
    let env = TestEnv::new();
    let out = env.cmd(&["ls"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("No sessions"));

    let out = env.cmd(&["new", "nosuchtool", "--detach"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown tool `nosuchtool`"), "{err}");
    assert!(err.contains("fakeagent"), "{err}");

    let out = env.cmd(&["new", "fakeagent", "--detach", "--name", "bg"]);
    assert!(out.status.success(), "{out:?}");
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let s = only_session(&env);
    assert_eq!(s["id"], id.as_str());
    assert_eq!(s["name"], "bg");

    let out = env.cmd(&["attach", "zzzzzz"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no session matches"));
}

#[cfg(unix)]
#[test]
fn socket_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let env = TestEnv::new();
    let out = env.cmd(&["new", "fakeagent", "--detach"]);
    assert!(out.status.success(), "{out:?}");
    let mode = std::fs::metadata(env.home.path().join("harness.sock"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn too_long_home_path_fails_fast_with_clear_message() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("x".repeat(120));
    let start = Instant::now();
    let out = Command::new(harness_bin())
        .args(["new", "fakeagent", "--detach"])
        .env("HARNESS_HOME", &home)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(start.elapsed() < Duration::from_secs(3));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("too long"), "{err}");
}
