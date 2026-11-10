//! One agent process running in a PTY, owned by the daemon.

use crate::vt::{VirtualTerminal, Vt100Terminal};
use harness_core::{SessionInfo, SessionState, SpawnSpec};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use tokio::sync::broadcast;

/// Raw output kept in memory per session (and flushed to `~/.harness/scrollback/`).
pub const RAW_SCROLLBACK_BYTES: usize = 1024 * 1024;
const BROADCAST_CAPACITY: usize = 4096;

/// Events streamed to attached clients.
#[derive(Debug, Clone)]
pub enum Output {
    Data(Arc<[u8]>),
    Exited(Option<i32>),
}

struct TermState {
    vt: Box<dyn VirtualTerminal>,
    raw: VecDeque<u8>,
    dirty: bool,
}

pub struct Session {
    pub id: String,
    pub name: String,
    pub tool: String,
    pub cwd: PathBuf,
    pub command: Vec<String>,
    pub created_at: u64,
    state: Mutex<SessionState>,
    attached: AtomicUsize,
    term: Mutex<TermState>,
    tx: broadcast::Sender<Output>,
    input: Mutex<mpsc::Sender<Vec<u8>>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

/// Lock a mutex, recovering from poisoning: one panicking thread must not take the whole
/// daemon down.
fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What an attaching client gets: the screen so far, plus a live stream (if still running).
pub struct AttachStart {
    pub replay: Vec<u8>,
    pub rx: broadcast::Receiver<Output>,
    pub exited: Option<Option<i32>>,
}

pub struct NewSession {
    pub id: String,
    pub name: String,
    pub tool: String,
    pub spec: SpawnSpec,
    pub client_env: BTreeMap<String, String>,
    pub rows: u16,
    pub cols: u16,
}

impl Session {
    /// Start the agent in a new PTY. `on_exit` runs (on a background thread) once the
    /// agent's output has ended and it has exited.
    pub fn spawn(
        req: NewSession,
        on_exit: impl FnOnce(&Arc<Session>) + Send + 'static,
    ) -> anyhow::Result<Arc<Session>> {
        let size = PtySize {
            rows: req.rows.max(1),
            cols: req.cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system().openpty(size)?;

        let mut cmd = CommandBuilder::new(&req.spec.program);
        cmd.args(&req.spec.args);
        cmd.cwd(&req.spec.cwd);
        if !req.client_env.is_empty() {
            cmd.env_clear();
            for (k, v) in &req.client_env {
                cmd.env(k, v);
            }
        }
        for (k, v) in &req.spec.env {
            cmd.env(k, v);
        }
        if cmd.get_env("TERM").is_none() {
            cmd.env("TERM", "xterm-256color");
        }
        cmd.env("HARNESS_SESSION_ID", &req.id);

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| anyhow::anyhow!("could not start `{}`: {e}", req.spec.program))?;
        // Drop our copy of the slave so we see EOF when the agent exits.
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let killer = child.clone_killer();
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();

        let mut command = vec![req.spec.program.clone()];
        command.extend(req.spec.args.iter().cloned());

        let session = Arc::new(Session {
            id: req.id,
            name: req.name,
            tool: req.tool,
            cwd: req.spec.cwd.clone(),
            command,
            created_at: now_secs(),
            state: Mutex::new(SessionState::Running),
            attached: AtomicUsize::new(0),
            term: Mutex::new(TermState {
                vt: Box::new(Vt100Terminal::new(size.rows, size.cols)),
                raw: VecDeque::new(),
                dirty: false,
            }),
            tx,
            input: Mutex::new(input_tx),
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
        });

        // Writer thread: PTY writes can block, so they never happen on the async runtime.
        std::thread::Builder::new()
            .name(format!("pty-writer-{}", session.id))
            .spawn(move || {
                while let Ok(bytes) = input_rx.recv() {
                    if writer
                        .write_all(&bytes)
                        .and_then(|_| writer.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })?;

        // Reader thread: feeds the terminal emulator and broadcasts to attached clients.
        let s = Arc::clone(&session);
        std::thread::Builder::new()
            .name(format!("pty-reader-{}", session.id))
            .spawn(move || {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => s.on_output(&buf[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                let code = match child.wait() {
                    Ok(status) if status.signal().is_none() => Some(status.exit_code() as i32),
                    Ok(_) => None,
                    Err(e) => {
                        tracing::warn!(session = %s.id, "wait failed: {e}");
                        None
                    }
                };
                tracing::info!(session = %s.id, ?code, "agent exited");
                {
                    let term = lock(&s.term);
                    *lock(&s.state) = SessionState::Exited { code };
                    let _ = s.tx.send(Output::Exited(code));
                    drop(term);
                }
                on_exit(&s);
            })?;

        Ok(session)
    }

    fn on_output(&self, bytes: &[u8]) {
        let mut term = lock(&self.term);
        term.vt.process(bytes);
        term.raw.extend(bytes);
        let excess = term.raw.len().saturating_sub(RAW_SCROLLBACK_BYTES);
        term.raw.drain(..excess);
        term.dirty = true;
        // No receivers is fine: nobody is attached.
        let _ = self.tx.send(Output::Data(Arc::from(bytes)));
    }

    pub fn state(&self) -> SessionState {
        lock(&self.state).clone()
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state(), SessionState::Running)
    }

    pub fn info(&self) -> SessionInfo {
        SessionInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            tool: self.tool.clone(),
            cwd: self.cwd.clone(),
            command: self.command.clone(),
            created_at: self.created_at,
            state: self.state(),
            attached: self.attached.load(Ordering::SeqCst),
        }
    }

    /// Resize the PTY and the emulator.
    pub fn resize(&self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(1), cols.max(1));
        let mut term = lock(&self.term);
        term.vt.resize(rows, cols);
        if self.is_running() {
            let size = PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            };
            if let Err(e) = lock(&self.master).resize(size) {
                tracing::warn!(session = %self.id, "resize failed: {e}");
            }
        }
    }

