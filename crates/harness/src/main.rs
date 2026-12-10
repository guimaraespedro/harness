mod mcp_cmd;
mod todo_cmd;

use anyhow::Context;
use clap::{Parser, Subcommand};
use harness_client::{self as client, client_env, expect_ok, Client};
use harness_core::config::Settings;
use harness_core::paths::Paths;
use harness_core::{format_age, Request, Response, ScreenSnapshot, SessionInfo};
use harness_tui::attach::AttachEnd;
use harness_tui::dialog::NewSessionSpec;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "harness",
    version,
    about = "Mission control for your AI coding agents"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start a new agent session in the current folder and attach to it.
    New {
        /// Which tool to run: claude, codex, gemini, opencode, or a custom tool from
        /// ~/.harness/config.json.
        tool: String,
        /// Session name (defaults to the folder name).
        #[arg(long)]
        name: Option<String>,
        /// Model to use, in the tool's own naming (e.g. `opus`, `gpt-5.5`, `pro`,
        /// `anthropic/claude-sonnet-4-5`).
        #[arg(short, long)]
        model: Option<String>,
        /// First prompt to send.
        #[arg(short, long)]
        prompt: Option<String>,
        /// Start it in the background without attaching.
        #[arg(short, long)]
        detach: bool,
        /// Start it in a new git worktree of this repository (under ~/.harness/worktrees),
        /// on a new branch: BRANCH, or `harness/<session id>` if not given.
        #[arg(short, long, value_name = "BRANCH", num_args = 0..=1, default_missing_value = "")]
        worktree: Option<String>,
        /// Extra arguments passed to the tool (after `--`).
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Attach to a session (by id, id prefix or name). Ctrl-] detaches. A session that
    /// isn't running (e.g. after a reboot) is resumed with its tool's own resume command.
    Attach { id: String },
    /// Rename a session.
    Rename { id: String, name: String },
    /// Stop sessions (if they're running) and remove them from the list.
    Kill {
        /// Session ids, id prefixes or names.
        #[arg(required = true)]
        ids: Vec<String>,
        /// Also delete the git worktrees harness created for them (one with uncommitted
        /// changes is kept; branches are always kept).
        #[arg(long)]
        delete_worktree: bool,
    },
    /// List sessions.
    Ls {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// List the MCP servers configured in your AI tools (for this folder and every
    /// session's folder), with their health. Waits for checks that are still running.
    Mcp {
        /// Re-run every health check instead of showing the latest results.
        #[arg(short = 'R', long)]
        refresh: bool,
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Also list each server's tools.
        #[arg(short, long)]
        tools: bool,
    },
    /// The board: cards to do, in progress, to review and done (the same board as the
    /// dashboard's `T` and the app's Board tab).
    Todo {
        #[command(subcommand)]
        cmd: todo_cmd::TodoCmd,
    },
    /// Forward an agent CLI's hook event (JSON on stdin) to the daemon. Run by the hooks
    /// harness installs; always exits 0 and prints nothing.
    #[command(hide = true)]
    HookEvent {
        /// Session id (defaults to $HARNESS_SESSION_ID, set for every agent).
        #[arg(long)]
        session: Option<String>,
        /// Hook token (defaults to $HARNESS_HOOK_TOKEN, set for every agent).
        #[arg(long)]
        token: Option<String>,
    },
    /// Open the harness Mac app (it shows the same sessions as the dashboard).
    App,
    /// Run the background daemon in the foreground (normally started automatically).
    Daemon {
        /// Stop the running daemon and every session it owns.
        #[arg(long)]
        stop: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("harness: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    let client = Client::new(paths.clone());
    match cli.command {
        None => {
            // Start the daemon (if needed) before taking over the screen.
            client.request(&Request::Ping, true)?;
            let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
            let settings = Settings::load_or_default(&paths.config_file());
            harness_tui::dashboard::run(
                &DashboardApi { client: &client },
                &cwd,
                harness_tui::dashboard::Options {
                    bell: settings.notifications.bell,
                    enter: settings.enter,
                },
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Cmd::HookEvent { session, token }) => {
            hook_event(&client, session, token);
            Ok(ExitCode::SUCCESS)
        }
        Some(Cmd::Daemon { stop: false }) => run_daemon(paths),
        Some(Cmd::Daemon { stop: true }) => {
            let pid = match client.request(&Request::Ping, false) {
                Ok(Response::Pong { pid, .. }) => Some(pid),
                _ => None,
            };
            match client.request(&Request::Shutdown, false) {
                Ok(_) => {
                    // Wait until it's really gone (it stops its sessions first), so a
                    // command right after this one starts a fresh daemon.
                    if let Some(pid) = pid {
                        let deadline = std::time::Instant::now() + Duration::from_secs(10);
                        // SAFETY: kill(pid, 0) only checks that the process exists.
                        while unsafe { libc::kill(pid as i32, 0) } == 0
                            && std::time::Instant::now() < deadline
                        {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    }
                    println!("harness daemon stopped")
                }
                Err(_) => println!("harness daemon is not running"),
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(Cmd::Ls { json }) => {
            // Starts the daemon if needed, so sessions saved by a previous one show up.
            let sessions = match client.request(&Request::List, true)? {
                Response::Sessions { sessions } => sessions,
                other => anyhow::bail!("unexpected response: {other:?}"),
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&sessions)?);
            } else {
                print_sessions(&sessions);
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(Cmd::New {
            tool,
            name,
            model,
            prompt,
            detach,
            worktree,
            args,
        }) => {
            let cwd = std::env::current_dir().context("current folder")?;
            let (cols, rows) = harness_tui::terminal::size();
            let req = Request::New {
                tool,
                args,
                cwd,
                name,
                model,
                prompt,
                env: client_env(),
                cols,
                rows,
                worktree: worktree.is_some(),
                branch: worktree.filter(|b| !b.is_empty()),
                todo: None,
                chat: false,
            };
            let session = match client.request(&req, true)? {
                Response::Created { session } => session,
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected response: {other:?}"),
            };
            if detach {
                println!("{}", session.id);
                return Ok(ExitCode::SUCCESS);
            }
            attach_and_report(&client, &session.id).with_context(|| {
                format!(
                    "session {} started and keeps running in the background",
                    session.id
                )
            })
        }
        Some(Cmd::Attach { id }) => attach_and_report(&client, &id),
        Some(Cmd::Rename { id, name }) => {
            expect_ok(client.request(&Request::Rename { id, name }, true)?)?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Cmd::Kill {
            ids,
            delete_worktree,
        }) => {
            client.connect_or_start()?;
            let failed = client.kill_many(&ids, delete_worktree);
            for (id, why) in &failed {
                eprintln!("harness: {id}: {why}");
            }
            Ok(if failed.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Some(Cmd::Mcp {
            refresh,
            json,
            tools,
        }) => mcp_cmd::run(&client, refresh, json, tools),
        Some(Cmd::App) => open_app(),
        Some(Cmd::Todo { cmd }) => todo_cmd::run(&client, cmd),
    }
}

/// `harness attach` / `harness new`: attach, then say how to get back.
fn attach_and_report(client: &Client, id: &str) -> anyhow::Result<ExitCode> {
    let (session, end) = attach(client, id)?;
    match end {
        AttachEnd::Detached => println!(
            "\r\n[harness: detached from {} ({}). Reattach with: harness attach {}]",
            session.name, session.id, session.id
        ),
        AttachEnd::StreamClosed => {
            println!("\r\n[harness: {} ({}) ended]", session.name, session.id)
        }
    }
    Ok(ExitCode::SUCCESS)
}

struct DashboardApi<'a> {
    client: &'a Client,
}

impl harness_tui::dashboard::DaemonApi for DashboardApi<'_> {
    fn sessions(&self) -> anyhow::Result<Vec<SessionInfo>> {
        self.client.sessions()
    }

    fn screen(&self, id: &str, scroll: usize) -> anyhow::Result<ScreenSnapshot> {
        self.client.screen(id, scroll)
    }

    fn attach(&self, id: &str) -> anyhow::Result<()> {
        attach(self.client, id).map(|_| ())
    }

    fn open_pane(&self, id: &str, cols: u16, rows: u16) -> anyhow::Result<UnixStream> {
        let (stream, _) = self
            .client
            .open_attach(id, cols, rows, client_env(), true)?;
        Ok(stream)
    }

    fn resize(&self, id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.client.resize(id, cols, rows)
    }

    fn mcp(
        &self,
        folders: &[std::path::PathBuf],
        recheck: bool,
    ) -> anyhow::Result<harness_core::McpReport> {
        self.client.mcp(folders.to_vec(), recheck)
    }

    fn tools(&self) -> anyhow::Result<Vec<String>> {
        self.client.tools()
    }

    fn new_session(
        &self,
        spec: &NewSessionSpec,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<SessionInfo> {
        self.client.create(&Request::New {
            tool: spec.tool.clone(),
            args: Vec::new(),
            cwd: spec.cwd.clone(),
            name: spec.name.clone(),
            model: spec.model.clone(),
            prompt: spec.prompt.clone(),
            env: client_env(),
            cols,
            rows,
            worktree: spec.worktree,
            branch: spec.branch.clone(),
            todo: spec.todo,
            chat: false,
        })
    }

    fn rename(&self, id: &str, name: &str) -> anyhow::Result<()> {
        self.client.rename(id, name)
    }

    fn todos(&self) -> anyhow::Result<Vec<harness_core::Todo>> {
        self.client.todos()
    }

    fn todo(&self, op: harness_core::TodoOp) -> anyhow::Result<Option<harness_core::Todo>> {
        self.client.todo(op)
    }

    fn summarize(
        &self,
        ids: &[String],
        start: bool,
    ) -> anyhow::Result<Vec<harness_core::SessionSummary>> {
        let env = if start {
            client_env()
        } else {
            Default::default()
        };
        self.client.summarize(ids, start, env)
    }

    fn kill(&self, id: &str, delete_worktree: bool) -> anyhow::Result<()> {
        self.client.kill(id, delete_worktree)
    }

    // `gh` and the reviewing CLI run with this terminal's environment (the daemon may also
    // fetch the list by itself when it's old, so it's always sent).
    fn reviews(&self, refresh: bool) -> anyhow::Result<harness_core::review::ReviewsReport> {
        self.client.reviews(refresh, client_env())
    }

    fn review(
        &self,
        prs: &[String],
        all: bool,
    ) -> anyhow::Result<harness_core::review::ReviewsReport> {
        self.client.review(prs, all, client_env())
    }

    fn review_folder(
        &self,
        repo: &str,
        folder: &std::path::Path,
    ) -> anyhow::Result<harness_core::review::ReviewsReport> {
        self.client.review_folder(repo, folder)
    }

    fn review_discuss(&self, pr: &str, cols: u16, rows: u16) -> anyhow::Result<SessionInfo> {
        self.client.review_discuss(pr, cols, rows, client_env())
    }

    fn review_post(&self, pr: &str, body: &str) -> anyhow::Result<()> {
        self.client.review_post(pr, body, client_env())
    }
}

/// Forward a hook payload to the daemon. Never fails loudly: a hook must not disturb the
/// agent (Claude Code adds hook output to the conversation; Gemini CLI expects nothing
/// or JSON).
fn hook_event(client: &Client, session: Option<String>, token: Option<String>) {
    let mut payload = Vec::new();
    let _ = std::io::stdin().take(1024 * 1024).read_to_end(&mut payload);
    let Some(session) = session.or_else(|| std::env::var(harness_core::SESSION_ID_ENV).ok()) else {
        return; // not running under harness
    };
    let token = token
        .or_else(|| std::env::var(harness_core::HOOK_TOKEN_ENV).ok())
        .unwrap_or_default();
    let Ok(mut stream) = client.connect() else {
        return;
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
    let req = Request::HookEvent {
        session,
        token,
        payload: String::from_utf8_lossy(&payload).into_owned(),
    };
    if client::send(&mut stream, &req).is_ok() {
        let _ = client::read_response(&mut stream);
    }
}

fn attach(client: &Client, id: &str) -> anyhow::Result<(SessionInfo, AttachEnd)> {
    let (cols, rows) = harness_tui::terminal::size();
    let (stream, session) = client.open_attach(id, cols, rows, client_env(), false)?;
    let sid = session.id.clone();
    let end = harness_tui::attach::run(stream, |cols, rows| {
        let _ = client.request(
            &Request::Resize {
                id: sid.clone(),
                cols,
                rows,
            },
            false,
        );
    })?;
    Ok((session, end))
}

/// Where the Mac app is installed: `$HARNESS_APP`, `/Applications`, `~/Applications`, or
/// the build folder next to this program (`target/release/bundle`).
fn find_app() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut places: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("HARNESS_APP").filter(|p| !p.is_empty()) {
        places.push(PathBuf::from(p));
    }
    places.push(PathBuf::from("/Applications/harness.app"));
    if let Some(home) = std::env::var_os("HOME") {
        places.push(PathBuf::from(home).join("Applications/harness.app"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            places.push(dir.join("bundle/harness.app"));
            places.push(dir.join("../release/bundle/harness.app"));
        }
    }
    places
        .into_iter()
        .find(|p| p.join("Contents/MacOS/harness-app").exists())
}

/// `harness app`: open the Mac app (or bring it to the front).
fn open_app() -> anyhow::Result<ExitCode> {
    if !cfg!(target_os = "macos") {
        anyhow::bail!("the harness app is for macOS only; use `harness` for the dashboard");
    }
    let Some(app) = find_app() else {
        anyhow::bail!(
            "the harness Mac app isn't installed. Build and install it from the harness \
             source folder with: scripts/build-app.sh --install"
        );
    };
    let mut cmd = std::process::Command::new("/usr/bin/open");
    // harness's own settings (e.g. HARNESS_HOME) go to the app too.
    let ours: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| k.starts_with("HARNESS_") && k != "HARNESS_APP")
        .collect();
    if !ours.is_empty() {
        cmd.arg("-n");
    }
    for (k, v) in ours {
        cmd.arg("--env").arg(format!("{k}={v}"));
    }
    let status = cmd.arg(&app).status().context("running open")?;
    if !status.success() {
        anyhow::bail!("could not open {}", app.display());
    }
    Ok(ExitCode::SUCCESS)
}

fn run_daemon(paths: Paths) -> anyhow::Result<ExitCode> {
    std::fs::create_dir_all(paths.logs_dir())?;
    let appender = tracing_appender::rolling::daily(paths.logs_dir(), "daemon.log");
    let (writer, _flush_guard) = tracing_appender::non_blocking(appender);
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("HARNESS_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let rt = tokio::runtime::Runtime::new()?;
    if let Err(e) = rt.block_on(harness_daemon::run(paths)) {
        tracing::error!("daemon failed: {e:#}");
        return Err(e);
    }
    Ok(ExitCode::SUCCESS)
}

fn print_sessions(sessions: &[SessionInfo]) {
    if sessions.is_empty() {
        println!("No sessions. Start one with: harness new claude (or codex, gemini, opencode)");
        return;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let rows: Vec<[String; 7]> = sessions
        .iter()
        .map(|s| {
            let status = s.status_label();
            let mut folder = s.cwd.display().to_string();
            if !home.is_empty() && folder.starts_with(&home) {
                folder = format!("~{}", &folder[home.len()..]);
            }
            [
                s.id.clone(),
                s.name.clone(),
                s.tool.clone(),
                status,
                format_age(now.saturating_sub(s.created_at)),
                if s.attached > 0 { "yes" } else { "" }.to_string(),
                folder,
            ]
        })
        .collect();
    let header = ["ID", "NAME", "TOOL", "STATUS", "AGE", "ATTACHED", "FOLDER"];
    let mut widths: Vec<usize> = header.iter().map(|h| h.len()).collect();
    for r in &rows {
        for (w, c) in widths.iter_mut().zip(r) {
            *w = (*w).max(c.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let mut out = String::new();
        for (i, c) in cells.iter().enumerate() {
            if i + 1 == cells.len() {
                out.push_str(c);
            } else {
                out.push_str(&format!("{:<w$}  ", c, w = widths[i]));
            }
        }
        println!("{}", out.trim_end());
    };
    line(header.to_vec());
    for r in &rows {
        line(r.iter().map(String::as_str).collect());
    }
}
