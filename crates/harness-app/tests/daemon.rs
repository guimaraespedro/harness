//! The Mac app's Rust side against the real daemon, with the fake agent standing in for a
//! real AI CLI: starting the daemon, the session list model, the attach bridge (replayed
//! scrollback, keys, keyboard modes, sizes), notifications, and living alongside the
//! terminal dashboard.

use harness_app::app::{new_request, CreateSpec};
use harness_app::bridge::Bridge;
use harness_app::chat::{AskCard, BoxView, ChatBridge, ChatPatch, HeadView, RowOut};
use harness_app::model::{board_view, ListState};
use harness_app::notify;
use harness_client::Client;
use harness_core::paths::Paths;
use harness_core::protocol::Event;
use harness_core::review::ReviewsReport;
use harness_core::{BoardFilter, Column, SessionInfo, SessionState, Status, TodoOp};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(15);

/// `target/<profile>/<name>` (built by `cargo test --workspace`; built here if missing).
fn bin(name: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().parent().unwrap(); // deps/ → target/<profile>
    let path = dir.join(name);
    if !path.exists() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = Command::new(cargo)
            .args(["build", "-q", "-p", "harness", "-p", "fakeagent"])
            .status()
            .unwrap();
        assert!(status.success(), "building harness and fakeagent failed");
    }
    path
}

struct Env {
    home: tempfile::TempDir,
    work: tempfile::TempDir,
    client: Client,
}

impl Env {
    fn new() -> Self {
        Self::with(Vec::new())
    }

    /// With more variables for the daemon.
    fn with(extra: Vec<(String, String)>) -> Self {
        let home = tempfile::Builder::new().prefix("ha").tempdir().unwrap();
        let work = tempfile::Builder::new().prefix("proj").tempdir().unwrap();
        let fake = bin("fakeagent");
        let config = serde_json::json!({
            "tools": { "fakeagent": { "command": fake, "resume_args": ["--resume", "{id}"] } }
        });
        std::fs::write(home.path().join("config.json"), config.to_string()).unwrap();
        let daemon_env = vec![
            (
                "HARNESS_NOTIFY_LOG".to_string(),
                home.path().join("daemon-notes.log").display().to_string(),
            ),
            ("HARNESS_CLAUDE_BIN".to_string(), fake.display().to_string()),
            ("HARNESS_SHELL_BIN".to_string(), "/bin/sh".to_string()),
            // Summaries: the fake agent answers `claude -p` quickly, and saves its
            // conversations in here (never the real ~/.claude).
            ("FAKEAGENT_HEADLESS_MS".to_string(), "50".to_string()),
            (
                "CLAUDE_CONFIG_DIR".to_string(),
                home.path().join("claude").display().to_string(),
            ),
        ]
        .into_iter()
        .chain(extra)
        .collect();
        let client = Client::new(Paths::at(home.path()))
            .with_daemon_exe(bin("harness"))
            .with_daemon_env(daemon_env);
        Self { home, work, client }
    }

    fn create(&self, tool: &str, cols: u16, rows: u16) -> SessionInfo {
        self.create_in(tool, self.work.path(), cols, rows)
    }

    fn create_in(&self, tool: &str, folder: &Path, cols: u16, rows: u16) -> SessionInfo {
        let spec = CreateSpec {
            tool: tool.into(),
            name: None,
            model: None,
            prompt: None,
            folder: folder.display().to_string(),
            worktree: false,
            cols,
            rows,
            todo: None,
            chat: false,
            branch: None,
        };
        self.client
            .create(&new_request(spec, harness_client::client_env()))
            .unwrap()
    }

    fn session(&self, id: &str) -> SessionInfo {
        self.client
            .sessions()
            .unwrap()
            .into_iter()
            .find(|s| s.id == id)
            .unwrap()
    }

    fn daemon_notes(&self) -> String {
        std::fs::read_to_string(self.home.path().join("daemon-notes.log")).unwrap_or_default()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.client.request(&harness_core::Request::Shutdown, false);
    }
}

/// A terminal view: what xterm.js would show, fed by a bridge.
struct View {
    screen: Arc<Mutex<vt100::Parser>>,
    raw: Arc<Mutex<Vec<u8>>>,
    ended: Arc<Mutex<bool>>,
    bridge: Option<Bridge>,
}

