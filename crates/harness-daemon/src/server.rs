//! The daemon: owns sessions and serves clients over the Unix socket.

use crate::chat::ChatSide;
use crate::notify::{Notifier, SafePoint};
use crate::reviews::Reviews;
use crate::session::{NewSession, Output, Session};
use crate::store::Store;
use crate::summary::{Outcome, Summaries};
use crate::worktree;
use harness_adapters::Registry;
use harness_core::config::Settings;
use harness_core::listing::project_root;
use harness_core::paths::{Paths, HOME_ENV};
use harness_core::protocol::{encode_line, Event};
use harness_core::title::title_from_prompt;
use harness_core::todo::{auto_move, session_name, TodoOp};
use harness_core::{
    shell_quote, Adapter, HookGuard, HookTarget, LaunchOpts, Request, Response, SessionHook,
    SessionKind, SessionState, Status, StatusEvent, WorktreeInfo, HOOK_TOKEN_ENV,
};
use harness_mcp::{McpManager, SessionRef};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, Notify};

const FLUSH_INTERVAL: Duration = Duration::from_secs(5);
/// How often cards started on the board check what their agent is doing.
const BOARD_INTERVAL: Duration = Duration::from_millis(250);
/// MCP health checks re-run this often (and on startup, and on request).
const MCP_RECHECK: Duration = Duration::from_secs(10 * 60);

pub struct Daemon {
    paths: Paths,
    store: Store,
    /// Per-boot secret handed to agents; hook events must carry it.
    token: String,
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    /// Installed hooks per (tool, folder), shared by all sessions there.
    hooks: Mutex<HashMap<(String, PathBuf), (usize, HookGuard)>>,
    shutting_down: AtomicBool,
    shutdown: Notify,
    mcp: Arc<McpManager>,
    /// Session ids that just started waiting / finished while nobody was attached to them:
    /// clients attached to *other* sessions ring the bell.
    bells: broadcast::Sender<String>,
    notifier: Notifier,
    /// Clients following events (`Request::Watch`).
    events: broadcast::Sender<Event>,
    /// Watching clients that show notifications themselves (the Mac app); while there are
    /// any, the daemon shows none.
    notifying_watchers: Arc<AtomicUsize>,
    /// One resume at a time, so two clients attaching at once don't start the tool twice.
    resume_lock: Mutex<()>,
    /// Session summaries (M10).
    summaries: Summaries,
    /// Summarizing CLIs running at once.
    summary_slots: Arc<tokio::sync::Semaphore>,
    /// PR reviews (M12).
    reviews: Reviews,
    /// Reviewing CLIs running at once.
    review_slots: Arc<tokio::sync::Semaphore>,
    /// Chats (M13) of the sessions in the list, by session id. Kept across runs of their
    /// process, so clients following one keep following it.
    chats: Mutex<HashMap<String, Arc<ChatSide>>>,
    /// Projects' checkouts (M13).
    checkouts: crate::checkouts::Cache,
}

/// Everything needed to start (or restart) an agent process for a session.
struct StartPlan {
    id: String,
    name: String,
    auto_title: bool,
    tool: String,
    adapter: Arc<dyn Adapter>,
    opts: LaunchOpts,
    rows: u16,
    cols: u16,
    worktree: Option<WorktreeInfo>,
    /// Resuming: the original start time and the tool's conversation id.
    created_at: Option<u64>,
    native_id: Option<String>,
    /// Output to show above the new process's (a restarted terminal's old scrollback).
    history: Vec<u8>,
    /// Run it as a chat (M13).
    chat: bool,
}

/// Run the daemon until it is asked to shut down. Returns `Ok(())` immediately if another
/// daemon already holds the lock for this harness home.
pub async fn run(paths: Paths) -> anyhow::Result<()> {
    paths.check_socket_path()?;
    create_private_dir(&paths.home)?;
    let Some(_lock) = acquire_lock(&paths.lock_file())? else {
        tracing::info!("another daemon is already running");
        return Ok(());
    };
    // Closing the terminal that started us must not kill us.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }

    let listener = bind_socket(&paths.socket())?;
    tracing::info!(socket = %paths.socket().display(), pid = std::process::id(), "daemon listening");

    let store = Store::open(&paths.db_file())?;
    let daemon = Arc::new(Daemon {
        paths: paths.clone(),
        store,
        token: uuid::Uuid::new_v4().simple().to_string(),
        sessions: Mutex::new(BTreeMap::new()),
        hooks: Mutex::new(HashMap::new()),
        shutting_down: AtomicBool::new(false),
        shutdown: Notify::new(),
        mcp: McpManager::new(
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/")),
            std::env::vars().collect(),
        ),
        bells: broadcast::channel(64).0,
        notifier: Notifier::from_env(),
        events: broadcast::channel(64).0,
        notifying_watchers: Arc::new(AtomicUsize::new(0)),
        resume_lock: Mutex::new(()),
        summaries: Summaries::default(),
        summary_slots: Arc::new(tokio::sync::Semaphore::new(crate::summary::MAX_PARALLEL)),
        reviews: Reviews::default(),
        review_slots: Arc::new(tokio::sync::Semaphore::new(
            harness_core::review::MAX_PARALLEL,
        )),
        chats: Mutex::new(HashMap::new()),
        checkouts: Default::default(),
    });
    daemon.cleanup_stale_hooks();
    // Files generated for sessions of a previous run; those sessions are gone.
    let _ = std::fs::remove_dir_all(paths.run_dir());
    daemon.restore_sessions();
    daemon.restart_terminals();

    let flusher = {
        let d = Arc::clone(&daemon);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(FLUSH_INTERVAL);
            loop {
                tick.tick().await;
                d.flush_all();
            }
        })
    };

    // Cards with an agent move along as it works and finishes.
    let board = {
        let d = Arc::clone(&daemon);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(BOARD_INTERVAL);
            loop {
                tick.tick().await;
                d.move_cards();
            }
        })
    };

    // MCP health checks: now, then every 10 minutes.
    let mcp_timer = {
        let d = Arc::clone(&daemon);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(MCP_RECHECK);
            loop {
                tick.tick().await;
                d.mcp_report(Vec::new(), true).await;
            }
        })
    };

    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let d = Arc::clone(&daemon);
                    tokio::spawn(async move {
                        if let Err(e) = d.handle_connection(stream).await {
                            tracing::debug!("connection ended with error: {e:#}");
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
            _ = daemon.shutdown.notified() => break,
        }
    }

    tracing::info!("shutting down");
    flusher.abort();
    board.abort();
    mcp_timer.abort();
    daemon.shutting_down.store(true, Ordering::SeqCst);
    for s in daemon.all_sessions() {
        if s.is_running() {
            let mut info = s.info();
            info.state = SessionState::Stopped;
            daemon.save_info(&info, s.size());
            s.kill();
        }
    }
    daemon.release_all_hooks();
    daemon.flush_all();
    let _ = std::fs::remove_file(paths.socket());
    Ok(())
}

fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Exclusive lock so only one daemon runs per harness home. `None` = already locked.
fn acquire_lock(path: &Path) -> anyhow::Result<Option<std::fs::File>> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Ok(None);
    }
    Ok(Some(file))
}

