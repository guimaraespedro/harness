//! The Tauri side of the Mac app: state shared with the web page, the commands it calls,
//! background threads that follow the daemon, menus, the Dock badge and window handling.

use crate::bridge::Bridge;
use crate::catchup::{panel_view, Panel, PanelView, UiState};
use crate::chat::{ChatBridge, ChatPatch};
use crate::env::{agent_env, fallback_env, login_shell_env, mac_locale, user_shell};
use crate::files::FileCache;
use crate::model::{board_view, BoardView, ListState, ListView};
use crate::notify::{self, Notifier};
use crate::panes::{self, Axis, Dir, Layout, PanesView, MAX_PANES};
use crate::reviews::ReviewsView;
use harness_client::{client_env, Client};
use harness_core::chat::{ChatAnswer, ChatImage};
use harness_core::config::Settings;
use harness_core::paths::Paths;
use harness_core::review::ReviewsReport;
use harness_core::{
    BoardFilter, McpReport, Request, ScreenSnapshot, SessionInfo, SessionSummary, Todo, TodoOp,
    TERMINAL_TOOL,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, InvokeBody, InvokeResponseBody};
use tauri::menu::{ContextMenu, Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WindowEvent};

/// How often the session list is fetched (sessions changed elsewhere show up within this).
const POLL: Duration = Duration::from_millis(300);
/// How often the MCP report is fetched (the daemon caches it; checks run in the
/// background).
const MCP_POLL: Duration = Duration::from_secs(2);
/// How often the PR reviews are fetched while the Reviews tab is open (the daemon answers
/// from memory; it asks GitHub itself only when the list is ten minutes old).
const REVIEWS_POLL: Duration = Duration::from_secs(2);
/// … and while it isn't (for the tab's badge).
const REVIEWS_POLL_IDLE: Duration = Duration::from_secs(15);
/// How often the projects' checkouts (+/−, ↑) and the past chats are fetched.
const PROJECTS_POLL: Duration = Duration::from_secs(5);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Is the daemon reachable?
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DaemonView {
    Starting,
    Running,
    Down { message: String },
}

/// Everything the page draws (sent as the `model` event whenever it changes).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Model {
    pub list: ListView,
    pub board: BoardView,
    /// The sessions side by side (one pane: the selected session, as before).
    pub panes: PanesView,
    pub daemon: DaemonView,
    pub filter: String,
    /// The summary panel (Summarize), if open.
    pub catch_up: Option<PanelView>,
    /// The Reviews tab (M12).
    pub reviews: ReviewsView,
}

pub struct Shared {
    paths: Paths,
    client: RwLock<Option<Arc<Client>>>,
    /// Environment for agents (the login shell's); `None` until it's known.
    env: Mutex<Option<BTreeMap<String, String>>>,
    env_ready: Condvar,
    list: Mutex<ListState>,
    sessions: Mutex<Vec<SessionInfo>>,
    todos: Mutex<Vec<Todo>>,
    /// The open summary panel, and the summaries the daemon sent for it.
    panel: Mutex<Option<Panel>>,
    summaries: Mutex<HashMap<String, SessionSummary>>,
    mcp: Mutex<Option<McpReport>>,
    /// PR reviews (M12): the daemon's report, the PR selected in the tab, and whether the
    /// tab is open (it's then fetched more often).
    reviews: Mutex<Option<ReviewsReport>>,
    review_sel: Mutex<Option<String>>,
    reviews_open: AtomicBool,
    daemon: Mutex<DaemonView>,
    /// The sessions side by side; the focused pane is `list.selected`.
    layout: Mutex<Layout>,
    /// The layout last written to `app.json`.
    saved_layout: Mutex<Layout>,
    /// The session list came from the daemon at least once (until then the remembered
    /// panes can't be checked against it).
    loaded: AtomicBool,
    /// The live attach stream of each session shown in a pane.
    bridges: Mutex<HashMap<String, Bridge>>,
    /// The chats being followed (M13), by the view showing them (a pane's or the past
    /// chat's): two views can show the same chat, and closing one mustn't stop the other.
    /// The value is the session id and its link.
    chats: Mutex<HashMap<String, (String, ChatBridge)>>,
    /// The latest open (or close) per view, so a slow open that's been overtaken is
    /// dropped.
    chat_gens: Mutex<HashMap<String, u64>>,
    /// Files per folder, for `@` in the chat box.
    files: FileCache,
    /// The latest attach (or detach) per session, so a slow attach that's been overtaken
    /// is dropped.
    gens: Mutex<HashMap<String, u64>>,
    attach_gen: AtomicU64,
    last_model: Mutex<Option<Model>>,
    /// Wakes the poller early (after a change made from the app).
    poke: (Mutex<bool>, Condvar),
    app: Mutex<Option<AppHandle>>,
}

impl Shared {
    pub fn new(paths: Paths) -> Arc<Self> {
        let home = dirs::home_dir()
            .map(|h| h.display().to_string())
            .unwrap_or_default();
        let layout = UiState::load(&paths.home).layout;
        Arc::new(Self {
            paths,
            client: RwLock::new(None),
            env: Mutex::new(None),
            env_ready: Condvar::new(),
            list: Mutex::new(ListState::new(home)),
            sessions: Mutex::new(Vec::new()),
            todos: Mutex::new(Vec::new()),
            panel: Mutex::new(None),
            summaries: Mutex::new(HashMap::new()),
            mcp: Mutex::new(None),
            reviews: Mutex::new(None),
            review_sel: Mutex::new(None),
            reviews_open: AtomicBool::new(false),
            daemon: Mutex::new(DaemonView::Starting),
            saved_layout: Mutex::new(layout.clone()),
            layout: Mutex::new(layout),
            loaded: AtomicBool::new(false),
            bridges: Mutex::new(HashMap::new()),
            chats: Mutex::new(HashMap::new()),
            chat_gens: Mutex::new(HashMap::new()),
            files: FileCache::default(),
            gens: Mutex::new(HashMap::new()),
            attach_gen: AtomicU64::new(0),
            last_model: Mutex::new(None),
            poke: (Mutex::new(false), Condvar::new()),
            app: Mutex::new(None),
        })
    }

