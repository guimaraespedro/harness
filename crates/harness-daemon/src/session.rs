//! One agent process running in a PTY, owned by the daemon.

use crate::vt::{VirtualTerminal, Vt100Terminal};
use harness_core::{
    Adapter, ScreenSnapshot, SessionInfo, SessionState, SpawnSpec, Status, StatusEvent,
    SESSION_ID_ENV,
};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// Raw output kept in memory per session (and flushed to `~/.harness/scrollback/`).
pub const RAW_SCROLLBACK_BYTES: usize = 1024 * 1024;
const BROADCAST_CAPACITY: usize = 4096;

/// Tools without hooks (or whose hooks haven't reported yet): "running" while output
/// arrived this recently.
const ACTIVITY_WINDOW: Duration = Duration::from_secs(3);
/// Tools with hooks: a "running" session with no output for this long was most likely
/// interrupted (Claude Code fires no hook when you press Esc); show it as idle.
const RUNNING_SILENCE: Duration = Duration::from_secs(30);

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

/// Status as reported by hooks, plus when output was last seen.
struct Activity {
    status: Status,
    since: u64,
    native_id: Option<String>,
    /// A hook event has arrived, so the hooks work. Until then (and forever if the CLI
    /// skips them, e.g. Gemini in an untrusted folder), status comes from output activity.
    hooks_seen: bool,
    last_output: Instant,
    last_output_secs: u64,
}

/// The live process side of a session. Absent for sessions restored from the database.
struct Pty {
    input: Mutex<mpsc::Sender<Vec<u8>>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

pub struct Session {
    pub id: String,
    pub name: String,
    pub tool: String,
    pub cwd: PathBuf,
    pub command: Vec<String>,
    pub created_at: u64,
    pub adapter: Option<Arc<dyn Adapter>>,
    /// Status comes from the tool's hooks (otherwise from output activity).
    pub uses_hooks: bool,
    state: Mutex<SessionState>,
    attached: AtomicUsize,
    activity: Mutex<Activity>,
    term: Mutex<TermState>,
    tx: broadcast::Sender<Output>,
    pty: Option<Pty>,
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
    /// The session isn't running: show this and end the attach.
    pub ended: Option<String>,
}

pub struct NewSession {
    pub id: String,
    pub name: String,
    pub tool: String,
    pub adapter: Arc<dyn Adapter>,
    pub uses_hooks: bool,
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
        cmd.env(SESSION_ID_ENV, &req.id);

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| anyhow::anyhow!("could not start `{}`: {e}", req.spec.program))?;
        // Drop our copy of the slave so we see EOF when the agent exits.
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let killer = child.clone_killer();
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();

        let mut command = vec![req.spec.program.clone()];
        command.extend(req.spec.args.iter().cloned());

        let session = Arc::new(Session::new(
            SessionInfo {
                id: req.id,
                name: req.name,
                tool: req.tool,
                cwd: req.spec.cwd.clone(),
                command,
                created_at: now_secs(),
                state: SessionState::Running,
                attached: 0,
                status: Status::Idle,
                status_since: now_secs(),
                native_id: None,
            },
            Some(req.adapter),
            req.uses_hooks,
            Box::new(Vt100Terminal::new(size.rows, size.cols)),
            Some(Pty {
                input: Mutex::new(input_tx),
                master: Mutex::new(pair.master),
                killer: Mutex::new(killer),
            }),
        ));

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

    /// A session from a previous daemon run: no process, just its saved screen.
    pub fn restored(
        info: SessionInfo,
        adapter: Option<Arc<dyn Adapter>>,
        rows: u16,
        cols: u16,
        saved_output: &[u8],
    ) -> Arc<Session> {
        let mut vt = Vt100Terminal::new(rows.max(1), cols.max(1));
        vt.process(saved_output);
        let uses_hooks = false;
        Arc::new(Session::new(info, adapter, uses_hooks, Box::new(vt), None))
    }

    fn new(
        info: SessionInfo,
        adapter: Option<Arc<dyn Adapter>>,
        uses_hooks: bool,
        vt: Box<dyn VirtualTerminal>,
        pty: Option<Pty>,
    ) -> Session {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Session {
            id: info.id,
            name: info.name,
            tool: info.tool,
            cwd: info.cwd,
            command: info.command,
            created_at: info.created_at,
            adapter,
            uses_hooks,
            state: Mutex::new(info.state),
            attached: AtomicUsize::new(0),
            activity: Mutex::new(Activity {
                status: info.status,
                since: info.status_since,
                native_id: info.native_id,
                hooks_seen: false,
                last_output: Instant::now(),
                last_output_secs: info.status_since,
            }),
            term: Mutex::new(TermState {
                vt,
                raw: VecDeque::new(),
                dirty: false,
            }),
            tx,
            pty,
        }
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
        drop(term);
        let mut a = lock(&self.activity);
        a.last_output = Instant::now();
        a.last_output_secs = now_secs();
    }

