//! Talking to the harness daemon over its Unix socket: used by the `harness` command line,
//! the terminal dashboard and the Mac app alike.

use harness_core::chat::{ChatAnswer, ChatImage, ChatItem, ChatMeta, ChatUpdate};
use harness_core::checkout::{PastChat, ProjectCheckouts};
use harness_core::paths::Paths;
use harness_core::protocol::{encode_line, Event};
use harness_core::review::ReviewsReport;
use harness_core::{
    McpReport, Request, Response, ScreenSnapshot, SessionInfo, SessionSummary, Todo, TodoOp,
};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct Client {
    pub paths: Paths,
    /// The `harness` program that runs the daemon (default: this program).
    daemon_exe: Option<PathBuf>,
    /// Extra environment for a daemon this client starts.
    daemon_env: Vec<(String, String)>,
    /// Start the daemon with only `daemon_env` (not this process's environment).
    daemon_env_only: bool,
}

impl Client {
    pub fn new(paths: Paths) -> Self {
        Self {
            paths,
            daemon_exe: None,
            daemon_env: Vec::new(),
            daemon_env_only: false,
        }
    }

    /// Start the daemon with `exe daemon` instead of this program (the Mac app isn't the
    /// `harness` program itself).
    pub fn with_daemon_exe(mut self, exe: impl Into<PathBuf>) -> Self {
        self.daemon_exe = Some(exe.into());
        self
    }

    /// Extra environment for a daemon this client starts (it gets this process's own
    /// environment plus these).
    pub fn with_daemon_env(mut self, env: Vec<(String, String)>) -> Self {
        self.daemon_env = env;
        self
    }

    /// Start the daemon with exactly this environment (the Mac app passes the login
    /// shell's, not its own bare one).
    pub fn with_daemon_env_only(mut self, env: Vec<(String, String)>) -> Self {
        self.daemon_env = env;
        self.daemon_env_only = true;
        self
    }

    pub fn connect(&self) -> std::io::Result<UnixStream> {
        UnixStream::connect(self.paths.socket())
    }

    /// The daemon is running (its socket answers).
    pub fn is_running(&self) -> bool {
        self.connect().is_ok()
    }