fn bind_socket(path: &Path) -> anyhow::Result<UnixListener> {
    // We hold the lock, so any existing socket file is stale.
    let _ = std::fs::remove_file(path);
    // Create the socket with mode 0600 from the start (no window where it's world-usable).
    let old = unsafe { libc::umask(0o077) };
    let res = UnixListener::bind(path);
    unsafe {
        libc::umask(old);
    }
    let listener = res.map_err(|e| anyhow::anyhow!("binding {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

impl Daemon {
    fn hook_target(&self) -> HookTarget {
        HookTarget {
            command: format!(
                "{} hook-event",
                shell_quote(&harness_exe().to_string_lossy())
            ),
            backup_dir: self.paths.backups_dir(),
        }
    }

    fn save(&self, s: &Session) {
        if s.is_removed() {
            return;
        }
        self.save_info(&s.info(), s.size());
    }

    fn save_info(&self, info: &harness_core::SessionInfo, (rows, cols): (u16, u16)) {
        if let Err(e) = self.store.save(info, rows, cols) {
            tracing::warn!(session = %info.id, "saving session failed: {e:#}");
        }
    }

    /// Hooks left behind by a daemon that didn't shut down cleanly.
    fn cleanup_stale_hooks(&self) {
        let installs = match self.store.hook_installs() {
            Ok(i) => i,
            Err(e) => {
                tracing::warn!("reading hook installs failed: {e:#}");
                return;
            }
        };
        let registry = Registry::load(&self.paths.config_file()).unwrap_or_default();
        let target = self.hook_target();
        for (tool, cwd) in installs {
            if let Some(adapter) = registry.get(&tool) {
                if let Err(e) = adapter.remove_hooks(&cwd, &target) {
                    tracing::warn!(%tool, cwd = %cwd.display(), "removing stale hooks failed: {e:#}");
                }
            }
            let _ = self.store.remove_hook_install(&tool, &cwd);
        }
    }

    /// Bring back sessions from the database (as stopped, with their saved screen).
    fn restore_sessions(&self) {
        let saved = match self.store.load_for_restart() {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("loading saved sessions failed: {e:#}");
                return;
            }
        };
        let registry = Registry::load(&self.paths.config_file()).unwrap_or_default();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        for s in saved {
            let log = self
                .paths
                .scrollback_dir()
                .join(format!("{}.log", s.info.id));
            let output = std::fs::read(log).unwrap_or_default();
            let adapter = registry.get(&s.info.tool);
            let id = s.info.id.clone();
            let chat = s
                .info
                .chat
                .then(|| self.chat_side(&id, &s.info.cwd, adapter.as_ref(), s.info.model.clone()));
            sessions.insert(
                id,
                Session::restored(s.info, adapter, s.rows, s.cols, &output, chat),
            );
        }
    }

    /// Terminals that were open when the previous daemon stopped come back as a fresh shell
    /// in the same folder, below their old output. (Agents wait for the user: resuming
    /// one costs money.)
    fn restart_terminals(self: &Arc<Self>) {
        for s in self.all_sessions() {
            if s.kind != SessionKind::Terminal || s.state() != SessionState::Stopped {
                continue;
            }
            let (rows, cols) = s.size();
            // The daemon's own environment (no client asked for it).
            if let Err(e) = self.resume(&s, BTreeMap::new(), rows, cols) {
                tracing::warn!(session = %s.id, "restarting terminal failed: {e:#}");
            }
        }
    }

    /// Make sure the tool's hooks are installed in `cwd`. Returns whether status will come
    /// from hooks.
    fn acquire_hooks(&self, adapter: &Arc<dyn Adapter>, cwd: &Path) -> bool {
        let key = (adapter.id().to_string(), cwd.to_path_buf());
        let target = self.hook_target();
        let mut hooks = self.hooks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((count, _)) = hooks.get_mut(&key) {
            // Re-install in case the file was edited meanwhile; the first guard cleans up.
            if let Ok(Some(g)) = adapter.install_hooks(cwd, &target) {
                g.disarm();
            }
            *count += 1;
            return true;
        }
        match adapter.install_hooks(cwd, &target) {
            Ok(Some(guard)) => {
                if let Err(e) = self.store.add_hook_install(&key.0, cwd) {
                    tracing::warn!("recording hook install failed: {e:#}");
                }
                hooks.insert(key, (1, guard));
                true
            }
            Ok(None) => false,
            Err(e) => {
                tracing::warn!(tool = %key.0, cwd = %cwd.display(), "installing hooks failed: {e:#}");
                false
            }
        }
    }

    fn release_hooks(&self, tool: &str, cwd: &Path) {
        let key = (tool.to_string(), cwd.to_path_buf());
        let mut hooks = self.hooks.lock().unwrap_or_else(|e| e.into_inner());
        let Some((count, _)) = hooks.get_mut(&key) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            hooks.remove(&key); // dropping the guard removes the hooks
            let _ = self.store.remove_hook_install(tool, cwd);
        }
    }

    fn release_all_hooks(&self) {
        let drained: Vec<_> = self
            .hooks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect();
        for ((tool, cwd), _guard) in drained {
            let _ = self.store.remove_hook_install(&tool, &cwd);
        }
    }

    fn all_sessions(&self) -> Vec<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    fn flush_all(&self) {
        let dir = self.paths.scrollback_dir();
        for s in self.all_sessions() {
            if let Err(e) = s.flush_scrollback(&dir) {
                tracing::warn!(session = %s.id, "flushing scrollback failed: {e:#}");
            }
        }
        let chats: Vec<Arc<ChatSide>> = self
            .chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for c in chats {
            if let Err(e) = c.save(&self.paths.chats_dir()) {
                tracing::warn!(session = %c.id, "saving the chat failed: {e:#}");
            }
        }
    }

    /// Find a session by exact id, exact name, or unique id prefix.
    fn find(&self, key: &str) -> Result<Arc<Session>, String> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = sessions.get(key) {
            return Ok(Arc::clone(s));
        }
        let matches: Vec<_> = sessions
            .values()
            .filter(|s| s.name() == key || s.id.starts_with(key))
            .collect();
        match matches.as_slice() {
            [one] => Ok(Arc::clone(one)),
            [] => Err(format!("no session matches `{key}`")),
            _ => Err(format!(
                "`{key}` matches more than one session; use the full id"
            )),
        }
    }

    async fn handle_connection(self: Arc<Self>, stream: UnixStream) -> anyhow::Result<()> {
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let req: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let resp = Response::Error {
                    message: format!("bad request: {e}"),
                };
                write.write_all(&encode_line(&resp)?).await?;
                return Ok(());
            }
        };

        if let Request::Mcp { folders, refresh } = req {
            let report = self.mcp_report(folders, refresh).await;
            write
                .write_all(&encode_line(&Response::Mcp { report })?)
                .await?;
            return Ok(());
        }

        if let Request::Attach {
            id,
            cols,
            rows,
            env,
            quiet,
        } = req
        {
            let session = self
                .find(&id)
                .map_err(|e| anyhow::anyhow!(e))
                .and_then(|s| {
                    if s.is_running() {
                        Ok(s)
                    } else {
                        self.resume(&s, env.clone(), rows, cols)
                    }
                });
            return match session {
                Ok(session) if session.chat.is_some() => {
                    self.attach_chat(session, rows, cols, env, reader, write)
                        .await
                }
                Ok(session) => self.attach(session, rows, cols, quiet, reader, write).await,
                Err(e) => {
                    let resp = Response::Error {
                        message: format!("{e:#}"),
                    };
                    write.write_all(&encode_line(&resp)?).await?;
                    Ok(())
                }
            };
        }

        if let Request::Watch { notifications } = req {
            return self.watch(notifications, reader, write).await;
        }

        if let Request::ChatOpen { id } = req {
            return self.chat_open(&id, reader, write).await;
        }

        if let Request::Kill {
            id,
            delete_worktree,
        } = req
        {
            let resp = match self.remove_session(&id, delete_worktree).await {
                Ok(()) => Response::Ok,
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            };
            write.write_all(&encode_line(&resp)?).await?;
            return Ok(());
        }

        let resp = match req {
            Request::Projects { roots } => self.projects(roots).await,
            Request::ForgetChats { ids } => {
                let live: Vec<String> = ids
                    .into_iter()
                    .filter(|id| {
                        !self
                            .sessions
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .contains_key(id)
                    })
                    .collect();
                let mut failed = None;
                for id in &live {
                    match self.store.forget(id) {
                        Ok(()) => crate::chat::ChatSide::delete_saved(&self.paths.chats_dir(), id),
                        Err(e) => failed = Some(e),
                    }
                }
                match failed {
                    None => Response::Ok,
                    Some(e) => Response::Error {
                        message: format!("{e:#}"),
                    },
                }
            }
            Request::DeleteCheckout { path, force } => {
                match self.delete_checkout(&path, force).await {
                    Ok(()) => Response::Ok,
                    Err(e) => Response::Error {
                        message: format!("{e:#}"),
                    },
                }
            }
            Request::SwitchView {
                id,
                chat,
                env,
                cols,
                rows,
            } => self.switch_view(&id, chat, env, rows, cols).await,
            Request::ReviewFolder { repo, folder } => self.review_folder(&repo, &folder).await,
            Request::ReviewPost { pr, body, env } => self.review_post(&pr, &body, &env).await,
            req => self.handle_request(req),
        };
        write.write_all(&encode_line(&resp)?).await?;
        Ok(())
    }

    fn handle_request(self: &Arc<Self>, req: Request) -> Response {
        match req {
            Request::Ping => Response::Pong {
                version: env!("CARGO_PKG_VERSION").to_string(),
                pid: std::process::id(),
            },
            Request::List => {
                let mut sessions: Vec<_> = self.all_sessions().iter().map(|s| s.info()).collect();
                sessions.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
                Response::Sessions { sessions }
            }
            Request::New {
                tool,
                args,
                cwd,
                name,
                model,
                prompt,
                env,
                cols,
                rows,
                worktree,
                branch,
                todo,
                chat,
            } => {
                // Started from a card: it must still be there and not done; the session
                // is named after it unless a name was given.
                let todo = match todo.map(|id| self.store.todo(id)).transpose() {
                    Ok(t) => t,
                    Err(e) => {
                        return Response::Error {
                            message: format!("{e:#}"),
                        }
                    }
                };
                if todo.as_ref().is_some_and(|t| t.done()) {
                    return Response::Error {
                        message: "that card is already done".into(),
                    };
                }
                let name = name
                    .filter(|n| !n.trim().is_empty())
                    .or_else(|| todo.as_ref().map(|t| session_name(&t.text)));
                match self.new_session(
                    tool,
                    LaunchOpts {
                        cwd,
                        args,
                        model,
                        prompt,
                        env,
                        hook: None,
                    },
                    name,
                    (rows, cols),
                    worktree.then_some(branch),
                    chat,
                ) {
                    Ok(s) => {
                        if let Some(t) = &todo {
                            if let Err(e) = self.store.link_todo(t.id, &s.id) {
                                tracing::warn!(todo = t.id, "linking the card failed: {e:#}");
                            }
                        }
                        Response::Created { session: s.info() }
                    }
                    Err(e) => Response::Error {
                        message: format!("{e:#}"),
                    },
                }
            }
            Request::Todos => match self.store.todos() {
                Ok(todos) => Response::Todos { todos },
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            },
            Request::Todo { op } => self.todo_op(op),
            Request::Resize { id, cols, rows } => match self.find(&id) {
                Ok(s) => {
                    s.resize(rows, cols);
                    self.save(&s);
                    Response::Ok
                }
                Err(message) => Response::Error { message },
            },
            Request::Screen { id, scroll } => match self.find(&id) {
                Ok(s) => Response::Screen {
                    screen: s.snapshot(scroll),
                },
                Err(message) => Response::Error { message },
            },
            Request::HookEvent {
                session,
                token,
                payload,
            } => self.hook_event(&session, &token, payload.as_bytes()),
            Request::Rename { id, name } => match self.find(&id) {
                Ok(s) => {
                    let name = name.trim();
                    if name.is_empty() {
                        return Response::Error {
                            message: "a session name can't be empty".into(),
                        };
                    }
                    s.rename(name);
                    self.save(&s);
                    Response::Ok
                }
                Err(message) => Response::Error { message },
            },
            Request::Tools => match Registry::load(&self.paths.config_file()) {
                Ok(r) => Response::Tools { tools: r.ids() },
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            },
            Request::Summarize { ids, start, env } => self.summarize(ids, start, env),
            Request::Reviews { refresh, env } => {
                self.check_prs(refresh, env);
                self.reviews_report()
            }
            Request::Review { prs, all, env } => self.review(prs, all, env),
            Request::ReviewDiscuss {
                pr,
                env,
                cols,
                rows,
            } => match self.review_discuss(&pr, env, rows, cols) {
                Ok(s) => Response::Created { session: s.info() },
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            },
            Request::ChatSend {
                id,
                text,
                images,
                env,
            } => self.chat_send(&id, &text, images, env),
            Request::ChatAnswer { id, ask, answer } => self.chat_answer(&id, &ask, answer),
            Request::ChatStop { id } => self.chat_stop(&id),
            Request::ChatUnqueue { id, n } => self.chat_unqueue(&id, n),
            Request::ChatSet { id, model, mode } => self.chat_set(&id, model, mode),
            Request::Reopen {
                id,
                env,
                cols,
                rows,
            } => match self.reopen(&id, env, rows, cols) {
                Ok(s) => Response::Created { session: s.info() },
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            },
            Request::Shutdown => {
                self.shutdown.notify_one();
                Response::Ok
            }
            Request::ChatOpen { .. }
            | Request::Projects { .. }
            | Request::DeleteCheckout { .. }
            | Request::ForgetChats { .. }
            | Request::SwitchView { .. }
            | Request::Attach { .. }
            | Request::Mcp { .. }
            | Request::Kill { .. }
            | Request::Watch { .. }
            | Request::ReviewFolder { .. }
            | Request::ReviewPost { .. } => Response::Error {
                message: "handled separately".into(),
            },
        }
    }

    fn todo_op(&self, op: TodoOp) -> Response {
        let changed = match op {
            TodoOp::Add {
                project,
                text,
                notes,
                column,
            } => self
                .store
                .add_todo(project.as_deref(), &text, &notes, column)
                .map(Some),
            TodoOp::Edit { id, text, notes } => self.store.edit_todo(id, &text, &notes).map(Some),
            TodoOp::Tag { id, project } => self.store.tag_todo(id, project.as_deref()).map(Some),
            TodoOp::Move { id, column, before } => {
                self.store.move_todo(id, column, before).map(Some)
            }
            TodoOp::Done { id, done } => self.store.set_todo_done(id, done).map(Some),
            TodoOp::Delete { id } => self.store.delete_todo(id).map(|_| None),
            TodoOp::ClearDone { ids } => self.store.clear_done_todos(&ids).map(|_| None),
        };
        match changed {
            Ok(Some(todo)) => Response::Todo { todo },
            Ok(None) => Response::Ok,
            Err(e) => Response::Error {
                message: format!("{e:#}"),
            },
        }
    }

    /// `Request::Summarize`: where each session's summary is, starting the ones asked for.
    fn summarize(
        self: &Arc<Self>,
        ids: Vec<String>,
        start: bool,
        env: BTreeMap<String, String>,
    ) -> Response {
        let mut summaries = Vec::new();
        for key in ids {
            let Ok(s) = self.find(&key) else { continue };
            if start && self.summaries.begin(&s) {
                let d = Arc::clone(self);
                let env = env.clone();
                let job = Arc::clone(&s);
                tokio::spawn(async move { d.summary_job(job, env).await });
            }
            summaries.push(self.summaries.report(&s));
        }
        Response::Summaries { summaries }
    }

    /// Write session `s`'s summary: from the cache if its input hasn't changed, else with
    /// the summarizing CLI (`config.json` `summarize`, Claude Code by default).
    async fn summary_job(self: Arc<Self>, s: Arc<Session>, env: BTreeMap<String, String>) {
        let seq = s.output_seq();
        let info = s.info();
        let kind = info.kind;
        let mut vars: BTreeMap<String, String> = std::env::vars().collect();
        vars.extend(env.clone());
        let ctx = harness_core::McpContext {
            home: vars
                .get("HOME")
                .filter(|h| !h.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/")),
            cwd: info.cwd.clone(),
            env: vars,
        };
        let session = Arc::clone(&s);
        let built =
            tokio::task::spawn_blocking(move || crate::summary::build_input(&session, &info, &ctx))
                .await;
        let (input, key) = match built {
            Ok(i) => i,
            Err(e) => {
                let why = format!("reading the session failed: {e}");
                return self.summaries.finish(&s.id, seq, Outcome::Failed(why));
            }
        };
        let instructions = harness_core::summary::instructions(kind);
        match self.store.summary(&s.id) {
            Ok(Some((k, text, at))) if k == key => {
                return self
                    .summaries
                    .finish(&s.id, seq, Outcome::Written { text, at });
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(session = %s.id, "reading the saved summary failed: {e:#}"),
        }
        let outcome = match self.run_summarizer(instructions, input, &env).await {
            Ok(text) => {
                let at = crate::session::now_secs();
                if !s.is_removed() {
                    if let Err(e) = self.store.save_summary(&s.id, &key, &text, at) {
                        tracing::warn!(session = %s.id, "saving the summary failed: {e:#}");
                    }
                }
                Outcome::Written { text, at }
            }
            Err(why) => {
                tracing::info!(session = %s.id, "summary failed: {why}");
                Outcome::Failed(why)
            }
        };
        self.summaries.finish(&s.id, seq, outcome);
    }

    /// Ask the summarizing CLI, headless, waiting for a free slot first.
    async fn run_summarizer(
        &self,
        prompt: String,
        input: String,
        env: &BTreeMap<String, String>,
    ) -> Result<String, String> {
        let settings = Settings::load_or_default(&self.paths.config_file()).summarize;
        let registry = Registry::load(&self.paths.config_file()).map_err(|e| format!("{e:#}"))?;
        let tool = settings.tool.clone();
        let adapter = registry.get(&tool).ok_or_else(|| {
            format!("the summarizing tool `{tool}` (config.json \"summarize\") isn't a known tool")
        })?;
        let cwd = self.paths.run_dir().join("summaries");
        std::fs::create_dir_all(&cwd).map_err(|e| format!("{}: {e}", cwd.display()))?;
        let spec = adapter
            .headless(&harness_core::HeadlessOpts {
                prompt,
                model: settings.model.clone(),
                cwd,
                ..Default::default()
            })
            .ok_or_else(|| {
                format!(
                    "`{tool}` can't write summaries; set \"summarize\": {{\"tool\": \"claude\"}} in {}",
                    self.paths.config_file().display()
                )
            })?;
        let _slot = self
            .summary_slots
            .acquire()
            .await
            .map_err(|e| e.to_string())?;
        crate::summary::run_headless(
            spec,
            env,
            input,
            crate::summary::TIMEOUT,
            crate::summary::MAX_SUMMARY_CHARS,
        )
        .await
    }

    // -----------------------------------------------------------------------------------
    // PR reviews (M12)

    fn reviews_report(&self) -> Response {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let report = self
            .reviews
            .report(&self.store, |id| sessions.contains_key(id));
        Response::Reviews { report }
    }

    /// Fetch the PR list again in the background if asked to, or if it's old.
    fn check_prs(self: &Arc<Self>, force: bool, env: BTreeMap<String, String>) {
        if !self.reviews.begin_check(force, crate::session::now_secs()) {
            return;
        }
        let d = Arc::clone(self);
        tokio::spawn(async move {
            let result = crate::reviews::fetch_list(&env).await;
            let ok = result.is_ok();
            if let Err(why) = &result {
                tracing::info!("listing PRs failed: {why}");
            }
            d.reviews.finish_check(result, crate::session::now_secs());
            if ok {
                d.find_review_folders(&env).await;
                d.drop_closed_reviews(&env).await;
            }
        });
    }

    /// Repos with PRs but no folder yet: look for a clone among the folders harness knows
    /// (sessions' projects, the board's projects, other repos' folders) and remember it.
    async fn find_review_folders(&self, env: &BTreeMap<String, String>) {
        let mut folders = self.store.review_folders().unwrap_or_default();
        // A remembered folder that's gone is forgotten (it's asked for again).
        let missing: Vec<String> = folders
            .iter()
            .filter(|(_, f)| !f.is_dir())
            .map(|(r, _)| r.clone())
            .collect();
        for repo in &missing {
            folders.remove(repo);
        }
        let report = match self.reviews_report() {
            Response::Reviews { report } => report,
            _ => return,
        };
        let wanted: BTreeSet<String> = report
            .prs
            .iter()
            .map(|r| r.pr.repo.clone())
            .filter(|r| !folders.contains_key(r))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let mut candidates: BTreeSet<PathBuf> = self
            .all_sessions()
            .iter()
            .map(|s| match &s.worktree {
                Some(wt) => wt.repo.clone(),
                None => harness_core::listing::project_root(&s.cwd),
            })
            .collect();
        candidates.extend(
            self.store
                .todos()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|t| t.project),
        );
        candidates.extend(folders.values().cloned());
        let reviews_dir = self.paths.reviews_dir();
        for folder in candidates {
            if folder.starts_with(&reviews_dir) || !folder.is_dir() {
                continue;
            }
            for (_, repo) in crate::reviews::remotes_of(&folder, env).await {
                if wanted.contains(&repo) && !folders.contains_key(&repo) {
                    tracing::info!(%repo, folder = %folder.display(), "found the clone for PR reviews");
                    if let Err(e) = self.store.set_review_folder(&repo, &folder) {
                        tracing::warn!("saving the review folder failed: {e:#}");
                    }
                    folders.insert(repo, folder.clone());
                }
            }
        }
    }

    /// Saved reviews of PRs that left the list: if the PR was merged or closed, its review
    /// and worktree go (unless a session is open in the worktree; then next time).
    async fn drop_closed_reviews(&self, env: &BTreeMap<String, String>) {
        let vanished = self.reviews.vanished(&self.store);
        if vanished.is_empty() {
            return;
        }
        let closed = match crate::reviews::closed(&vanished, env).await {
            Ok(c) => c,
            Err(why) => {
                tracing::info!("checking closed PRs failed: {why}");
                return;
            }
        };
        let saved = self.store.pr_reviews().unwrap_or_default();
        let folders = self.store.review_folders().unwrap_or_default();
        for key in closed {
            let Some(r) = saved.get(&key) else { continue };
            let in_use = self
                .all_sessions()
                .iter()
                .any(|s| s.is_running() && s.cwd.starts_with(&r.worktree));
            if in_use {
                continue;
            }
            let repo = key.rsplit_once('#').map(|(r, _)| r).unwrap_or(&key);
            crate::reviews::remove_worktree(
                folders.get(repo).map(PathBuf::as_path),
                &r.worktree,
                env,
            )
            .await;
            if let Err(e) = self.store.delete_pr_review(&key) {
                tracing::warn!(pr = %key, "deleting the review failed: {e:#}");
            }
            tracing::info!(pr = %key, "PR closed: its review and worktree are gone");
        }
    }

    /// Review `prs` (or, with `all`, every PR that needs it) in the background.
    fn review(
        self: &Arc<Self>,
        prs: Vec<String>,
        all: bool,
        env: BTreeMap<String, String>,
    ) -> Response {
        let keys: Vec<String> = if all {
            match self.reviews_report() {
                Response::Reviews { report } => report
                    .prs
                    .iter()
                    .filter(|r| r.needs_review())
                    .map(|r| r.pr.key())
                    .collect(),
                other => return other,
            }
        } else {
            prs
        };
        for key in keys {
            if self.reviews.begin(&key) {
                let d = Arc::clone(self);
                let env = env.clone();
                tokio::spawn(async move { d.review_job(key, env).await });
            }
        }
        self.reviews_report()
    }

    async fn review_job(self: Arc<Self>, key: String, env: BTreeMap<String, String>) {
        let outcome = self.run_review(&key, &env).await;
        if let Err(why) = &outcome {
            tracing::info!(pr = %key, "review failed: {why}");
        }
        if let Some(text) = self.reviews.finish(&key, outcome) {
            self.notify_reviews_done(&text);
        }
    }

    /// Review one PR: get it into a worktree, ask the reviewing CLI, save what it said.
    /// `Ok(true)` if the review found issues.
    async fn run_review(&self, key: &str, env: &BTreeMap<String, String>) -> Result<bool, String> {
        let _slot = self
            .review_slots
            .acquire()
            .await
            .map_err(|e| e.to_string())?;
        self.reviews.working(key);
        let pr = self
            .reviews
            .pr(key)
            .ok_or_else(|| "it isn't in the list any more".to_string())?;
        let folder = self
            .store
            .review_folders()
            .map_err(|e| format!("{e:#}"))?
            .remove(&pr.repo)
            .ok_or_else(|| format!("no folder for {}: choose one first", pr.repo))?;
        let settings = Settings::load_or_default(&self.paths.config_file()).review;
        let registry = Registry::load(&self.paths.config_file()).map_err(|e| format!("{e:#}"))?;
        let tool = settings.tool.clone();
        let adapter = registry.get(&tool).ok_or_else(|| {
            format!("the reviewing tool `{tool}` (config.json \"review\") isn't a known tool")
        })?;
        let worktree = self.paths.reviews_dir().join(pr.worktree_name());
        let prepared = {
            let lock = self.reviews.clone_lock(&folder);
            let _one_at_a_time = lock.lock().await;
            crate::reviews::prepare(&folder, &pr, &worktree, env).await?
        };
        let conversation = uuid::Uuid::new_v4().to_string();
        let spec = adapter
            .headless(&harness_core::HeadlessOpts {
                prompt: settings
                    .instructions
                    .clone()
                    .filter(|i| !i.trim().is_empty())
                    .unwrap_or_else(harness_core::review::instructions),
                model: settings.model.clone(),
                cwd: worktree.clone(),
                read_only_tools: true,
                session_id: Some(conversation.clone()),
            })
            .ok_or_else(|| {
                format!(
                    "`{tool}` can't review PRs; set \"review\": {{\"tool\": \"claude\"}} in {}",
                    self.paths.config_file().display()
                )
            })?;
        let input = harness_core::review::input(&pr, &prepared.stat, &prepared.diff);
        let text = crate::summary::run_headless(
            spec,
            env,
            input,
            crate::reviews::TIMEOUT,
            crate::reviews::MAX_REVIEW_CHARS,
        )
        .await?;
        let issues = harness_core::review::parse(&text).has_issues();
        let saved = crate::store::SavedReview {
            sha: prepared.sha,
            text,
            at: crate::session::now_secs(),
            tool,
            conversation: Some(conversation),
            worktree,
            session: None,
            posted_at: None,
        };
        self.store
            .save_pr_review(key, &saved)
            .map_err(|e| format!("saving the review failed: {e:#}"))?;
        Ok(issues)
    }

    /// "5 PRs reviewed — 2 have issues": to watching clients (the Mac app shows it), and as
    /// the daemon's own notification when none of them shows notifications.
    fn notify_reviews_done(&self, text: &str) {
        let _ = self.events.send(Event::ReviewsDone {
            text: text.to_string(),
        });
        let settings = Settings::load_or_default(&self.paths.config_file());
        let app_notifies = self.notifying_watchers.load(Ordering::SeqCst) > 0;
        if settings.notifications.os && !app_notifies {
            self.notifier.show("harness · PR reviews", text);
        }
    }

    /// `Request::ReviewFolder`: remember the clone of `repo`.
    async fn review_folder(&self, repo: &str, folder: &Path) -> Response {
        let env: BTreeMap<String, String> = BTreeMap::new();
        match crate::reviews::check_folder(repo, folder, &env).await {
            Ok(top) => match self.store.set_review_folder(repo, &top) {
                Ok(()) => self.reviews_report(),
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            },
            Err(message) => Response::Error { message },
        }
    }

    /// `Request::ReviewPost`: post the review on GitHub as a comment.
    async fn review_post(&self, key: &str, body: &str, env: &BTreeMap<String, String>) -> Response {
        let Some(pr) = self.reviews.pr(key) else {
            return Response::Error {
                message: format!("{key} isn't in the list"),
            };
        };
        if body.trim().is_empty() {
            return Response::Error {
                message: "there's nothing to post".into(),
            };
        }
        match crate::reviews::post(&pr.url, body, env).await {
            Ok(()) => {
                if let Err(e) = self
                    .store
                    .set_review_posted(key, crate::session::now_secs())
                {
                    tracing::warn!(pr = %key, "saving the posted mark failed: {e:#}");
                }
                tracing::info!(pr = %key, "review posted");
                Response::Ok
            }
            Err(message) => Response::Error { message },
        }
    }

    /// `Request::ReviewDiscuss`: the session discussing a PR's review — the one already
    /// open, or a new one in the review's worktree that continues the reviewer's
    /// conversation (or, if its CLI can't, starts with the review as its first prompt).
    fn review_discuss(
        self: &Arc<Self>,
        key: &str,
        env: BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> anyhow::Result<Arc<Session>> {
        let pr = self
            .reviews
            .pr(key)
            .ok_or_else(|| anyhow::anyhow!("{key} isn't in the list"))?;
        let saved = self
            .store
            .pr_review(key)?
            .ok_or_else(|| anyhow::anyhow!("{} hasn't been reviewed yet", pr.short()))?;
        if let Some(open) = saved.session.as_deref().and_then(|id| self.find(id).ok()) {
            return Ok(open);
        }
        if !saved.worktree.is_dir() {
            anyhow::bail!(
                "the checkout this review ran in is gone; review {} again",
                pr.short()
            );
        }
        let registry = Registry::load(&self.paths.config_file())?;
        let adapter = registry
            .get(&saved.tool)
            .ok_or_else(|| anyhow::anyhow!("the tool `{}` is no longer configured", saved.tool))?;
        let name = harness_core::review::discuss_name(&pr);
        let chat_default =
            Settings::load_or_default(&self.paths.config_file()).chat && adapter.chat().is_some();
        let opts = LaunchOpts {
            cwd: saved.worktree.clone(),
            env,
            ..Default::default()
        };
        let can_continue = saved
            .conversation
            .as_deref()
            .is_some_and(|c| adapter.resume(c, &opts).is_some());
        let session = if can_continue {
            self.start(StartPlan {
                id: self.fresh_id(),
                name,
                auto_title: false,
                tool: saved.tool.clone(),
                adapter,
                opts,
                rows,
                cols,
                worktree: None,
                created_at: None,
                native_id: saved.conversation.clone(),
                history: Vec::new(),
                chat: chat_default,
            })?
        } else {
            self.new_session(
                saved.tool.clone(),
                LaunchOpts {
                    prompt: Some(harness_core::review::discuss_prompt(&pr, &saved.text)),
                    ..opts
                },
                Some(name),
                (rows, cols),
                None,
                chat_default,
            )?
        };
        self.store.set_review_session(key, Some(&session.id))?;
        Ok(session)
    }

    /// Move cards whose agent started working again or finished (see `auto_move`).
    fn move_cards(&self) {
        let todos = match self.store.todos() {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("reading the board failed: {e:#}");
                return;
            }
        };
        if !todos.iter().any(|t| t.session.is_some() && !t.done()) {
            return;
        }
        let sessions: Vec<_> = self.all_sessions().iter().map(|s| s.info()).collect();
        for t in &todos {
            if let Some((column, step)) = auto_move(t, &sessions) {
                if let Err(e) = self.store.auto_move_todo(t.id, column, step) {
                    tracing::warn!(todo = t.id, "moving the card failed: {e:#}");
                }
            }
        }
    }

    /// MCP servers for every session's folder plus `folders`.
    async fn mcp_report(&self, folders: Vec<PathBuf>, recheck: bool) -> harness_core::McpReport {
        let adapters = Registry::load(&self.paths.config_file())
            .unwrap_or_else(|e| {
                tracing::warn!("reading config failed: {e:#}");
                Registry::load(Path::new("/nonexistent")).unwrap_or_default()
            })
            .all();
        let sessions = self
            .all_sessions()
            .iter()
            .filter(|s| s.kind == SessionKind::Agent) // terminals have no MCP servers
            .map(|s| SessionRef {
                id: s.id.clone(),
                tool: s.tool.clone(),
                cwd: s.cwd.clone(),
            })
            .collect();
        self.mcp.report(adapters, folders, sessions, recheck).await
    }

    fn hook_event(&self, id: &str, token: &str, payload: &[u8]) -> Response {
        if token != self.token {
            return Response::Error {
                message: "bad hook token".into(),
            };
        }
        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned();
        let Some(session) = session else {
            return Response::Error {
                message: format!("no session `{id}`"),
            };
        };
        let Some(adapter) = &session.adapter else {
            return Response::Ok;
        };
        if session.kind == SessionKind::Terminal {
            return Response::Ok; // terminals have no status
        }
        if session.chat.is_some() {
            return Response::Ok; // a chat's status comes from the chat itself
        }
        match adapter.parse_hook(payload) {
            Ok(ev) => {
                tracing::debug!(session = %id, ?ev, "hook event");
                self.apply_status(&session, ev);
                Response::Ok
            }
            Err(e) => {
                tracing::debug!(session = %id, "unparseable hook event: {e:#}");
                Response::Error {
                    message: format!("{e:#}"),
                }
            }
        }
    }

    /// A status change reported by a session's agent (a hook event, or its chat): save it,
    /// tell watching clients, and notify if nobody is looking at it.
    fn apply_status(&self, session: &Arc<Session>, ev: StatusEvent) {
        let applied = session.apply(ev);
        if applied.changed {
            self.save(session);
        }
        if let Some(st) = applied.needs_you {
            let _ = self.events.send(Event::NeedsYou {
                session: session.info(),
                status: st,
            });
        }
        if let Some(st @ (Status::Waiting | Status::Done)) = applied.became {
            if session.attached() == 0 {
                self.needs_you(session, st);
            }
        }
    }

    /// A session moved to waiting / done while nobody was attached to it: OS notification,
    /// and a bell for clients attached to other sessions.
    fn needs_you(&self, s: &Session, status: Status) {
        let settings = Settings::load_or_default(&self.paths.config_file());
        let name = s.name();
        // A watching client (the Mac app) shows its own notifications.
        let app_notifies = self.notifying_watchers.load(Ordering::SeqCst) > 0;
        if settings.notifications.os && !app_notifies {
            let what = if status == Status::Waiting {
                "is waiting for you"
            } else {
                "is done"
            };
            let project = s
                .cwd
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.notifier.show(
                &format!("harness · {project}"),
                &format!("{name} ({}) {what}", s.tool),
            );
        }
        if settings.notifications.bell {
            let _ = self.bells.send(s.id.clone());
        }
    }

    fn new_session(
        self: &Arc<Self>,
        tool: String,
        mut opts: LaunchOpts,
        name: Option<String>,
        (rows, cols): (u16, u16),
        worktree: Option<Option<String>>,
        chat: bool,
    ) -> anyhow::Result<Arc<Session>> {
        // Re-read config each time so newly added custom tools work without a restart.
        let registry = Registry::load(&self.paths.config_file())?;
        let adapter = registry.get(&tool).ok_or_else(|| {
            anyhow::anyhow!(
                "unknown tool `{tool}` (known: {})",
                registry.ids().join(", ")
            )
        })?;
        if !opts.cwd.is_dir() {
            anyhow::bail!("folder {} does not exist", opts.cwd.display());
        }
        let adapter_can_chat = adapter.chat().is_some();
        let id = self.fresh_id();
        let created = match worktree {
            Some(branch) => Some(worktree::create(
                &opts.cwd,
                branch.as_deref(),
                &id,
                &self.paths.worktrees_dir(),
            )?),
            None => None,
        };
        if let Some(c) = &created {
            opts.cwd = c.cwd.clone();
        }
        // Explicit name > title from the first prompt > placeholder (replaced by the first
        // prompt typed later; a terminal keeps it).
        let placeholder = match &created {
            Some(c) => c.info.branch.clone(),
            None => opts
                .cwd
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| tool.clone()),
        };
        // A terminal in the home folder (the app's, which belong to no project): "Terminal".
        let at_home = std::env::var_os("HOME").is_some_and(|h| Path::new(&h) == opts.cwd);
        let (name, auto_title) = match name.filter(|n| !n.trim().is_empty()) {
            Some(n) => (n.trim().to_string(), false),
            None if adapter.kind() == SessionKind::Terminal && at_home => {
                ("Terminal".to_string(), false)
            }
            None if adapter.kind() == SessionKind::Terminal => (placeholder, false),
            None => match opts.prompt.as_deref().and_then(title_from_prompt) {
                Some(t) => (t, false),
                None => (placeholder, true),
            },
        };
        let plan = StartPlan {
            id,
            name,
            auto_title,
            tool,
            adapter,
            opts,
            rows,
            cols,
            worktree: created.as_ref().map(|c| c.info.clone()),
            created_at: None,
            native_id: None,
            history: Vec::new(),
            chat: chat && adapter_can_chat,
        };
        let res = self.start(plan);
        if let (Some(c), Ok(_)) = (&created, &res) {
            self.checkouts.forget(&c.info.repo);
        }
        if let (Err(_), Some(c)) = (&res, &created) {
            worktree::discard(c);
        }
        res
    }

    /// Start a session that isn't running (stopped by a daemon restart, or exited) again:
    /// with the tool's own resume command if it has one and we know the conversation id,
    /// otherwise as a fresh start of the same tool in the same folder. Keeps its id, name
    /// and place in the list. A terminal gets a fresh shell below its old output.
    fn resume(
        self: &Arc<Self>,
        old: &Arc<Session>,
        env: BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> anyhow::Result<Arc<Session>> {
        self.resume_as(old, env, rows, cols, None)
    }

    /// [`resume`](Self::resume), as a chat or in the tool's terminal view (`None`: as it
    /// was).
    fn resume_as(
        self: &Arc<Self>,
        old: &Arc<Session>,
        env: BTreeMap<String, String>,
        rows: u16,
        cols: u16,
        chat: Option<bool>,
    ) -> anyhow::Result<Arc<Session>> {
        let _one_at_a_time = self.resume_lock.lock().unwrap_or_else(|e| e.into_inner());
        // Someone else may have resumed (or removed) it meanwhile.
        let current = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&old.id)
            .cloned();
        let Some(current) = current else {
            anyhow::bail!("session {} was removed", old.id);
        };
        if current.is_running() {
            return Ok(current);
        }
        if !current.is_finished() {
            anyhow::bail!("{} is still shutting down; try again", current.name());
        }
        let registry = Registry::load(&self.paths.config_file())?;
        let adapter = registry.get(&current.tool).ok_or_else(|| {
            anyhow::anyhow!(
                "can't resume: the tool `{}` is no longer configured",
                current.tool
            )
        })?;
        let info = current.info();
        let chat = chat.unwrap_or(info.chat) && adapter.chat().is_some();
        // A chat's model can be changed from the chat.
        let model = match &current.chat {
            Some(c) => c.meta().model.or(info.model),
            None => info.model,
        };
        let history = match info.kind {
            SessionKind::Terminal => current.history_for_restart(),
            SessionKind::Agent => Vec::new(), // the tool redraws its own conversation
        };
        tracing::info!(session = %info.id, native_id = ?info.native_id, "resuming");
        self.start(StartPlan {
            id: info.id,
            name: info.name,
            auto_title: info.auto_title,
            tool: info.tool,
            adapter,
            opts: LaunchOpts {
                cwd: info.cwd,
                args: info.args,
                model,
                prompt: None,
                env,
                hook: None,
            },
            rows,
            cols,
            worktree: info.worktree,
            created_at: Some(info.created_at),
            native_id: info.native_id,
            history,
            chat,
        })
    }

    /// Start the agent process for a session and add it to the list (replacing an old entry
    /// with the same id).
    fn start(self: &Arc<Self>, plan: StartPlan) -> anyhow::Result<Arc<Session>> {
        let StartPlan {
            id,
            name,
            auto_title,
            tool,
            adapter,
            mut opts,
            rows,
            cols,
            worktree,
            created_at,
            native_id,
            history,
            chat,
        } = plan;
        let cwd = opts.cwd.clone();
        if !cwd.is_dir() {
            anyhow::bail!("folder {} does not exist (any more)", cwd.display());
        }
        if chat {
            return self.start_chat(StartPlan {
                id,
                name,
                auto_title,
                tool,
                adapter,
                opts,
                rows,
                cols,
                worktree,
                created_at,
                native_id,
                history,
                chat,
            });
        }
        let run_dir = self.paths.run_dir().join(&id);
        create_private_dir(&self.paths.run_dir())?;
        opts.hook = Some(SessionHook {
            program: harness_exe(),
            session_id: id.clone(),
            token: self.token.clone(),
            run_dir: run_dir.clone(),
        });
        // Resume the tool's conversation if it can; otherwise start it fresh.
        let resumed = native_id
            .as_deref()
            .and_then(|nid| adapter.resume(nid, &opts));
        let native_id = if resumed.is_some() { native_id } else { None };
        let mut spec = match resumed.map(Ok).unwrap_or_else(|| adapter.launch(&opts)) {
            Ok(spec) => spec,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&run_dir);
                return Err(e);
            }
        };
        if adapter.kind() == SessionKind::Agent {
            spec.env.insert(HOOK_TOKEN_ENV.into(), self.token.clone());
        }
        spec.env.insert(
            HOME_ENV.into(),
            self.paths.home.to_string_lossy().into_owned(),
        );
        let folder_hooks = self.acquire_hooks(&adapter, &cwd);
        let uses_hooks = folder_hooks || spec.launch_hooks;
        let dir = self.paths.scrollback_dir();
        let daemon = Arc::downgrade(self);
        let cleanup_dir = run_dir.clone();
        let spawned = Session::spawn(
            NewSession {
                id: id.clone(),
                name,
                auto_title,
                tool: tool.clone(),
                adapter,
                uses_hooks,
                spec,
                client_env: opts.env,
                rows,
                cols,
                model: opts.model,
                args: opts.args,
                worktree,
                created_at,
                native_id,
                history,
            },
            move |s| {
                if !s.is_removed() {
                    if let Err(e) = s.flush_scrollback(&dir) {
                        tracing::warn!(session = %s.id, "flushing scrollback failed: {e:#}");
                    }
                }
                let _ = std::fs::remove_dir_all(&cleanup_dir);
                let Some(d) = daemon.upgrade() else { return };
                if d.shutting_down.load(Ordering::SeqCst) {
                    return; // already recorded as stopped
                }
                if folder_hooks {
                    d.release_hooks(&s.tool, &s.cwd);
                }
                d.save(s);
            },
        );
        let session = match spawned {
            Ok(s) => s,
            Err(e) => {
                if folder_hooks {
                    self.release_hooks(&tool, &cwd);
                }
                let _ = std::fs::remove_dir_all(&run_dir);
                return Err(e);
            }
        };
        tracing::info!(session = %id, command = ?session.command, uses_hooks, "session started");
        self.save(&session);
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::clone(&session));
        Ok(session)
    }

    /// `x`: kill a session if it's running and take it off the list (and out of the
    /// database). With `delete_worktree`, also remove the git worktree harness made for it,
    /// unless that has uncommitted changes.
    async fn remove_session(&self, key: &str, delete_worktree: bool) -> anyhow::Result<()> {
        let s = self.find(key).map_err(|e| anyhow::anyhow!(e))?;
        s.mark_removed();
        s.kill();
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&s.id);
        // Kept as a past chat of its project (with its chat history, if it's a chat).
        let project = match &s.worktree {
            Some(w) => w.repo.clone(),
            None => project_root(&s.cwd),
        };
        self.store.remove(&s.id, &project)?;
        let side = self
            .chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&s.id);
        if let Some(c) = side {
            if let Err(e) = c.save(&self.paths.chats_dir()) {
                tracing::warn!(session = %s.id, "saving the chat failed: {e:#}");
            }
        }
        self.summaries.forget(&s.id);
        // A card it was working on goes back to "To do" (unless it's done).
        if let Err(e) = self.store.unlink_todos(&s.id) {
            tracing::warn!(session = %s.id, "unlinking to-dos failed: {e:#}");
        }
        let _ = std::fs::remove_file(self.paths.scrollback_dir().join(format!("{}.log", s.id)));
        tracing::info!(session = %s.id, "session removed");
        let Some(wt) = s.worktree.clone().filter(|_| delete_worktree) else {
            return Ok(());
        };
        // Let the agent exit and its hooks be cleaned up first (they live in the
        // worktree; git would count them as changes).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !s.is_finished() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let cwd = s.cwd.clone();
        tokio::task::spawn_blocking(move || {
            let top = worktree::top_of(&cwd).unwrap_or(cwd);
            worktree::remove(&wt, &top).map_err(|e| {
                anyhow::anyhow!(
                    "the session is gone, but its worktree was kept: {e} \
                     (it's at {}, branch {})",
                    top.display(),
                    wt.branch
                )
            })
        })
        .await?
    }

    fn fresh_id(&self) -> String {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let id: String = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
            if !sessions.contains_key(&id) {
                return id;
            }
        }
    }
}

