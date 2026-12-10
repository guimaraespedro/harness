//! One agent process running in a PTY, owned by the daemon.

use crate::chat::ChatSide;
use crate::input::LineTracker;
use crate::vt::{VirtualTerminal, Vt100Terminal};
use harness_core::title::title_from_prompt;
use harness_core::{
    Adapter, ScreenSnapshot, SessionInfo, SessionKind, SessionState, SpawnSpec, Status,
    StatusEvent, WorktreeInfo, SESSION_ID_ENV,
};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
    /// Output has arrived since the process started.
    output_seen: bool,
    /// A hook reported a finished turn since the process started (or it's a resumed
    /// conversation, which has finished turns behind it).
    turn_done: bool,
}

/// The live process side of a session. Absent for sessions restored from the database.
struct Pty {
    input: Mutex<mpsc::Sender<Vec<u8>>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

pub struct Session {
    pub id: String,
    pub tool: String,
    pub cwd: PathBuf,
    pub command: Vec<String>,
    pub created_at: u64,
    pub model: Option<String>,
    pub args: Vec<String>,
    pub worktree: Option<WorktreeInfo>,
    pub kind: SessionKind,
    pub adapter: Option<Arc<dyn Adapter>>,
    /// Status comes from the tool's hooks (otherwise from output activity).
    pub uses_hooks: bool,
    name: Mutex<Title>,
    /// Watch what's typed for the first prompt (tools whose hooks don't report prompts).
    typed: Mutex<Option<LineTracker>>,
    /// The user removed it (`x`): don't save it again.
    removed: AtomicBool,
    /// The process has exited and its exit handler has run (hooks released etc.). Always
    /// true for sessions restored from the database.
    finished: AtomicBool,
    state: Mutex<SessionState>,
    attached: AtomicUsize,
    /// Bytes of output so far (since this process started): a summary taken at one count
    /// is current while the count hasn't moved.
    output_seq: AtomicU64,
    activity: Mutex<Activity>,
    term: Mutex<TermState>,
    tx: broadcast::Sender<Output>,
    pty: Option<Pty>,
    /// A chat (M13): its conversation, and its process while it runs.
    pub chat: Option<Arc<ChatSide>>,
}

/// A session's name, and whether it's still a placeholder the first prompt replaces.
struct Title {
    name: String,
    auto: bool,
}

/// What applying a hook event did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// Anything worth saving changed.
    pub changed: bool,
    /// The status changed to this.
    pub became: Option<Status>,
    /// The agent started waiting for the user or finished a turn (even if, finishing
    /// while someone watches, it's recorded as seen).
    pub needs_you: Option<Status>,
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
    /// `name` is a placeholder: replace it with a title from the first prompt.
    pub auto_title: bool,
    pub tool: String,
    pub adapter: Arc<dyn Adapter>,
    pub uses_hooks: bool,
    pub spec: SpawnSpec,
    pub client_env: BTreeMap<String, String>,
    pub rows: u16,
    pub cols: u16,
    pub model: Option<String>,
    pub args: Vec<String>,
    pub worktree: Option<WorktreeInfo>,
    /// When resuming: the original start time and the tool's conversation id.
    pub created_at: Option<u64>,
    pub native_id: Option<String>,
    /// Output shown above the new process's (a restarted terminal's old scrollback).
    pub history: Vec<u8>,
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
        let kind = req.adapter.kind();
        if kind == SessionKind::Agent {
            cmd.env(SESSION_ID_ENV, &req.id);
        } else {
            // An agent started by hand inside a terminal must not report its status as
            // the terminal's (nor inherit a session id from the client's environment).
            cmd.env_remove(SESSION_ID_ENV);
            cmd.env_remove(harness_core::HOOK_TOKEN_ENV);
        }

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