    fn client(&self) -> Result<Arc<Client>, String> {
        self.client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "still starting…".to_string())
    }

    /// The agents' environment, waiting (a few seconds at most) for the login shell.
    fn agent_env(&self) -> BTreeMap<String, String> {
        let mut env = lock(&self.env);
        let deadline = Instant::now() + Duration::from_secs(10);
        while env.is_none() && Instant::now() < deadline {
            env = self
                .env_ready
                .wait_timeout(env, Duration::from_millis(200))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        env.clone().unwrap_or_else(fallback_env)
    }

    /// The app's window is in front and has the keyboard.
    fn window_focused(&self) -> bool {
        let app = lock(&self.app).clone();
        app.and_then(|a| a.get_webview_window("main"))
            .and_then(|w| Some(w.is_focused().ok()? && w.is_visible().ok()?))
            .unwrap_or(false)
    }

    /// The sessions shown in the app's panes (terminals and chats).
    fn viewed(&self) -> Vec<String> {
        let mut ids: Vec<String> = lock(&self.bridges).keys().cloned().collect();
        ids.extend(lock(&self.chats).values().map(|(id, _)| id.clone()));
        ids
    }

    pub fn model(&self) -> Model {
        let sessions = lock(&self.sessions).clone();
        let todos = lock(&self.todos).clone();
        let mut list = lock(&self.list);
        let mut layout = lock(&self.layout);
        let loaded = self.loaded.load(Ordering::SeqCst);
        let exists = |id: &str| sessions.iter().any(|s| s.id == id);
        if loaded {
            layout.sync(exists, &mut list.selected);
        }
        let view = list.view_with(&sessions, &todos, now_secs());
        if loaded {
            layout.sync(exists, &mut list.selected);
        }
        let board = board_view(&todos, &sessions, &list.board_filter);
        let mcp = lock(&self.mcp);
        let panes = if loaded {
            panes::view(&layout, &list, &sessions, mcp.as_ref())
        } else {
            PanesView::default()
        };
        let catch_up = lock(&self.panel)
            .as_ref()
            .map(|p| panel_view(p, &sessions, &lock(&self.summaries), now_secs()));
        let reviews = crate::reviews::view(
            lock(&self.reviews).as_ref(),
            lock(&self.review_sel).as_deref(),
            now_secs(),
        );
        Model {
            panes,
            list: view,
            board,
            daemon: lock(&self.daemon).clone(),
            filter: list.filter.clone(),
            catch_up,
            reviews,
        }
    }

    /// Change the panes; the focused one becomes the selected session.
    fn change_layout<T>(&self, f: impl FnOnce(&mut Layout, &mut ListState) -> T) -> T {
        let out = {
            let mut list = lock(&self.list);
            let mut layout = lock(&self.layout);
            let out = f(&mut layout, &mut list);
            if let Some(id) = layout.focused_id() {
                list.selected = Some(id.to_string());
            }
            out
        };
        self.publish();
        out
    }

    /// Remember the panes in `app.json` when they changed.
    fn save_layout(&self) {
        if !self.loaded.load(Ordering::SeqCst) {
            return;
        }
        let layout = lock(&self.layout).clone();
        let mut saved = lock(&self.saved_layout);
        if *saved == layout {
            return;
        }
        let mut ui = UiState::load(&self.paths.home);
        ui.layout = layout.clone();
        match ui.save(&self.paths.home) {
            Ok(()) => *saved = layout,
            Err(e) => tracing::warn!("saving the panes failed: {e:#}"),
        }
    }

    /// Send the model to the page if it changed; keep the Dock badge up to date.
    pub fn publish(&self) {
        let model = self.model();
        self.save_layout();
        {
            let mut last = lock(&self.last_model);
            if last.as_ref() == Some(&model) {
                return;
            }
            let badge_changed = last.as_ref().map(|m| m.list.waiting) != Some(model.list.waiting);
            *last = Some(model.clone());
            drop(last);
            let Some(app) = lock(&self.app).clone() else {
                return;
            };
            if badge_changed {
                set_badge(&app, model.list.waiting);
            }
            let _ = app.emit("model", &model);
        }
    }

    fn set_summaries(&self, summaries: Vec<SessionSummary>) {
        let mut map = lock(&self.summaries);
        for s in summaries {
            map.insert(s.session.clone(), s);
        }
    }

    /// Open the summary panel on `panel` and (re)write the summaries that need it.
    fn summarize(&self, panel: Panel) -> Result<(), String> {
        let ids = panel.ids.clone();
        *lock(&self.panel) = Some(panel);
        self.publish();
        let summaries = self
            .client()?
            .summarize(&ids, true, self.agent_env())
            .map_err(err)?;
        self.set_summaries(summaries);
        self.publish();
        Ok(())
    }

    /// Fetch the session list now (after a change made from the app).
    fn refresh(&self) {
        if let Ok(client) = self.client() {
            self.poll_once(&client, false);
            self.fetch_projects(&client);
        }
        self.publish();
    }

    /// The projects' checkouts and the past chats.
    fn fetch_projects(&self, client: &Client) {
        let sessions = lock(&self.sessions).clone();
        let roots = lock(&self.list).roots(&sessions);
        match client.projects(roots) {
            Ok((projects, past)) => lock(&self.list).set_projects(projects, past),
            Err(e) => tracing::debug!("fetching the projects: {e:#}"),
        }
    }

    fn poke(&self) {
        let (m, cv) = &self.poke;
        *lock(m) = true;
        cv.notify_all();
    }

    fn poll_once(&self, client: &Client, with_mcp: bool) {
        if let Ok(t) = client.todos() {
            *lock(&self.todos) = t;
        }
        let open = lock(&self.panel).as_ref().map(|p| p.ids.clone());
        if let Some(ids) = open {
            if let Ok(s) = client.summarize(&ids, false, BTreeMap::new()) {
                self.set_summaries(s);
            }
        }
        match client.sessions() {
            Ok(s) => {
                *lock(&self.sessions) = s;
                self.loaded.store(true, Ordering::SeqCst);
                *lock(&self.daemon) = DaemonView::Running;
                if with_mcp {
                    if let Ok(r) = client.mcp(Vec::new(), false) {
                        *lock(&self.mcp) = Some(r);
                    }
                }
            }
            Err(e) => {
                *lock(&self.daemon) = DaemonView::Down {
                    message: format!("{e:#}"),
                };
            }
        }
    }

    /// The PR reviews, now (`refresh`: have the daemon ask GitHub again).
    fn fetch_reviews(&self, client: &Client, refresh: bool) -> Result<(), String> {
        let report = client.reviews(refresh, self.agent_env()).map_err(err)?;
        *lock(&self.reviews) = Some(report);
        Ok(())
    }

    /// Follow the daemon: the session and to-do lists every 300 ms, MCP every 2 s, PR
    /// reviews every 2 s while their tab is open (else every 15 s, for the badge).
    fn poller(self: Arc<Self>) {
        let mut last_mcp: Option<Instant> = None;
        let mut last_reviews: Option<Instant> = None;
        let mut last_projects: Option<Instant> = None;
        loop {
            if let Ok(client) = self.client() {
                let due = last_mcp.is_none_or(|t| t.elapsed() >= MCP_POLL);
                self.poll_once(&client, due);
                if due {
                    last_mcp = Some(Instant::now());
                }
                if last_projects.is_none_or(|t| t.elapsed() >= PROJECTS_POLL)
                    && self.loaded.load(Ordering::SeqCst)
                {
                    self.fetch_projects(&client);
                    last_projects = Some(Instant::now());
                }
                let every = if self.reviews_open.load(Ordering::SeqCst) {
                    REVIEWS_POLL
                } else {
                    REVIEWS_POLL_IDLE
                };
                if last_reviews.is_none_or(|t| t.elapsed() >= every) {
                    if let Err(e) = self.fetch_reviews(&client, false) {
                        tracing::debug!("fetching reviews: {e}");
                    }
                    last_reviews = Some(Instant::now());
                }
            }
            self.publish();
            let (m, cv) = &self.poke;
            let mut poked = lock(m);
            if !*poked {
                poked = cv
                    .wait_timeout(poked, POLL)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            *poked = false;
        }
    }

    /// Follow the daemon's events and show notifications for them.
    fn watcher(self: Arc<Self>, notifier: Notifier) {
        loop {
            if let Ok(client) = self.client() {
                if let Ok(mut watch) = client.watch(true) {
                    while let Ok(ev) = watch.next_event() {
                        let ctx = notify::Context {
                            viewed: self.viewed(),
                            focused: self.window_focused(),
                            enabled: Settings::load_or_default(&self.paths.config_file())
                                .notifications
                                .os,
                        };
                        if let Some(note) = notify::decide(&ev, &ctx) {
                            notifier.show(&note);
                        }
                        self.poke();
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Ask the login shell for the environment, find `harness`, start the daemon if
    /// needed, then start following it.
    fn startup(self: Arc<Self>, app_exe: Option<PathBuf>) {
        let app_env = client_env();
        let login = match login_shell_env(&user_shell(), Duration::from_secs(8)) {
            Ok(env) => env,
            Err(e) => {
                tracing::warn!("asking the login shell for its environment failed: {e:#}");
                fallback_env()
            }
        };
        let env = agent_env(login, &app_env, mac_locale().as_deref());
        *lock(&self.env) = Some(env.clone());
        self.env_ready.notify_all();

        let mut client = Client::new(self.paths.clone());
        match crate::locate::harness_exe(app_exe.as_deref(), env.get("PATH").map(String::as_str)) {
            Some(exe) => {
                tracing::info!(exe = %exe.display(), "harness program");
                client = client
                    .with_daemon_exe(exe)
                    .with_daemon_env_only(env.into_iter().collect());
            }
            None => tracing::warn!("no `harness` program found; can't start the daemon"),
        }
        let client = Arc::new(client);
        if let Err(e) = client.connect_or_start() {
            *lock(&self.daemon) = DaemonView::Down {
                message: format!("{e:#}"),
            };
        }
        *self.client.write().unwrap_or_else(|e| e.into_inner()) = Some(client);
        self.publish();
    }

    /// The attach stream ended by itself (session exited or killed, daemon gone).
    fn attach_ended(&self, id: &str, gen: u64) {
        if lock(&self.gens).get(id) != Some(&gen) {
            return;
        }
        lock(&self.bridges).remove(id);
        if let Some(app) = lock(&self.app).clone() {
            let _ = app.emit("attach-ended", id);
        }
        self.poke();
    }

    /// The chat link of `view` ended by itself (the daemon went away): the page opens it
    /// again.
    fn chat_ended(&self, view: &str, gen: u64) {
        if lock(&self.chat_gens).get(view) != Some(&gen) {
            return;
        }
        lock(&self.chats).remove(view);
        if let Some(app) = lock(&self.app).clone() {
            let _ = app.emit("chat-ended", view);
        }
        self.poke();
    }

    fn next_chat_gen(&self, view: &str) -> u64 {
        let gen = self.attach_gen.fetch_add(1, Ordering::SeqCst) + 1;
        lock(&self.chat_gens).insert(view.to_string(), gen);
        gen
    }

    /// A new attach (or detach) of session `id`: what overtakes any older one.
    fn next_gen(&self, id: &str) -> u64 {
        let gen = self.attach_gen.fetch_add(1, Ordering::SeqCst) + 1;
        lock(&self.gens).insert(id.to_string(), gen);
        gen
    }

    /// ⌘W in the sessions page: close the focused pane (false: it's the only one).
    pub fn close_focused_pane(&self) -> bool {
        self.change_layout(|layout, _| match layout.focused_id().map(String::from) {
            Some(id) => layout.close(&id),
            None => false,
        })
    }

    /// Show the window on a session (a notification was clicked), or on the Reviews tab
    /// (the "PRs reviewed" notification).
    fn reveal(&self, id: &str) {
        if id == notify::REVIEWS_TARGET {
            if let Some(app) = lock(&self.app).clone() {
                show_window(&app);
                let _ = app.emit("show-reviews", ());
            }
            return;
        }
        lock(&self.list).selected = Some(id.to_string());
        self.publish();
        if let Some(app) = lock(&self.app).clone() {
            show_window(&app);
            let _ = app.emit("reveal", id);
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The Dock icon's badge: how many sessions are waiting for you (none when 0).
fn set_badge(app: &AppHandle, waiting: usize) {
    let label = (waiting > 0).then(|| waiting.to_string());
    #[cfg(target_os = "macos")]
    {
        let res = app.run_on_main_thread(move || {
            use objc2_foundation::NSString;
            let Some(mtm) = objc2::MainThreadMarker::new() else {
                return;
            };
            let tile = objc2_app_kit::NSApplication::sharedApplication(mtm).dockTile();
            tile.setBadgeLabel(label.as_deref().map(NSString::from_str).as_deref());
            let shown = tile.badgeLabel().map(|l| l.to_string());
            tracing::info!(badge = ?shown, "dock badge");
        });
        if let Err(e) = res {
            tracing::debug!("badge: {e}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, label);
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let was_hidden = !w.is_visible().unwrap_or(true);
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        if was_hidden {
            let _ = app.emit("window-shown", ());
        }
    }
}

/// `~/x` → `/Users/me/x`.
fn expand_tilde(p: &str) -> PathBuf {
    match (p.strip_prefix("~"), dirs::home_dir()) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(p),
    }
}

/// Run blocking daemon calls off the main thread.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

type St<'a> = State<'a, Arc<Shared>>;

// ---------------------------------------------------------------------------------------
// Commands

#[tauri::command]
fn model(state: St<'_>) -> Model {
    let m = state.model();
    *lock(&state.last_model) = Some(m.clone());
    m
}

#[tauri::command]
fn select(state: St<'_>, id: String) {
    lock(&state.list).select(&id);
    state.publish();
}

/// The multi-selection: `toggle` (⌘-click), `range` (Shift-click), `all` (⌘A: the
/// selected session's project), `clear`.
#[tauri::command]
fn mark(state: St<'_>, id: Option<String>, mode: String) {
    let sessions = lock(&state.sessions).clone();
    {
        let mut list = lock(&state.list);
        match (mode.as_str(), id) {
            ("toggle", Some(id)) => list.mark_toggle(&id),
            ("range", Some(id)) => list.mark_range(&sessions, &id),
            ("all", _) => list.mark_all(&sessions),
            _ => list.marked.clear(),
        }
    }
    state.publish();
}

/// What killing session `id` would kill (the multi-selection, if it's in it).
#[tauri::command]
fn kill_list(state: St<'_>, id: String) -> Option<crate::model::KillList> {
    let sessions = lock(&state.sessions).clone();
    let list = lock(&state.list).kill_list(&sessions, &id);
    list
}

/// What "Clean up" proposes for the project at `root`.
#[tauri::command]
fn cleanup_list(state: St<'_>, root: String) -> crate::model::KillList {
    let sessions = lock(&state.sessions).clone();
    let list = lock(&state.list).cleanup_list(&sessions, Path::new(&root));
    list
}

/// Kill several sessions. Returns what went wrong (`name: why`), if anything; the others
/// are gone.
#[tauri::command]
async fn kill_many(
    state: St<'_>,
    ids: Vec<String>,
    delete_worktrees: bool,
) -> Result<Vec<String>, String> {
    let shared = state.inner().clone();
    blocking(move || {
        let names: HashMap<String, String> = lock(&shared.sessions)
            .iter()
            .map(|s| (s.id.clone(), s.name.clone()))
            .collect();
        let failed = shared.client()?.kill_many(&ids, delete_worktrees);
        lock(&shared.list).marked.clear();
        shared.refresh();
        Ok(failed
            .into_iter()
            .map(|(id, why)| format!("{}: {why}", names.get(&id).unwrap_or(&id)))
            .collect())
    })
    .await
}

/// The multi-selection's sessions (`live`) and / or past chats (`past`), to close.
#[tauri::command]
fn marked_list(state: St<'_>, live: bool, past: bool) -> crate::model::KillList {
    let sessions = lock(&state.sessions).clone();
    let list = lock(&state.list).marked_list(&sessions, live, past);
    list
}

/// What "Close all / idle and finished / Delete past chats here…" on a project or a
/// checkout (`path`) would remove.
#[tauri::command]
fn here_list(state: St<'_>, path: String, what: crate::model::Here) -> crate::model::KillList {
    let sessions = lock(&state.sessions).clone();
    let list = lock(&state.list).here_list(&sessions, Path::new(&path), what);
    list
}

/// Close sessions `ids` (agents are kept as past chats) and delete past chats `past` for
/// good. Returns what went wrong (`name: why`), if anything; the rest is done.
#[tauri::command]
async fn close_many(
    state: St<'_>,
    ids: Vec<String>,
    past: Vec<String>,
    delete_worktrees: bool,
) -> Result<Vec<String>, String> {
    let shared = state.inner().clone();
    blocking(move || {
        let names: HashMap<String, String> = lock(&shared.sessions)
            .iter()
            .map(|s| (s.id.clone(), s.name.clone()))
            .collect();
        let client = shared.client()?;
        let mut failed: Vec<String> = client
            .kill_many(&ids, delete_worktrees)
            .into_iter()
            .map(|(id, why)| format!("{}: {why}", names.get(&id).unwrap_or(&id)))
            .collect();
        if !past.is_empty() {
            if let Err(e) = client.forget_chats(past) {
                failed.push(format!("deleting the past chats: {e:#}"));
            }
        }
        lock(&shared.list).marked.clear();
        shared.refresh();
        Ok(failed)
    })
    .await
}

/// "Delete worktree…": remove the git worktree at `path` (its sessions are closed and kept
/// as past chats; its branch is kept). `force`: even with uncommitted changes.
#[tauri::command]
async fn delete_worktree(state: St<'_>, path: String, force: bool) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let result = shared
            .client()?
            .delete_checkout(Path::new(&path), force)
            .map_err(err);
        shared.refresh();
        result
    })
    .await
}

/// The settings popover: new Claude sessions open as a chat (or in the terminal view).
#[tauri::command]
fn set_chat_default(state: St<'_>, on: bool) -> Result<(), String> {
    crate::settings::set_chat(&state.paths.config_file(), on).map_err(err)
}

/// Remember whether the sidebar is folded to its icons.
#[tauri::command]
fn set_sidebar_collapsed(state: St<'_>, collapsed: bool) -> Result<(), String> {
    let _writing = lock(&state.saved_layout); // one writer of app.json at a time
    let mut ui = UiState::load(&state.paths.home);
    ui.sidebar_collapsed = collapsed;
    ui.save(&state.paths.home).map_err(err)
}

/// Right-click on a project (`project`: `path` is its root) or a checkout in the list.
#[tauri::command]
fn place_menu(
    app: AppHandle,
    window: tauri::Window,
    state: St<'_>,
    path: String,
    project: bool,
) -> Result<(), String> {
    use crate::model::Here;
    let sessions = lock(&state.sessions).clone();
    let (all, idle, past, worktree) = {
        let mut list = lock(&state.list);
        let p = Path::new(&path);
        let all = list.here_list(&sessions, p, Here::All).items.len();
        let idle = list.here_list(&sessions, p, Here::Idle).items.len();
        let past = list.here_list(&sessions, p, Here::Past).past.len();
        let worktree = !project
            && list
                .checkouts
                .values()
                .flatten()
                .any(|c| !c.main && c.path == p);
        (all, idle, past, worktree)
    };
    let item = |action: &str, label: String, enabled: bool| {
        MenuItemBuilder::with_id(format!("ctx|{action}|{path}"), label)
            .enabled(enabled)
            .build(&app)
            .map_err(|e| e.to_string())
    };
    let count = |n: usize| {
        if n > 0 {
            format!(" ({n})")
        } else {
            String::new()
        }
    };
    let mut menu = MenuBuilder::new(&app);
    if !project {
        menu = menu
            .item(&item("new_chat_here", "New Chat Here".into(), true)?)
            .separator();
    }
    menu = menu
        .item(&item(
            "close_here_all",
            format!("Close All Sessions Here…{}", count(all)),
            all > 0,
        )?)
        .item(&item(
            "close_here_idle",
            format!("Close Idle and Finished Here…{}", count(idle)),
            idle > 0,
        )?)
        .item(&item(
            "forget_here",
            format!("Delete Past Chats Here…{}", count(past)),
            past > 0,
        )?);
    if worktree {
        menu = menu
            .separator()
            .item(&item("delete_worktree", "Delete Worktree…".into(), true)?);
    }
    let menu = menu.build().map_err(|e| e.to_string())?;
    menu.popup(window).map_err(|e| e.to_string())
}

/// Right-click on a past chat: delete it (or, if it's in a multi-selection, the
/// selection's menu).
#[tauri::command]
fn past_menu(
    app: AppHandle,
    window: tauri::Window,
    state: St<'_>,
    id: String,
) -> Result<(), String> {
    let in_selection = {
        let list = lock(&state.list);
        list.marked.len() > 1 && list.marked.contains(&id)
    };
    if in_selection {
        return selection_menu(&app, window, &state, &id);
    }
    let menu = MenuBuilder::new(&app)
        .item(
            &MenuItemBuilder::with_id(format!("ctx|kill|{id}"), "Delete Past Chat…")
                .build(&app)
                .map_err(|e| e.to_string())?,
        )
        .build()
        .map_err(|e| e.to_string())?;
    menu.popup(window).map_err(|e| e.to_string())
}

/// The menu of a multi-selection: side by side (sessions only), close its sessions,
/// delete its past chats.
fn selection_menu(
    app: &AppHandle,
    window: tauri::Window,
    state: &St<'_>,
    id: &str,
) -> Result<(), String> {
    let sessions = lock(&state.sessions).clone();
    let (live, past) = {
        let list = lock(&state.list);
        let live = list
            .marked
            .iter()
            .filter(|m| sessions.iter().any(|s| &s.id == *m))
            .count();
        (live, list.marked.len() - live)
    };
    let item = |action: &str, label: String| {
        MenuItemBuilder::with_id(format!("ctx|{action}|{id}"), label)
            .build(app)
            .map_err(|e| e.to_string())
    };
    let mut menu = MenuBuilder::new(app);
    if live > 1 && live <= MAX_PANES && past == 0 {
        menu = menu
            .item(&item("side_by_side", format!("Open {live} Side by Side"))?)
            .separator();
    }
    if live > 0 {
        let what = if live == 1 {
            "1 Session".to_string()
        } else {
            format!("{live} Sessions")
        };
        menu = menu.item(&item("close_marked", format!("Close {what}…"))?);
    }
    if past > 0 {
        let what = if past == 1 {
            "1 Past Chat".to_string()
        } else {
            format!("{past} Past Chats")
        };
        menu = menu.item(&item("forget_marked", format!("Delete {what}…"))?);
    }
    let menu = menu.build().map_err(|e| e.to_string())?;
    menu.popup(window).map_err(|e| e.to_string())
}

/// ⌘↓ / ⌘↑.
#[tauri::command]
fn step(state: St<'_>, delta: i32) {
    let sessions = lock(&state.sessions).clone();
    lock(&state.list).step(&sessions, delta as isize);
    state.publish();
}

/// ⌘1–⌘9.
#[tauri::command]
fn nth(state: St<'_>, n: usize) {
    let sessions = lock(&state.sessions).clone();
    lock(&state.list).nth(&sessions, n);
    state.publish();
}

#[tauri::command]
fn set_filter(state: St<'_>, text: String) {
    lock(&state.list).filter = text;
    state.publish();
}

/// Which cards the Board tab shows: all, one project's, or those without a project.
#[tauri::command]
fn board_filter(state: St<'_>, filter: BoardFilter) {
    lock(&state.list).board_filter = filter;
    state.publish();
}

/// Change the board (add, edit, tag, move, done, delete, clear done). Returns the card
/// added or changed.
#[tauri::command]
async fn todo_op(state: St<'_>, op: TodoOp) -> Result<Option<Todo>, String> {
    let shared = state.inner().clone();
    blocking(move || {
        let res = shared.client()?.todo(op).map_err(err);
        shared.refresh();
        res
    })
    .await
}

#[tauri::command]
fn toggle_project(state: St<'_>, root: String) {
    lock(&state.list).toggle_project(Path::new(&root));
    state.publish();
}

/// Show session `id` in the terminal view: attach at the view's size (resuming it if it
/// isn't running). Its scrollback, screen and then live output arrive on `output`.
#[tauri::command]
async fn attach(
    state: St<'_>,
    id: String,
    cols: u16,
    rows: u16,
    output: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    let shared = state.inner().clone();
    let gen = shared.next_gen(&id);
    lock(&shared.bridges).remove(&id); // let go of an older stream of it now
    blocking(move || {
        let client = shared.client()?;
        let env = shared.agent_env();
        let ended = Arc::clone(&shared);
        let ended_id = id.clone();
        let (bridge, _) = Bridge::open(
            &client,
            &id,
            (cols.max(2), rows.max(1)),
            env,
            move |bytes| {
                let _ = output.send(InvokeResponseBody::Raw(bytes));
            },
            move || ended.attach_ended(&ended_id, gen),
        )
        .map_err(err)?;
        if lock(&shared.gens).get(&id) != Some(&gen) {
            return Err("superseded".into()); // the pane moved on meanwhile
        }
        lock(&shared.bridges).insert(id, bridge);
        shared.poke();
        Ok(())
    })
    .await
}

/// Let go of session `id`'s stream (its pane shows another session, or closed).
#[tauri::command]
fn detach(state: St<'_>, id: String) {
    state.next_gen(&id);
    lock(&state.bridges).remove(&id);
    state.poke();
}

/// Keys typed in a pane (raw bytes; header `x-session` = the session they're meant for).
#[tauri::command]
fn input(state: St<'_>, request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err("expected raw bytes".into());
    };
    let target = request
        .headers()
        .get("x-session")
        .and_then(|v| v.to_str().ok());
    if let Some(t) = target {
        if let Some(b) = lock(&state.bridges).get(t) {
            b.write(bytes.clone());
        }
    }
    Ok(())
}

#[tauri::command]
async fn resize(state: St<'_>, id: String, cols: u16, rows: u16) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        shared
            .client()?
            .resize(&id, cols.max(2), rows.max(1))
            .map_err(err)
    })
    .await
}

/// The saved screen of a session that isn't running.
#[tauri::command]
async fn screen(state: St<'_>, id: String) -> Result<ScreenSnapshot, String> {
    let shared = state.inner().clone();
    blocking(move || shared.client()?.screen(&id, 0).map_err(err)).await
}

#[tauri::command]
async fn tools(state: St<'_>) -> Result<Vec<String>, String> {
    let shared = state.inner().clone();
    blocking(move || shared.client()?.tools().map_err(err)).await
}

#[derive(Debug, Deserialize)]
pub struct CreateSpec {
    pub tool: String,
    /// Empty: the folder's name, then an auto-title from the first prompt.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    pub folder: String,
    #[serde(default)]
    pub worktree: bool,
    pub cols: u16,
    pub rows: u16,
    /// Started from this to-do.
    #[serde(default)]
    pub todo: Option<i64>,
    /// Run it as a chat (M13).
    #[serde(default)]
    pub chat: bool,
    /// The worktree's branch (new, or an existing one to check out); `None`: made up.
    #[serde(default)]
    pub branch: Option<String>,
}

/// The `Request::New` for a session started from the app.
pub fn new_request(spec: CreateSpec, env: BTreeMap<String, String>) -> Request {
    let clean = |o: Option<String>| o.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let terminal = spec.tool == TERMINAL_TOOL;
    Request::New {
        tool: spec.tool,
        args: Vec::new(),
        cwd: expand_tilde(spec.folder.trim()),
        name: clean(spec.name),
        model: if terminal { None } else { clean(spec.model) },
        prompt: if terminal { None } else { clean(spec.prompt) },
        env,
        cols: spec.cols.max(2),
        rows: spec.rows.max(1),
        worktree: spec.worktree,
        branch: if spec.worktree {
            clean(spec.branch)
        } else {
            None
        },
        todo: spec.todo,
        chat: spec.chat && !terminal,
    }
}

/// Start a session and select it. Returns its id.
#[tauri::command]
async fn create(state: St<'_>, spec: CreateSpec) -> Result<String, String> {
    let shared = state.inner().clone();
    blocking(move || {
        let client = shared.client()?;
        let req = new_request(spec, shared.agent_env());
        let s = client.create(&req).map_err(err)?;
        lock(&shared.list).selected = Some(s.id.clone());
        shared.refresh();
        Ok(s.id)
    })
    .await
}

/// ⌘T: a terminal in the current project's folder.
#[tauri::command]
async fn new_terminal(state: St<'_>, cols: u16, rows: u16) -> Result<String, String> {
    // Terminals belong to no project: they start in the home folder.
    let folder = state.model().list.home;
    create(
        state,
        CreateSpec {
            tool: TERMINAL_TOOL.into(),
            name: None,
            model: None,
            prompt: None,
            folder,
            worktree: false,
            cols,
            rows,
            todo: None,
            chat: false,
            branch: None,
        },
    )
    .await
}

#[tauri::command]
async fn rename(state: St<'_>, id: String, name: String) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        shared.client()?.rename(&id, &name).map_err(err)?;
        shared.refresh();
        Ok(())
    })
    .await
}

#[tauri::command]
async fn kill(state: St<'_>, id: String, delete_worktree: bool) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let res = shared.client()?.kill(&id, delete_worktree).map_err(err);
        shared.refresh();
        res
    })
    .await
}

#[tauri::command]
async fn mcp_page(state: St<'_>, refresh: bool) -> Result<crate::mcp_page::McpPage, String> {
    let shared = state.inner().clone();
    blocking(move || {
        let report = shared.client()?.mcp(Vec::new(), refresh).map_err(err)?;
        *lock(&shared.mcp) = Some(report.clone());
        let sessions = lock(&shared.sessions).clone();
        let home = lock(&shared.list).home.clone();
        Ok(crate::mcp_page::page(&report, &sessions, &home, now_secs()))
    })
    .await
}

/// The native folder picker.
#[tauri::command]
async fn pick_folder(app: AppHandle, start: String) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_directory(expand_tilde(&start))
            .blocking_pick_folder();
        Ok(picked
            .and_then(|p| p.into_path().ok())
            .map(|p| p.display().to_string()))
    })
    .await
}

