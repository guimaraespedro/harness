//! M13 end-to-end tests: chats through the real daemon, with the fake agent speaking
//! Claude Code's chat protocol behind the real Claude adapter. Repositories are throwaway
//! git repos in a temp folder.

mod common;

use common::*;
use harness_client::Client;
use harness_core::chat::{ChatAnswer, ChatBody, ChatItem, ChatMeta, ToolKind, ToolState};
use harness_core::paths::Paths;
use harness_core::{Request, SessionInfo, Status};
use std::collections::BTreeMap;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn setup() -> TestEnv {
    let mut env = TestEnv::with_fake_tools();
    let log = env.home.path().join("chat.log");
    env.env
        .push(("FAKEAGENT_CHAT_LOG".into(), log.display().to_string()));
    env
}

/// The project folder as a git repo with one commit.
fn repo(env: &TestEnv) -> PathBuf {
    let dir = env.workdir.path().canonicalize().unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "init"]);
    dir
}

fn client(env: &TestEnv) -> Client {
    let c = Client::new(Paths::at(env.home.path()))
        .with_daemon_exe(harness_bin())
        .with_daemon_env(env.env.clone());
    c.request(&Request::Ping, true).unwrap();
    c
}

fn client_env(env: &TestEnv) -> BTreeMap<String, String> {
    let mut vars: BTreeMap<String, String> = std::env::vars().collect();
    vars.extend(env.env.iter().cloned());
    vars
}

fn new_chat(env: &TestEnv, cwd: &Path, worktree: Option<&str>) -> SessionInfo {
    client(env)
        .create(&Request::New {
            tool: "claude".into(),
            args: vec![],
            cwd: cwd.to_path_buf(),
            name: None,
            model: None,
            prompt: None,
            env: client_env(env),
            cols: 100,
            rows: 30,
            worktree: worktree.is_some(),
            branch: worktree.map(String::from),
            todo: None,
            chat: true,
        })
        .unwrap()
}

fn session(env: &TestEnv, id: &str) -> Option<SessionInfo> {
    client(env)
        .sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.id == id)
}

fn chat_log(env: &TestEnv) -> String {
    std::fs::read_to_string(env.home.path().join("chat.log")).unwrap_or_default()
}

/// Follows a chat the way the app does, keeping its entries up to date.
struct Follower {
    items: Arc<Mutex<BTreeMap<u64, ChatItem>>>,
    meta: Arc<Mutex<ChatMeta>>,
    saw_streaming: Arc<AtomicBool>,
    stream: UnixStream,
    cwd: PathBuf,
}

impl Follower {
    fn new(env: &TestEnv, id: &str) -> Self {
        let (start, mut stream) = client(env).chat_open(id).unwrap();
        let items = Arc::new(Mutex::new(
            start
                .items
                .into_iter()
                .map(|i| (i.n, i))
                .collect::<BTreeMap<_, _>>(),
        ));
        let meta = Arc::new(Mutex::new(start.meta));
        let saw = Arc::new(AtomicBool::new(false));
        let sock = stream.stream().try_clone().unwrap();
        let (i2, m2, s2) = (Arc::clone(&items), Arc::clone(&meta), Arc::clone(&saw));
        std::thread::spawn(move || {
            while let Ok(u) = stream.next_update() {
                let mut items = i2.lock().unwrap();
                for it in u.items {
                    if matches!(&it.body, ChatBody::Answer { done: false, .. }) {
                        s2.store(true, Ordering::SeqCst);
                    }
                    items.insert(it.n, it);
                }
                *m2.lock().unwrap() = u.meta;
            }
        });
        Self {
            items,
            meta,
            saw_streaming: saw,
            stream: sock,
            cwd: start.cwd,
        }
    }

    fn items(&self) -> Vec<ChatItem> {
        self.items.lock().unwrap().values().cloned().collect()
    }

    fn meta(&self) -> ChatMeta {
        self.meta.lock().unwrap().clone()
    }