        let track_input = req.auto_title && !(req.uses_hooks && req.adapter.prompts_in_hooks());
        let session = Arc::new(Session::new(
            SessionInfo {
                id: req.id,
                name: req.name,
                tool: req.tool,
                cwd: req.spec.cwd.clone(),
                command,
                created_at: req.created_at.unwrap_or_else(now_secs),
                state: SessionState::Running,
                attached: 0,
                status: Status::Idle,
                status_since: now_secs(),
                native_id: req.native_id,
                model: req.model,
                args: req.args,
                auto_title: req.auto_title,
                worktree: req.worktree,
                kind,
                // A resumed conversation has finished turns behind it.
                finished_turn: req.created_at.is_some(),
                chat: false,
            },
            Some(req.adapter),
            req.uses_hooks,
            Box::new(Vt100Terminal::new(size.rows, size.cols)),
            Some(Pty {
                input: Mutex::new(input_tx),
                master: Mutex::new(pair.master),
                killer: Mutex::new(killer),
            }),
            None,
            true,
        ));
        if track_input {
            *lock(&session.typed) = Some(LineTracker::default());
        }
        if !req.history.is_empty() {
            // Before the reader thread starts, so it lands above the new output.
            session.on_output(&req.history);
        }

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
                s.finished.store(true, Ordering::SeqCst);
            })?;

        Ok(session)
    }

    /// Start a chat (M13): the agent runs with pipes instead of a terminal, and what it
    /// says goes to `on_events` (in order, on a background thread). `on_exit` runs once its
    /// process has ended: its exit code, whether we stopped it, the end of its stderr.
    pub fn spawn_chat(
        req: NewSession,
        side: Arc<ChatSide>,
        codec: Box<dyn harness_core::ChatCodec>,
        on_events: impl Fn(&Arc<Session>, Vec<harness_core::chat::ChatEvent>) + Send + 'static,
        on_exit: impl FnOnce(&Arc<Session>, Option<i32>, bool, String) + Send + 'static,
    ) -> anyhow::Result<Arc<Session>> {
        let mut command = vec![req.spec.program.clone()];
        command.extend(req.spec.args.iter().cloned());
        let session = Arc::new(Session::new(
            SessionInfo {
                id: req.id,
                name: req.name,
                tool: req.tool,
                cwd: req.spec.cwd.clone(),
                command,
                created_at: req.created_at.unwrap_or_else(now_secs),
                state: SessionState::Running,
                attached: 0,
                status: Status::Idle,
                status_since: now_secs(),
                native_id: req.native_id,
                model: req.model,
                args: req.args,
                auto_title: req.auto_title,
                worktree: req.worktree,
                kind: SessionKind::Agent,
                finished_turn: req.created_at.is_some(),
                chat: true,
            },
            Some(req.adapter),
            true,
            Box::new(Vt100Terminal::new(req.rows.max(1), req.cols.max(1))),
            None,
            Some(Arc::clone(&side)),
            true,
        ));
        lock(&session.activity).hooks_seen = true;
        let for_events = Arc::clone(&session);
        let for_exit = Arc::clone(&session);
        side.start(
            &req.spec,
            &req.client_env,
            codec,
            move |events| on_events(&for_events, events),
            move |code, expected, stderr| {
                let s = for_exit;
                *lock(&s.state) = SessionState::Exited { code };
                let _ = s.tx.send(Output::Exited(code));
                on_exit(&s, code, expected, stderr);
                s.finished.store(true, Ordering::SeqCst);
            },
        )?;
        Ok(session)
    }

    /// A session from a previous daemon run: no process, just its saved screen.
    pub fn restored(
        info: SessionInfo,
        adapter: Option<Arc<dyn Adapter>>,
        rows: u16,
        cols: u16,
        saved_output: &[u8],
        chat: Option<Arc<ChatSide>>,
    ) -> Arc<Session> {
        let mut vt = Vt100Terminal::new(rows.max(1), cols.max(1));
        vt.process(saved_output);
        let uses_hooks = chat.is_some();
        let s = Session::new(info, adapter, uses_hooks, Box::new(vt), None, chat, false);
        // Kept (not re-flushed: not dirty) so a restarted terminal can show it again.
        lock(&s.term).raw.extend(saved_output);
        Arc::new(s)
    }

    fn new(
        info: SessionInfo,
        adapter: Option<Arc<dyn Adapter>>,
        uses_hooks: bool,
        vt: Box<dyn VirtualTerminal>,
        pty: Option<Pty>,
        chat: Option<Arc<ChatSide>>,
        live: bool,
    ) -> Session {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Session {
            id: info.id,
            tool: info.tool,
            cwd: info.cwd,
            command: info.command,
            created_at: info.created_at,
            model: info.model,
            args: info.args,
            worktree: info.worktree,
            kind: info.kind,
            adapter,
            uses_hooks,
            name: Mutex::new(Title {
                name: info.name,
                auto: info.auto_title,
            }),
            typed: Mutex::new(None),
            removed: AtomicBool::new(false),
            finished: AtomicBool::new(!live),
            state: Mutex::new(info.state),
            attached: AtomicUsize::new(0),
            output_seq: AtomicU64::new(0),
            activity: Mutex::new(Activity {
                status: info.status,
                since: info.status_since,
                native_id: info.native_id,
                hooks_seen: false,
                last_output: Instant::now(),
                last_output_secs: info.status_since,
                output_seen: false,
                turn_done: info.finished_turn,
            }),
            term: Mutex::new(TermState {
                vt,
                raw: VecDeque::new(),
                dirty: false,
            }),
            tx,
            pty,
            chat,
        }
    }

    fn on_output(&self, bytes: &[u8]) {
        let mut term = lock(&self.term);
        term.vt.process(bytes);
        term.raw.extend(bytes);
        let excess = term.raw.len().saturating_sub(RAW_SCROLLBACK_BYTES);
        term.raw.drain(..excess);
        term.dirty = true;
        self.output_seq
            .fetch_add(bytes.len() as u64, Ordering::SeqCst);
        // No receivers is fine: nobody is attached.
        let _ = self.tx.send(Output::Data(Arc::from(bytes)));
        drop(term);
        let mut a = lock(&self.activity);
        a.last_output = Instant::now();
        a.last_output_secs = now_secs();
        a.output_seen = true;
    }

    pub fn state(&self) -> SessionState {
        lock(&self.state).clone()
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state(), SessionState::Running)
    }

    /// Status as the user should see it right now, since when, and whether the agent has
    /// finished a turn since it started.
    fn effective_status(&self) -> (Status, u64, bool) {
        if self.kind == SessionKind::Terminal {
            // Terminals have no status, only alive or not; their age is since they opened.
            return (Status::Idle, self.created_at, false);
        }
        let a = lock(&self.activity);
        if self.chat.is_some() {
            // Status comes from the chat itself, which says when a turn ends.
            return (a.status, a.since, a.turn_done);
        }
        let quiet = a.last_output.elapsed();
        if !self.uses_hooks || !a.hooks_seen {
            // No hooks: it worked (printed) and has gone quiet.
            if quiet < ACTIVITY_WINDOW {
                return (Status::Running, a.last_output_secs, a.turn_done);
            }
            return (
                Status::Idle,
                a.last_output_secs,
                a.turn_done || a.output_seen,
            );
        }
        if a.status == Status::Running && quiet >= RUNNING_SILENCE {
            // Most likely interrupted: it stopped working.
            return (Status::Idle, a.last_output_secs, true);
        }
        (a.status, a.since, a.turn_done)
    }

    pub fn name(&self) -> String {
        lock(&self.name).name.clone()
    }

    /// Rename (by the user): no automatic title after this.
    pub fn rename(&self, name: &str) {
        let mut t = lock(&self.name);
        t.name = name.to_string();
        t.auto = false;
        *lock(&self.typed) = None;
    }

    /// Title the session from `prompt` if it still has a placeholder name. Returns true
    /// if it was renamed.
    pub fn title_from(&self, prompt: &str) -> bool {
        let mut t = lock(&self.name);
        if !t.auto {
            return false;
        }
        let Some(title) = title_from_prompt(prompt) else {
            return false;
        };
        t.name = title;
        t.auto = false;
        *lock(&self.typed) = None;
        true
    }

    pub fn mark_removed(&self) {
        self.removed.store(true, Ordering::SeqCst);
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    pub fn is_removed(&self) -> bool {
        self.removed.load(Ordering::SeqCst)
    }

    pub fn info(&self) -> SessionInfo {
        let (status, status_since, finished_turn) = self.effective_status();
        let (name, auto_title) = {
            let t = lock(&self.name);
            (t.name.clone(), t.auto)
        };
        SessionInfo {
            id: self.id.clone(),
            name,
            tool: self.tool.clone(),
            cwd: self.cwd.clone(),
            command: self.command.clone(),
            created_at: self.created_at,
            state: self.state(),
            attached: self.attached.load(Ordering::SeqCst),
            status,
            status_since,
            native_id: lock(&self.activity).native_id.clone(),
            model: self.model.clone(),
            args: self.args.clone(),
            auto_title,
            worktree: self.worktree.clone(),
            kind: self.kind,
            finished_turn,
            chat: self.chat.is_some(),
        }
    }

    /// Apply a hook event.
    pub fn apply(&self, ev: StatusEvent) -> Applied {
        let mut out = Applied::default();
        if let Some(p) = &ev.prompt {
            out.changed |= self.title_from(p);
        }
        let attached = self.attached() > 0;
        let mut a = lock(&self.activity);
        out.changed |= !a.hooks_seen;
        a.hooks_seen = true;
        if let Some(id) = ev.native_id {
            if a.native_id.as_deref() != Some(id.as_str()) {
                a.native_id = Some(id);
                out.changed = true;
            }
        }
        if let Some(mut st) = ev.status {
            if ev.only_from.is_some_and(|from| from != a.status) {
                return out;
            }
            let asked = st;
            if asked == Status::Done {
                a.turn_done = true;
            }
            // Finishing while you watch: you've already seen it.
            if st == Status::Done && attached {
                st = Status::Idle;
            }
            if asked != a.status && matches!(asked, Status::Waiting | Status::Done) {
                out.needs_you = Some(asked);
            }
            if st != a.status {
                a.status = st;
                a.since = now_secs();
                out.changed = true;
                out.became = Some(st);
            }
        }
        out
    }

    /// Clients currently attached.
    pub fn attached(&self) -> usize {
        self.attached.load(Ordering::SeqCst) + self.chat.as_ref().map_or(0, |c| c.viewers())
    }

    /// Someone is looking at it: anything finished is now seen. Returns whether that
    /// changed its status.
    pub fn seen(&self) -> bool {
        let mut a = lock(&self.activity);
        if a.status == Status::Done {
            a.status = Status::Idle;
            a.since = now_secs();
            return true;
        }
        false
    }

    /// The agent did something (a chat event): it's been active just now.
    pub fn touch(&self) {
        let mut a = lock(&self.activity);
        a.last_output = Instant::now();
        a.last_output_secs = now_secs();
        a.output_seen = true;
    }

    pub fn size(&self) -> (u16, u16) {
        lock(&self.term).vt.size()
    }

    /// Resize the PTY and the emulator.
    pub fn resize(&self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(1), cols.max(1));
        let mut term = lock(&self.term);
        if self.chat.is_some() {
            term.vt.resize(rows, cols); // only the size the chat is drawn at
            return;
        }
        if !self.is_running() {
            return; // keep the final screen as it was drawn
        }
        if term.vt.size() == (rows, cols) {
            return; // nothing to tell the agent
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

    /// Type bytes into the agent. Returns true if this titled the session (its first
    /// typed line, for tools whose hooks don't report prompts).
    pub fn write_input(&self, bytes: &[u8]) -> bool {
        if let Some(pty) = &self.pty {
            let _ = lock(&pty.input).send(bytes.to_vec());
        }
        let lines = match lock(&self.typed).as_mut() {
            Some(t) => t.feed(bytes),
            None => return false,
        };
        lines.iter().any(|l| self.title_from(l))
    }

    /// What a fresh shell replacing this terminal shows above its prompt: the old output
    /// as plain, coloured lines (no full-screen app or input modes carried over), then a
    /// marker line.
    pub fn history_for_restart(&self) -> Vec<u8> {
        let term = lock(&self.term);
        let raw: Vec<u8> = term.raw.iter().copied().collect();
        let (rows, cols) = term.vt.size();
        drop(term);
        crate::vt::history_for_restart(&raw, rows, cols)
    }

    /// How much the session has printed (see `output_seq`).
    pub fn output_seq(&self) -> u64 {
        match &self.chat {
            Some(c) => c.meta().rev,
            None => self.output_seq.load(Ordering::SeqCst),
        }
    }

    /// Its output so far as plain text lines (scrollback, then the main screen).
    pub fn plain_history(&self) -> String {
        if let Some(c) = &self.chat {
            return c.plain();
        }
        let term = lock(&self.term);
        let raw: Vec<u8> = term.raw.iter().copied().collect();
        let (rows, cols) = term.vt.size();
        drop(term);
        crate::vt::plain_history(&raw, rows, cols)
    }

    pub fn screen_text(&self) -> String {
        lock(&self.term).vt.text()
    }

    pub fn snapshot(&self, scroll: usize) -> ScreenSnapshot {
        if let Some(c) = &self.chat {
            let (rows, cols) = self.size();
            return c.screen(rows, cols, scroll);
        }
        lock(&self.term).vt.snapshot(scroll)
    }

    pub fn kill(&self) {
        if let Some(c) = &self.chat {
            if self.is_running() {
                c.kill();
            }
        }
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
