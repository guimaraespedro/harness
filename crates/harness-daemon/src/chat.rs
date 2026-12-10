//! The daemon's side of a chat (M13): the conversation (kept across runs of the agent's
//! process and daemon restarts), the process itself (pipes, one JSON message per line),
//! and the chat drawn as text for the terminal dashboard.

use crate::vt::{VirtualTerminal, Vt100Terminal};
use harness_core::chat::{
    footer_lines, terminal_frame, text_lines, ChatCommand, ChatEvent, ChatItem, ChatMeta,
    ChatState, Effects, SavedChat,
};
use harness_core::{ChatCodec, ScreenSnapshot, SpawnSpec};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use tokio::sync::watch;

/// The end of what the agent printed on stderr, kept to say why it stopped.
const STDERR_TAIL: usize = 2000;

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One run of the agent's process.
struct Proc {
    input: mpsc::Sender<String>,
    codec: Arc<Mutex<Box<dyn ChatCodec>>>,
    pid: u32,
    /// We're stopping it on purpose (kill, switching views): no "it ended" note.
    expected: Arc<AtomicBool>,
}

/// A chat: shared by every run of its process, so clients following it keep following it
/// when it's continued.
pub struct ChatSide {
    pub id: String,
    pub cwd: PathBuf,
    /// What to call the agent ("Claude").
    pub agent: String,
    state: Mutex<ChatState>,
    rev: watch::Sender<u64>,
    proc: Mutex<Option<Proc>>,
    /// Clients showing it (the app's chat view, the dashboard's pane).
    viewers: AtomicUsize,
    /// Changed since it was last saved.
    dirty: AtomicBool,
    /// The text version, for the dashboard's preview: (rev, cols, lines).
    text: Mutex<Option<(u64, u16, Vec<String>)>>,
}

impl ChatSide {
    pub fn new(id: &str, cwd: &Path, agent: &str, state: ChatState) -> Arc<Self> {
        let rev = state.rev();
        Arc::new(Self {
            id: id.to_string(),
            cwd: cwd.to_path_buf(),
            agent: agent.to_string(),
            state: Mutex::new(state),
            rev: watch::channel(rev).0,
            proc: Mutex::new(None),
            viewers: AtomicUsize::new(0),
            dirty: AtomicBool::new(false),
            text: Mutex::new(None),
        })
    }

    fn file(dir: &Path, id: &str) -> PathBuf {
        dir.join(format!("{id}.json"))
    }