    /// Resize to the client's terminal, then snapshot the screen and subscribe to new
    /// output atomically (no output is lost or duplicated in between).
    pub fn attach(&self, rows: u16, cols: u16) -> AttachStart {
        self.resize(rows, cols);
        let term = lock(&self.term);
        let replay = term.vt.replay(true);
        let rx = self.tx.subscribe();
        let exited = match self.state() {
            SessionState::Running => None,
            SessionState::Exited { code } => Some(code),
        };
        drop(term);
        AttachStart { replay, rx, exited }
    }

    /// After a client fell too far behind: fresh subscription + full redraw.
    pub fn resync(&self, rx: &mut broadcast::Receiver<Output>) -> Vec<u8> {
        let term = lock(&self.term);
        *rx = self.tx.subscribe();
        let mut out = b"\x1b[H\x1b[2J".to_vec();
        out.extend(term.vt.replay(false));
        out
    }

    pub fn client_attached(&self) {
        self.attached.fetch_add(1, Ordering::SeqCst);
    }

    pub fn client_detached(&self) {
        self.attached.fetch_sub(1, Ordering::SeqCst);
    }

    /// Type bytes into the agent.
    pub fn write_input(&self, bytes: &[u8]) {
        let _ = lock(&self.input).send(bytes.to_vec());
    }

    pub fn screen_text(&self) -> String {
        lock(&self.term).vt.text()
    }

    pub fn kill(&self) {
        if let Err(e) = lock(&self.killer).kill() {
            tracing::warn!(session = %self.id, "kill failed: {e}");
        }
    }

    /// Write the raw output buffer to `<dir>/<id>.log` if it changed since the last flush.
    pub fn flush_scrollback(&self, dir: &Path) -> anyhow::Result<()> {
        let data: Vec<u8> = {
            let mut term = lock(&self.term);
            if !term.dirty {
                return Ok(());
            }
            term.dirty = false;
            term.raw.iter().copied().collect()
        };
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{}.log.tmp", self.id));
        std::fs::write(&tmp, &data)?;
        std::fs::rename(&tmp, dir.join(format!("{}.log", self.id)))?;
        Ok(())
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
