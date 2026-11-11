mod client;
mod mcp_cmd;

use anyhow::Context;
use clap::{Parser, Subcommand};
use client::Client;
use harness_core::config::Settings;
use harness_core::paths::Paths;
use harness_core::{format_age, Request, Response, ScreenSnapshot, SessionInfo};
use harness_tui::attach::AttachEnd;
use harness_tui::dialog::NewSessionSpec;
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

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
    /// Stop a session (if it's running) and remove it from the list.
    Kill {
        id: String,
        /// Also delete the git worktree harness created for it (refused if it has
        /// uncommitted changes; the branch is kept).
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
            match client.request(&Request::Shutdown, false) {
                Ok(_) => println!("harness daemon stopped"),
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
            id,
            delete_worktree,
        }) => {
            expect_ok(client.request(
                &Request::Kill {
                    id,
                    delete_worktree,
                },
                true,
            )?)?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Cmd::Mcp {
            refresh,
            json,
            tools,
        }) => mcp_cmd::run(&client, refresh, json, tools),
    }
}

/// This process's environment (agents are started with the environment of the terminal
/// that asked for them).
fn client_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn expect_ok(resp: Response) -> anyhow::Result<()> {
    match resp {
        Response::Ok => Ok(()),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected response: {other:?}"),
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
        match self.client.request(&Request::List, false)? {
            Response::Sessions { sessions } => Ok(sessions),
            other => anyhow::bail!("unexpected response: {other:?}"),
        }
    }

    fn screen(&self, id: &str, scroll: usize) -> anyhow::Result<ScreenSnapshot> {
        match self.client.request(
            &Request::Screen {
                id: id.into(),
                scroll,
            },
            false,
        )? {
            Response::Screen { screen } => Ok(screen),
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected response: {other:?}"),
        }
    }

    fn attach(&self, id: &str) -> anyhow::Result<()> {
        attach(self.client, id).map(|_| ())
    }

    fn open_pane(&self, id: &str, cols: u16, rows: u16) -> anyhow::Result<UnixStream> {
        let (stream, _) = open_attach(self.client, id, cols, rows, true)?;
        Ok(stream)
    }

    fn resize(&self, id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        expect_ok(self.client.request(
            &Request::Resize {
                id: id.into(),
                cols,
                rows,
            },
            false,
        )?)
    }

    fn mcp(
        &self,
        folders: &[std::path::PathBuf],
        recheck: bool,
    ) -> anyhow::Result<harness_core::McpReport> {
        mcp_cmd::fetch(self.client, folders.to_vec(), recheck)
    }

    fn tools(&self) -> anyhow::Result<Vec<String>> {
        match self.client.request(&Request::Tools, false)? {
            Response::Tools { tools } => Ok(tools),
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected response: {other:?}"),
        }
    }

    fn new_session(
        &self,
        spec: &NewSessionSpec,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<SessionInfo> {
        let req = Request::New {
            tool: spec.tool.clone(),
            args: Vec::new(),
            cwd: spec.cwd.clone(),
            name: None,
            model: spec.model.clone(),
            prompt: spec.prompt.clone(),
            env: client_env(),
            cols,
            rows,
            worktree: spec.worktree,
            branch: spec.branch.clone(),
        };
        match self.client.request(&req, false)? {
            Response::Created { session } => Ok(session),
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected response: {other:?}"),
        }
    }

    fn rename(&self, id: &str, name: &str) -> anyhow::Result<()> {
        expect_ok(self.client.request(
            &Request::Rename {
                id: id.into(),
                name: name.into(),
            },
            false,
        )?)
    }

    fn kill(&self, id: &str, delete_worktree: bool) -> anyhow::Result<()> {
        expect_ok(self.client.request(
            &Request::Kill {
                id: id.into(),
                delete_worktree,
            },
            false,
        )?)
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

/// Ask the daemon to attach to session `id` at `cols` x `rows` (resuming it if needed).
/// On success the stream is in raw mode: the agent's output one way, keys the other.
fn open_attach(
    client: &Client,
    id: &str,
    cols: u16,
    rows: u16,
    quiet: bool,
) -> anyhow::Result<(UnixStream, SessionInfo)> {
    let mut stream = client
        .connect()
        .map_err(|_| anyhow::anyhow!("the harness daemon is not running (no sessions)"))?;
    client::send(
        &mut stream,
        &Request::Attach {
            id: id.to_string(),
            cols,
            rows,
            env: client_env(),
            quiet,
        },
    )?;
    match client::read_response(&mut stream)? {
        Response::Attached { session } => Ok((stream, session)),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected response: {other:?}"),
    }
}

fn attach(client: &Client, id: &str) -> anyhow::Result<(SessionInfo, AttachEnd)> {
    let (cols, rows) = harness_tui::terminal::size();
    let (stream, session) = open_attach(client, id, cols, rows, false)?;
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
