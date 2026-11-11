//! Shared helpers for end-to-end tests: the real `harness` binary, driven through a
//! pseudo-terminal exactly as a user's terminal would, with the fake agent standing in for
//! a real AI CLI.
#![allow(dead_code)]

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const TIMEOUT: Duration = Duration::from_secs(15);

pub fn harness_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_harness"))
}

pub fn fakeagent_bin() -> PathBuf {
    let path = harness_bin().with_file_name("fakeagent");
    if !path.exists() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = Command::new(cargo)
            .args(["build", "-q", "-p", "fakeagent"])
            .status()
            .expect("run cargo build -p fakeagent");
        assert!(status.success(), "building fakeagent failed");
    }
    path
}

/// An isolated harness home with the fake agent registered as a custom tool.
pub struct TestEnv {
    pub home: tempfile::TempDir,
    pub workdir: tempfile::TempDir,
    /// Extra environment for every harness process (and so the daemon and agents).
    pub env: Vec<(String, String)>,
}

impl TestEnv {
    pub fn new() -> Self {
        let home = tempfile::Builder::new().prefix("h").tempdir().unwrap();
        let workdir = tempfile::Builder::new().prefix("proj").tempdir().unwrap();
        let config = serde_json::json!({
            "tools": { "fakeagent": {
                "command": fakeagent_bin(),
                "resume_args": ["--resume", "{id}"],
            }}
        });
        std::fs::write(home.path().join("config.json"), config.to_string()).unwrap();
        // OS notifications go to a file instead of the notification center.
        let notify_log = home.path().join("notifications.log");
        Self {
            home,
            workdir,
            env: vec![(
                "HARNESS_NOTIFY_LOG".into(),
                notify_log.to_string_lossy().into_owned(),
            )],
        }
    }