impl View {
    fn open(env: &Env, id: &str, cols: u16, rows: u16) -> Self {
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            rows.try_into().unwrap(),
            cols.try_into().unwrap(),
            20_000,
        )));
        let raw = Arc::new(Mutex::new(Vec::new()));
        let ended = Arc::new(Mutex::new(false));
        let (s, r, e) = (Arc::clone(&screen), Arc::clone(&raw), Arc::clone(&ended));
        let (bridge, _) = Bridge::open(
            &env.client,
            id,
            (cols, rows),
            BTreeMap::new(),
            move |bytes| {
                s.lock().unwrap().process(&bytes);
                r.lock().unwrap().extend_from_slice(&bytes);
            },
            move || *e.lock().unwrap() = true,
        )
        .unwrap();
        Self {
            screen,
            raw,
            ended,
            bridge: Some(bridge),
        }
    }

    fn type_text(&self, s: &str) {
        self.bridge.as_ref().unwrap().write(s.as_bytes().to_vec());
    }

    fn visible(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    /// Screen plus the scrollback the view received (what the trackpad scrolls through).
    fn everything(&self) -> String {
        let p = self.screen.lock().unwrap();
        let mut s = String::new();
        let _ = p.screen().write_contents_formatted_basic(
            &mut s,
            vt100::capture::BasicFormattedCaptureRange::Full(&mut Default::default()),
        );
        vt100::capture::basic_formatted_to_plain(&s).collect()
    }

    fn raw(&self) -> String {
        String::from_utf8_lossy(&self.raw.lock().unwrap()).into_owned()
    }

    fn wait_for(&self, needle: &str) {
        wait_until(
            &format!("{needle:?} on screen:\n{}", self.visible()),
            || self.visible().contains(needle),
        );
    }

    fn close(mut self) {
        self.bridge.take();
    }
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn starts_the_daemon_and_replays_scrollback_on_attach() {
    let env = Env::new();
    assert!(!env.client.is_running());
    env.client.connect_or_start().unwrap();
    assert!(env.client.is_running());

    let s = env.create("fakeagent", 80, 24);
    let v = View::open(&env, &s.id, 80, 24);
    v.wait_for("fakeagent ready");
    v.type_text("lines 500\r");
    v.wait_for("line 0500");
    // Switching away (the bridge closes) doesn't stop the agent.
    v.close();
    wait_until("detached", || env.session(&s.id).attached == 0);
    assert_eq!(env.session(&s.id).state, SessionState::Running);

    // Showing it again: the whole history arrives first, so it can be scrolled back.
    let v = View::open(&env, &s.id, 80, 24);
    v.wait_for("line 0500");
    let all = v.everything();
    for l in ["fakeagent ready", "line 0001", "line 0250", "line 0500"] {
        assert!(all.contains(l), "{l} missing from the scrollback:\n{all}");
    }
    assert_eq!(env.session(&s.id).attached, 1);
    v.type_text("still here\r");
    v.wait_for("echo: still here");
}

#[test]
fn keys_and_keyboard_modes_reach_the_agent() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let s = env.create("fakeagent", 80, 24);
    let v = View::open(&env, &s.id, 80, 24);
    v.wait_for("> ");
    // The agent switches on the kitty keyboard protocol, as Claude Code does.
    v.type_text("keyboard\r");
    v.wait_for("keyboard modes on");
    v.close();

    // A fresh view (the app opened again) gets the modes switched back on, so xterm.js
    // encodes keys the way the agent asked.
    let v = View::open(&env, &s.id, 80, 24);
    v.wait_for("keyboard modes on");
    let raw = v.raw();
    assert!(
        raw.contains("\x1b[>5u"),
        "kitty flags not replayed: {raw:?}"
    );
    // Keys as xterm.js sends them in kitty mode, Ctrl-C, Esc and Shift-Tab included.
    v.type_text("keys\r");
    v.wait_for("keys>");
    for (key, shown) in [
        ("\x1b[13;2u", "key: \\x1b[13;2u"), // Shift-Enter
        ("\x1b[99;5u", "key: \\x1b[99;5u"), // Ctrl-C
        ("\x1b[27u", "key: \\x1b[27u"),     // Esc
        ("\x1b[Z", "key: \\x1b[Z"),         // Shift-Tab
        ("é", "key: \\xc3\\xa9"),
    ] {
        v.type_text(key);
        v.wait_for(shown);
    }
    v.type_text(".");
    v.wait_for("keys done");
}

#[test]
fn the_session_follows_the_views_size() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let s = env.create("fakeagent", 100, 30);
    let v = View::open(&env, &s.id, 120, 40);
    v.wait_for("> ");
    v.type_text("size\r");
    v.wait_for("size: 120x40");
    // The window got smaller.
    env.client.resize(&s.id, 90, 25).unwrap();
    v.screen
        .lock()
        .unwrap()
        .set_size(25.try_into().unwrap(), 90.try_into().unwrap());
    v.type_text("size\r");
    v.wait_for("size: 90x25");
}

#[test]
fn list_model_from_the_daemon() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let a = env.create("fakeagent", 80, 24);
    let t = env.create("shell", 80, 24);
    let other = tempfile::Builder::new().prefix("side").tempdir().unwrap();
    let b = env.create_in("fakeagent", other.path(), 80, 24);

    let sessions = env.client.sessions().unwrap();
    let mut st = ListState::new("");
    let v = st.view(&sessions, 0);
    assert_eq!(v.projects.len(), 2);
    // (Projects are ordered by their oldest session; these started in the same second.)
    let proj = |id: &str| {
        v.projects
            .iter()
            .find(|p| p.agents.iter().any(|r| r.id == id))
            .unwrap()
    };
    let p = proj(&a.id);
    assert_eq!(p.agents.len(), 1);
    // The terminal (started in the same folder) is in no project: it's listed on its own.
    assert_eq!(p.count, 1);
    assert_eq!(v.terminals.len(), 1);
    assert_eq!(v.terminals[0].id, t.id);
    assert_eq!(v.terminals[0].tool, "sh");
    assert_eq!(proj(&b.id).agents.len(), 1);
    assert_ne!(p.root, proj(&b.id).root);

    st.selected = Some(a.id.clone());
    // Killing a session elsewhere (e.g. `x` in the dashboard) moves the selection on.
    env.client.kill(&a.id, false).unwrap();
    let after = env.client.sessions().unwrap();
    let v = st.view(&after, 0);
    let first = st.order(&after).into_iter().next();
    assert!(v.selected.is_some() && v.selected != Some(a.id.clone()));
    assert_eq!(v.selected, first);
    assert_eq!(v.total, 2);
}