/// Right-click on a session: a native menu.
#[tauri::command]
fn session_menu(
    app: AppHandle,
    window: tauri::Window,
    state: St<'_>,
    id: String,
) -> Result<(), String> {
    let s = lock(&state.sessions).iter().find(|s| s.id == id).cloned();
    let Some(s) = s else { return Ok(()) };
    let many = {
        let list = lock(&state.list);
        if list.marked.len() > 1 && list.marked.contains(&id) {
            list.marked.len()
        } else {
            0
        }
    };
    let (in_pane, panes, full) = {
        let layout = lock(&state.layout);
        (layout.contains(&id), layout.len(), layout.is_full())
    };
    let item = |action: &str, label: &str| {
        MenuItemBuilder::with_id(format!("ctx|{action}|{id}"), label)
            .build(&app)
            .map_err(|e| e.to_string())
    };
    let mut menu = MenuBuilder::new(&app);
    if many > 0 {
        return selection_menu(&app, window, &state, &id);
    }
    if !in_pane {
        let beside = MenuItemBuilder::with_id(format!("ctx|beside|{id}"), "Open Beside")
            .enabled(!full)
            .build(&app)
            .map_err(|e| e.to_string())?;
        menu = menu.item(&beside).separator();
    } else if panes > 1 {
        menu = menu.item(&item("close_pane", "Close Pane")?).separator();
    }
    if !s.is_running() && !s.chat {
        menu = menu.item(&item(
            "resume",
            if s.is_terminal() { "Restart" } else { "Resume" },
        )?);
    }
    let menu = menu
        .item(&item("rename", "Rename…")?)
        .item(&item(
            "kill",
            if s.is_terminal() && !s.is_running() {
                "Remove"
            } else {
                "Kill…"
            },
        )?)
        .build()
        .map_err(|e| e.to_string())?;
    menu.popup(window).map_err(|e| e.to_string())
}

