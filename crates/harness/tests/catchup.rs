//! M10 end-to-end tests: summaries through the real binary and daemon, with the fake agent
//! standing in for Claude Code — both as the agents being summarized and as the CLI that
//! writes the summaries (`claude -p`, headless).

mod common;

use common::*;
use harness_client::Client;
use harness_core::paths::Paths;
use harness_core::summary::parse;
use harness_core::{SessionSummary, SummaryState};
use std::collections::BTreeMap;
use std::path::Path;

fn new_detached(env: &TestEnv, cwd: &Path, args: &[&str]) -> String {
    let mut all = vec!["new"];
    all.extend(args);
    all.push("--detach");
    let out = env.cmd_in(cwd, &all);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn client(env: &TestEnv) -> Client {
    Client::new(Paths::at(env.home.path()))
}

/// What a client passes along: the environment the summarizing CLI runs with.
fn client_env(env: &TestEnv) -> BTreeMap<String, String> {
    let mut vars: BTreeMap<String, String> = std::env::vars().collect();
    vars.extend(env.env.iter().cloned());
    vars
}

fn summarize(env: &TestEnv, ids: &[String], start: bool) -> Vec<SessionSummary> {
    client(env)
        .summarize(ids, start, client_env(env))
        .expect("summarize")
}

/// Poll until none of `ids` is being written.
fn wait_summaries(env: &TestEnv, ids: &[String]) -> Vec<SessionSummary> {
    let mut last = Vec::new();
    wait_until("the summaries to be written", || {
        last = summarize(env, ids, false);
        last.iter().all(|s| s.state != SummaryState::Working)
    });
    last
}

fn headless_runs(env: &TestEnv) -> usize {
    std::fs::read_to_string(env.home.path().join("headless.log"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn status_of(env: &TestEnv, id: &str) -> String {
    env.sessions()
        .into_iter()
        .find(|s| s["id"] == id)
        .map(|s| s["status"].as_str().unwrap_or("").to_string())
        .unwrap_or_default()
}

/// The agent has finished a turn (not just started: it's "idle" before its first prompt).
fn finished(env: &TestEnv, id: &str) -> bool {
    env.sessions()
        .into_iter()
        .any(|s| s["id"] == id && s["finished_turn"] == true)
}

fn env_with_log() -> TestEnv {
    let mut env = TestEnv::with_fake_tools();
    let log = env.home.path().join("headless.log");
    env.env.extend([
        (
            "FAKEAGENT_HEADLESS_LOG".to_string(),
            log.display().to_string(),
        ),
        ("FAKEAGENT_HEADLESS_MS".to_string(), "300".to_string()),
        ("HARNESS_SHELL_BIN".to_string(), "/bin/sh".to_string()),
    ]);
    // Claude's folder (where the fake agent saves conversations, like Claude Code does) is
    // a temporary one, never the real `~/.claude`.
    let claude_dir = env.home.path().join("claude-config");
    env.env.push((
        "CLAUDE_CONFIG_DIR".to_string(),
        claude_dir.display().to_string(),
    ));
    env
}

#[test]
fn summaries_of_a_project() {
    let env = env_with_log();
    let dir = env.workdir.path().to_path_buf();
    // One finished, one asking a question, one still working, and a terminal.
    let done = new_detached(
        &env,
        &dir,
        &["claude", "--name", "finished", "-p", "hello there"],
    );
    let asking = new_detached(&env, &dir, &["claude", "--name", "asking", "-p", "ask"]);
    let working = new_detached(
        &env,
        &dir,
        &["claude", "--name", "working", "-p", "work 40"],
    );
    let term = new_detached(&env, &dir, &["shell", "--name", "term"]);
    wait_until("the agents to get going", || {
        status_of(&env, &asking) == "waiting"
            && status_of(&env, &working) == "running"
            && finished(&env, &done)
    });
    let c = client(&env);
    // Type a command into the terminal (attach, type, detach).
    {
        let mut t = env.terminal(&["attach", &term]);
        t.type_text("echo built-ok\r");
        wait_until("the command to run", || {
            t.visible().matches("built-ok").count() >= 2
        });
        t.type_text("\x1d");
        t.wait_exit();
    }
    let ids = vec![done.clone(), asking.clone(), working.clone(), term.clone()];

    // Nothing asked yet: nothing there, and the CLI never ran.
    let before = summarize(&env, &ids, false);
    assert!(before.iter().all(|s| s.state == SummaryState::None));
    assert_eq!(headless_runs(&env), 0);

    // Press Summarize: each is being written, then comes in.
    let started = summarize(&env, &ids, true);
    assert_eq!(started.len(), 4);
    assert!(started.iter().all(|s| s.state == SummaryState::Working));
    let all = wait_summaries(&env, &ids);
    let by_id = |id: &str| all.iter().find(|s| s.session == id).unwrap().clone();
    for s in &all {
        assert_eq!(s.state, SummaryState::Ready, "{s:?}");
    }
    let finished = parse(by_id(&done).text.as_deref().unwrap());
    assert_eq!(finished.lines[0].text, "hello there", "{finished:?}");
    assert_eq!(finished.needs_you, None);
    let asked = parse(by_id(&asking).text.as_deref().unwrap());
    let needs = asked.needs_you.expect("the asking one needs me");
    assert!(needs.contains("Allow? (y/n)"), "{needs}");
    let busy = parse(by_id(&working).text.as_deref().unwrap());
    assert!(
        busy.lines.iter().any(|l| l.text.starts_with("working;")),
        "{busy:?}"
    );
    assert_eq!(busy.needs_you, None);
    let shell = parse(by_id(&term).text.as_deref().unwrap());
    assert_eq!(shell.lines[0].label, "Ran");
    assert_eq!(shell.lines[0].text, "echo built-ok", "{shell:?}");
    assert_eq!(headless_runs(&env), 4);

    // Pressing again right away: the ones that printed nothing new come straight from the
    // cache; only the one still working is redone (its last summary stays up meanwhile).
    wait_until("the working one to print more", || {
        summarize(&env, std::slice::from_ref(&working), false)[0].outdated
    });
    let again = summarize(&env, &ids, true);
    for s in &again {
        if s.session == working {
            assert_eq!(s.state, SummaryState::Working);
            assert!(s.text.is_some(), "the old summary stays up while redoing");
        } else {
            assert_eq!(s.state, SummaryState::Ready, "{s:?}");
            assert!(!s.outdated);
        }
    }
    wait_summaries(&env, &ids);
    assert_eq!(headless_runs(&env), 5);

    // The asking one gets its answer: it printed something, so it's outdated and redone.
    let mut t = env.terminal(&["attach", &asking]);
    t.wait_for("Allow?");
    t.type_text("y\r");
    t.wait_for("done");
    t.type_text("\x1d");
    t.wait_exit();
    let now = summarize(&env, std::slice::from_ref(&asking), false);
    assert!(now[0].outdated);
    summarize(&env, std::slice::from_ref(&asking), true);
    let after = wait_summaries(&env, std::slice::from_ref(&asking));
    assert_eq!(parse(after[0].text.as_deref().unwrap()).needs_you, None);
    assert_eq!(headless_runs(&env), 6);

    // Killing a session drops its summary; unknown ids are left out.
    assert!(c.kill(&done, false).is_ok());
    let rest = summarize(&env, &[done.clone(), "nope".into(), term.clone()], false);
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].session, term);
}

#[test]
fn a_failing_summary_does_not_stop_the_others() {
    let env = env_with_log();
    let dir = env.workdir.path().to_path_buf();
    let good = new_detached(&env, &dir, &["claude", "-p", "all good"]);
    let bad = new_detached(&env, &dir, &["claude", "-p", "summary-fail"]);
    wait_until("both to finish", || {
        finished(&env, &good) && finished(&env, &bad)
    });
    let ids = vec![good.clone(), bad.clone()];
    summarize(&env, &ids, true);
    let all = wait_summaries(&env, &ids);
    let good_s = all.iter().find(|s| s.session == good).unwrap();
    let bad_s = all.iter().find(|s| s.session == bad).unwrap();
    assert_eq!(good_s.state, SummaryState::Ready);
    assert_eq!(bad_s.state, SummaryState::Failed);
    let why = bad_s.error.as_deref().unwrap();
    assert!(why.contains("failed on purpose"), "{why}");

    // A tool that can't write summaries says so.
    env.set_config(serde_json::json!({ "summarize": { "tool": "gemini" } }));
    summarize(&env, std::slice::from_ref(&bad), true);
    let all = wait_summaries(&env, std::slice::from_ref(&bad));
    let why = all[0].error.as_deref().unwrap();
    assert!(why.contains("`gemini` can't write summaries"), "{why}");
}

#[test]
fn from_the_saved_conversation_and_kept_across_restarts() {
    let env = env_with_log();
    let dir = env.workdir.path().to_path_buf();
    let id = new_detached(&env, &dir, &["claude", "-p", "tidy the readme"]);
    wait_until("it to finish", || finished(&env, &id));
    let ids = vec![id.clone()];
    summarize(&env, &ids, true);
    let s = wait_summaries(&env, &ids).remove(0);
    let text = s.text.unwrap();
    assert!(text.contains("Asked: tidy the readme"), "{text}");
    assert!(text.contains("read its conversation"), "{text}");
    assert_eq!(headless_runs(&env), 1);

    // After a daemon restart the session hasn't changed: the saved summary is reused.
    assert!(env.cmd(&["daemon", "--stop"]).status.success());
    assert_eq!(env.sessions().len(), 1); // starts the daemon again
    summarize(&env, &ids, true);
    let again = wait_summaries(&env, &ids).remove(0);
    assert_eq!(again.state, SummaryState::Ready);
    assert_eq!(again.text.as_deref(), Some(text.as_str()));
    assert_eq!(headless_runs(&env), 1, "no new run of the summarizing CLI");
}

#[test]
fn catch_up_in_the_dashboard() {
    let env = env_with_log();
    let dir = env.workdir.path().to_path_buf();
    let done = new_detached(
        &env,
        &dir,
        &["claude", "--name", "finished", "-p", "hello there"],
    );
    let asking = new_detached(&env, &dir, &["claude", "--name", "asking", "-p", "ask"]);
    let working = new_detached(
        &env,
        &dir,
        &["claude", "--name", "working", "-p", "work 40"],
    );
    wait_until("the agents to get going", || {
        status_of(&env, &asking) == "waiting"
            && status_of(&env, &working) == "running"
            && finished(&env, &done)
    });
    let mut t = env.terminal_sized(&[], 30, 110);
    t.wait_for("! asking");
    // S: every session in the project, each summarized as it's ready.
    t.type_text("S");
    t.wait_for("catch up ─");
    t.wait_for("Asked       hello there");
    t.wait_for("! Needs you yes, answer its question: Allow? (y/n)");
    t.wait_for("1 need you");
    t.wait_for("Now         working;");
    let screen = t.visible();
    assert!(!screen.contains("Summarizing…"), "{screen}");
    let runs = headless_runs(&env);
    assert_eq!(runs, 3);
    // Esc, then S again: the unchanged ones are there at once; only the one still working
    // (it has printed more since) is redone.
    t.type_text("\x1b");
    t.wait_gone("catch up ─");
    wait_until("the working one to print more", || {
        summarize(&env, std::slice::from_ref(&working), false)[0].outdated
    });
    t.type_text("S");
    t.wait_for("catch up ─");
    let screen = t.visible();
    assert!(screen.contains("Asked       hello there"), "{screen}");
    assert!(!screen.contains("Summarizing…"), "{screen}");
    wait_until("the working one to be redone", || {
        headless_runs(&env) > runs
    });
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(
        headless_runs(&env),
        runs + 1,
        "only the working one is redone"
    );
    // Enter on the waiting one (listed by newest activity; select it) opens it to type into.
    let order: Vec<String> = t
        .visible()
        .lines()
        .filter_map(|l| {
            ["finished", "asking", "working"]
                .into_iter()
                .find(|n| l.contains(&format!(" {n}  claude")))
                .map(String::from)
        })
        .collect();
    let pos = order.iter().position(|n| n == "asking").unwrap();
    for _ in 0..pos {
        t.type_text("j");
    }
    t.wait_for("›! asking");
    t.type_text("\r");
    t.wait_for("typing into asking");
    t.type_text("y\r");
    wait_until("the answer to go through", || {
        matches!(status_of(&env, &asking).as_str(), "done" | "idle")
    });
    // Back to the list; `s` summarizes just the selected one.
    t.type_text("\x1d");
    t.wait_gone("typing into asking");
    t.type_text("s");
    t.wait_for("catch up ─ asking");
    t.wait_for("Needs you   no");
    t.type_text("\x1b");
    t.wait_gone("catch up ─");
    t.type_text("q");
    assert!(t.wait_exit().success());
}