/// M8: a name typed in the new-session dialog; selecting several and killing them at once.
#[test]
fn named_sessions_and_killing_several() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let spec = CreateSpec {
        tool: "fakeagent".into(),
        name: Some("  my agent  ".into()),
        model: None,
        prompt: None,
        folder: env.work.path().display().to_string(),
        worktree: false,
        cols: 80,
        rows: 24,
        todo: None,
        chat: false,
        branch: None,
    };
    let named = env
        .client
        .create(&new_request(spec, harness_client::client_env()))
        .unwrap();
    assert_eq!(named.name, "my agent");
    assert!(
        !named.auto_title,
        "a typed name isn't replaced by the first prompt"
    );
    let b = env.create("fakeagent", 80, 24);
    let c = env.create("shell", 80, 24);

    let sessions = env.client.sessions().unwrap();
    let mut st = ListState::new("");
    st.select(&named.id);
    st.mark_toggle(&c.id);
    let list = st.kill_list(&sessions, &c.id).unwrap();
    let ids: Vec<String> = list.items.iter().map(|i| i.id.clone()).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&named.id) && ids.contains(&c.id));
    let failed = env.client.kill_many(&ids, false);
    assert!(failed.is_empty(), "{failed:?}");
    let left: Vec<String> = env
        .client
        .sessions()
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(left, std::slice::from_ref(&b.id));
    assert_eq!(st.view(&env.client.sessions().unwrap(), 0).marked, 0);
}

/// The app watches for "needs you" events and shows the notifications itself; the daemon
/// shows none while it does (no doubles), and takes over again when the app quits.
#[test]
fn notifications_go_through_the_app_while_it_runs() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let watch = env.client.watch(true).unwrap();
    let events: Arc<Mutex<Vec<Event>>> = Arc::default();
    let (ev2, mut watch) = (Arc::clone(&events), watch);
    std::thread::spawn(move || {
        while let Ok(ev) = watch.next_event() {
            ev2.lock().unwrap().push(ev);
        }
    });

    // `harness new claude` runs the fake agent through the real Claude adapter (hooks).
    let s = env.create("claude", 80, 24);
    let v = View::open(&env, &s.id, 80, 24);
    v.wait_for("> ");
    v.type_text("ask\r");
    v.wait_for("Allow?");
    wait_until("a waiting event", || {
        events.lock().unwrap().iter().any(|e| {
            matches!(e, Event::NeedsYou { session, status: Status::Waiting } if session.id == s.id)
        })
    });
    let ev = events.lock().unwrap().last().cloned().unwrap();
    // Looking at it in the app (attached, window in front): no notification.
    let looking = notify::Context {
        viewed: vec![s.id.clone()],
        focused: true,
        enabled: true,
    };
    assert!(notify::decide(&ev, &looking).is_none());
    // App in the background: notify.
    let away = notify::Context {
        focused: false,
        ..looking.clone()
    };
    let note = notify::decide(&ev, &away).unwrap();
    assert!(note.body.ends_with("is waiting for you"), "{note:?}");
    assert_eq!(note.session, s.id);

    // Finishing while the app shows it still produces an event (the app may be hidden).
    v.type_text("y\r");
    v.wait_for("done");
    wait_until("a done event", || {
        events.lock().unwrap().iter().any(|e| {
            matches!(e, Event::NeedsYou { session, status: Status::Done } if session.id == s.id)
        })
    });
    v.close();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        env.daemon_notes(),
        "",
        "the daemon notified while the app was watching"
    );
}

#[test]
fn daemon_takes_notifications_back_when_the_app_is_gone() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let s = env.create("claude", 80, 24);
    {
        let v = View::open(&env, &s.id, 80, 24);
        v.wait_for("> ");
        v.close();
    }
    wait_until("detached", || env.session(&s.id).attached == 0);
    let watch = env.client.watch(true).unwrap();
    // Type "ask" through a short-lived view, then leave so nobody is attached.
    let v = View::open(&env, &s.id, 80, 24);
    v.type_text("ask 1\r");
    v.wait_for("ask 1");
    v.close();
    wait_until("detached", || env.session(&s.id).attached == 0);
    wait_until("waiting", || env.session(&s.id).status == Status::Waiting);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        env.daemon_notes(),
        "",
        "app is watching: the daemon stays quiet"
    );

    drop(watch); // the app quits
    std::thread::sleep(Duration::from_millis(200));
    let v = View::open(&env, &s.id, 80, 24);
    v.type_text("y\r");
    v.wait_for("done");
    v.type_text("ask 1\r");
    v.wait_for("ask 1");
    v.close();
    wait_until("the daemon's own notification", || {
        env.daemon_notes().contains("is waiting for you")
    });
}

/// The app and the terminal dashboard on the same session at once; the app going away
/// never stops the agent.
#[test]
fn app_and_dashboard_share_sessions() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let s = env.create("fakeagent", 80, 24);
    let app = View::open(&env, &s.id, 80, 24);
    let dashboard = View::open(&env, &s.id, 80, 24);
    app.wait_for("> ");
    app.type_text("from the app\r");
    dashboard.wait_for("echo: from the app");
    dashboard.type_text("from the dashboard\r");
    app.wait_for("echo: from the dashboard");
    assert_eq!(env.session(&s.id).attached, 2);

    // The app quits (or crashes): its connection just goes away.
    app.close();
    wait_until("one client left", || env.session(&s.id).attached == 1);
    dashboard.type_text("after\r");
    dashboard.wait_for("echo: after");
    assert_eq!(env.session(&s.id).state, SessionState::Running);
    assert!(!*dashboard.ended.lock().unwrap());
}

#[test]
fn ended_session_reports_the_end_and_can_be_restarted() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let t = env.create("shell", 80, 24);
    let v = View::open(&env, &t.id, 80, 24);
    v.type_text("echo hi-$((6*7))\r");
    v.wait_for("hi-42");
    v.type_text("exit\r");
    wait_until("the view hears the end", || *v.ended.lock().unwrap());
    wait_until("ended", || !env.session(&t.id).is_running());
    let saved = env.client.screen(&t.id, 0).unwrap();
    assert!(saved.formatted.contains("hi-42"));
    // "Restart" = attach again: a fresh shell below the old output.
    let v = View::open(&env, &t.id, 80, 24);
    v.wait_for("new shell");
    assert!(env.session(&t.id).is_running());
}