/// "Summarize" above the list: every session shown in the selected session's project.
#[tauri::command]
async fn summarize_project(state: St<'_>) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let sessions = lock(&shared.sessions).clone();
        let (root, filter) = {
            let mut list = lock(&shared.list);
            let root = list
                .selected
                .clone()
                .and_then(|id| sessions.iter().find(|s| s.id == id).map(|s| s.cwd.clone()))
                .map(|cwd| list.root_of(&cwd));
            (root, list.filter.clone())
        };
        let panel = root
            .and_then(|r| Panel::project(&sessions, &r, &filter))
            .ok_or_else(|| "There are no sessions to summarize.".to_string())?;
        shared.summarize(panel)
    })
    .await
}

/// "Summarize" in a session's header: just that one.
#[tauri::command]
async fn summarize_session(state: St<'_>, id: String) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let s = lock(&shared.sessions).iter().find(|s| s.id == id).cloned();
        let s = s.ok_or_else(|| "That session is gone.".to_string())?;
        shared.summarize(Panel::session(&s))
    })
    .await
}

/// "Summarize again" in the panel: redo the ones that changed.
#[tauri::command]
async fn summarize_again(state: St<'_>) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let panel = lock(&shared.panel).clone();
        match panel {
            Some(p) => shared.summarize(p),
            None => Ok(()),
        }
    })
    .await
}