    pub fn state(&self) -> SessionState {
        lock(&self.state).clone()
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state(), SessionState::Running)
    }

    /// Status as the user should see it right now.
    fn effective_status(&self) -> (Status, u64) {
        let a = lock(&self.activity);
        let quiet = a.last_output.elapsed();
        if !self.uses_hooks || !a.hooks_seen {
            let st = if quiet < ACTIVITY_WINDOW {
                Status::Running
            } else {
                Status::Idle
            };
            return (st, a.last_output_secs);
        }
        if a.status == Status::Running && quiet >= RUNNING_SILENCE {
            return (Status::Idle, a.last_output_secs);
        }
        (a.status, a.since)
    }

    pub fn info(&self) -> SessionInfo {
        let (status, status_since) = self.effective_status();
        SessionInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            tool: self.tool.clone(),
            cwd: self.cwd.clone(),
            command: self.command.clone(),
            created_at: self.created_at,
            state: self.state(),
            attached: self.attached.load(Ordering::SeqCst),
            status,
            status_since,
            native_id: lock(&self.activity).native_id.clone(),
        }
    }

    /// Apply a hook event. Returns true if anything changed.
    pub fn apply(&self, ev: StatusEvent) -> bool {
        let attached = self.attached.load(Ordering::SeqCst) > 0;
        let mut a = lock(&self.activity);
        let mut changed = !a.hooks_seen;
        a.hooks_seen = true;
        if let Some(id) = ev.native_id {
            if a.native_id.as_deref() != Some(id.as_str()) {
                a.native_id = Some(id);
                changed = true;
            }
        }
        if let Some(mut st) = ev.status {
            if ev.only_from.is_some_and(|from| from != a.status) {
                return changed;
            }
            // Finishing while you watch: you've already seen it.
            if st == Status::Done && attached {
                st = Status::Idle;
            }
            if st != a.status {
                a.status = st;
                a.since = now_secs();
                changed = true;
            }
        }
        changed
    }

    pub fn size(&self) -> (u16, u16) {
        lock(&self.term).vt.size()
    }

    /// Resize the PTY and the emulator.
    pub fn resize(&self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(1), cols.max(1));
        let mut term = lock(&self.term);
        if !self.is_running() {
            return; // keep the final screen as it was drawn
        }
        term.vt.resize(rows, cols);
        if let Some(pty) = &self.pty {
            let size = PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            };
            if let Err(e) = lock(&pty.master).resize(size) {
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
        let ended = match self.state() {
            SessionState::Running => None,
            SessionState::Exited { code: Some(c) } => Some(format!("session exited with code {c}")),
            SessionState::Exited { code: None } => Some("session was killed".into()),
            SessionState::Stopped => {
                Some("this session stopped when the harness daemon stopped".into())
            }
        };
        drop(term);
        AttachStart { replay, rx, ended }
    }

    /// After a client fell too far behind: fresh subscription + full redraw.
    pub fn resync(&self, rx: &mut broadcast::Receiver<Output>) -> Vec<u8> {
        let term = lock(&self.term);
        *rx = self.tx.subscribe();
        let mut out = b"\x1b[H\x1b[2J".to_vec();
        out.extend(term.vt.replay(false));
        out
    }

    /// A client attached: anything finished is now seen.
    pub fn client_attached(&self) -> bool {
        self.attached.fetch_add(1, Ordering::SeqCst);
        let mut a = lock(&self.activity);
        if a.status == Status::Done {
            a.status = Status::Idle;
            a.since = now_secs();
            return true;
        }
        false
    }

    pub fn client_detached(&self) {
        self.attached.fetch_sub(1, Ordering::SeqCst);
    }

    /// Type bytes into the agent.
    pub fn write_input(&self, bytes: &[u8]) {
        if let Some(pty) = &self.pty {
            let _ = lock(&pty.input).send(bytes.to_vec());
        }
    }

    pub fn screen_text(&self) -> String {
        lock(&self.term).vt.text()
    }

    pub fn snapshot(&self) -> ScreenSnapshot {
        lock(&self.term).vt.snapshot()
    }

    pub fn kill(&self) {
        if let Some(pty) = &self.pty {
            if let Err(e) = lock(&pty.killer).kill() {
                tracing::warn!(session = %self.id, "kill failed: {e}");
            }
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
