//! The daemon: owns sessions and serves clients over the Unix socket.

use crate::session::{NewSession, Output, Session};
use crate::store::Store;
use harness_adapters::Registry;
use harness_core::paths::{Paths, HOME_ENV};
use harness_core::protocol::encode_line;
use harness_core::{
    shell_quote, Adapter, HookGuard, HookTarget, LaunchOpts, Request, Response, SessionHook,
    SessionState, HOOK_TOKEN_ENV,
};
use harness_mcp::{McpManager, SessionRef};
use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, Notify};

const FLUSH_INTERVAL: Duration = Duration::from_secs(5);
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
    });
    daemon.cleanup_stale_hooks();
    // Files generated for sessions of a previous run; those sessions are gone.
    let _ = std::fs::remove_dir_all(paths.run_dir());
    daemon.restore_sessions();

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
            sessions.insert(
                id,
                Session::restored(s.info, adapter, s.rows, s.cols, &output),
            );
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
    }

    /// Find a session by exact id, exact name, or unique id prefix.
    fn find(&self, key: &str) -> Result<Arc<Session>, String> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = sessions.get(key) {
            return Ok(Arc::clone(s));
        }
        let matches: Vec<_> = sessions
            .values()
            .filter(|s| s.name == key || s.id.starts_with(key))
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

        if let Request::Attach { id, cols, rows } = req {
            return match self.find(&id) {
                Ok(session) => self.attach(session, rows, cols, reader, write).await,
                Err(message) => {
                    write
                        .write_all(&encode_line(&Response::Error { message })?)
                        .await?;
                    Ok(())
                }
            };
        }

        let resp = self.handle_request(req);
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
            } => match self.new_session(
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
                cols,
                rows,
            ) {
                Ok(s) => Response::Created { session: s.info() },
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            },
            Request::Resize { id, cols, rows } => match self.find(&id) {
                Ok(s) => {
                    s.resize(rows, cols);
                    self.save(&s);
                    Response::Ok
                }
                Err(message) => Response::Error { message },
            },
            Request::Screen { id } => match self.find(&id) {
                Ok(s) => Response::Screen {
                    screen: s.snapshot(),
                },
                Err(message) => Response::Error { message },
            },
            Request::HookEvent {
                session,
                token,
                payload,
            } => self.hook_event(&session, &token, payload.as_bytes()),
            Request::Kill { id } => match self.find(&id) {
                Ok(s) => {
                    s.kill();
                    Response::Ok
                }
                Err(message) => Response::Error { message },
            },
            Request::Shutdown => {
                self.shutdown.notify_one();
                Response::Ok
            }
            Request::Attach { .. } | Request::Mcp { .. } => Response::Error {
                message: "handled separately".into(),
            },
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
        match adapter.parse_hook(payload) {
            Ok(ev) => {
                tracing::debug!(session = %id, ?ev, "hook event");
                if session.apply(ev) {
                    self.save(&session);
                }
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

    fn new_session(
        self: &Arc<Self>,
        tool: String,
        mut opts: LaunchOpts,
        name: Option<String>,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<Arc<Session>> {
        // Re-read config each time so newly added custom tools work without a restart.
        let registry = Registry::load(&self.paths.config_file())?;
        let adapter = registry.get(&tool).ok_or_else(|| {
            anyhow::anyhow!(
                "unknown tool `{tool}` (known: {})",
                registry.ids().join(", ")
            )
        })?;
        let cwd = opts.cwd.clone();
        if !cwd.is_dir() {
            anyhow::bail!("folder {} does not exist", cwd.display());
        }
        let id = self.fresh_id();
        let run_dir = self.paths.run_dir().join(&id);
        create_private_dir(&self.paths.run_dir())?;
        opts.hook = Some(SessionHook {
            program: harness_exe(),
            session_id: id.clone(),
            token: self.token.clone(),
            run_dir: run_dir.clone(),
        });
        let mut spec = match adapter.launch(&opts) {
            Ok(spec) => spec,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&run_dir);
                return Err(e);
            }
        };
        spec.env.insert(HOOK_TOKEN_ENV.into(), self.token.clone());
        spec.env.insert(
            HOME_ENV.into(),
            self.paths.home.to_string_lossy().into_owned(),
        );
        let name = name.unwrap_or_else(|| {
            cwd.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| tool.clone())
        });
        let folder_hooks = self.acquire_hooks(&adapter, &cwd);
        let uses_hooks = folder_hooks || spec.launch_hooks;
        let dir = self.paths.scrollback_dir();
        let daemon = Arc::downgrade(self);
        let cleanup_dir = run_dir.clone();
        let spawned = Session::spawn(
            NewSession {
                id: id.clone(),
                name,
                tool: tool.clone(),
                adapter,
                uses_hooks,
                spec,
                client_env: opts.env,
                rows,
                cols,
            },
            move |s| {
                if let Err(e) = s.flush_scrollback(&dir) {
                    tracing::warn!(session = %s.id, "flushing scrollback failed: {e:#}");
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
        let mut buf = vec![0u8; 8 * 1024];
        loop {
            tokio::select! {
                n = reader.read(&mut buf) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => session.write_input(&buf[..n]),
                },
                msg = rx.recv() => match msg {
                    Ok(Output::Data(bytes)) => write.write_all(&bytes).await?,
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