#[tauri::command]
fn close_catch_up(state: St<'_>) {
    *lock(&state.panel) = None;
    state.publish();
}

// ---------------------------------------------------------------------------------------
// Chats (M13)

/// Follow chat `id` in `view` (a name the page gives each place that shows a chat):
/// everything so far, then every change, as patches on `output`. A past chat gets one
/// patch (it isn't followed until something is typed into it).
#[tauri::command]
async fn chat_open(
    state: St<'_>,
    id: String,
    view: String,
    output: Channel<ChatPatch>,
) -> Result<(), String> {
    let shared = state.inner().clone();
    let gen = shared.next_chat_gen(&view);
    lock(&shared.chats).remove(&view);
    blocking(move || {
        let client = shared.client()?;
        let ended = Arc::clone(&shared);
        let ended_view = view.clone();
        let bridge = ChatBridge::open(
            &client,
            &id,
            move |patch| {
                let _ = output.send(patch);
            },
            move || ended.chat_ended(&ended_view, gen),
        )
        .map_err(err)?;
        if lock(&shared.chat_gens).get(&view) != Some(&gen) {
            return Err("superseded".into());
        }
        if let Some(b) = bridge {
            lock(&shared.chats).insert(view, (id, b));
        }
        shared.poke();
        Ok(())
    })
    .await
}

