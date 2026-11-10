//! End-to-end tests: the real `harness` binary, driven through a pseudo-terminal exactly as
//! a user's terminal would, with the fake agent standing in for a real AI CLI.

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(15);

fn harness_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_harness"))
}

fn fakeagent_bin() -> PathBuf {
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
struct TestEnv {
    home: tempfile::TempDir,
    workdir: tempfile::TempDir,
}

impl TestEnv {
    fn new() -> Self {
        let home = tempfile::Builder::new().prefix("h").tempdir().unwrap();
        let workdir = tempfile::Builder::new().prefix("proj").tempdir().unwrap();
        let config = serde_json::json!({
            "tools": { "fakeagent": {
                "command": fakeagent_bin(),
                "resume_args": ["--resume", "{id}"],
            }}
        });
        std::fs::write(home.path().join("config.json"), config.to_string()).unwrap();
        Self { home, workdir }
    }

    fn cmd(&self, args: &[&str]) -> std::process::Output {
        Command::new(harness_bin())
            .args(args)
            .env("HARNESS_HOME", self.home.path())
            .current_dir(self.workdir.path())
            .output()
            .unwrap()
    }

    fn sessions(&self) -> Vec<serde_json::Value> {
        let out = self.cmd(&["ls", "--json"]);
        assert!(out.status.success(), "ls failed: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// Run `harness <args>` inside a fresh pseudo-terminal (a "terminal window").
    fn terminal(&self, args: &[&str]) -> Terminal {
        Terminal::spawn(self.home.path(), self.workdir.path(), args)
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = self.cmd(&["daemon", "--stop"]);
    }
}

/// A pseudo-terminal running a harness client, with a VT emulator playing the role of
/// the user's terminal application.
struct Terminal {
    master: Option<Box<dyn MasterPty + Send>>,
    master_fd: i32,
    child: Box<dyn Child + Send + Sync>,
    screen: Arc<Mutex<vt100::Parser>>,
    raw: Arc<Mutex<Vec<u8>>>,
    stop_reader: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl Terminal {
    fn spawn(home: &Path, cwd: &Path, args: &[&str]) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(harness_bin());
        cmd.args(args);
        cmd.cwd(cwd);
        cmd.env("HARNESS_HOME", home);
        cmd.env("TERM", "xterm-256color");
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            24.try_into().unwrap(),
            80.try_into().unwrap(),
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

    fn type_text(&mut self, text: &str) {
        // Write straight to the master fd: portable-pty's writer types Ctrl-D when dropped,
        // which a real terminal window never does.
        let mut bytes = text.as_bytes();
        while !bytes.is_empty() {
            let n = unsafe { libc::write(self.master_fd, bytes.as_ptr().cast(), bytes.len()) };
            assert!(n > 0, "write to pty failed");
            bytes = &bytes[n as usize..];
        }
    }

    fn visible(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    /// Visible screen plus everything that scrolled off the top.
    fn everything(&self) -> String {
        let p = self.screen.lock().unwrap();
        let mut s = String::new();
        let _ = p.screen().write_contents_formatted_basic(
            &mut s,
            vt100::capture::BasicFormattedCaptureRange::Full(&mut Default::default()),
        );
        vt100::capture::basic_formatted_to_plain(&s).collect()
    }

    fn wait_for(&self, needle: &str) {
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

    fn wait_exit(&mut self) -> portable_pty::ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("client did not exit. Screen was:\n{}", self.visible());
    }

    fn raw_text(&self) -> String {
        String::from_utf8_lossy(&self.raw.lock().unwrap()).into_owned()
    }

    /// Close the terminal window: the pty goes away and the client gets SIGHUP.
    fn close_window(mut self) {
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

    fn kill_client(mut self) {
        if let Some(pid) = self.child.process_id() {
            unsafe {
                libc::kill(pid as i32, libc::SIGKILL);
            }
        }
        self.wait_exit();
    }
}

fn only_session(env: &TestEnv) -> serde_json::Value {
    let sessions = env.sessions();
    assert_eq!(sessions.len(), 1, "expected one session: {sessions:?}");
    sessions.into_iter().next().unwrap()
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting until {what}");
}

#[test]
fn session_survives_detach_client_exit_and_reattach() {
    let env = TestEnv::new();

    // `harness new` starts the daemon and attaches.
    let mut t1 = env.terminal(&["new", "fakeagent"]);
    t1.wait_for("fakeagent ready");
    t1.type_text("hello\r");
    t1.wait_for("echo: hello");
    t1.type_text("lines 60\r");
    t1.wait_for("line 0060");

    // Ctrl-] detaches; the client exits cleanly and the agent keeps running.
    t1.type_text("\x1d");
    assert!(t1.wait_exit().success());
    assert!(t1.raw_text().contains("detached from"), "{}", t1.raw_text());
    let s = only_session(&env);
    assert_eq!(s["state"]["state"], "running");
    let id = s["id"].as_str().unwrap().to_string();
    wait_until("no clients attached", || {
        only_session(&env)["attached"].as_u64() == Some(0)
    });

    // Attach again, then have that client die abruptly.
    let t2 = env.terminal(&["attach", &id]);
    t2.wait_for("line 0060");
    wait_until("client counted as attached", || {
        only_session(&env)["attached"].as_u64() == Some(1)
    });
    t2.kill_client();
    assert_eq!(only_session(&env)["state"]["state"], "running");

    // Reattach (by id prefix): screen and scrollback are intact, and the agent responds.
    let mut t3 = env.terminal(&["attach", &id[..4]]);
    t3.wait_for("line 0060");
    let visible = t3.visible();
    assert!(visible.contains("line 0040"), "screen:\n{visible}");
    assert!(
        visible.trim_end().ends_with('>'),
        "prompt missing:\n{visible}"
    );
    let all = t3.everything();
    assert!(all.contains("fakeagent ready"), "scrollback lost:\n{all}");
    assert!(all.contains("echo: hello"), "scrollback lost:\n{all}");
    assert!(all.contains("line 0001"), "scrollback lost:\n{all}");
    t3.type_text("still here\r");
    t3.wait_for("echo: still here");
    t3.type_text("\x1d");
    assert!(t3.wait_exit().success());
    assert_eq!(only_session(&env)["state"]["state"], "running");
}

/// Claude Code turns on the kitty keyboard protocol (flags 5 = report alternate keys) and
/// modifyOtherKeys, so terminals like iTerm2 send Ctrl-] as an escape sequence.
#[test]
fn detach_works_in_extended_keyboard_modes_and_modes_survive_reattach() {
    let env = TestEnv::new();
    for detach_key in ["\x1b[93::93;5u", "\x1b[93;5u", "\x1b[27;5;93~"] {
        let mut t = if env.sessions().is_empty() {
            env.terminal(&["new", "fakeagent"])
        } else {
            let id = only_session(&env)["id"].as_str().unwrap().to_string();
            env.terminal(&["attach", &id])
        };
        t.wait_for("> ");
        t.type_text("keyboard\r");
        t.wait_for("keyboard modes on");
        t.type_text(detach_key);
        assert!(t.wait_exit().success(), "{detach_key:?} did not detach");
        let raw = t.raw_text();
        assert!(raw.contains("detached from"), "{raw}");
        // Detaching hands the shell back a terminal in normal keyboard mode.
        let after = &raw[raw.rfind("keyboard modes on").unwrap()..];
        assert!(after.contains("\x1b[<99u") && after.contains("\x1b[>4;0m"));
    }

    // Reattach: the agent's keyboard modes are switched back on for the new terminal.
    let id = only_session(&env)["id"].as_str().unwrap().to_string();
    let mut t = env.terminal(&["attach", &id]);
    t.wait_for("keyboard modes on");
    let raw = t.raw_text();
    assert!(
        raw.contains("\x1b[>5u") && raw.contains("\x1b[>4;2m"),
        "{raw:?}"
    );
    t.type_text("\x1b[93::93;5u");
    assert!(t.wait_exit().success());
    assert_eq!(only_session(&env)["state"]["state"], "running");
}

#[test]
fn agent_keeps_running_when_terminal_window_closes() {
    let env = TestEnv::new();
    let mut t1 = env.terminal(&["new", "fakeagent"]);
    t1.wait_for("fakeagent ready");
    t1.type_text("work 3\r");
    t1.wait_for("working 1/3");
    t1.close_window();

    assert_eq!(only_session(&env)["state"]["state"], "running");
    let id = only_session(&env)["id"].as_str().unwrap().to_string();

    // A brand-new "terminal window": the work finished while nobody was watching.
    let mut t2 = env.terminal(&["attach", &id]);
    t2.wait_for("done");
    t2.type_text("after\r");
    t2.wait_for("echo: after");
    t2.type_text("\x1d");
    assert!(t2.wait_exit().success());
}

#[test]
fn exited_session_is_listed_and_shows_final_screen() {
    let env = TestEnv::new();
    let mut t1 = env.terminal(&["new", "fakeagent"]);
    t1.wait_for("fakeagent ready");
    t1.type_text("exit 3\r");
    assert!(t1.wait_exit().success());
    assert!(t1.raw_text().contains("ended"), "{}", t1.raw_text());

    wait_until("session marked exited", || {
        only_session(&env)["state"]["state"] == "exited"
    });
    let s = only_session(&env);
    assert_eq!(s["state"]["code"], 3);
    assert!(String::from_utf8_lossy(&env.cmd(&["ls"]).stdout).contains("exited (3)"));

    let mut t2 = env.terminal(&["attach", s["id"].as_str().unwrap()]);
    t2.wait_for("bye");
    t2.wait_for("exited with code 3");
    assert!(t2.wait_exit().success());
}

#[test]
fn detached_new_and_helpful_errors() {
    let env = TestEnv::new();
    let out = env.cmd(&["ls"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("No sessions"));

    let out = env.cmd(&["new", "nosuchtool", "--detach"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown tool `nosuchtool`"), "{err}");
    assert!(err.contains("fakeagent"), "{err}");

    let out = env.cmd(&["new", "fakeagent", "--detach", "--name", "bg"]);
    assert!(out.status.success(), "{out:?}");
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let s = only_session(&env);
    assert_eq!(s["id"], id.as_str());
    assert_eq!(s["name"], "bg");

    let out = env.cmd(&["attach", "zzzzzz"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no session matches"));
}

#[cfg(unix)]
#[test]
fn socket_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let env = TestEnv::new();
    let out = env.cmd(&["new", "fakeagent", "--detach"]);
    assert!(out.status.success(), "{out:?}");
    let mode = std::fs::metadata(env.home.path().join("harness.sock"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn too_long_home_path_fails_fast_with_clear_message() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("x".repeat(120));
    let start = Instant::now();
    let out = Command::new(harness_bin())
        .args(["new", "fakeagent", "--detach"])
        .env("HARNESS_HOME", &home)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(start.elapsed() < Duration::from_secs(3));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("too long"), "{err}");
}
