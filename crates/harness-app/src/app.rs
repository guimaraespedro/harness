//! The Tauri side of the Mac app: state shared with the web page, the commands it calls,
//! background threads that follow the daemon, menus, the Dock badge and window handling.

use crate::bridge::Bridge;
use crate::catchup::{panel_view, Panel, PanelView, UiState};
use crate::env::{agent_env, fallback_env, login_shell_env, mac_locale, user_shell};
use crate::model::{board_view, mcp_bar, BoardView, ListState, ListView, McpBar};
use crate::notify::{self, Notifier};
use harness_client::{client_env, Client};
use harness_core::config::Settings;
use harness_core::paths::Paths;
use harness_core::{
    BoardFilter, McpReport, Request, ScreenSnapshot, SessionInfo, SessionSummary, Todo, TodoOp,
    TERMINAL_TOOL,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
    pub mcp_bar: Option<McpBar>,
    pub daemon: DaemonView,
    pub filter: String,
    /// The summary panel (Summarize), if open.
    pub catch_up: Option<PanelView>,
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
    daemon: Mutex<DaemonView>,
    /// The live attach stream of the session in the terminal view.
    bridge: Mutex<Option<Bridge>>,
    /// Bumped on every attach, so a slow attach that's been overtaken is dropped.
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
            daemon: Mutex::new(DaemonView::Starting),
            bridge: Mutex::new(None),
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

    fn viewed(&self) -> Option<String> {
        lock(&self.bridge).as_ref().map(|b| b.id().to_string())
    }

    pub fn model(&self) -> Model {
        let sessions = lock(&self.sessions).clone();
        let todos = lock(&self.todos).clone();
        let mut list = lock(&self.list);
        let view = list.view_with(&sessions, &todos, now_secs());
        let board = board_view(&todos, &sessions, &list.board_filter);
        let current = view
            .selected
            .as_ref()
            .and_then(|id| sessions.iter().find(|s| &s.id == id));
        let mcp = lock(&self.mcp);
        let catch_up = lock(&self.panel)
            .as_ref()
            .map(|p| panel_view(p, &sessions, &lock(&self.summaries), now_secs()));
        Model {
            mcp_bar: mcp_bar(mcp.as_ref(), current),
            list: view,
            board,
            daemon: lock(&self.daemon).clone(),
            filter: list.filter.clone(),
            catch_up,
        }
    }

    /// Send the model to the page if it changed; keep the Dock badge up to date.
    pub fn publish(&self) {
        let model = self.model();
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
        }
        self.publish();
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

    /// Follow the daemon: the session and to-do lists every 300 ms, MCP every 2 s.
    fn poller(self: Arc<Self>) {
        let mut last_mcp: Option<Instant> = None;
        loop {
            if let Ok(client) = self.client() {
                let due = last_mcp.is_none_or(|t| t.elapsed() >= MCP_POLL);
                self.poll_once(&client, due);
                if due {
                    last_mcp = Some(Instant::now());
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
        if self.attach_gen.load(Ordering::SeqCst) != gen {
            return;
        }
        let mut bridge = lock(&self.bridge);
        if bridge.as_ref().is_some_and(|b| b.id() == id) {
            *bridge = None;
        }
        drop(bridge);
        if let Some(app) = lock(&self.app).clone() {
            let _ = app.emit("attach-ended", id);
        }
        self.poke();
    }

    /// Show the window on a session (a notification was clicked).
    fn reveal(&self, id: &str) {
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
    let gen = shared.attach_gen.fetch_add(1, Ordering::SeqCst) + 1;
    lock(&shared.bridge).take(); // detach from the previous one now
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
        if shared.attach_gen.load(Ordering::SeqCst) != gen {
            return Err("superseded".into()); // another session was picked meanwhile
        }
        *lock(&shared.bridge) = Some(bridge);
        shared.poke();
        Ok(())
    })
    .await
}

#[tauri::command]
fn detach(state: St<'_>) {
    state.attach_gen.fetch_add(1, Ordering::SeqCst);
    lock(&state.bridge).take();
    state.poke();
}

/// Keys typed in the terminal view (raw bytes; header `x-session` = the session they're
/// meant for, so keys in flight while switching don't land in the next one).
#[tauri::command]
fn input(state: St<'_>, request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err("expected raw bytes".into());
    };
    let target = request
        .headers()
        .get("x-session")
        .and_then(|v| v.to_str().ok());
    if let Some(b) = lock(&state.bridge).as_ref() {
        if target.is_none_or(|t| t == b.id()) {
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
        branch: None,
        todo: spec.todo,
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
    let folder = state.model().list.folder;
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
    let item = |action: &str, label: &str| {
        MenuItemBuilder::with_id(format!("ctx|{action}|{id}"), label)
            .build(&app)
            .map_err(|e| e.to_string())
    };
    let mut menu = MenuBuilder::new(&app);
    if many > 0 {
        let menu = menu
            .item(&item("kill", &format!("Kill {many} Sessions…"))?)
            .build()
            .map_err(|e| e.to_string())?;
        return menu.popup(window).map_err(|e| e.to_string());
    }
    if !s.is_running() {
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
    let mut ui = UiState::load(&state.paths.home);
    ui.sidebar_width = width.map(f64::round);
    ui.save(&state.paths.home).map_err(err)
}

#[tauri::command]
fn open_url(url: String) {
    if url.starts_with("https://") || url.starts_with("http://") {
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
        .close_window()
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
            lock(&shared.bridge).take();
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