/// Stop following the chat in `view` (it shows something else, or closed).
#[tauri::command]
fn chat_close(state: St<'_>, view: String) {
    state.next_chat_gen(&view);
    lock(&state.chats).remove(&view);
    state.poke();
}

/// Send a message (a past chat, or one that isn't running, is continued first).
#[tauri::command]
async fn chat_send(
    state: St<'_>,
    id: String,
    text: String,
    images: Vec<ChatImage>,
) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let res = shared
            .client()?
            .chat_send(&id, &text, images, shared.agent_env())
            .map_err(err);
        shared.refresh();
        res
    })
    .await
}

/// Answer a question card.
#[tauri::command]
async fn chat_answer(
    state: St<'_>,
    id: String,
    ask: String,
    answer: ChatAnswer,
) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || shared.client()?.chat_answer(&id, &ask, answer).map_err(err)).await
}

/// Stop: the current step ends; the messages that were waiting come back (for the box).
#[tauri::command]
async fn chat_stop(state: St<'_>, id: String) -> Result<Vec<String>, String> {
    let shared = state.inner().clone();
    blocking(move || shared.client()?.chat_stop(&id).map_err(err)).await
}

/// × on a queued message: it comes back (for the box).
#[tauri::command]
async fn chat_unqueue(state: St<'_>, id: String, n: u64) -> Result<Vec<String>, String> {
    let shared = state.inner().clone();
    blocking(move || shared.client()?.chat_unqueue(&id, n).map_err(err)).await
}

/// The model or permission mode picked under the box.
#[tauri::command]
async fn chat_set(
    state: St<'_>,
    id: String,
    model: Option<String>,
    mode: Option<String>,
) -> Result<(), String> {
    let shared = state.inner().clone();
    let config = state.paths.config_file();
    blocking(move || {
        shared
            .client()?
            .chat_set(&id, model, mode.clone())
            .map_err(err)?;
        // New chats start in the mode picked last (it's what the user works in).
        if let Some(m) = mode {
            if let Err(e) = crate::settings::set_chat_mode(&config, &m) {
                tracing::warn!("remembering the chat mode failed: {e:#}");
            }
        }
        Ok(())
    })
    .await
}

/// `@` in the box: the files of `cwd` that match `query`, best first.
#[tauri::command]
async fn chat_files(state: St<'_>, cwd: String, query: String) -> Result<Vec<String>, String> {
    let shared = state.inner().clone();
    blocking(move || {
        let files = shared.files.get(Path::new(&cwd));
        Ok(crate::files::find(&files, &query, 30))
    })
    .await
}

/// "Open as terminal" (`chat` false) / "Open as chat" (`chat` true): the same conversation
/// continued in the other view.
#[tauri::command]
async fn switch_view(
    state: St<'_>,
    id: String,
    chat: bool,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let res = shared
            .client()?
            .switch_view(&id, chat, shared.agent_env(), (cols.max(2), rows.max(1)))
            .map(|_| ())
            .map_err(err);
        shared.refresh();
        res
    })
    .await
}

/// Show past chat `id` (read-only until something is typed into it).
#[tauri::command]
fn open_past(state: St<'_>, id: String) {
    lock(&state.list).open_past(&id);
    state.publish();
}

/// Leave the past chat that's shown (back to the panes).
#[tauri::command]
fn close_past(state: St<'_>) {
    lock(&state.list).past_open = None;
    state.publish();
}

/// Continue a past session that ran in its terminal view, in its terminal view.
#[tauri::command]
async fn reopen(state: St<'_>, id: String, cols: u16, rows: u16) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let s = shared
            .client()?
            .reopen(&id, shared.agent_env(), (cols.max(2), rows.max(1)))
            .map_err(err)?;
        lock(&shared.list).select(&s.id);
        shared.refresh();
        Ok(())
    })
    .await
}

/// Open or close a checkout in the list.
#[tauri::command]
fn toggle_checkout(state: St<'_>, path: String) {
    let sessions = lock(&state.sessions).clone();
    lock(&state.list).toggle_checkout(&sessions, Path::new(&path));
    state.publish();
}

/// Show or hide a checkout's past chats over 30 days old.
#[tauri::command]
fn toggle_older(state: St<'_>, path: String) {
    lock(&state.list).toggle_older(Path::new(&path));
    state.publish();
}

/// "+ New chat" (in `folder`) and "+ New worktree…" (`worktree`, on `branch`). Returns its
/// id.
#[tauri::command]
async fn new_chat(
    state: St<'_>,
    folder: String,
    worktree: bool,
    branch: Option<String>,
    cols: u16,
    rows: u16,
) -> Result<String, String> {
    let shared = state.inner().clone();
    blocking(move || {
        let client = shared.client()?;
        let tools = client.tools().map_err(err)?;
        let tool = crate::model::CHAT_TOOLS
            .iter()
            .find(|t| tools.iter().any(|x| x == *t))
            .ok_or_else(|| "No tool that can chat is set up (Claude Code).".to_string())?;
        let spec = CreateSpec {
            tool: tool.to_string(),
            name: None,
            model: None,
            prompt: None,
            folder,
            worktree,
            cols,
            rows,
            todo: None,
            chat: true,
            branch,
        };
        let s = client
            .create(&new_request(spec, shared.agent_env()))
            .map_err(err)?;
        lock(&shared.list).select(&s.id);
        shared.refresh();
        Ok(s.id)
    })
    .await
}

