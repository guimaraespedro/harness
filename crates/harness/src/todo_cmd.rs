//! `harness todo add|ls|done|move`: the board from the command line, for scripts.

use anyhow::Context;
use clap::Subcommand;
use harness_client::Client;
use harness_core::listing::{project_name, project_root};
use harness_core::todo::{agent_label, column_cards, linked_session};
use harness_core::{BoardFilter, Column, SessionInfo, Todo, TodoOp};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum TodoCmd {
    /// Add a card to the board, tagged with this folder's project.
    Add {
        /// Its title (quote it, or pass several words).
        #[arg(required = true)]
        text: Vec<String>,
        /// More details; sent to the agent with the title when it's started.
        #[arg(long)]
        notes: Option<String>,
        /// No project tag (a card for yourself).
        #[arg(long, alias = "no-project")]
        personal: bool,
        /// The column: todo (default), doing, review or done.
        #[arg(long, value_parser = parse_column)]
        column: Option<Column>,
    },
    /// List the board's cards by column, with their number (#12), project and agent.
    Ls {
        /// Only cards tagged with this folder's project.
        #[arg(long)]
        here: bool,
        /// Print JSON instead.
        #[arg(long)]
        json: bool,
    },
    /// Move cards to "Done", by their number in `harness todo ls`.
    Done {
        #[arg(required = true)]
        numbers: Vec<i64>,
    },
    /// Move a card to a column: todo, doing, review or done.
    Move {
        number: i64,
        #[arg(value_parser = parse_column)]
        column: Column,
    },
}

fn parse_column(s: &str) -> Result<Column, String> {
    Column::parse(s).ok_or_else(|| format!("'{s}' isn't a column: use todo, doing, review or done"))
}

fn here() -> anyhow::Result<PathBuf> {
    let cwd = std::env::current_dir().context("current folder")?;
    Ok(project_root(&cwd))
}

/// `#12` → 12.
fn find(todos: &[Todo], n: i64) -> anyhow::Result<&Todo> {
    todos
        .iter()
        .find(|t| t.id == n)
        .with_context(|| format!("there's no card #{n} (see `harness todo ls`)"))
}

pub fn run(client: &Client, cmd: TodoCmd) -> anyhow::Result<ExitCode> {
    client.connect_or_start()?;
    match cmd {
        TodoCmd::Add {
            text,
            notes,
            personal,
            column,
        } => {
            let project = if personal { None } else { Some(here()?) };
            let column = column.unwrap_or_default();
            let t = client
                .todo(TodoOp::Add {
                    project,
                    text: text.join(" "),
                    notes: notes.unwrap_or_default(),
                    column,
                })?
                .context("the daemon didn't return the new card")?;
            let tag = t
                .project
                .as_deref()
                .map(|p| format!(" [{}]", project_name(p)))
                .unwrap_or_default();
            println!("#{} {}{tag} → {}", t.id, t.text, column.label());
            Ok(ExitCode::SUCCESS)
        }
        TodoCmd::Ls {
            here: only_here,
            json,
        } => {
            let todos = client.todos()?;
            let sessions = client.sessions()?;
            let filter = if only_here {
                BoardFilter::Project(here()?)
            } else {
                BoardFilter::All
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&as_json(&todos, &sessions, &filter))?
                );
            } else {
                print!("{}", listing(&todos, &sessions, &filter));
            }
            Ok(ExitCode::SUCCESS)
        }
        TodoCmd::Done { numbers } => {
            let todos = client.todos()?;
            let picked = numbers
                .iter()
                .map(|n| find(&todos, *n).cloned())
                .collect::<anyhow::Result<Vec<_>>>()?;
            for t in picked {
                client.todo(TodoOp::Done {
                    id: t.id,
                    done: true,
                })?;
                println!("✓ #{} {}", t.id, t.text);
            }
            Ok(ExitCode::SUCCESS)
        }
        TodoCmd::Move { number, column } => {
            let todos = client.todos()?;
            let t = find(&todos, number)?;
            client.todo(TodoOp::Move {
                id: t.id,
                column,
                before: None,
            })?;
            println!("#{} {} → {}", t.id, t.text, column.label());
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Done cards shown by `harness todo ls` (the most recent).
const DONE_SHOWN: usize = 5;

/// The text `harness todo ls` prints.
pub fn listing(todos: &[Todo], sessions: &[SessionInfo], filter: &BoardFilter) -> String {
    if !todos.iter().any(|t| filter.matches(t)) {
        return match filter {
            BoardFilter::Project(p) => format!(
                "No cards for {}. Add one with: harness todo add \"…\"\n",
                project_name(p)
            ),
            _ => "The board is empty. Add a card with: harness todo add \"…\"\n".into(),
        };
    }
    let shown: Vec<&Todo> = todos.iter().filter(|t| filter.matches(t)).collect();
    let num_w = shown
        .iter()
        .map(|t| t.id.to_string().len())
        .max()
        .unwrap_or(1);
    let text_w = shown
        .iter()
        .map(|t| t.text.chars().count())
        .max()
        .unwrap_or(0)
        .min(50);
    let tags = matches!(filter, BoardFilter::All);
    let tag_w = shown
        .iter()
        .filter_map(|t| t.project.as_deref())
        .map(|p| project_name(p).chars().count())
        .max()
        .unwrap_or(0)
        .min(20);
    let mut out = String::new();
    for column in Column::ALL {
        let cards = column_cards(todos, column, filter);
        out.push_str(&format!(
            "{} ({})\n",
            column.label().to_uppercase(),
            cards.len()
        ));
        let limit = if column == Column::Done {
            DONE_SHOWN
        } else {
            usize::MAX
        };
        for t in cards.iter().take(limit) {
            let mut line = format!(
                "  {:>w$} {}",
                format!("#{}", t.id),
                fit(&t.text, text_w),
                w = num_w + 1
            );
            if tags {
                let tag = t.project.as_deref().map(project_name).unwrap_or_default();
                line.push_str(&format!("  {}", fit(&tag, tag_w)));
            }
            if let Some(s) = linked_session(t, sessions) {
                line.push_str(&format!("  ▸ {} · {}", s.name, agent_label(s)));
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        if cards.len() > limit {
            out.push_str(&format!("  … and {} more\n", cards.len() - limit));
        }
    }
    out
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

fn as_json(todos: &[Todo], sessions: &[SessionInfo], filter: &BoardFilter) -> serde_json::Value {
    let items: Vec<serde_json::Value> = Column::ALL
        .iter()
        .flat_map(|c| column_cards(todos, *c, filter))
        .map(|t| {
            let s = linked_session(t, sessions);
            serde_json::json!({
                "number": t.id,
                "text": t.text,
                "notes": t.notes,
                "column": t.column,
                "project": t.project,
                "session": s.map(|s| s.id.clone()),
                "session_name": s.map(|s| s.name.clone()),
                "agent": s.map(agent_label),
            })
        })
        .collect();
    serde_json::Value::Array(items)
}