#[test]
fn a_card_started_from_the_app_moves_to_in_progress_then_to_review() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let project = env.work.path().canonicalize().unwrap();
    let add = |text: &str, notes: &str| {
        env.client
            .todo(TodoOp::Add {
                project: Some(project.clone()),
                text: text.into(),
                notes: notes.into(),
                column: Column::Todo,
            })
            .unwrap()
            .unwrap()
    };
    let card = add("work 2", "then stop");
    let other = add("not started", "");
    let board = || {
        board_view(
            &env.client.todos().unwrap(),
            &env.client.sessions().unwrap(),
            &BoardFilter::All,
        )
    };
    let find = |id: i64| {
        board()
            .columns
            .into_iter()
            .flat_map(|c| c.cards)
            .find(|t| t.id == id)
            .unwrap()
    };
    // ▶ Start: the dialog's spec, with the card's title and notes as the first prompt.
    let c = find(card.id);
    assert_eq!(c.prompt, "work 2\n\nthen stop");
    let spec = CreateSpec {
        tool: "claude".into(),
        name: Some(c.title.clone()),
        model: None,
        prompt: Some(c.prompt.clone()),
        folder: project.display().to_string(),
        worktree: false,
        cols: 100,
        rows: 30,
        todo: Some(card.id),
        chat: false,
        branch: None,
    };
    let s = env
        .client
        .create(&new_request(spec, harness_client::client_env()))
        .unwrap();
    // The app shows the new session right away (so it's watching when it finishes).
    let _view = View::open(&env, &s.id, 100, 30);
    let c = find(card.id);
    assert_eq!(c.column, Column::Doing);
    assert_eq!(c.session_name.as_deref(), Some("work 2"));
    assert!(!c.can_start);
    let o = find(other.id);
    assert_eq!((o.column, o.session), (Column::Todo, None));
    // The agent finishes: the daemon moves the card to "To review".
    wait_until("to review", || find(card.id).column == Column::Review);
    assert_eq!(find(card.id).agent, Some("finished"));
    // Watched while it finished: seen, so idle rather than unread.
    assert_eq!(env.session(&s.id).status, Status::Idle);
    // Done: it stays done, and can't be started again.
    env.client
        .todo(TodoOp::Done {
            id: card.id,
            done: true,
        })
        .unwrap();
    assert_eq!(find(card.id).column, Column::Done);
    let again = CreateSpec {
        tool: "claude".into(),
        name: None,
        model: None,
        prompt: None,
        folder: project.display().to_string(),
        worktree: false,
        cols: 100,
        rows: 30,
        todo: Some(card.id),
        chat: false,
        branch: None,
    };
    let err = env
        .client
        .create(&new_request(again, harness_client::client_env()))
        .unwrap_err();
    assert!(format!("{err:#}").contains("already done"), "{err:#}");
}

#[test]
fn summaries_panel_from_the_daemon() {
    use harness_app::catchup::{panel_view, Panel};
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let start = |name: &str, prompt: &str| {
        let spec = CreateSpec {
            tool: "claude".into(),
            name: Some(name.into()),
            model: None,
            prompt: Some(prompt.into()),
            folder: env.work.path().display().to_string(),
            worktree: false,
            cols: 100,
            rows: 30,
            todo: None,
            chat: false,
            branch: None,
        };
        env.client
            .create(&new_request(spec, harness_client::client_env()))
            .unwrap()
    };
    let done = start("finished", "hello there");
    let asking = start("asking", "ask");
    wait_until("both agents to get going", || {
        env.session(&asking.id).status == Status::Waiting && env.session(&done.id).finished_turn
    });
    let sessions = env.client.sessions().unwrap();
    let root = harness_core::listing::project_root(env.work.path());
    let panel = Panel::project(&sessions, &root, "").unwrap();
    assert_eq!(panel.ids.len(), 2);
    let started = env
        .client
        .summarize(&panel.ids, true, harness_client::client_env())
        .unwrap();
    assert!(started
        .iter()
        .all(|s| s.state == harness_core::SummaryState::Working));
    let mut view = None;
    wait_until("the summaries", || {
        let got = env
            .client
            .summarize(&panel.ids, false, BTreeMap::new())
            .unwrap();
        let map = got.into_iter().map(|s| (s.session.clone(), s)).collect();
        let sessions = env.client.sessions().unwrap();
        let v = panel_view(&panel, &sessions, &map, 0);
        let ready = v.items.iter().all(|i| i.state == "ready");
        view = Some(v);
        ready
    });
    let v = view.unwrap();
    assert_eq!(v.need_you, 1);
    let ask = v.items.iter().find(|i| i.id == asking.id).unwrap();
    assert!(ask.needs_you);
    assert!(ask
        .lines
        .iter()
        .any(|l| l.alert && l.text.contains("Allow?")));
    let fin = v.items.iter().find(|i| i.id == done.id).unwrap();
    assert_eq!(fin.lines[0].text, "hello there");
    assert!(!fin.needs_you);
}