    /// The saved history of chat `id`, if there is one.
    pub fn load(dir: &Path, id: &str) -> Option<SavedChat> {
        let text = std::fs::read_to_string(Self::file(dir, id)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Save its history if it changed.
    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        if !self.dirty.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        let saved = lock(&self.state).saved();
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{}.json.tmp", self.id));
        std::fs::write(&tmp, serde_json::to_vec(&saved)?)?;
        std::fs::rename(&tmp, Self::file(dir, &self.id))?;
        Ok(())
    }

    pub fn delete_saved(dir: &Path, id: &str) {
        let _ = std::fs::remove_file(Self::file(dir, id));
    }

    /// Change the conversation.
    pub fn with<T>(&self, f: impl FnOnce(&mut ChatState) -> T) -> T {
        f(&mut lock(&self.state))
    }

    /// Tell everyone following it that it changed.
    pub fn changed(&self) {
        self.dirty.store(true, Ordering::SeqCst);
        let rev = lock(&self.state).rev();
        self.rev.send_replace(rev);
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.rev.subscribe()
    }

    pub fn everything(&self) -> (Vec<ChatItem>, ChatMeta) {
        let st = lock(&self.state);
        (st.items().to_vec(), st.meta())
    }

    pub fn changed_since(&self, rev: u64) -> (Vec<ChatItem>, ChatMeta) {
        let st = lock(&self.state);
        (st.changed_since(rev), st.meta())
    }

    pub fn meta(&self) -> ChatMeta {
        lock(&self.state).meta()
    }

    pub fn is_live(&self) -> bool {
        lock(&self.proc).is_some()
    }

    pub fn viewers(&self) -> usize {
        self.viewers.load(Ordering::SeqCst)
    }

    pub fn viewer(self: &Arc<Self>) -> ViewerGuard {
        self.viewers.fetch_add(1, Ordering::SeqCst);
        ViewerGuard(Arc::clone(self))
    }

    /// Tell the agent these things. Fails if its process isn't running.
    pub fn write(&self, cmds: &[ChatCommand]) -> Result<(), String> {
        if cmds.is_empty() {
            return Ok(());
        }
        let p = lock(&self.proc);
        let Some(p) = p.as_ref() else {
            return Err("the chat isn't running".into());
        };
        let mut codec = lock(&p.codec);
        for cmd in cmds {
            for line in codec.encode(cmd) {
                p.input
                    .send(line)
                    .map_err(|_| "the chat's process has ended".to_string())?;
            }
        }
        Ok(())
    }

    /// Stop the process: close its input (it ends once it's done) and ask it to quit.
    pub fn kill(&self) {
        let p = lock(&self.proc).take();
        if let Some(p) = p {
            p.expected.store(true, Ordering::SeqCst);
            drop(p.input);
            // SAFETY: plain kill(2) on a pid we started (it can't have been reused while
            // its waiter thread hasn't reaped it).
            unsafe {
                libc::kill(p.pid as i32, libc::SIGTERM);
            }
        }
    }

    /// The chat as text lines (cached per change and width).
    fn lines(&self, cols: u16) -> Vec<String> {
        let rev = lock(&self.state).rev();
        if let Some((r, c, lines)) = lock(&self.text).as_ref() {
            if *r == rev && *c == cols {
                return lines.clone();
            }
        }
        let (mut lines, meta) = {
            let st = lock(&self.state);
            (text_lines(st.items(), &self.cwd, cols as usize), st.meta())
        };
        let foot = footer_lines(&meta, &self.agent, &self.cwd, cols as usize);
        if !foot.is_empty() {
            lines.push(String::new());
            lines.extend(foot);
        }
        *lock(&self.text) = Some((rev, cols, lines.clone()));
        lines
    }

    /// The chat as a screen (the dashboard's preview), `scroll` lines up from the end.
    pub fn screen(&self, rows: u16, cols: u16, scroll: usize) -> ScreenSnapshot {
        let mut vt = Vt100Terminal::new(rows.max(1), cols.max(1));
        let text = self.lines(cols).join("\r\n");
        vt.process(b"\x1b[?25l");
        vt.process(text.as_bytes());
        vt.snapshot(scroll)
    }

    /// The chat as plain text (for summaries when the agent's own record can't be read).
    pub fn plain(&self) -> String {
        let lines = self.lines(100);
        let mut out = String::new();
        for l in lines {
            let mut esc = false;
            for c in l.chars() {
                match (esc, c) {
                    (false, '\x1b') => esc = true,
                    (true, c) if c.is_ascii_alphabetic() => esc = false,
                    (true, _) => {}
                    (false, c) => out.push(c),
                }
            }
            out.push('\n');
        }
        out
    }

    /// A full redraw for a terminal of `size` showing the chat and `input` in its box.
    pub fn frame(&self, input: &str, size: (u16, u16)) -> Vec<u8> {
        let st = lock(&self.state);
        terminal_frame(st.items(), &st.meta(), &self.agent, &self.cwd, input, size)
    }

    /// Start the agent's process for this chat. Each batch of events it prints goes to
    /// `on_events`; `on_exit` runs once it has ended (with its exit code, whether we stopped
    /// it, and the end of its stderr).
    pub fn start(
        self: &Arc<Self>,
        spec: &SpawnSpec,
        client_env: &BTreeMap<String, String>,
        mut codec: Box<dyn ChatCodec>,
        on_events: impl Fn(Vec<ChatEvent>) + Send + 'static,
        on_exit: impl FnOnce(Option<i32>, bool, String) + Send + 'static,
    ) -> anyhow::Result<()> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if !client_env.is_empty() {
            cmd.env_clear();
            cmd.envs(client_env);
        }
        cmd.envs(&spec.env);
        // Hooks harness installed for other sessions in this folder must not report this
        // one's status (it comes from the chat itself).
        cmd.env_remove(harness_core::SESSION_ID_ENV);
        cmd.env_remove(harness_core::HOOK_TOKEN_ENV);
        let mut child = cmd
            .spawn()
            .map_err(|e| anyhow::anyhow!("could not start `{}`: {e}", spec.program))?;
        let pid = child.id();
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stdout"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stderr"))?;
        let (tx, rx) = mpsc::channel::<String>();
        for line in codec.hello() {
            let _ = tx.send(line);
        }
        let codec = Arc::new(Mutex::new(codec));
        let expected = Arc::new(AtomicBool::new(false));
        *lock(&self.proc) = Some(Proc {
            input: tx,
            codec: Arc::clone(&codec),
            pid,
            expected: Arc::clone(&expected),
        });
        self.with(|st| st.started());
        self.changed();

        std::thread::Builder::new()
            .name(format!("chat-writer-{}", self.id))
            .spawn(move || {
                while let Ok(line) = rx.recv() {
                    if stdin
                        .write_all(line.as_bytes())
                        .and_then(|_| stdin.write_all(b"\n"))
                        .and_then(|_| stdin.flush())
                        .is_err()
                    {
                        break;
                    }
                }
                // Dropping stdin tells the agent there's nothing more.
            })?;
        let tail = Arc::new(Mutex::new(String::new()));
        let tail_w = Arc::clone(&tail);
        std::thread::Builder::new()
            .name(format!("chat-stderr-{}", self.id))
            .spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut t = lock(&tail_w);
                    t.push_str(&String::from_utf8_lossy(&buf[..n]));
                    let excess = t.len().saturating_sub(STDERR_TAIL);
                    if excess > 0 {
                        let cut = (excess..t.len())
                            .find(|i| t.is_char_boundary(*i))
                            .unwrap_or(t.len());
                        t.drain(..cut);
                    }
                }
            })?;
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name(format!("chat-reader-{}", self.id))
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    let events = lock(&codec).parse(&line);
                    if !events.is_empty() {
                        on_events(events);
                    }
                }
                let code = match child.wait() {
                    Ok(st) => st.code(),
                    Err(e) => {
                        tracing::warn!(chat = %me.id, "wait failed: {e}");
                        None
                    }
                };
                // Only forget the process if it's still this one (not a newer run).
                {
                    let mut p = lock(&me.proc);
                    if p.as_ref().is_some_and(|p| p.pid == pid) {
                        *p = None;
                    }
                }
                let stderr = lock(&tail).trim().to_string();
                tracing::info!(chat = %me.id, ?code, "chat process ended");
                on_exit(code, expected.load(Ordering::SeqCst), stderr);
            })?;
        Ok(())
    }

    /// What ending means for the conversation.
    pub fn ended(&self, code: Option<i32>, expected: bool, stderr: &str) -> Effects {
        let last = stderr.lines().last().unwrap_or("").to_string();
        let fx = self.with(|st| st.ended(code, expected, &last));
        self.changed();
        fx
    }
}

