//! `harness mcp`: the MCP screen as text.

use crate::client::Client;
use harness_core::{McpHealth, McpReport, Request, Response};
use harness_tui::mcp::{from_short, latency, origin_label, status, summary, tool_count};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// Longest we wait for checks still running (local servers get 30 s each).
const WAIT: Duration = Duration::from_secs(120);

pub fn fetch(client: &Client, folders: Vec<PathBuf>, refresh: bool) -> anyhow::Result<McpReport> {
    match client.request(&Request::Mcp { folders, refresh }, false)? {
        Response::Mcp { report } => Ok(report),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected response: {other:?}"),
    }
}

pub fn run(client: &Client, refresh: bool, json: bool, tools: bool) -> anyhow::Result<ExitCode> {
    // Starts the daemon if needed.
    client.request(&Request::Ping, true)?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let mut report = fetch(client, vec![cwd.clone()], refresh)?;
    let started = Instant::now();
    if report.busy() && !json {
        eprintln!("checking MCP servers…");
    }
    while report.busy() && started.elapsed() < WAIT {
        std::thread::sleep(Duration::from_millis(250));
        report = fetch(client, vec![cwd.clone()], false)?;
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_report(&report, tools);
    }
    Ok(ExitCode::SUCCESS)
}

fn print_report(report: &McpReport, tools: bool) {
    let home = std::env::var("HOME").unwrap_or_default();
    if report.servers.is_empty() {
        println!("No MCP servers are configured in any of your AI tools for this folder.");
    }
    let header = [
        "NAME", "STATUS", "TOOLS", "TYPE", "TARGET", "FROM", "LATENCY",
    ];
    let rows: Vec<[String; 7]> = report
        .servers
        .iter()
        .map(|s| {
            let (glyph, label, _) = status(s);
            let mut target = s.target.clone();
            if target.chars().count() > 50 {
                target = target.chars().take(49).collect::<String>() + "…";
            }
            [
                s.name.clone(),
                format!("{glyph} {label}"),
                tool_count(s).map(|n| n.to_string()).unwrap_or_default(),
                s.kind.clone(),
                target,
                from_short(s),
                latency(s),
            ]
        })
        .collect();
    if !rows.is_empty() {
        let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
        for r in &rows {
            for (w, c) in widths.iter_mut().zip(r) {
                *w = (*w).max(c.chars().count());
            }
        }
        let line = |cells: Vec<&str>| {
            let out: Vec<String> = cells
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let pad = widths[i].saturating_sub(c.chars().count());
                    format!("{c}{}", " ".repeat(pad))
                })
                .collect();
            println!("{}", out.join("  ").trim_end());
        };
        line(header.to_vec());
        for (r, s) in rows.iter().zip(&report.servers) {
            line(r.iter().map(String::as_str).collect());
            let detail = match &s.health {
                McpHealth::Failing { error, .. } => Some(error.as_str()),
                McpHealth::NeedsAuth { detail } => Some(detail.as_str()),
                _ => None,
            };
            if let Some(d) = detail {
                for l in d.lines().filter(|l| !l.trim().is_empty()).take(6) {
                    println!("    {l}");
                }
            }
            if tools {
                if let McpHealth::Ok { tools, .. } = &s.health {
                    for t in tools {
                        println!("    · {}", t.name);
                    }
                }
            }
        }
        println!();
        println!("{}", summary(report));
        println!("Where each server is configured:");
        for s in &report.servers {
            for o in &s.origins {
                println!("  {:<20} {}", s.name, origin_label(o, &home));
            }
        }
    }
    for e in &report.config_errors {
        println!(
            "✗ couldn't read {} ({}): {}",
            harness_tui::mcp::tilde(&e.file, &home),
            e.tool,
            e.error
        );
    }
}