    /// OS notifications the daemon sent so far (`title\tbody` lines).
    pub fn notifications(&self) -> Vec<String> {
        std::fs::read_to_string(self.home.path().join("notifications.log"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    /// Write `~/.harness/config.json` (keeping the fake agent registered).
    pub fn set_config(&self, extra: serde_json::Value) {
        let mut config = serde_json::json!({
            "tools": { "fakeagent": {
                "command": fakeagent_bin(),
                "resume_args": ["--resume", "{id}"],
            }}
        });
        if let (Some(c), Some(e)) = (config.as_object_mut(), extra.as_object()) {
            c.extend(e.clone());
        }
        std::fs::write(self.home.path().join("config.json"), config.to_string()).unwrap();
    }

    /// Like `new`, but `harness new claude|codex|gemini|opencode` run the fake agent
    /// instead of the real CLI. They go through the real adapters, hooks included; the
    /// fake agent fires each CLI's hooks the way that CLI would.
    pub fn with_fake_tools() -> Self {
        let mut env = Self::new();
        for tool in ["CLAUDE", "CODEX", "GEMINI", "OPENCODE"] {
            env.env.push((
                format!("HARNESS_{tool}_BIN"),
                fakeagent_bin().to_string_lossy().into_owned(),
            ));
        }
        env
    }

    pub fn with_fake_claude() -> Self {
        Self::with_fake_tools()
    }

    pub fn cmd(&self, args: &[&str]) -> std::process::Output {
        self.cmd_in(self.workdir.path(), args)
    }

    pub fn cmd_in(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        Command::new(harness_bin())
            .args(args)
            .env("HARNESS_HOME", self.home.path())
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .output()
            .unwrap()
    }

    pub fn sessions(&self) -> Vec<serde_json::Value> {
        let out = self.cmd(&["ls", "--json"]);
        assert!(out.status.success(), "ls failed: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// Run `harness <args>` inside a fresh pseudo-terminal (a "terminal window").
    pub fn terminal(&self, args: &[&str]) -> Terminal {
        self.terminal_sized(args, 24, 80)
    }

    pub fn terminal_sized(&self, args: &[&str], rows: u16, cols: u16) -> Terminal {
        Terminal::spawn(
            self.home.path(),
            self.workdir.path(),
            &self.env,
            args,
            rows,
            cols,
        )
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = self.cmd(&["daemon", "--stop"]);
    }
}

/// A pseudo-terminal running a harness client, with a VT emulator playing the role of
/// the user's terminal application.
pub struct Terminal {
    master: Option<Box<dyn MasterPty + Send>>,
    master_fd: i32,
    child: Box<dyn Child + Send + Sync>,
    screen: Arc<Mutex<vt100::Parser>>,
    raw: Arc<Mutex<Vec<u8>>>,
    stop_reader: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl Terminal {
    pub fn spawn(
        home: &Path,
        cwd: &Path,
        env: &[(String, String)],
        args: &[&str],
        rows: u16,
        cols: u16,
    ) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(harness_bin());
        cmd.args(args);
        cmd.cwd(cwd);
        cmd.env("HARNESS_HOME", home);
        cmd.env("TERM", "xterm-256color");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            rows.try_into().unwrap(),
            cols.try_into().unwrap(),
            5000,
        )));
        let raw = Arc::new(Mutex::new(Vec::new()));
        let stop_reader = Arc::new(AtomicBool::new(false));
        let master_fd = pair.master.as_raw_fd().unwrap();
        let reader = {
            let screen = Arc::clone(&screen);
            let raw = Arc::clone(&raw);
            let stop = Arc::clone(&stop_reader);
            // Poll with a timeout so the thread can be stopped and its (duplicated) master
            // fd closed: only then does the pty really hang up, like a closed window.
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                while !stop.load(Ordering::SeqCst) {
                    let mut pfd = libc::pollfd {
                        fd: master_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    if unsafe { libc::poll(&mut pfd, 1, 20) } <= 0 {
                        continue;
                    }
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            screen.lock().unwrap().process(&buf[..n]);
                            raw.lock().unwrap().extend_from_slice(&buf[..n]);
                        }
                    }
                }
            })
        };
        Self {
            master: Some(pair.master),
            master_fd,
            child,
            screen,
            raw,
            stop_reader,
            reader: Some(reader),
        }
    }

    pub fn type_text(&mut self, text: &str) {
        // Write straight to the master fd: portable-pty's writer types Ctrl-D when dropped,
        // which a real terminal window never does.
        let mut bytes = text.as_bytes();
        while !bytes.is_empty() {
            let n = unsafe { libc::write(self.master_fd, bytes.as_ptr().cast(), bytes.len()) };
            assert!(n > 0, "write to pty failed");
            bytes = &bytes[n as usize..];
        }
    }

    pub fn visible(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    /// Visible screen plus everything that scrolled off the top.
    pub fn everything(&self) -> String {
        let p = self.screen.lock().unwrap();
        let mut s = String::new();
        let _ = p.screen().write_contents_formatted_basic(
            &mut s,
            vt100::capture::BasicFormattedCaptureRange::Full(&mut Default::default()),
        );
        vt100::capture::basic_formatted_to_plain(&s).collect()
    }

    pub fn wait_for(&self, needle: &str) {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if self.visible().contains(needle) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "timed out waiting for {needle:?} on screen. Screen was:\n{}",
            self.visible()
        );
    }

    pub fn wait_exit(&mut self) -> portable_pty::ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("client did not exit. Screen was:\n{}", self.visible());
    }

    pub fn raw_text(&self) -> String {
        String::from_utf8_lossy(&self.raw.lock().unwrap()).into_owned()
    }

    /// How much raw output there is so far (a mark for [`raw_since`](Self::raw_since)).
    pub fn raw_len(&self) -> usize {
        self.raw.lock().unwrap().len()
    }

    /// Raw output written after `mark`.
    pub fn raw_since(&self, mark: usize) -> String {
        String::from_utf8_lossy(&self.raw.lock().unwrap()[mark..]).into_owned()
    }

    /// Look at the terminal's screen (cells, colours, cursor).
    pub fn with_screen<R>(&self, f: impl FnOnce(&vt100::Screen) -> R) -> R {
        f(self.screen.lock().unwrap().screen())
    }

    /// Resize the terminal window (the client gets SIGWINCH).
    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.screen
            .lock()
            .unwrap()
            .set_size(rows.try_into().unwrap(), cols.try_into().unwrap());
        if let Some(m) = &self.master {
            m.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        }
    }

    pub fn wait_gone(&self, needle: &str) {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if !self.visible().contains(needle) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "timed out waiting for {needle:?} to go away. Screen was:\n{}",
            self.visible()
        );
    }

    /// Close the terminal window: the pty goes away and the client gets SIGHUP.
    pub fn close_window(mut self) {
        self.stop_reader.store(true, Ordering::SeqCst);
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
        self.master.take();
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if self.child.try_wait().unwrap().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("client survived its terminal closing");
    }

    pub fn kill_client(mut self) {
        if let Some(pid) = self.child.process_id() {
            unsafe {
                libc::kill(pid as i32, libc::SIGKILL);
            }
        }
        self.wait_exit();
    }
}

pub fn only_session(env: &TestEnv) -> serde_json::Value {
    let sessions = env.sessions();
    assert_eq!(sessions.len(), 1, "expected one session: {sessions:?}");
    sessions.into_iter().next().unwrap()
}

pub fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting until {what}");
}