/// Side by side (M11): four sessions shown at once, each through its own stream at its own
/// pane's size; keys reach only the session they're typed into; closing a pane leaves the
/// session running; a session killed elsewhere leaves its pane; the panes are remembered.
#[test]
fn side_by_side_panes_from_the_daemon() {
    use harness_app::catchup::UiState;
    use harness_app::panes::Layout;
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let sessions: Vec<SessionInfo> = (0..3)
        .map(|_| env.create("claude", 80, 24)) // the fake agent, with Claude's hooks
        .chain([env.create("shell", 80, 24)])
        .collect();
    let ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
    let mut layout = Layout::default();
    layout.open_together(&ids);
    assert_eq!((layout.len(), layout.shape()), (4, (2, 2)));

    // One stream per pane, each at its pane's size.
    let sizes = [(61u16, 20u16), (57, 21), (49, 22), (45, 23)];
    let views: Vec<View> = ids
        .iter()
        .zip(sizes)
        .map(|(id, (c, r))| View::open(&env, id, c, r))
        .collect();
    for v in &views[..3] {
        v.wait_for("> ");
    }
    for (i, v) in views[..3].iter().enumerate() {
        v.type_text(&format!("size\rpane {i}\r"));
    }
    for (i, v) in views[..3].iter().enumerate() {
        let (c, r) = sizes[i];
        v.wait_for(&format!("size: {c}x{r}"));
        v.wait_for(&format!("echo: pane {i}"));
        for j in (0..3).filter(|&j| j != i) {
            assert!(
                !v.everything().contains(&format!("pane {j}")),
                "keys for pane {j} reached pane {i}"
            );
        }
    }
    views[3].type_text("stty size\r");
    views[3].wait_for("23 45");

    // A question in one pane, answered there, while another keeps working.
    views[1].type_text("work 2\r");
    views[0].type_text("ask\r");
    views[0].wait_for("Allow? (y/n)");
    wait_until("waiting", || env.session(&ids[0]).status == Status::Waiting);
    // Any pane counts as looking at it: no notification while the app is in front.
    let ctx = notify::Context {
        viewed: ids.clone(),
        focused: true,
        enabled: true,
    };
    let ev = Event::NeedsYou {
        session: env.session(&ids[0]),
        status: Status::Waiting,
    };
    assert!(notify::decide(&ev, &ctx).is_none());
    views[0].type_text("y\r");
    views[0].wait_for("done");
    views[1].wait_for("done");

    // Closing a pane: its session keeps running, the others still answer.
    let mut views = views;
    let closed = views.remove(2);
    assert!(layout.close(&ids[2]));
    closed.close();
    wait_until("pane closed", || env.session(&ids[2]).attached == 0);
    assert_eq!(env.session(&ids[2]).state, SessionState::Running);
    views[1].type_text("still\r");
    views[1].wait_for("echo: still");

    // Killed elsewhere: its pane goes, the focus moves to a pane that's left.
    layout.focused = layout.position(&ids[1]).unwrap();
    env.client.kill(&ids[1], false).unwrap();
    wait_until("stream ended", || *views[1].ended.lock().unwrap());
    let alive = env.client.sessions().unwrap();
    let mut selected = Some(ids[1].clone());
    layout.sync(|id| alive.iter().any(|s| s.id == id), &mut selected);
    assert_eq!(layout.panes, [ids[0].clone(), ids[3].clone()]);
    assert_eq!(selected.as_deref(), layout.focused_id());

    // Remembered after quitting: the same panes come back.
    let mut ui = UiState::load(env.home.path());
    ui.layout = layout.clone();
    ui.save(env.home.path()).unwrap();
    assert_eq!(UiState::load(env.home.path()).layout, layout);
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A fake "GitHub" repo (bare) with one PR (#1) adding a line with BUG, and a clone of it
/// at `clone` whose origin says github.com/`repo` (rewritten to the bare repo by git).
fn fake_github(root: &Path, repo: &str, clone: &Path) -> String {
    let bare = root.join("remote.git");
    let work = root.join("remote-work");
    git(
        root,
        &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    git(root, &["init", "-q", "-b", "main", work.to_str().unwrap()]);
    git(&work, &["config", "user.email", "t@example.com"]);
    git(&work, &["config", "user.name", "t"]);
    git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
    std::fs::write(work.join("app.txt"), "one\n").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-q", "-m", "init"]);
    git(&work, &["push", "-q", "origin", "main"]);
    git(&work, &["checkout", "-q", "-b", "pr1"]);
    std::fs::write(work.join("app.txt"), "one\nreturn days + 1; // BUG\n").unwrap();
    git(&work, &["commit", "-q", "-am", "pr 1"]);
    git(&work, &["push", "-q", "origin", "HEAD:refs/pull/1/head"]);
    let head = git(&work, &["rev-parse", "HEAD"]);
    let url = format!("https://github.com/{repo}.git");
    git(
        root,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(clone, &["remote", "set-url", "origin", &url]);
    git(
        clone,
        &["config", &format!("url.{}.insteadOf", bare.display()), &url],
    );
    head
}

#[test]
fn reviews_tab_from_the_daemon() {
    use harness_app::reviews::{post_text, step, view};
    let gh = tempfile::Builder::new().prefix("gh").tempdir().unwrap();
    let env = Env::with(vec![
        ("HARNESS_GH_BIN".into(), bin("fakegh").display().to_string()),
        ("FAKEGH_DIR".into(), gh.path().display().to_string()),
    ]);
    let clone = env.work.path().join("app");
    let head = fake_github(env.work.path(), "acme/app", &clone);
    let node = |repo: &str, n: u64, title: &str, author: &str, head: &str| {
        serde_json::json!({
            "number": n, "title": title, "url": format!("https://github.com/{repo}/pull/{n}"),
            "isDraft": false, "headRefOid": head, "baseRefName": "main",
            "headRefName": format!("feature/{n}"), "body": "",
            "updatedAt": "2026-12-01T10:00:00Z", "author": {"login": author},
            "repository": {"nameWithOwner": repo}
        })
    };
    let answer = serde_json::json!({"data": {
        "viewer": {"login": "me"},
        "requested": {"nodes": [node("acme/app", 1, "Add streaks", "ana", &head)]},
        "assigned": {"nodes": []},
        "mine": {"nodes": [node("acme/api", 7, "Mine", "me", "abc")]},
    }});
    std::fs::write(gh.path().join("search.json"), answer.to_string()).unwrap();
    env.client.connect_or_start().unwrap();
    let mut agent_env = harness_client::client_env();
    for (k, v) in [
        ("HARNESS_CLAUDE_BIN", bin("fakeagent").display().to_string()),
        ("HARNESS_GH_BIN", bin("fakegh").display().to_string()),
        ("FAKEGH_DIR", gh.path().display().to_string()),
        ("FAKEAGENT_HEADLESS_MS", "50".to_string()),
        (
            "CLAUDE_CONFIG_DIR",
            env.home.path().join("claude").display().to_string(),
        ),
    ] {
        agent_env.insert(k.to_string(), v);
    }

    // The list, grouped; no folder known for either repo yet.
    env.client.reviews(true, agent_env.clone()).unwrap();
    let mut report = ReviewsReport::default();
    wait_until("the PR list", || {
        report = env.client.reviews(false, agent_env.clone()).unwrap();
        !report.checking && report.checked_at > 0
    });
    let now = report.checked_at + 5;
    let v = view(Some(&report), None, now);
    assert_eq!(v.login, "me");
    assert_eq!(v.count, 2);
    assert_eq!(v.checked, "checked 5s ago");
    let titles: Vec<_> = v.groups.iter().map(|g| g.title).collect();
    assert_eq!(titles, ["For me to review", "Mine"]);
    let d = v.detail.as_ref().unwrap();
    assert_eq!(d.key, "acme/app#1");
    assert!(d.needs_folder && !d.can_review && !d.can_post);
    assert_eq!(
        step(Some(&report), Some("acme/app#1"), 1).as_deref(),
        Some("acme/api#7")
    );

    // A folder that isn't a clone of the repo is refused, with a reason.
    let refused = env.client.review_folder("acme/app", env.work.path());
    assert!(refused.is_err(), "{refused:?}");

    // The real clone is taken; reviewing finds the BUG line.
    report = env.client.review_folder("acme/app", &clone).unwrap();
    let v = view(Some(&report), Some("acme/app#1"), now);
    assert!(v.detail.as_ref().unwrap().can_review);
    env.client
        .review(&["acme/app#1".to_string()], false, agent_env.clone())
        .unwrap();
    wait_until("the review", || {
        report = env.client.reviews(false, agent_env.clone()).unwrap();
        report.busy() == 0
            && report
                .find("acme/app#1")
                .is_some_and(|p| p.review.is_some())
    });
    let v = view(Some(&report), Some("acme/app#1"), now);
    let row = &v.groups[0].rows[0];
    assert_eq!((row.mark, row.class), ("✓", "warn"));
    assert_eq!(row.status, "1 issue");
    let d = v.detail.unwrap();
    assert_eq!(d.verdict_class, "bad");
    assert_eq!(d.findings.len(), 1);
    assert_eq!(d.findings[0].severity, "bug");
    assert_eq!(d.findings[0].place, "app.txt:2");
    assert!(d.can_post && d.can_discuss);

    // The text to post follows the ticks; posting goes through `gh`.
    let all = post_text(Some(&report), "acme/app#1", &[0]).unwrap();
    let none = post_text(Some(&report), "acme/app#1", &[]).unwrap();
    assert!(
        all.contains("app.txt:2") && !none.contains("app.txt:2"),
        "{all}\n{none}"
    );
    env.client
        .review_post("acme/app#1", &none, agent_env.clone())
        .unwrap();
    let posted = std::fs::read_to_string(gh.path().join("posted.jsonl")).unwrap();
    assert!(
        posted.contains("acme/app/pull/1") && !posted.contains("app.txt:2"),
        "{posted}"
    );
    report = env.client.reviews(false, agent_env).unwrap();
    let d = view(Some(&report), Some("acme/app#1"), now).detail.unwrap();
    assert!(d.posted.is_some(), "{d:?}");
}

/// A chat view as the page keeps it: the rows by key in order, the cards and the box, from
/// the patches Rust sends.
#[derive(Default)]
struct ChatPage {
    rows: BTreeMap<String, RowOut>,
    order: Vec<String>,
    asks: Vec<AskCard>,
    composer: Option<BoxView>,
    head: HeadView,
    patches: usize,
}

impl ChatPage {
    fn apply(&mut self, p: ChatPatch) {
        if p.reset {
            self.rows.clear();
        }
        for r in p.rows {
            self.rows.insert(r.row.key().to_string(), r);
        }
        if let Some(o) = p.order {
            self.rows.retain(|k, _| o.contains(k));
            self.order = o;
        }
        self.asks = p.asks;
        self.composer = Some(p.composer);
        self.head = p.head;
        self.patches += 1;
    }

    fn shown(&self) -> Vec<serde_json::Value> {
        self.order
            .iter()
            .filter_map(|k| self.rows.get(k))
            .map(|r| serde_json::to_value(r).unwrap())
            .collect()
    }
}

struct ChatWindow {
    page: Arc<Mutex<ChatPage>>,
    _bridge: Option<ChatBridge>,
}

impl ChatWindow {
    fn open(env: &Env, id: &str) -> Self {
        let page = Arc::new(Mutex::new(ChatPage::default()));
        let p = Arc::clone(&page);
        let bridge = ChatBridge::open(
            &env.client,
            id,
            move |patch| p.lock().unwrap().apply(patch),
            || {},
        )
        .unwrap();
        Self {
            page,
            _bridge: bridge,
        }
    }

    fn wait(&self, what: &str, f: impl Fn(&ChatPage) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if f(&self.page.lock().unwrap()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let p = self.page.lock().unwrap();
        panic!(
            "timed out waiting for {what}:\n{:#?}\n{:#?}",
            p.shown(),
            p.asks
        );
    }

    fn has(&self, f: impl Fn(&serde_json::Value) -> bool) -> bool {
        self.page.lock().unwrap().shown().iter().any(f)
    }
}

fn answer_html_has(text: &'static str) -> impl Fn(&ChatPage) -> bool {
    move |p| {
        p.shown().iter().any(|r| {
            r["type"] == "answer"
                && r["streaming"] == false
                && r["html"].as_str().is_some_and(|h| h.contains(text))
        })
    }
}

#[test]
fn a_chat_in_a_new_worktree_from_the_app_then_a_past_chat() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let repo = env.work.path().canonicalize().unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // "+ New worktree…" → fix-login, as a chat.
    let spec = CreateSpec {
        tool: "claude".into(),
        name: None,
        model: None,
        prompt: None,
        folder: repo.display().to_string(),
        worktree: true,
        cols: 100,
        rows: 30,
        todo: None,
        chat: true,
        branch: Some("fix-login".into()),
    };
    let s = env
        .client
        .create(&new_request(spec, harness_client::client_env()))
        .unwrap();
    assert!(s.chat, "{s:?}");
    assert_eq!(s.worktree.as_ref().unwrap().branch, "fix-login");
    let w = ChatWindow::open(&env, &s.id);
    w.wait("the first patch", |p| p.patches > 0);
    assert!(
        w.page
            .lock()
            .unwrap()
            .composer
            .as_ref()
            .unwrap()
            .placeholder
            .len()
            > 3
    );

    // Markdown comes as safe HTML.
    env.client
        .chat_send(
            &s.id,
            "**bold** <script>x</script>",
            Vec::new(),
            harness_client::client_env(),
        )
        .unwrap();
    w.wait("the answer", answer_html_has("<strong>bold</strong>"));
    assert!(!w.has(|r| r["html"].as_str().is_some_and(|h| h.contains("<script"))));
    assert!(w.has(|r| r["type"] == "user" && r["text"] == "**bold** <script>x</script>"));

    // An edit asks first: a permission card; allowed, the edit is a line with its diff.
    env.client
        .chat_send(
            &s.id,
            "edit a.txt",
            Vec::new(),
            harness_client::client_env(),
        )
        .unwrap();
    w.wait("the permission card", |p| {
        p.asks
            .iter()
            .any(|a| a.view.title == "Claude wants to edit a.txt")
    });
    let ask = w.page.lock().unwrap().asks[0].view.id.clone();
    env.client
        .chat_answer(&s.id, &ask, harness_core::chat::ChatAnswer::Allow)
        .unwrap();
    w.wait("the edit's line", |p| {
        p.asks.is_empty()
            && p.shown().iter().any(|r| {
                r["type"] == "tool"
                    && r["tool"]["verb"] == "Edit"
                    && r["tool"]["state"] == "ok"
                    && r["tool"]["detail"]["type"] == "diff"
            })
    });

    // A question card, answered with one of its choices.
    env.client
        .chat_send(&s.id, "ask", Vec::new(), harness_client::client_env())
        .unwrap();
    w.wait("the question card", |p| {
        p.asks.iter().any(|a| {
            a.view
                .questions
                .first()
                .is_some_and(|q| q.question == "Which color?")
        })
    });
    let ask = w.page.lock().unwrap().asks[0].view.id.clone();
    let mut answers = BTreeMap::new();
    answers.insert("Which color?".to_string(), "Blue".to_string());
    env.client
        .chat_answer(
            &s.id,
            &ask,
            harness_core::chat::ChatAnswer::Answers { answers },
        )
        .unwrap();
    w.wait("no card", |p| p.asks.is_empty() && !p.head.working);

    // The list: the worktree is a checkout of the project with its changes and the chat.
    let sessions = env.client.sessions().unwrap();
    let mut list = ListState::new("/nonexistent-home");
    let roots = list.roots(&sessions);
    assert_eq!(roots, std::slice::from_ref(&repo));
    let (projects, past) = env.client.projects(roots.clone()).unwrap();
    list.set_projects(projects, past);
    let v = list.view(&sessions, now());
    let p = &v.projects[0];
    assert!(p.git);
    let labels: Vec<&str> = p.checkouts.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["main", "fix-login"]);
    let wt = &p.checkouts[1];
    assert_eq!(wt.agents[0].id, s.id);
    assert!(wt.agents[0].chat);
    assert_eq!(wt.changes, "+1 −2");
    assert_eq!(v.chat_folder, wt.path, "{v:#?}");

    // Killed: it's a past chat under that worktree, and its history can be read.
    drop(w);
    env.client.kill(&s.id, false).unwrap();
    let sessions = env.client.sessions().unwrap();
    assert!(sessions.is_empty());
    let (projects, past) = env.client.projects(roots).unwrap();
    list.set_projects(projects, past);
    let v = list.view(&sessions, now());
    let wt = &v.projects[0].checkouts[1];
    assert_eq!(wt.label, "fix-login");
    assert_eq!(wt.past.len(), 1, "{v:#?}");
    assert_eq!(wt.past[0].id, s.id);
    list.open_past(&s.id);
    assert_eq!(
        list.view(&sessions, now()).past.unwrap().branch.as_deref(),
        Some("fix-login")
    );
    let page = Arc::new(Mutex::new(ChatPage::default()));
    let p2 = Arc::clone(&page);
    let bridge = ChatBridge::open(
        &env.client,
        &s.id,
        move |p| p2.lock().unwrap().apply(p),
        || {},
    )
    .unwrap();
    assert!(bridge.is_none(), "a past chat isn't followed");
    {
        let page = page.lock().unwrap();
        assert!(page.shown().iter().any(|r| r["html"]
            .as_str()
            .is_some_and(|h| h.contains("<strong>bold</strong>"))));
        assert_eq!(
            page.composer.as_ref().unwrap().placeholder,
            "Type to continue this chat…"
        );
    }

    // Typing into it continues it: back in the list, and the answer arrives.
    env.client
        .chat_send(&s.id, "again", Vec::new(), harness_client::client_env())
        .unwrap();
    wait_until("the chat back in the list", || {
        env.client.sessions().unwrap().iter().any(|x| x.id == s.id)
    });
    let sessions = env.client.sessions().unwrap();
    let v = list.view(&sessions, now());
    assert!(v.past.is_none());
    assert_eq!(v.selected.as_deref(), Some(s.id.as_str()));
    let w = ChatWindow::open(&env, &s.id);
    w.wait("the answer after reopening", answer_html_has("echo: again"));
    assert!(w.has(|r| r["html"]
        .as_str()
        .is_some_and(|h| h.contains("<strong>bold</strong>"))));
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A git repo in the test's work folder, with one commit.
fn repo_in(env: &Env) -> PathBuf {
    let repo = env.work.path().canonicalize().unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

fn new_in(env: &Env, folder: &Path, worktree: Option<&str>) -> SessionInfo {
    let spec = CreateSpec {
        tool: "claude".into(),
        name: None,
        model: None,
        prompt: None,
        folder: folder.display().to_string(),
        worktree: worktree.is_some(),
        cols: 100,
        rows: 30,
        todo: None,
        chat: true,
        branch: worktree.map(String::from),
    };
    env.client
        .create(&new_request(spec, harness_client::client_env()))
        .unwrap()
}

/// The list as the app draws it, with the daemon's checkouts and past chats.
fn app_list(env: &Env, list: &mut ListState) -> harness_app::model::ListView {
    let sessions = env.client.sessions().unwrap();
    let roots = list.roots(&sessions);
    let (projects, past) = env.client.projects(roots).unwrap();
    list.set_projects(projects, past);
    list.view(&sessions, now())
}

#[test]
fn deleting_a_worktree_from_the_list() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let repo = repo_in(&env);
    let main = new_in(&env, &repo, None);
    let s = new_in(&env, &repo, Some("try-it"));
    let wt = s.cwd.clone();
    let mut list = ListState::new("");
    let v = app_list(&env, &mut list);
    let p = &v.projects[0];
    assert!(p.checkouts[0].main && p.checkouts[0].delete.is_none());
    let c = p
        .checkouts
        .iter()
        .find(|c| !c.main)
        .expect("the worktree is listed");
    let d = c.delete.as_ref().unwrap();
    assert_eq!(d.title, "Delete worktree try-it?");
    assert!(d.lines.iter().any(|l| l.starts_with("1 session running")));
    // Where each session is.
    let place = |id: &str| {
        let sessions = env.client.sessions().unwrap();
        list.current(sessions.iter().find(|x| x.id == id).unwrap())
            .place
            .unwrap()
    };
    assert!(!place(&main.id).worktree);
    assert_eq!(place(&s.id).label, "try-it");
    assert!(place(&s.id).worktree);

    env.client
        .delete_checkout(Path::new(&c.path), d.force)
        .unwrap();
    assert!(!wt.exists(), "the worktree's folder is gone");
    let sessions = env.client.sessions().unwrap();
    assert!(
        sessions.iter().all(|x| x.id != s.id),
        "its session is closed"
    );
    assert!(sessions.iter().any(|x| x.id == main.id), "the others stay");
    let v = app_list(&env, &mut list);
    assert_eq!(v.projects[0].checkouts.len(), 1);
}

#[test]
fn closing_several_then_deleting_them_for_good() {
    let env = Env::new();
    env.client.connect_or_start().unwrap();
    let repo = repo_in(&env);
    let a = new_in(&env, &repo, None);
    let b = new_in(&env, &repo, None);
    let keep = new_in(&env, &repo, None);
    // Each has said something, so they're kept as past chats when closed.
    for s in [&a, &b, &keep] {
        env.client
            .chat_send(&s.id, "hi", Vec::new(), harness_client::client_env())
            .unwrap();
    }
    wait_until("their conversations started", || {
        env.client
            .sessions()
            .unwrap()
            .iter()
            .filter(|s| s.native_id.is_some())
            .count()
            == 3
    });
    let mut list = ListState::new("");
    app_list(&env, &mut list);
    list.select(&a.id);
    list.mark_toggle(&b.id);
    let sessions = env.client.sessions().unwrap();
    let k = list.marked_list(&sessions, true, true);
    let ids: Vec<String> = k.items.iter().map(|i| i.id.clone()).collect();
    assert_eq!(ids.len(), 2);
    assert!(env.client.kill_many(&ids, false).is_empty());
    list.marked.clear();

    // Both are past chats now; delete them for good, from the project's menu.
    let v = app_list(&env, &mut list);
    assert!(v.projects[0].checkouts[0].past.iter().any(|p| p.id == a.id));
    let k = list.here_list(
        &env.client.sessions().unwrap(),
        &repo,
        harness_app::model::Here::Past,
    );
    let mut past: Vec<String> = k.past.iter().map(|p| p.id.clone()).collect();
    past.sort();
    let mut want = vec![a.id.clone(), b.id.clone()];
    want.sort();
    assert_eq!(past, want);
    assert!(k.lines.iter().any(|l| l.contains("can't be undone")));
    env.client.forget_chats(past).unwrap();
    let v = app_list(&env, &mut list);
    let left: Vec<&str> = v
        .projects
        .iter()
        .flat_map(|p| &p.checkouts)
        .flat_map(|c| c.past.iter().chain(&c.older))
        .map(|p| p.id.as_str())
        .collect();
    assert!(left.is_empty(), "{left:?}");
    assert!(env
        .client
        .sessions()
        .unwrap()
        .iter()
        .any(|s| s.id == keep.id));
}