/// Counts a client showing the chat for as long as it lives.
pub struct ViewerGuard(Arc<ChatSide>);

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.0.viewers.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Keys typed into a chat shown as a terminal (the dashboard's pane, `harness attach`).
#[derive(Debug, Default)]
pub struct LineEditor {
    pub input: String,
    /// Bytes of an unfinished UTF-8 character.
    partial: Vec<u8>,
}

/// What a key typed into a chat's terminal view asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyAction {
    Send(String),
    /// `1`–`9` with an empty box while a question waits.
    Choose(usize),
    Stop,
}

impl LineEditor {
    /// Handle typed bytes; `asking`: a question is waiting (digits answer it).
    pub fn feed(&mut self, bytes: &[u8], asking: bool) -> Vec<KeyAction> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            i += 1;
            match b {
                b'\r' | b'\n' => {
                    let text = std::mem::take(&mut self.input);
                    if !text.trim().is_empty() {
                        out.push(KeyAction::Send(text));
                    }
                }
                0x7f | 0x08 => {
                    self.input.pop();
                }
                0x15 => self.input.clear(),
                0x03 => {
                    if self.input.is_empty() {
                        out.push(KeyAction::Stop);
                    }
                    self.input.clear();
                }
                0x1b => {
                    // An escape sequence (arrows, focus, mouse…) is skipped; Esc alone stops.
                    match bytes.get(i) {
                        Some(b'[') | Some(b'O') => {
                            i += 1;
                            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                                i += 1;
                            }
                            i += 1;
                        }
                        Some(_) => {}
                        None => out.push(KeyAction::Stop),
                    }
                }
                b'1'..=b'9' if asking && self.input.is_empty() => {
                    out.push(KeyAction::Choose((b - b'0') as usize));
                }
                b if b < 0x20 => {}
                b => {
                    self.partial.push(b);
                    match std::str::from_utf8(&self.partial) {
                        Ok(s) => {
                            self.input.push_str(s);
                            self.partial.clear();
                        }
                        Err(e) if e.error_len().is_some() => self.partial.clear(),
                        Err(_) => {} // wait for the rest of the character
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_into_a_chat() {
        let mut e = LineEditor::default();
        assert!(e.feed(b"hi there", false).is_empty());
        assert_eq!(e.input, "hi there");
        e.feed(b"\x7f\x7f\x7f\x7f\x7f\x7f", false);
        assert_eq!(e.input, "hi");
        assert_eq!(e.feed(b"!\r", false), vec![KeyAction::Send("hi!".into())]);
        assert!(e.input.is_empty());
        assert!(e.feed(b"\r", false).is_empty(), "nothing to send");
        assert_eq!(e.feed(b"2", true), vec![KeyAction::Choose(2)]);
        assert!(e.feed(b"2", false).is_empty());
        assert_eq!(e.input, "2");
        e.feed(b"\x15", false);
        assert_eq!(e.feed(b"\x1b[A\x1b[1;5C", false), vec![]);
        assert_eq!(e.feed(b"\x1b", false), vec![KeyAction::Stop]);
        assert_eq!(e.feed(b"\x03", false), vec![KeyAction::Stop]);
        e.feed("caf\u{e9}".as_bytes(), false);
        assert_eq!(e.input, "café");
        let bytes = "ü".as_bytes();
        e.feed(&bytes[..1], false);
        e.feed(&bytes[1..], false);
        assert_eq!(e.input, "caféü");
    }
}
