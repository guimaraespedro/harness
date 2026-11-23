//! `harness todo add|ls|done`: the to-do list of the current folder's project, for scripts
//! and the command line.

use anyhow::Context;
use clap::Subcommand;
use harness_client::Client;
use harness_core::listing::{project_name, project_root};
use harness_core::todo::{linked_session, project_todos, todo_state};
use harness_core::{SessionInfo, Todo, TodoOp};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum TodoCmd {
    /// Add a to-do at the end of the list.
    Add {
        /// What to do (quote it, or pass several words).
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// List the to-dos: open ones numbered, with their state and session, then done ones.
    Ls {
        /// Print JSON instead of a list.
        #[arg(long)]
        json: bool,
    },
    /// Tick off to-dos by their number in `harness todo ls`.
    Done {
        #[arg(required = true)]
        numbers: Vec<usize>,
    },
}

fn project() -> anyhow::Result<PathBuf> {
    let cwd = std::env::current_dir().context("current folder")?;
    Ok(project_root(&cwd))
}

pub fn run(client: &Client, cmd: TodoCmd) -> anyhow::Result<ExitCode> {
    client.connect_or_start()?;
    let project = project()?;
    match cmd {
        TodoCmd::Add { text } => {
            let text = text.join(" ");
            let todo = client
                .todo(TodoOp::Add {
                    project: project.clone(),
                    text,
                })?
                .context("the daemon didn't return the new to-do")?;
            let todos = client.todos()?;
            let (open, _) = project_todos(&todos, &project);
            let n = open
                .iter()
                .position(|t| t.id == todo.id)
                .map_or(0, |i| i + 1);
            println!("{n}. {} (in {})", todo.text, project_name(&project));
            Ok(ExitCode::SUCCESS)
        }
        TodoCmd::Ls { json } => {
            let todos = client.todos()?;
            let sessions = client.sessions()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&as_json(&todos, &sessions, &project))?
                );
            } else {
                print!("{}", listing(&todos, &sessions, &project));
            }
            Ok(ExitCode::SUCCESS)
        }
        TodoCmd::Done { numbers } => {
            let todos = client.todos()?;
            let (open, _) = project_todos(&todos, &project);
            // Look every number up first: ticking one shifts the numbers after it.
            let mut picked = Vec::new();
            for n in &numbers {
                match n.checked_sub(1).and_then(|i| open.get(i)) {
                    Some(t) => picked.push((*t).clone()),
                    None => anyhow::bail!(
                        "there's no to-do number {n} in {} (see `harness todo ls`)",
                        project_name(&project)
                    ),
                }
            }
            for t in picked {
                client.todo(TodoOp::Done {
                    id: t.id,
                    done: true,
                })?;
                println!("✓ {}", t.text);
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The text `harness todo ls` prints.
pub fn listing(todos: &[Todo], sessions: &[SessionInfo], project: &std::path::Path) -> String {
    let name = project_name(project);
    let (open, done) = project_todos(todos, project);
    if open.is_empty() && done.is_empty() {
        return format!("No to-dos in {name}. Add one with: harness todo add \"…\"\n");
    }
    let mut out = format!("{name} — to do ({})\n", open.len());
    let width = open
        .iter()
        .map(|t| t.text.chars().count())
        .max()
        .unwrap_or(0)
        .min(50);
    for (i, t) in open.iter().enumerate() {
        let state = todo_state(t, sessions);
        let text = fit(&t.text, width);
        let session = linked_session(t, sessions)
            .map(|s| format!("  ▸ {} · {}", s.name, state.label()))
            .unwrap_or_default();
        out.push_str(&format!(
            "{:>3}. {} {text}{session}\n",
            i + 1,
            state.glyph()
        ));
    }
    if !done.is_empty() {
        out.push_str(&format!("done ({})\n", done.len()));
        for t in &done {
            out.push_str(&format!("     ✓ {}\n", t.text));
        }
    }
    // Trailing spaces from padding the last column aren't wanted.
    out.lines().map(|l| format!("{}\n", l.trim_end())).collect()
}

fn fit(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w {
        format!("{s:<w$}")
    } else {
        let mut out: String = s.chars().take(w.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn as_json(
    todos: &[Todo],
    sessions: &[SessionInfo],
    project: &std::path::Path,
) -> serde_json::Value {
    let (open, done) = project_todos(todos, project);
    let item = |n: Option<usize>, t: &Todo| {
        let s = linked_session(t, sessions);
        serde_json::json!({
            "number": n,
            "id": t.id,
            "text": t.text,
            "state": todo_state(t, sessions),
            "session": s.map(|s| s.id.clone()),
            "session_name": s.map(|s| s.name.clone()),
            "project": t.project,
        })
    };
    let items: Vec<serde_json::Value> = open
        .iter()
        .enumerate()
        .map(|(i, t)| item(Some(i + 1), t))
        .chain(done.iter().map(|t| item(None, t)))
        .collect();
    serde_json::Value::Array(items)
}