/// The branches of the repo at `root`, most recently used first (for "+ New worktree…").
#[tauri::command]
async fn branches(root: String) -> Result<Vec<String>, String> {
    blocking(move || {
        let out = std::process::Command::new("git")
            .args([
                "for-each-ref",
                "--sort=-committerdate",
                "--format=%(refname:short)",
                "--count=200",
                "refs/heads",
            ])
            .current_dir(expand_tilde(&root))
            .output()
            .map_err(|e| e.to_string())?;
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .filter(|l| !l.is_empty())
            .collect())
    })
    .await
}

/// For the ⌘N dialog's "As a chat" box.
#[derive(Debug, Clone, Serialize)]
pub struct ChatInfo {
    /// New sessions of tools that can chat start as chats (the `chat` setting).
    pub default: bool,
    /// The tools that can.
    pub tools: Vec<&'static str>,
}

#[tauri::command]
fn chat_info(state: St<'_>) -> ChatInfo {
    ChatInfo {
        default: Settings::load_or_default(&state.paths.config_file()).chat,
        tools: crate::model::CHAT_TOOLS.to_vec(),
    }
}

// ---------------------------------------------------------------------------------------
// PR reviews (M12)

/// The Reviews tab opened (the list is fetched from GitHub again) or closed.
#[tauri::command]
async fn reviews_open(state: St<'_>, open: bool) -> Result<(), String> {
    let shared = state.inner().clone();
    shared.reviews_open.store(open, Ordering::SeqCst);
    if !open {
        return Ok(());
    }
    blocking(move || {
        let client = shared.client()?;
        let res = shared.fetch_reviews(&client, true);
        shared.publish();
        res
    })
    .await
}

/// The refresh button: ask GitHub again.
#[tauri::command]
async fn reviews_refresh(state: St<'_>) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let client = shared.client()?;
        let res = shared.fetch_reviews(&client, true);
        shared.publish();
        res
    })
    .await
}

/// Show PR `key`'s review.
#[tauri::command]
fn review_select(state: St<'_>, key: String) {
    *lock(&state.review_sel) = Some(key);
    state.publish();
}

/// ↑ / ↓ in the PR list.
#[tauri::command]
fn review_step(state: St<'_>, delta: i32) {
    let current = state.model().reviews.detail.map(|d| d.key);
    let next = crate::reviews::step(lock(&state.reviews).as_ref(), current.as_deref(), delta);
    if next.is_some() {
        *lock(&state.review_sel) = next;
    }
    state.publish();
}

/// "Review all" (`all`), or "Review" / "Review again" on the PRs `keys`.
#[tauri::command]
async fn review_start(state: St<'_>, keys: Vec<String>, all: bool) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let report = shared
            .client()?
            .review(&keys, all, shared.agent_env())
            .map_err(err)?;
        *lock(&shared.reviews) = Some(report);
        shared.publish();
        Ok(())
    })
    .await
}

/// "Choose folder…": `folder` is the local clone of `repo` (refused if it isn't).
#[tauri::command]
async fn review_folder(state: St<'_>, repo: String, folder: String) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let report = shared
            .client()?
            .review_folder(&repo, &expand_tilde(folder.trim()))
            .map_err(err)?;
        *lock(&shared.reviews) = Some(report);
        shared.publish();
        Ok(())
    })
    .await
}

/// "Discuss": the session discussing PR `key`'s review (opened if needed), selected so it
/// shows in the focused pane. Returns its id.
#[tauri::command]
async fn review_discuss(
    state: St<'_>,
    key: String,
    cols: u16,
    rows: u16,
) -> Result<String, String> {
    let shared = state.inner().clone();
    blocking(move || {
        let client = shared.client()?;
        let s = client
            .review_discuss(&key, cols.max(2), rows.max(1), shared.agent_env())
            .map_err(err)?;
        lock(&shared.list).selected = Some(s.id.clone());
        shared.refresh();
        let _ = shared.fetch_reviews(&client, false);
        shared.publish();
        Ok(s.id)
    })
    .await
}

/// What "Post…" would post for PR `key`, with the findings whose index is in `keep`.
#[tauri::command]
fn review_post_text(state: St<'_>, key: String, keep: Vec<usize>) -> Option<String> {
    crate::reviews::post_text(lock(&state.reviews).as_ref(), &key, &keep)
}

/// "Post to GitHub": `body` as one review comment on PR `key`.
#[tauri::command]
async fn review_post(state: St<'_>, key: String, body: String) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        let client = shared.client()?;
        client
            .review_post(&key, &body, shared.agent_env())
            .map_err(err)?;
        let _ = shared.fetch_reviews(&client, false);
        shared.publish();
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------------------
// Side by side

/// "Open Beside": a pane for `id` next to the focused one.
#[tauri::command]
fn open_beside(state: St<'_>, id: String) -> Result<(), String> {
    state.change_layout(|layout, _| layout.open_beside(&id))
}

/// "Open Side by Side" on the multi-selection: exactly those, in list order.
#[tauri::command]
fn open_side_by_side(state: St<'_>) {
    let sessions = lock(&state.sessions).clone();
    state.change_layout(|layout, list| {
        let mut ids: Vec<String> = list
            .order(&sessions)
            .into_iter()
            .filter(|id| list.marked.contains(id))
            .collect();
        for id in &list.marked {
            if !ids.contains(id) {
                ids.push(id.clone()); // in a folded project
            }
        }
        layout.open_together(&ids);
        list.marked.clear();
    });
}

/// A session dragged from the list onto pane number `target`.
#[tauri::command]
fn drop_on_pane(state: St<'_>, id: String, target: usize) {
    state.change_layout(|layout, list| {
        layout.drop_on(&id, target);
        list.marked.clear();
    });
}

/// × on a pane (the session keeps running).
#[tauri::command]
fn close_pane(state: St<'_>, id: String) -> bool {
    state.change_layout(|layout, _| layout.close(&id))
}

/// ⌥⌘ + arrow: the pane in that direction gets the keys.
#[tauri::command]
fn focus_pane(state: St<'_>, dir: Dir) {
    state.change_layout(|layout, _| {
        if let Some(i) = layout.neighbour(dir) {
            layout.focused = i;
        }
    });
}

/// Column widths and row heights, as shares of the whole.
#[derive(Debug, Clone, Serialize)]
pub struct Splits {
    pub cols: Vec<f64>,
    pub rows: Vec<f64>,
}

/// Dragging the line after column / row `boundary` to `at` (a share of the whole).
/// Returns the new sizes (the page applies them at once); `commit` (the mouse was let go)
/// sends the model and remembers them.
#[tauri::command]
fn set_split(state: St<'_>, axis: Axis, boundary: usize, at: f64, commit: bool) -> Splits {
    let splits = {
        let mut layout = lock(&state.layout);
        layout.set_split(axis, boundary, at);
        Splits {
            cols: layout.col_shares(),
            rows: layout.row_shares(),
        }
    };
    if commit {
        state.publish();
    }
    splits
}

/// Double-click on a line between panes: equal sizes.
#[tauri::command]
fn equal_split(state: St<'_>, axis: Axis) {
    lock(&state.layout).equal_split(axis);
    state.publish();
}

/// ⌘W with a single pane (or not on the sessions page): close the window, like other Mac
/// apps (the app keeps running in the Dock).
#[tauri::command]
fn hide_window(app: AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
        let _ = w.emit("window-hidden", ());
    }
}

/// What the app remembers between runs (the list's width).
#[tauri::command]
fn ui_state(state: St<'_>) -> UiState {
    UiState::load(&state.paths.home)
}

/// The list's width for a `window`-wide window when it's `saved` wide (or the default),
/// given what the tabs need (`min`).
#[tauri::command]
fn sidebar_width(saved: Option<f64>, min: f64, window: f64) -> f64 {
    crate::catchup::sidebar_width(saved, min, window)
}

/// Remember the list's width (`None`: back to the default).
#[tauri::command]
fn set_sidebar_width(state: St<'_>, width: Option<f64>) -> Result<(), String> {
    let _writing = lock(&state.saved_layout); // one writer of app.json at a time
    let mut ui = UiState::load(&state.paths.home);
    ui.sidebar_width = width.map(f64::round);
    ui.save(&state.paths.home).map_err(err)
}