    fn describe(&self) -> String {
        format!(
            "{:#?}\n{:#?}",
            harness_core::chat::rows(&self.items(), &self.cwd),
            self.meta()
        )
    }

    fn wait(&self, what: &str, f: impl Fn(&[ChatItem], &ChatMeta) -> bool) {
        let deadline = std::time::Instant::now() + TIMEOUT;
        while std::time::Instant::now() < deadline {
            if f(&self.items(), &self.meta()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("timed out waiting until {what}:\n{}", self.describe());
    }

    fn wait_answer(&self, text: &str) {
        self.wait(&format!("the answer `{text}`"), |items, _| {
            items.iter().any(
                |i| matches!(&i.body, ChatBody::Answer { text: t, done: true, .. } if t == text),
            )
        });
    }

    fn wait_idle(&self) {
        self.wait("the turn ends", |_, m| !m.working);
    }

    fn wait_ask(&self, tool: &str) -> String {
        self.wait(&format!("a question from {tool}"), |_, m| {
            m.asks.iter().any(|a| a.tool == tool)
        });
        self.meta()
            .asks
            .into_iter()
            .find(|a| a.tool == tool)
            .unwrap()
            .id
    }

    fn wait_answer_tool_ok(&self, name: &str) {
        self.wait(&format!("{name} ran"), |_, _| {
            matches!(self.tool(name), Some((ToolState::Ok, _)))
        });
    }

    fn tool(&self, name: &str) -> Option<(ToolState, String)> {
        self.items().into_iter().rev().find_map(|i| match i.body {
            ChatBody::Tool {
                name: n,
                state,
                output,
                ..
            } if n == name => Some((state, output)),
            _ => None,
        })
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[test]
fn a_chat_in_a_new_worktree_answers_edits_asks_queues_and_stops() {
    let env = setup();
    let root = repo(&env);
    let c = client(&env);
    let s = new_chat(&env, &root, Some("fix-login"));
    assert!(s.chat, "started as a chat");
    let wt = s.cwd.clone();
    assert_ne!(wt, root, "in a worktree");
    let f = Follower::new(&env, &s.id);

    // An answer, written in pieces as it arrives.
    c.chat_send(&s.id, "hello", vec![], client_env(&env))
        .unwrap();
    f.wait_answer("echo: hello");
    f.wait_idle();
    assert!(
        f.saw_streaming.load(Ordering::SeqCst),
        "the text arrived in pieces"
    );
    let info = session(&env, &s.id).unwrap();
    assert_eq!(info.name, "hello", "titled after the first message");
    assert!(info.native_id.is_some(), "knows Claude's conversation id");
    assert_ne!(info.status, Status::Done, "finished while watched: seen");
    let args = chat_log(&env);
    assert!(args.contains("--input-format") && args.contains("stream-json"));
    assert!(args.contains("--permission-prompt-tool"));

    // Edits and commands ask first; the session waits for me meanwhile.
    c.chat_send(&s.id, "edit a.txt; run npm test", vec![], client_env(&env))
        .unwrap();
    let ask = f.wait_ask("Edit");
    wait_until("the session waits for me", || {
        session(&env, &s.id).is_some_and(|i| i.status == Status::Waiting)
    });
    c.chat_answer(&s.id, &ask, ChatAnswer::Allow).unwrap();
    let ask = f.wait_ask("Bash");
    assert!(
        c.chat_answer(&s.id, "not-a-question", ChatAnswer::Allow)
            .is_err(),
        "an unknown question is refused"
    );
    c.chat_answer(&s.id, &ask, ChatAnswer::AllowAlways).unwrap();
    f.wait_idle();
    assert_eq!(
        std::fs::read_to_string(wt.join("a.txt")).unwrap(),
        "changed\n",
        "the edit happened in the worktree"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "one\ntwo\n",
        "the main folder is untouched"
    );
    let rows = harness_core::chat::rows(&f.items(), &f.cwd);
    let edit = rows.iter().find_map(|r| match r {
        harness_core::chat::Row::Tool { tool, .. } if tool.kind == ToolKind::Edit => Some(tool),
        _ => None,
    });
    let edit = edit.unwrap_or_else(|| panic!("no edit row: {}", f.describe()));
    assert_eq!(edit.target, "a.txt");
    assert_eq!(edit.stat, "+1 −2");
    assert_eq!(
        f.tool("Bash"),
        Some((ToolState::Ok, "ran: npm test".into()))
    );
    assert!(
        chat_log(&env).contains(r#""destination":"session""#),
        "always allow is for this session only: {}",
        chat_log(&env)
    );

    // Its own multiple-choice question.
    c.chat_send(&s.id, "ask", vec![], client_env(&env)).unwrap();
    let ask = f.wait_ask("AskUserQuestion");
    let mut answers = BTreeMap::new();
    answers.insert("Which color?".to_string(), "Blue".to_string());
    c.chat_answer(&s.id, &ask, ChatAnswer::Answers { answers })
        .unwrap();
    f.wait_answer("You chose Blue.");
    f.wait_idle();

    // A message sent while it works waits its turn, then goes in.
    c.chat_send(&s.id, "work 1", vec![], client_env(&env))
        .unwrap();
    c.chat_send(&s.id, "next one", vec![], client_env(&env))
        .unwrap();
    f.wait("it's queued", |_, m| {
        m.queued.len() == 1 && m.queued[0].text == "next one"
    });
    f.wait_answer("echo: next one");
    f.wait("the queue is empty", |_, m| {
        m.queued.is_empty() && !m.working
    });

    // Stop: the step ends, and what was queued comes back unsent.
    c.chat_send(&s.id, "work 30", vec![], client_env(&env))
        .unwrap();
    c.chat_send(&s.id, "later", vec![], client_env(&env))
        .unwrap();
    f.wait("it's working", |items, m| {
        m.working
            && items
                .iter()
                .any(|i| matches!(&i.body, ChatBody::Answer { done: false, text, .. } if text.starts_with("w1")))
    });
    let unsent = c.chat_stop(&s.id).unwrap();
    assert_eq!(unsent, vec!["later".to_string()]);
    f.wait("it stopped", |items, m| {
        !m.working
            && items
                .iter()
                .any(|i| matches!(&i.body, ChatBody::Note { text } if text == "Stopped."))
    });
    assert!(f.meta().cost_usd > 0.0);
    assert!(f.meta().context > 0);
    assert_eq!(f.meta().context_max, 200_000);

    // The project's checkouts: the main folder and the worktree, with its changes.
    let (projects, _) = c.projects(vec![root.clone()]).unwrap();
    let p = projects.iter().find(|p| p.root == root).unwrap();
    assert_eq!(p.checkouts.len(), 2, "{projects:?}");
    assert!(p.checkouts[0].main);
    let w = &p.checkouts[1];
    assert_eq!(w.branch.as_deref(), Some("fix-login"));
    assert_eq!((w.added, w.removed), (1, 2));
    assert!(w.dirty);
}

#[test]
fn closed_chats_are_kept_reopened_and_continued() {
    let env = setup();
    let root = repo(&env);
    let c = client(&env);
    let s = new_chat(&env, &root, None);
    {
        let f = Follower::new(&env, &s.id);
        c.chat_send(&s.id, "remember me", vec![], client_env(&env))
            .unwrap();
        f.wait_answer("echo: remember me");
        f.wait_idle();
    }
    let native = session(&env, &s.id).unwrap().native_id.unwrap();
    c.kill(&s.id, false).unwrap();
    assert!(session(&env, &s.id).is_none());

    // It's a past chat of the project, and its history can still be read.
    let (_, past) = c.projects(vec![root.clone()]).unwrap();
    let p = past.iter().find(|p| p.id == s.id).expect("a past chat");
    assert!(p.chat);
    assert_eq!(p.project, root);
    assert_eq!(p.name, "remember me");
    let (start, _) = c.chat_open(&s.id).unwrap();
    assert!(!start.live);
    assert!(start
        .items
        .iter()
        .any(|i| matches!(&i.body, ChatBody::Answer { text, .. } if text == "echo: remember me")));

    // Typing into it continues the same conversation.
    c.chat_send(&s.id, "and again", vec![], client_env(&env))
        .unwrap();
    let back = session(&env, &s.id).expect("back in the list");
    assert!(back.chat && back.is_running());
    let f = Follower::new(&env, &s.id);
    f.wait_answer("echo: and again");
    assert!(
        f.items().iter().any(
            |i| matches!(&i.body, ChatBody::Answer { text, .. } if text == "echo: remember me")
        ),
        "the old history is still there"
    );
    assert!(
        chat_log(&env).contains(&format!(r#""--resume","{native}""#)),
        "continued with Claude's resume: {}",
        chat_log(&env)
    );
    let (_, past) = c.projects(vec![root.clone()]).unwrap();
    assert!(past.iter().all(|p| p.id != s.id), "no longer a past chat");

    // Closing many at once, then clearing them from the past chats.
    let more: Vec<String> = (0..3).map(|_| new_chat(&env, &root, None).id).collect();
    for id in &more {
        c.chat_send(id, "hi", vec![], client_env(&env)).unwrap();
    }
    wait_until("they all started talking", || {
        more.iter()
            .all(|id| session(&env, id).is_some_and(|i| i.native_id.is_some()))
    });
    for id in more.iter().chain([&s.id]) {
        c.kill(id, false).unwrap();
    }
    let (_, past) = c.projects(vec![root.clone()]).unwrap();
    assert_eq!(past.len(), 4, "{past:?}");
    let mut ids = more.clone();
    ids.push(s.id.clone());
    c.forget_chats(ids).unwrap();
    let (_, past) = c.projects(vec![root.clone()]).unwrap();
    assert!(past.is_empty(), "{past:?}");
    assert!(c.chat_open(&s.id).is_err(), "a forgotten chat is gone");
    assert!(!env
        .home
        .path()
        .join(format!("chats/{}.json", s.id))
        .exists());
}

#[test]
fn a_chat_survives_a_restart_switches_views_and_says_why_it_ended() {
    let env = setup();
    let root = repo(&env);
    let c = client(&env);
    let s = new_chat(&env, &root, None);
    {
        let f = Follower::new(&env, &s.id);
        c.chat_send(&s.id, "before", vec![], client_env(&env))
            .unwrap();
        f.wait_answer("echo: before");
        f.wait_idle();
    }

    // The daemon restarts: the chat comes back with its history and continues.
    let _ = env.cmd(&["daemon", "--stop"]);
    let c = client(&env);
    let info = session(&env, &s.id).expect("still listed");
    assert!(info.chat && !info.is_running());
    let f = Follower::new(&env, &s.id);
    assert!(!f.meta().live);
    c.chat_send(&s.id, "after", vec![], client_env(&env))
        .unwrap();
    f.wait_answer("echo: after");
    f.wait_idle();
    assert!(f
        .items()
        .iter()
        .any(|i| matches!(&i.body, ChatBody::Answer { text, .. } if text == "echo: before")));

    // Not while it's working.
    c.chat_send(&s.id, "work 5", vec![], client_env(&env))
        .unwrap();
    f.wait("it's working", |_, m| m.working);
    let err = c
        .switch_view(&s.id, false, client_env(&env), (80, 24))
        .unwrap_err();
    assert!(err.to_string().contains("working"), "{err}");
    c.chat_stop(&s.id).unwrap();
    f.wait_idle();

    // Open as terminal: the same conversation in Claude's own terminal view.
    let native = session(&env, &s.id).unwrap().native_id.unwrap();
    let t = c
        .switch_view(&s.id, false, client_env(&env), (80, 24))
        .unwrap();
    assert!(!t.chat && t.is_running());
    wait_until("the terminal view resumed it", || {
        c.screen(&s.id, 0)
            .map(|sc| sc.formatted.contains(&format!("resumed {native}")))
            .unwrap_or(false)
    });
    // And back.
    let back = c
        .switch_view(&s.id, true, client_env(&env), (80, 24))
        .unwrap();
    assert!(back.chat);
    let f = Follower::new(&env, &s.id);
    assert!(f.items().iter().any(|i| matches!(&i.body,
        ChatBody::Note { text } if text.starts_with("Continued here from the terminal view"))));
    c.chat_send(&s.id, "chatting again", vec![], client_env(&env))
        .unwrap();
    f.wait_answer("echo: chatting again");

    // If the agent dies, the chat says so.
    c.chat_send(&s.id, "exit 3", vec![], client_env(&env))
        .unwrap();
    f.wait("the chat says it ended", |items, m| {
        !m.live
            && items.iter().any(|i| {
                matches!(&i.body,
                ChatBody::Note { text } if text.contains("exit code 3") && text.contains("boom"))
            })
    });
}

#[test]
fn nobody_watching_a_waiting_chat_gets_a_notification() {
    let env = setup();
    let root = repo(&env);
    let c = client(&env);
    let s = new_chat(&env, &root, None);
    c.chat_send(&s.id, "run rm -rf build", vec![], client_env(&env))
        .unwrap();
    wait_until("a notification", || {
        env.notifications()
            .iter()
            .any(|n| n.contains("is waiting for you"))
    });
    // Mode and model can be changed from the chat.
    c.chat_set(&s.id, Some("haiku".into()), Some("acceptEdits".into()))
        .unwrap();
    assert!(c.chat_set(&s.id, None, Some("yolo".into())).is_err());
    wait_until("the agent was told", || {
        let log = chat_log(&env);
        log.contains(r#""mode":"acceptEdits""#) && log.contains(r#""model":"haiku""#)
    });
}

#[test]
fn a_chat_in_the_terminal_dashboard() {
    let env = setup();
    let root = repo(&env);
    let s = new_chat(&env, &root, None);
    let mut t = env.terminal_sized(&["attach", &s.id], 24, 80);
    t.wait_for("type a message");
    t.type_text("hello there\r");
    t.wait_for("echo: hello there");
    t.type_text("run ls\r");
    t.wait_for("1 allow once");
    t.type_text("1");
    t.wait_for("Run ls");
    t.wait_gone("1 allow once");
    t.type_text("\x1d");
    t.wait_exit();
    // The preview (a screen) shows the chat as text.
    let screen = client(&env).screen(&s.id, 0).unwrap();
    assert!(screen.formatted.contains("echo: hello there"));
}

#[test]
fn a_chat_in_the_dashboards_pane() {
    use harness_tui::dashboard::pane_bounds;
    const ROWS: u16 = 30;
    const COLS: u16 = 110;
    let pane = |t: &Terminal| {
        let (x, y, w, h) = pane_bounds(COLS, ROWS).unwrap();
        t.with_screen(|s| {
            s.rows(x, w)
                .skip(y as usize)
                .take(h as usize)
                .collect::<Vec<_>>()
                .join("\n")
        })
    };
    let env = setup();
    let root = repo(&env);
    let s = new_chat(&env, &root, None);
    let c = client(&env);
    let f = Follower::new(&env, &s.id);
    c.chat_send(&s.id, "first words", vec![], client_env(&env))
        .unwrap();
    f.wait_answer("echo: first words");
    f.wait_idle();
    drop(f);

    let mut t = env.terminal_sized(&[], ROWS, COLS);
    t.wait_for("PREVIEW: first words");
    // The preview is the chat as text.
    wait_until("the chat in the preview", || {
        pane(&t).contains("echo: first words")
    });
    // Typing into it: a message line; questions answered with 1/2/3.
    t.type_text("\r");
    t.wait_for("✎ TYPING");
    t.type_text("from the pane\r");
    wait_until("the answer in the pane", || {
        pane(&t).contains("echo: from the pane")
    });
    t.type_text("run make\r");
    wait_until("the question in the pane", || {
        pane(&t).contains("1 allow once")
    });
    t.type_text("3");
    wait_until("denied", || {
        !pane(&t).contains("1 allow once") && pane(&t).contains("Run make")
    });
    t.type_text("\x1d");
    t.wait_gone("✎ TYPING");
    t.type_text("q");
    assert!(t.wait_exit().success());
    assert!(session(&env, &s.id).unwrap().is_running());
}

#[test]
fn deleting_a_worktree_closes_its_sessions_and_keeps_its_branch() {
    let env = setup();
    let root = repo(&env);
    let c = client(&env);
    let s = new_chat(&env, &root, Some("try-delete"));
    let wt = s.cwd.clone();
    {
        let f = Follower::new(&env, &s.id);
        c.chat_send(&s.id, "edit a.txt", vec![], client_env(&env))
            .unwrap();
        let ask = f.wait_ask("Edit");
        c.chat_answer(&s.id, &ask, ChatAnswer::Allow).unwrap();
        f.wait_idle();
    }

    // Never the main folder.
    let err = c.delete_checkout(&root, true).unwrap_err();
    assert!(err.to_string().contains("main folder"), "{err}");
    // Not when work would be lost, unless asked to.
    let err = c.delete_checkout(&wt, false).unwrap_err();
    assert!(err.to_string().contains("uncommitted changes"), "{err}");
    assert!(wt.exists() && session(&env, &s.id).is_some());

    c.delete_checkout(&wt, true).unwrap();
    assert!(!wt.exists(), "the folder is gone");
    assert!(session(&env, &s.id).is_none(), "its session is closed");
    let (projects, past) = c.projects(vec![root.clone()]).unwrap();
    let p = projects.iter().find(|p| p.root == root).unwrap();
    assert_eq!(p.checkouts.len(), 1, "only the main folder: {projects:?}");
    assert!(past.iter().any(|p| p.id == s.id), "kept as a past chat");
    assert!(
        git(&root, &["branch", "--list", "try-delete"]).contains("try-delete"),
        "the branch is kept"
    );
}

/// Claude Code's auto mode: picked in the chat, Claude runs what's safe by itself and only
/// asks about the rest; the chat shows the mode Claude reports, and new chats start in the
/// mode picked last (`chat_mode`, which the app writes).
#[test]
fn auto_mode_and_new_chats_start_in_the_mode_picked_last() {
    let env = setup();
    let root = repo(&env);
    let c = client(&env);
    let s = new_chat(&env, &root, None);
    let f = Follower::new(&env, &s.id);
    c.chat_send(&s.id, "hello", vec![], client_env(&env))
        .unwrap();
    f.wait_idle();
    c.chat_set(&s.id, None, Some("auto".into())).unwrap();
    f.wait("Claude says it's in auto mode", |_, m| m.mode == "auto");
    c.chat_send(
        &s.id,
        "edit a.txt; run npm test; run rm -rf build",
        vec![],
        client_env(&env),
    )
    .unwrap();
    let ask = f.wait_ask("Bash");
    let asks = f.meta().asks;
    assert_eq!(asks.len(), 1, "only the risky command asks: {asks:?}");
    assert_eq!(asks[0].input["command"], "rm -rf build");
    c.chat_answer(&s.id, &ask, ChatAnswer::Allow).unwrap();
    f.wait_idle();
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "changed\n",
        "the edit went through without asking"
    );

    // The app remembers the mode picked; the next chat starts in it.
    env.set_config(serde_json::json!({"chat_mode": "auto"}));
    let next = new_chat(&env, &root, None);
    let g = Follower::new(&env, &next.id);
    c.chat_send(&next.id, "run npm test", vec![], client_env(&env))
        .unwrap();
    g.wait_answer_tool_ok("Bash");
    assert_eq!(g.meta().mode, "auto");
}
