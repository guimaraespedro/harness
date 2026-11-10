mod client;

use anyhow::Context;
use clap::{Parser, Subcommand};
use client::Client;
use harness_core::paths::Paths;
use harness_core::{Request, Response, SessionInfo, SessionState};
use harness_tui::attach::AttachEnd;
use std::collections::BTreeMap;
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
        /// Which tool to run, e.g. `claude`.
        tool: String,
        /// Session name (defaults to the folder name).
        #[arg(long)]
        name: Option<String>,
        /// Start it in the background without attaching.
        #[arg(short, long)]
        detach: bool,
        /// Extra arguments passed to the tool (after `--`).
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Attach to a running session (by id, id prefix or name). Ctrl-] detaches.
    Attach { id: String },
    /// List sessions.
    Ls {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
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
            println!("The dashboard arrives in milestone M1. For now:");
            println!("  harness new claude     start Claude Code here and attach");
            println!("  harness ls             list sessions");
            println!("  harness attach <id>    reattach (Ctrl-] detaches)");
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
            let sessions = match client.request(&Request::List, false) {
                Ok(Response::Sessions { sessions }) => sessions,
                Ok(other) => anyhow::bail!("unexpected response: {other:?}"),
                Err(_) => Vec::new(), // no daemon = no sessions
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
            detach,
            args,
        }) => {
            let cwd = std::env::current_dir().context("current folder")?;
            let (cols, rows) = harness_tui::terminal::size();
            let env: BTreeMap<String, String> = std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect();
            let req = Request::New {
                tool,
                args,
                cwd,
                name,
                env,
                cols,
                rows,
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
            attach(&client, &session.id).with_context(|| {
                format!(
                    "session {} started and keeps running in the background",
                    session.id
                )
            })
        }
        Some(Cmd::Attach { id }) => attach(&client, &id),
    }
}

fn attach(client: &Client, id: &str) -> anyhow::Result<ExitCode> {
    let (cols, rows) = harness_tui::terminal::size();
    let mut stream = client
        .connect()
        .map_err(|_| anyhow::anyhow!("the harness daemon is not running (no sessions)"))?;
    client::send(
        &mut stream,
        &Request::Attach {
            id: id.to_string(),
            cols,
            rows,
        },
    )?;
    let session = match client::read_response(&mut stream)? {
        Response::Attached { session } => session,
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected response: {other:?}"),
    };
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
    match end {
        AttachEnd::Detached => {
            println!(
                "\r\n[harness: detached from {} ({}). Reattach with: harness attach {}]",
                session.name, session.id, session.id
            );
        }
        AttachEnd::StreamClosed => {
            println!("\r\n[harness: {} ({}) ended]", session.name, session.id);
        }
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
        println!("No sessions. Start one with: harness new claude");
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
            let status = match &s.state {
                SessionState::Running => "running".to_string(),
                SessionState::Exited { code: Some(c) } => format!("exited ({c})"),
                SessionState::Exited { code: None } => "killed".to_string(),
            };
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

fn format_age(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}
