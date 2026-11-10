//! The daemon: owns sessions and serves clients over the Unix socket.

use crate::session::{NewSession, Output, Session};
use harness_adapters::Registry;
use harness_core::paths::Paths;
use harness_core::protocol::encode_line;
use harness_core::{LaunchOpts, Request, Response};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, Notify};

const FLUSH_INTERVAL: Duration = Duration::from_secs(5);

pub struct Daemon {
    paths: Paths,
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    shutdown: Notify,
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

    let daemon = Arc::new(Daemon {
        paths: paths.clone(),
        sessions: Mutex::new(BTreeMap::new()),
        shutdown: Notify::new(),
    });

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
    for s in daemon.all_sessions() {
        s.kill();
    }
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

        if let Request::Attach { id, cols, rows } = req {
            return match self.find(&id) {
                Ok(session) => attach(session, rows, cols, reader, write).await,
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
                env,
                cols,
                rows,
            } => match self.new_session(tool, args, cwd, name, env, cols, rows) {
                Ok(s) => Response::Created { session: s.info() },
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            },
            Request::Resize { id, cols, rows } => match self.find(&id) {
                Ok(s) => {
                    s.resize(rows, cols);
                    Response::Ok
                }
                Err(message) => Response::Error { message },
            },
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
            Request::Attach { .. } => Response::Error {
                message: "attach is handled separately".into(),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn new_session(
        self: &Arc<Self>,
        tool: String,
        args: Vec<String>,
        cwd: std::path::PathBuf,
        name: Option<String>,
        env: BTreeMap<String, String>,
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
        if !cwd.is_dir() {
            anyhow::bail!("folder {} does not exist", cwd.display());
        }
        let spec = adapter.launch(&LaunchOpts {
            cwd: cwd.clone(),
            args,
        })?;
        let id = self.fresh_id();
        let name = name.unwrap_or_else(|| {
            cwd.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| tool.clone())
        });
        let dir = self.paths.scrollback_dir();
        let session = Session::spawn(
            NewSession {
                id: id.clone(),
                name,
                tool,
                spec,
                client_env: env,
                rows,
                cols,
            },
            move |s| {
                if let Err(e) = s.flush_scrollback(&dir) {
                    tracing::warn!(session = %s.id, "flushing scrollback failed: {e:#}");
                }
            },
        )?;
        tracing::info!(session = %id, command = ?session.command, "session started");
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

/// Raw attach: stream the agent's terminal to the client and the client's keys to the agent
/// until the client disconnects (detach) or the agent exits.
async fn attach<R, W>(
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
    if let Some(code) = start.exited {
        write.write_all(exit_message(code).as_bytes()).await?;
        return Ok(());
    }

    session.client_attached();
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
                    write.write_all(exit_message(code).as_bytes()).await?;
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

struct DetachGuard(Arc<Session>);

impl Drop for DetachGuard {
    fn drop(&mut self) {
        self.0.client_detached();
    }
}

fn exit_message(code: Option<i32>) -> String {
    match code {
        Some(c) => format!("\r\n\x1b[0m[harness: session exited with code {c}]\r\n"),
        None => "\r\n\x1b[0m[harness: session was killed]\r\n".to_string(),
    }
}
