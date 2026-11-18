//! The MCP page: every MCP server configured in any tool, as the dashboard's MCP screen
//! shows it, ready for the web page to draw.

use crate::model::mcp_status;
use harness_core::{format_age, McpHealth, McpReport, SessionInfo};
use harness_tui::mcp::{from_short, latency, origin_label, summary, tilde, tool_count};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolRow {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerRow {
    pub key: String,
    pub name: String,
    pub glyph: &'static str,
    pub class: &'static str,
    /// `ok`, `needs auth`, `failing`, `checking`, `off`.
    pub status: &'static str,
    pub tools: Option<usize>,
    /// `stdio` / `http` / `sse`.
    pub kind: String,
    pub target: String,
    /// `claude user +1`.
    pub from: String,
    /// Every config that defines it: `claude · user · ~/.claude.json`.
    pub origins: Vec<String>,
    pub latency: String,
    pub checked: String,
    /// Names of the sessions that load it.
    pub used_by: Vec<String>,
    /// The full error (failing) or what the server said (needs auth).
    pub error: Option<String>,
    pub tool_list: Vec<ToolRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpPage {
    /// `12 servers · 9 ok · 1 needs auth · 2 failing`.
    pub summary: String,
    pub servers: Vec<ServerRow>,
    /// Config files that exist but couldn't be read.
    pub config_errors: Vec<String>,
    /// Some check is still running (ask again soon).
    pub busy: bool,
}

pub fn page(report: &McpReport, sessions: &[SessionInfo], home: &str, now: u64) -> McpPage {
    let servers = report
        .servers
        .iter()
        .map(|s| {
            let (glyph, class) = mcp_status(&s.health);
            let status = match &s.health {
                McpHealth::Checking => "checking",
                McpHealth::Ok { .. } => "ok",
                McpHealth::NeedsAuth { .. } => "needs auth",
                McpHealth::Failing { .. } => "failing",
                McpHealth::Disabled => "off",
            };
            let checked = if s.checking {
                "checking now…".to_string()
            } else {
                s.checked_at
                    .map(|at| format!("checked {} ago", format_age(now.saturating_sub(at))))
                    .unwrap_or_default()
            };
            ServerRow {
                key: s.key.clone(),
                name: s.name.clone(),
                glyph,
                class,
                status,
                tools: tool_count(s),
                kind: s.kind.clone(),
                target: s.target.clone(),
                from: from_short(s),
                origins: s.origins.iter().map(|o| origin_label(o, home)).collect(),
                latency: latency(s),
                checked,
                used_by: s
                    .sessions
                    .iter()
                    .map(|id| {
                        sessions
                            .iter()
                            .find(|x| &x.id == id)
                            .map(|x| x.name.clone())
                            .unwrap_or_else(|| id.clone())
                    })
                    .collect(),
                error: match &s.health {
                    McpHealth::Failing { error, .. } => Some(error.clone()),
                    McpHealth::NeedsAuth { detail } => Some(detail.clone()),
                    _ => None,
                },
                tool_list: match &s.health {
                    McpHealth::Ok { tools, .. } => tools
                        .iter()
                        .map(|t| ToolRow {
                            name: t.name.clone(),
                            description: t.description.clone(),
                        })
                        .collect(),
                    _ => Vec::new(),
                },
            }
        })
        .collect();
    McpPage {
        summary: summary(report),
        servers,
        config_errors: report
            .config_errors
            .iter()
            .map(|e| format!("{} · {}: {}", e.tool, tilde(&e.file, home), e.error))
            .collect(),
        busy: report.busy(),
    }
}