impl Daemon {
    /// Raw attach: stream the agent's terminal to the client and the client's keys to the agent
    /// until the client disconnects (detach) or the agent exits.
    async fn attach<R, W>(
        &self,
        session: Arc<Session>,
        rows: u16,
        cols: u16,
        quiet: bool,
        mut reader: BufReader<R>,
        mut write: W,
    ) -> anyhow::Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let start = session.attach(rows, cols);
        let resp = Response::Attached {
            session: session.info(),
        };
        write.write_all(&encode_line(&resp)?).await?;
        write.write_all(&start.replay).await?;
        if let Some(msg) = start.ended {
            write.write_all(ended_message(&msg).as_bytes()).await?;
            return Ok(());
        }

        session.client_attached();
        self.save(&session);
        let _guard = DetachGuard(Arc::clone(&session));
        tracing::info!(session = %session.id, "client attached");
        let mut rx = start.rx;
        let mut bells = self.bells.subscribe();
        // Where the agent's output is, so a bell never lands inside an escape sequence.
        let mut safe = SafePoint::default();
        safe.feed(&start.replay);
        let mut bell_due = false;
        let mut buf = vec![0u8; 8 * 1024];
        loop {
            if bell_due && safe.safe() {
                write.write_all(b"\x07").await?;
                bell_due = false;
            }
            tokio::select! {
                n = reader.read(&mut buf) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if session.write_input(&buf[..n]) {
                            self.save(&session); // titled from the first typed line
                        }
                    }
                },
                bell = bells.recv() => match bell {
                    Ok(id) if id != session.id && !quiet => bell_due = true,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {}
                },
                msg = rx.recv() => match msg {
                    Ok(Output::Data(bytes)) => {
                        safe.feed(&bytes);
                        write.write_all(&bytes).await?
                    }
                    Ok(Output::Exited(code)) => {
                        let msg = match code {
                            Some(c) => format!("session exited with code {c}"),
                            None => "session was killed".into(),
                        };
                        write.write_all(ended_message(&msg).as_bytes()).await?;
                        break;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let redraw = session.resync(&mut rx);
                        safe = SafePoint::default();
                        safe.feed(&redraw);
                        write.write_all(&redraw).await?;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        write.flush().await?;
        tracing::info!(session = %session.id, "client detached");
        Ok(())
    }
}

impl Daemon {
    /// `Request::Watch`: send events as they happen until the client hangs up.
    async fn watch<R, W>(
        &self,
        notifications: bool,
        mut reader: BufReader<R>,
        mut write: W,
    ) -> anyhow::Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut events = self.events.subscribe();
        write.write_all(&encode_line(&Response::Ok)?).await?;
        let _counted = notifications.then(|| CountGuard::new(&self.notifying_watchers));
        let mut buf = [0u8; 256];
        loop {
            tokio::select! {
                n = reader.read(&mut buf) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {} // nothing to read from a watcher; ignore
                },
                ev = events.recv() => match ev {
                    Ok(ev) => write.write_all(&encode_line(&ev)?).await?,
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        Ok(())
    }
}

#[path = "server_chat.rs"]
mod chat_ops;

/// Counts something for as long as it lives.
struct CountGuard(Arc<AtomicUsize>);

impl CountGuard {
    fn new(n: &Arc<AtomicUsize>) -> Self {
        n.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(n))
    }
}

impl Drop for CountGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct DetachGuard(Arc<Session>);

impl Drop for DetachGuard {
    fn drop(&mut self) {
        self.0.client_detached();
    }
}

fn ended_message(msg: &str) -> String {
    format!("\r\n\x1b[0m[harness: {msg}]\r\n")
}

/// The harness binary, which hooks run as `harness hook-event`.
fn harness_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("harness"))
}