    /// Connect, starting the daemon in the background first if it isn't running.
    pub fn connect_or_start(&self) -> anyhow::Result<UnixStream> {
        if let Ok(s) = self.connect() {
            return Ok(s);
        }
        self.paths.check_socket_path()?;
        let mut daemon = self.start_daemon()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match self.connect() {
                Ok(s) => {
                    // Reap it in the background (it exits at once if another daemon won the
                    // race; otherwise it runs until shut down).
                    std::thread::spawn(move || {
                        let _ = daemon.wait();
                    });
                    return Ok(s);
                }
                // Exit status 0 = another daemon won the race to start; keep connecting.
                Err(e) if matches!(daemon.try_wait(), Ok(Some(st)) if !st.success()) => {
                    anyhow::bail!(
                        "the harness daemon failed to start ({e}); see logs in {}",
                        self.paths.logs_dir().display()
                    )
                }
                Err(e) if Instant::now() > deadline => {
                    anyhow::bail!(
                        "the harness daemon did not start ({e}); see logs in {}",
                        self.paths.logs_dir().display()
                    )
                }
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }

    /// Spawn `harness daemon` fully detached from this terminal (own session, no stdio), so
    /// closing the terminal window (or quitting the app) doesn't take it down.
    fn start_daemon(&self) -> anyhow::Result<std::process::Child> {
        let exe = match &self.daemon_exe {
            Some(exe) => exe.clone(),
            None => std::env::current_exe()?,
        };
        let mut cmd = Command::new(&exe);
        if self.daemon_env_only {
            cmd.env_clear();
        }
        cmd.arg("daemon")
            .env(harness_core::paths::HOME_ENV, &self.paths.home)
            .envs(self.daemon_env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir("/");
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.spawn()
            .map_err(|e| anyhow::anyhow!("could not start {} daemon: {e}", exe.display()))
    }

    /// One request, one response. Starts the daemon if needed when `start` is true.
    pub fn request(&self, req: &Request, start: bool) -> anyhow::Result<Response> {
        let mut stream = if start {
            self.connect_or_start()?
        } else {
            self.connect()
                .map_err(|_| anyhow::anyhow!("the harness daemon is not running"))?
        };
        send(&mut stream, req)?;
        read_response(&mut stream)
    }

    pub fn sessions(&self) -> anyhow::Result<Vec<SessionInfo>> {
        match self.request(&Request::List, false)? {
            Response::Sessions { sessions } => Ok(sessions),
            other => unexpected(other),
        }
    }

    pub fn screen(&self, id: &str, scroll: usize) -> anyhow::Result<ScreenSnapshot> {
        let req = Request::Screen {
            id: id.into(),
            scroll,
        };
        match self.request(&req, false)? {
            Response::Screen { screen } => Ok(screen),
            other => unexpected(other),
        }
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        let req = Request::Resize {
            id: id.into(),
            cols,
            rows,
        };
        expect_ok(self.request(&req, false)?)
    }

    pub fn rename(&self, id: &str, name: &str) -> anyhow::Result<()> {
        let req = Request::Rename {
            id: id.into(),
            name: name.into(),
        };
        expect_ok(self.request(&req, false)?)
    }

    pub fn kill(&self, id: &str, delete_worktree: bool) -> anyhow::Result<()> {
        let req = Request::Kill {
            id: id.into(),
            delete_worktree,
        };
        expect_ok(self.request(&req, false)?)
    }

    /// Kill several sessions, one after another. `delete_worktrees` applies to those that
    /// have a worktree (one with uncommitted changes is kept; its session still goes).
    /// Returns what went wrong, per session id; every other session is gone.
    pub fn kill_many(&self, ids: &[String], delete_worktrees: bool) -> Vec<(String, String)> {
        ids.iter()
            .filter_map(|id| {
                self.kill(id, delete_worktrees)
                    .err()
                    .map(|e| (id.clone(), format!("{e:#}")))
            })
            .collect()
    }

    /// Every project's to-dos.
    pub fn todos(&self) -> anyhow::Result<Vec<Todo>> {
        match self.request(&Request::Todos, false)? {
            Response::Todos { todos } => Ok(todos),
            other => unexpected(other),
        }
    }

    /// Change the to-do list. Returns the to-do added or changed (`None` after a delete).
    pub fn todo(&self, op: TodoOp) -> anyhow::Result<Option<Todo>> {
        match self.request(&Request::Todo { op }, false)? {
            Response::Todo { todo } => Ok(Some(todo)),
            Response::Ok => Ok(None),
            other => unexpected(other),
        }
    }

    pub fn tools(&self) -> anyhow::Result<Vec<String>> {
        match self.request(&Request::Tools, false)? {
            Response::Tools { tools } => Ok(tools),
            other => unexpected(other),
        }
    }

    pub fn mcp(&self, folders: Vec<PathBuf>, refresh: bool) -> anyhow::Result<McpReport> {
        match self.request(&Request::Mcp { folders, refresh }, false)? {
            Response::Mcp { report } => Ok(report),
            other => unexpected(other),
        }
    }

    /// Session summaries (M10). With `start`, the missing and changed ones are (re)written
    /// in the background by the summarizing CLI, run with `env`; poll without `start` to
    /// see them come in.
    pub fn summarize(
        &self,
        ids: &[String],
        start: bool,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<Vec<SessionSummary>> {
        let req = Request::Summarize {
            ids: ids.to_vec(),
            start,
            env,
        };
        match self.request(&req, false)? {
            Response::Summaries { summaries } => Ok(summaries),
            other => unexpected(other),
        }
    }

    /// The Reviews tab (M12). With `refresh` (or when the list is old) the PR list is
    /// fetched again in the background with `gh`, run with `env`; poll to see it arrive.
    pub fn reviews(
        &self,
        refresh: bool,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<ReviewsReport> {
        match self.request(&Request::Reviews { refresh, env }, false)? {
            Response::Reviews { report } => Ok(report),
            other => unexpected(other),
        }
    }

    /// Review `prs` (`owner/name#n`), or with `all` every PR that needs it, in the
    /// background with the reviewing CLI run with `env`.
    pub fn review(
        &self,
        prs: &[String],
        all: bool,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<ReviewsReport> {
        let req = Request::Review {
            prs: prs.to_vec(),
            all,
            env,
        };
        match self.request(&req, false)? {
            Response::Reviews { report } => Ok(report),
            other => unexpected(other),
        }
    }

    /// Remember `folder` as the local clone of GitHub repo `repo` (`owner/name`).
    pub fn review_folder(&self, repo: &str, folder: &Path) -> anyhow::Result<ReviewsReport> {
        let req = Request::ReviewFolder {
            repo: repo.to_string(),
            folder: folder.to_path_buf(),
        };
        match self.request(&req, false)? {
            Response::Reviews { report } => Ok(report),
            other => unexpected(other),
        }
    }

    /// The session discussing PR `pr`'s review (opened if needed).
    pub fn review_discuss(
        &self,
        pr: &str,
        cols: u16,
        rows: u16,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<SessionInfo> {
        self.create(&Request::ReviewDiscuss {
            pr: pr.to_string(),
            env,
            cols,
            rows,
        })
    }

    /// Post `body` on PR `pr` as a review comment.
    pub fn review_post(
        &self,
        pr: &str,
        body: &str,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        expect_ok(self.request(
            &Request::ReviewPost {
                pr: pr.to_string(),
                body: body.to_string(),
                env,
            },
            false,
        )?)
    }

    /// Start a session (a `Request::New`).
    pub fn create(&self, req: &Request) -> anyhow::Result<SessionInfo> {
        match self.request(req, false)? {
            Response::Created { session } => Ok(session),
            other => unexpected(other),
        }
    }

    /// Ask the daemon to attach to session `id` at `cols` x `rows` (resuming it, with
    /// `env`, if it isn't running). On success the stream is in raw mode: first the
    /// session's scrollback and screen, then its live output one way; keys the other.
    pub fn open_attach(
        &self,
        id: &str,
        cols: u16,
        rows: u16,
        env: BTreeMap<String, String>,
        quiet: bool,
    ) -> anyhow::Result<(UnixStream, SessionInfo)> {
        let mut stream = self
            .connect()
            .map_err(|_| anyhow::anyhow!("the harness daemon is not running (no sessions)"))?;
        send(
            &mut stream,
            &Request::Attach {
                id: id.to_string(),
                cols,
                rows,
                env,
                quiet,
            },
        )?;
        match read_response(&mut stream)? {
            Response::Attached { session } => Ok((stream, session)),
            other => unexpected(other),
        }
    }

    /// Follow the daemon's events. With `notifications`, this client shows "needs you"
    /// notifications itself and the daemon doesn't, for as long as the watch lasts.
    pub fn watch(&self, notifications: bool) -> anyhow::Result<Watch> {
        let mut stream = self
            .connect()
            .map_err(|_| anyhow::anyhow!("the harness daemon is not running"))?;
        send(&mut stream, &Request::Watch { notifications })?;
        expect_ok(read_response(&mut stream)?)?;
        Ok(Watch {
            reader: BufReader::new(stream),
        })
    }
}

impl Client {
    /// Follow a chat (M13): everything so far, then its changes.
    pub fn chat_open(&self, id: &str) -> anyhow::Result<(ChatStart, ChatStream)> {
        let mut stream = self
            .connect()
            .map_err(|_| anyhow::anyhow!("the harness daemon is not running"))?;
        send(&mut stream, &Request::ChatOpen { id: id.to_string() })?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            anyhow::bail!("the harness daemon closed the connection");
        }
        match serde_json::from_str(&line)? {
            Response::Chat {
                items,
                meta,
                cwd,
                agent,
                live,
            } => Ok((
                ChatStart {
                    items,
                    meta,
                    cwd,
                    agent,
                    live,
                },
                ChatStream { reader },
            )),
            other => unexpected(other),
        }
    }

    /// Send a message in a chat (continuing it first if it isn't running).
    pub fn chat_send(
        &self,
        id: &str,
        text: &str,
        images: Vec<ChatImage>,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        expect_ok(self.request(
            &Request::ChatSend {
                id: id.to_string(),
                text: text.to_string(),
                images,
                env,
            },
            false,
        )?)
    }

    pub fn chat_answer(&self, id: &str, ask: &str, answer: ChatAnswer) -> anyhow::Result<()> {
        expect_ok(self.request(
            &Request::ChatAnswer {
                id: id.to_string(),
                ask: ask.to_string(),
                answer,
            },
            false,
        )?)
    }

    /// Stop the current step; returns the queued messages that won't be sent.
    pub fn chat_stop(&self, id: &str) -> anyhow::Result<Vec<String>> {
        unsent(self.request(&Request::ChatStop { id: id.to_string() }, false)?)
    }

    /// Take back queued message `n`.
    pub fn chat_unqueue(&self, id: &str, n: u64) -> anyhow::Result<Vec<String>> {
        unsent(self.request(
            &Request::ChatUnqueue {
                id: id.to_string(),
                n,
            },
            false,
        )?)
    }

    pub fn chat_set(
        &self,
        id: &str,
        model: Option<String>,
        mode: Option<String>,
    ) -> anyhow::Result<()> {
        expect_ok(self.request(
            &Request::ChatSet {
                id: id.to_string(),
                model,
                mode,
            },
            false,
        )?)
    }

    /// Switch between the chat and the tool's terminal view.
    pub fn switch_view(
        &self,
        id: &str,
        chat: bool,
        env: BTreeMap<String, String>,
        (cols, rows): (u16, u16),
    ) -> anyhow::Result<SessionInfo> {
        self.create(&Request::SwitchView {
            id: id.to_string(),
            chat,
            env,
            cols,
            rows,
        })
    }

    /// Put a past chat back in the list and continue it.
    pub fn reopen(
        &self,
        id: &str,
        env: BTreeMap<String, String>,
        (cols, rows): (u16, u16),
    ) -> anyhow::Result<SessionInfo> {
        self.create(&Request::Reopen {
            id: id.to_string(),
            env,
            cols,
            rows,
        })
    }

    /// Forget past chats for good.
    pub fn forget_chats(&self, ids: Vec<String>) -> anyhow::Result<()> {
        expect_ok(self.request(&Request::ForgetChats { ids }, false)?)
    }

    /// Delete a git worktree (its sessions are closed; its branch is kept).
    pub fn delete_checkout(&self, path: &Path, force: bool) -> anyhow::Result<()> {
        expect_ok(self.request(
            &Request::DeleteCheckout {
                path: path.to_path_buf(),
                force,
            },
            false,
        )?)
    }

    /// Projects' checkouts and every past chat.
    pub fn projects(
        &self,
        roots: Vec<PathBuf>,
    ) -> anyhow::Result<(Vec<ProjectCheckouts>, Vec<PastChat>)> {
        match self.request(&Request::Projects { roots }, false)? {
            Response::Projects { projects, past } => Ok((projects, past)),
            other => unexpected(other),
        }
    }
}

fn unsent(resp: Response) -> anyhow::Result<Vec<String>> {
    match resp {
        Response::Unsent { texts } => Ok(texts),
        other => unexpected(other),
    }
}

/// A chat as it was when it was opened.
#[derive(Debug, Clone)]
pub struct ChatStart {
    pub items: Vec<ChatItem>,
    pub meta: ChatMeta,
    pub cwd: PathBuf,
    pub agent: String,
    /// In the session list (vs. a past chat, which sends no updates).
    pub live: bool,
}

/// An open `ChatOpen` connection. Dropping it stops following the chat.
pub struct ChatStream {
    reader: BufReader<UnixStream>,
}

impl ChatStream {
    /// The next change; an error when the connection ends.
    pub fn next_update(&mut self) -> anyhow::Result<ChatUpdate> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            anyhow::bail!("the chat stream ended");
        }
        Ok(serde_json::from_str(&line)?)
    }

    pub fn stream(&self) -> &UnixStream {
        self.reader.get_ref()
    }
}

/// An open `Watch` connection. Dropping it ends the watch.
pub struct Watch {
    reader: BufReader<UnixStream>,
}

impl Watch {
    /// The next event; an error when the daemon goes away.
    pub fn next_event(&mut self) -> anyhow::Result<Event> {
        let mut line = String::new();
        loop {
            line.clear();
            if self.reader.read_line(&mut line)? == 0 {
                anyhow::bail!("the harness daemon closed the connection");
            }
            match serde_json::from_str(&line) {
                Ok(ev) => return Ok(ev),
                // An event this client doesn't know (newer daemon): skip it.
                Err(_) => continue,
            }
        }
    }

    /// The connection, e.g. to set a read timeout or shut it down from another thread.
    pub fn stream(&self) -> &UnixStream {
        self.reader.get_ref()
    }
}

fn unexpected<T>(resp: Response) -> anyhow::Result<T> {
    match resp {
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected response: {other:?}"),
    }
}

pub fn expect_ok(resp: Response) -> anyhow::Result<()> {
    match resp {
        Response::Ok => Ok(()),
        other => unexpected(other),
    }
}

/// This process's environment (agents are started with the environment of the client
/// that asked for them).
pub fn client_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

pub fn send(stream: &mut UnixStream, req: &Request) -> anyhow::Result<()> {
    stream.write_all(&encode_line(req)?)?;
    Ok(())
}

/// Read exactly one response line, byte by byte, so nothing after it (attach stream data)
/// gets swallowed into a buffer.
pub fn read_response(stream: &mut UnixStream) -> anyhow::Result<Response> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte)? {
            0 => anyhow::bail!("the harness daemon closed the connection unexpectedly"),
            _ if byte[0] == b'\n' => break,
            _ => line.push(byte[0]),
        }
    }
    Ok(serde_json::from_slice(&line)?)
}

/// `harness` on `PATH` (as given), if it's there.
pub fn find_on_path(program: &str, path: Option<&str>) -> Option<PathBuf> {
    let path = path?;
    path.split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(program))
        .find(|p| is_executable(p))
}

pub fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}