#[tauri::command]
fn open_url(url: String) {
    if url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:") {
        let _ = std::process::Command::new("/usr/bin/open").arg(url).spawn();
    }
}

/// The daemon isn't running: start it.
#[tauri::command]
async fn start_daemon(state: St<'_>) -> Result<(), String> {
    let shared = state.inner().clone();
    blocking(move || {
        shared.client()?.connect_or_start().map_err(err)?;
        shared.refresh();
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------------------
// Menus and the app

fn menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let item = |id: &str, label: &str, accel: Option<&str>| {
        let mut b = MenuItemBuilder::with_id(id, label);
        if let Some(a) = accel {
            b = b.accelerator(a);
        }
        b.build(app)
    };
    let app_menu = SubmenuBuilder::new(app, "harness")
        .about(None)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .quit()
        .build()?;
    let file = SubmenuBuilder::new(app, "File")
        .item(&item("new_session", "New Session…", Some("CmdOrCtrl+N"))?)
        .item(&item("new_terminal", "New Terminal", Some("CmdOrCtrl+T"))?)
        .separator()
        .item(&item("rename", "Rename Session…", None)?)
        .item(&item("kill", "Kill Session…", None)?)
        .separator()
        // A pane when several are open, else the window (the page decides).
        .item(&item("close", "Close", Some("CmdOrCtrl+W"))?)
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .cut()
        .copy()
        .paste()
        // Not the stock item: the page decides (text in a box, the terminal's text, or
        // every session when the list has the focus).
        .item(&item("select_all", "Select All", Some("CmdOrCtrl+A"))?)
        .separator()
        .item(&item("filter", "Filter Sessions", Some("CmdOrCtrl+F"))?)
        .build()?;
    let view = SubmenuBuilder::new(app, "View")
        .item(&item("sessions", "Sessions", Some("CmdOrCtrl+0"))?)
        .item(&item("board", "Board", Some("CmdOrCtrl+B"))?)
        .item(&item("reviews", "PR Reviews", Some("CmdOrCtrl+P"))?)
        .item(&item("mcp", "MCP Servers", Some("CmdOrCtrl+M"))?)
        .separator()
        .item(&item(
            "summarize_project",
            "Summarize Project",
            Some("CmdOrCtrl+Shift+S"),
        )?)
        .item(&item(
            "summarize_session",
            "Summarize Session",
            Some("CmdOrCtrl+Alt+S"),
        )?)
        .separator()
        .item(&item("prev", "Previous Session", Some("CmdOrCtrl+Up"))?)
        .item(&item("next", "Next Session", Some("CmdOrCtrl+Down"))?)
        .separator()
        .item(&item(
            "pane_left",
            "Pane on the Left",
            Some("CmdOrCtrl+Alt+Left"),
        )?)
        .item(&item(
            "pane_right",
            "Pane on the Right",
            Some("CmdOrCtrl+Alt+Right"),
        )?)
        .item(&item("pane_up", "Pane Above", Some("CmdOrCtrl+Alt+Up"))?)
        .item(&item(
            "pane_down",
            "Pane Below",
            Some("CmdOrCtrl+Alt+Down"),
        )?)
        .separator()
        .fullscreen()
        .build()?;
    let window = SubmenuBuilder::new(app, "Window")
        .item(&item("minimize", "Minimize", None)?)
        .maximize()
        .build()?;
    MenuBuilder::new(app)
        .items(&[&app_menu, &file, &edit, &view, &window])
        .build()
}

#[derive(Clone, Serialize)]
struct MenuAction {
    action: String,
    id: Option<String>,
}

pub fn run() {
    let paths = match Paths::from_env() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("harness: {e:#}");
            std::process::exit(1);
        }
    };
    let _log_guard = init_logs(&paths);
    let shared = Shared::new(paths);

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Arc::clone(&shared))
        .invoke_handler(tauri::generate_handler![
            model,
            select,
            mark,
            kill_list,
            cleanup_list,
            kill_many,
            step,
            nth,
            set_filter,
            toggle_project,
            board_filter,
            todo_op,
            attach,
            detach,
            input,
            resize,
            screen,
            tools,
            create,
            new_terminal,
            rename,
            kill,
            mcp_page,
            pick_folder,
            session_menu,
            open_url,
            start_daemon,
            summarize_project,
            summarize_session,
            summarize_again,
            close_catch_up,
            ui_state,
            sidebar_width,
            set_sidebar_width,
            open_beside,
            open_side_by_side,
            drop_on_pane,
            close_pane,
            focus_pane,
            set_split,
            equal_split,
            hide_window,
            reviews_open,
            reviews_refresh,
            review_select,
            review_step,
            review_start,
            review_folder,
            review_discuss,
            review_post_text,
            review_post,
            chat_open,
            chat_close,
            chat_send,
            chat_answer,
            chat_stop,
            chat_unqueue,
            chat_set,
            chat_files,
            switch_view,
            open_past,
            close_past,
            reopen,
            toggle_checkout,
            toggle_older,
            new_chat,
            branches,
            chat_info,
            marked_list,
            here_list,
            close_many,
            delete_worktree,
            set_chat_default,
            set_sidebar_collapsed,
            place_menu,
            past_menu,
        ])
        .setup({
            let shared = Arc::clone(&shared);
            move |app| {
                let handle = app.handle().clone();
                *lock(&shared.app) = Some(handle.clone());
                app.set_menu(menu(&handle)?)?;
                #[cfg(all(feature = "automation", target_os = "macos"))]
                crate::automation::start(handle.clone());
                let clicked = Arc::clone(&shared);
                let notifier = Notifier::new(move |id| clicked.reveal(&id));
                let exe = std::env::current_exe().ok();
                let s = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name("startup".into())
                    .spawn(move || {
                        Arc::clone(&s).startup(exe);
                        let p = Arc::clone(&s);
                        let _ = std::thread::Builder::new()
                            .name("poller".into())
                            .spawn(move || p.poller());
                        let _ = std::thread::Builder::new()
                            .name("watcher".into())
                            .spawn(move || s.watcher(notifier));
                    })?;
                Ok(())
            }
        })
        .on_menu_event(|app, event| {
            let id = event.id().as_ref().to_string();
            let action = match id.split_once('|') {
                Some(("ctx", rest)) => {
                    let (action, sid) = rest.split_once('|').unwrap_or((rest, ""));
                    MenuAction {
                        action: action.into(),
                        id: Some(sid.into()),
                    }
                }
                _ => MenuAction {
                    action: id,
                    id: None,
                },
            };
            if action.action == "minimize" {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.minimize();
                }
                return;
            }
            let _ = app.emit("menu", action);
        })
        .on_window_event(|window, event| {
            // Closing the window keeps the app (and its notifications) running, like other
            // Mac apps; the Dock icon brings it back. ⌘Q quits.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
                let _ = window.emit("window-hidden", ());
            }
        });

    let app = match builder.build(tauri::generate_context!()) {
        Ok(app) => app,
        Err(e) => {
            tracing::error!("starting the app failed: {e}");
            eprintln!("harness: starting the app failed: {e}");
            std::process::exit(1);
        }
    };
    app.run(move |handle, event| match event {
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_window(handle),
        RunEvent::Exit => {
            // Detach (the daemon keeps every session running).
            lock(&shared.bridges).clear();
            lock(&shared.chats).clear();
            set_badge(handle, 0);
        }
        _ => {}
    });
}

fn init_logs(paths: &Paths) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    std::fs::create_dir_all(paths.logs_dir()).ok()?;
    let appender = tracing_appender::rolling::daily(paths.logs_dir(), "app.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("HARNESS_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init()
        .ok()?;
    Some(guard)
}
