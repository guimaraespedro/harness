//! The MCP screen (`m`): every configured MCP server with its health, and a detail view
//! with its tools or its error. Also the labels the MCP bar and `harness mcp` use.

use crate::dashboard::{fit, hline};
use harness_core::mcp::McpOrigin;
use harness_core::{format_age, McpHealth, McpReport, McpServerInfo, SessionInfo};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use std::path::Path;

/// Where the user is on the MCP screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpView {
    /// Key of the selected server.
    pub selected: Option<String>,
    /// Showing the selected server's details.
    pub detail: bool,
    /// First line shown in the detail view.
    pub scroll: u16,
}

/// Glyph, label and colour for a server's status.
pub fn status(s: &McpServerInfo) -> (&'static str, &'static str, Style) {
    match &s.health {
        McpHealth::Checking => ("…", "checking", Style::new().fg(Color::DarkGray)),
        McpHealth::Ok { .. } => ("✓", "ok", Style::new().fg(Color::Green)),
        McpHealth::NeedsAuth { .. } => ("⚠", "needs auth", Style::new().fg(Color::Yellow)),
        McpHealth::Failing { .. } => ("✗", "failing", Style::new().fg(Color::Red)),
        McpHealth::Disabled => ("–", "off", Style::new().fg(Color::DarkGray)),
    }
}

pub fn tool_count(s: &McpServerInfo) -> Option<usize> {
    match &s.health {
        McpHealth::Ok { tools, .. } => Some(tools.len()),
        _ => None,
    }
}

pub fn latency(s: &McpServerInfo) -> String {
    let ms = match &s.health {
        McpHealth::Ok { latency_ms, .. } => Some(*latency_ms),
        McpHealth::Failing { latency_ms, .. } => *latency_ms,
        _ => None,
    };
    match ms {
        Some(ms) if ms < 1000 => format!("{ms} ms"),
        Some(ms) => format!("{:.1} s", ms as f64 / 1000.0),
        None => String::new(),
    }
}

/// `/Users/me/x` → `~/x`.
pub fn tilde(path: &Path, home: &str) -> String {
    let p = path.display().to_string();
    match p.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => p,
    }
}

/// `claude · user · ~/.claude.json`
pub fn origin_label(o: &McpOrigin, home: &str) -> String {
    format!(
        "{} · {} · {}",
        o.tool,
        o.scope.label(),
        tilde(&o.file, home)
    )
}

/// The first origin, short (`claude user`), plus how many more.
pub fn from_short(s: &McpServerInfo) -> String {
    let Some(first) = s.origins.first() else {
        return String::new();
    };
    let mut out = format!("{} {}", first.tool, first.scope.label());
    if s.origins.len() > 1 {
        out.push_str(&format!(" +{}", s.origins.len() - 1));
    }
    out
}

/// One-line summary: `12 servers · 9 ok · 1 needs auth · 2 failing`.
pub fn summary(report: &McpReport) -> String {
    let count = |f: fn(&McpHealth) -> bool| report.servers.iter().filter(|s| f(&s.health)).count();
    let mut parts = vec![format!(
        "{} server{}",
        report.servers.len(),
        if report.servers.len() == 1 { "" } else { "s" }
    )];
    for (n, label) in [
        (count(|h| matches!(h, McpHealth::Ok { .. })), "ok"),
        (
            count(|h| matches!(h, McpHealth::NeedsAuth { .. })),
            "needs auth",
        ),
        (count(|h| matches!(h, McpHealth::Failing { .. })), "failing"),
        (count(|h| matches!(h, McpHealth::Disabled)), "off"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {label}"));
        }
    }
    let busy = report
        .servers
        .iter()
        .filter(|s| s.checking || s.health == McpHealth::Checking)
        .count();
    if busy > 0 {
        parts.push(format!("checking {busy}…"));
    }
    parts.join(" · ")
}

/// The MCP bar: servers used by `session` (or every server if `None`), as
/// `✓ github (42)  ⚠ exa (needs auth)  ✗ local-db`, cut to `width` with `+N more`.
pub fn bar_spans(
    report: &McpReport,
    session: Option<&SessionInfo>,
    width: usize,
) -> Vec<Span<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let servers: Vec<&McpServerInfo> = report
        .servers
        .iter()
        .filter(|s| s.health != McpHealth::Disabled)
        .filter(|s| session.is_none_or(|x| s.sessions.contains(&x.id)))
        .collect();
    if servers.is_empty() {
        let msg = match session {
            Some(s) => format!("no MCP servers for {} here", s.tool),
            None => "no MCP servers configured".into(),
        };
        return vec![Span::styled(msg, dim)];
    }
    let mut spans = Vec::new();
    let mut used = 0usize;
    for (i, s) in servers.iter().enumerate() {
        let (glyph, label, style) = status(s);
        let text = match &s.health {
            McpHealth::Ok { tools, .. } => format!(" {} ({})  ", s.name, tools.len()),
            McpHealth::NeedsAuth { .. } => format!(" {} ({label})  ", s.name),
            _ => format!(" {}  ", s.name),
        };
        let len = 1 + text.chars().count();
        let left = servers.len() - i - 1;
        let more = if left > 0 {
            format!("+{left} more").len()
        } else {
            0
        };
        if i > 0 && used + len + more > width {
            spans.push(Span::styled(format!("+{} more", servers.len() - i), dim));
            break;
        }
        spans.push(Span::styled(glyph, style));
        spans.push(Span::raw(text));
        used += len;
    }
    spans
}

// ---------------------------------------------------------------------------------------
// The screen

/// Keys shown at the bottom of the MCP screen.
pub fn key_help(view: &McpView) -> &'static [(&'static str, &'static str)] {
    if view.detail {
        &[("↑↓", "scroll"), ("R", "re-check"), ("esc", "back")]
    } else {
        &[
            ("⏎", "details"),
            ("↑↓", "select"),
            ("R", "re-check all"),
            ("esc", "back"),
        ]
    }
}

pub struct ScreenData<'a> {
    pub report: Option<&'a McpReport>,
    pub error: Option<&'a str>,
    pub sessions: &'a [SessionInfo],
    pub home: &'a str,
    pub now: u64,
}

/// Draw the MCP screen into the whole `area`. `message` replaces the key help.
pub fn render(buf: &mut Buffer, area: Rect, view: &McpView, d: &ScreenData, message: Option<&str>) {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let (x0, y0) = (area.x, area.y);
    let x1 = area.x + area.width - 1;
    let ybot = area.y + area.height - 1;
    let keys_y = ybot - 1;
    let sep2_y = ybot - 2;
    let summary_y = ybot - 3;
    let sep1_y = ybot - 4;
    let inner_w = area.width - 2;
    hline(buf, y0, x0, x1, "┌", "┐");
    hline(buf, ybot, x0, x1, "└", "┘");
    hline(buf, sep1_y, x0, x1, "├", "┤");
    hline(buf, sep2_y, x0, x1, "├", "┤");
    for y in (y0 + 1)..ybot {
        if y != sep1_y && y != sep2_y {
            buf[(x0, y)].set_symbol("│");
            buf[(x1, y)].set_symbol("│");
        }
    }
    let selected = d.report.and_then(|r| {
        r.servers
            .iter()
            .find(|s| Some(&s.key) == view.selected.as_ref())
    });
    let title = match (view.detail, selected) {
        (true, Some(s)) => format!(" harness ─ MCP ─ {} ", s.name),
        _ => " harness ─ MCP servers ".to_string(),
    };
    Line::styled(title, bold).render(Rect::new(x0 + 1, y0, inner_w.saturating_sub(1), 1), buf);

    let body = Rect::new(x0 + 1, y0 + 1, inner_w, sep1_y - y0 - 1);
    match (d.report, d.error) {
        (_, Some(err)) => {
            Line::styled(
                format!(" Can't get MCP servers: {err}"),
                Style::new().fg(Color::Red),
            )
            .render(Rect::new(body.x, body.y, body.width, 1), buf);
        }
        (None, None) => {
            Line::styled(" Reading MCP config…", dim)
                .render(Rect::new(body.x, body.y, body.width, 1), buf);
        }
        (Some(report), None) => match (view.detail, selected) {
            (true, Some(s)) => render_detail(buf, body, s, view.scroll, d),
            _ => render_table(buf, body, report, view, d.home),
        },
    }

    let summary_area = Rect::new(x0 + 1, summary_y, inner_w, 1);
    if let Some(r) = d.report {
        let w = summary_area.width.saturating_sub(1) as usize;
        Line::styled(format!(" {}", fit(&summary(r), w)), dim).render(summary_area, buf);
    }
    let keys_area = Rect::new(x0 + 1, keys_y, inner_w, 1);
    match message {
        Some(msg) => {
            Line::styled(format!(" {msg}"), Style::new().fg(Color::Yellow)).render(keys_area, buf)
        }
        None => {
            let mut spans = Vec::new();
            for (k, what) in key_help(view) {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(*k, bold));
                spans.push(Span::raw(format!(" {what} ")));
            }
            Line::from(spans).render(keys_area, buf);
        }
    }
}

struct Columns {
    name: usize,
    status: usize,
    tools: usize,
    kind: usize,
    target: usize,
    from: usize,
    latency: usize,
}

fn columns(width: usize, report: &McpReport) -> Columns {
    let longest =
        |f: &dyn Fn(&McpServerInfo) -> usize| report.servers.iter().map(f).max().unwrap_or(0);
    let mut c = Columns {
        name: longest(&|s| s.name.chars().count()).clamp(4, 22),
        status: 12,
        tools: 5,
        kind: 5,
        target: 0,
        from: longest(&|s| from_short(s).chars().count()).clamp(4, 22),
        latency: 7,
    };
    // One leading space, one space between columns.
    let fixed = |c: &Columns| 1 + c.name + c.status + c.tools + c.kind + c.from + c.latency + 7;
    if fixed(&c) + 12 > width {
        c.latency = 0;
    }
    if fixed(&c) + 12 > width {
        c.from = 0;
    }
    c.target = width.saturating_sub(fixed(&c));
    c
}

fn render_table(buf: &mut Buffer, area: Rect, report: &McpReport, view: &McpView, home: &str) {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    // Config files that couldn't be read, below the table.
    let red = Style::new().fg(Color::Red);
    let mut error_lines = Vec::new();
    for e in &report.config_errors {
        let text = format!("✗ {} ({}): {}", tilde(&e.file, home), e.tool, e.error);
        for (i, l) in wrap(&text, area.width.saturating_sub(4) as usize)
            .into_iter()
            .enumerate()
        {
            let pad = if i == 0 { " " } else { "   " };
            error_lines.push(Line::styled(format!("{pad}{l}"), red));
        }
    }
    if report.servers.is_empty() {
        let mut lines = vec![
            Line::styled(
                " No MCP servers are configured in any of your AI tools",
                dim,
            ),
            Line::styled(
                " (user config, or project config in your sessions' folders).",
                dim,
            ),
        ];
        if !error_lines.is_empty() {
            lines.push(Line::raw(""));
            lines.extend(error_lines);
        }
        for (i, l) in lines.into_iter().take(area.height as usize).enumerate() {
            l.render(Rect::new(area.x, area.y + i as u16, area.width, 1), buf);
        }
        return;
    }
    let c = columns(area.width as usize, report);
    let row = |cells: [(&str, usize, bool); 7]| -> String {
        let mut out = String::from(" ");
        for (text, w, right) in cells {
            if w == 0 {
                continue;
            }
            if right {
                out.push_str(&format!("{:>w$} ", fit(text, w).trim_end()));
            } else {
                out.push_str(&fit(text, w));
                out.push(' ');
            }
        }
        out
    };
    let header = row([
        ("NAME", c.name, false),
        ("STATUS", c.status, false),
        ("TOOLS", c.tools, true),
        ("TYPE", c.kind, false),
        ("TARGET", c.target, false),
        ("FROM", c.from, false),
        ("LATENCY", c.latency, true),
    ]);
    Line::styled(header, bold).render(Rect::new(area.x, area.y, area.width, 1), buf);

    let rows_area = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    let n = rows_area.height as usize;
    let sel = report
        .servers
        .iter()
        .position(|s| Some(&s.key) == view.selected.as_ref())
        .unwrap_or(0);
    let first = sel.saturating_sub(n.saturating_sub(1));
    let mut y = rows_area.y;
    for (i, s) in report.servers.iter().enumerate().skip(first).take(n) {
        let (glyph, label, style) = status(s);
        let tools = tool_count(s).map(|n| n.to_string()).unwrap_or_default();
        let status_text = if s.checking && s.health != McpHealth::Checking {
            format!("{glyph} {label} …")
        } else {
            format!("{glyph} {label}")
        };
        let text_style = if s.health == McpHealth::Disabled {
            dim
        } else {
            Style::new()
        };
        let mut line = Line::from(vec![
            Span::raw(" "),
            Span::styled(fit(&s.name, c.name), text_style),
            Span::raw(" "),
            Span::styled(fit(&status_text, c.status), style),
            Span::raw(" "),
            Span::raw(format!("{:>w$} ", tools, w = c.tools)),
            Span::styled(fit(&s.kind, c.kind), dim),
            Span::raw(" "),
            Span::styled(fit(&s.target, c.target), text_style),
            Span::raw(" "),
        ]);
        if c.from > 0 {
            line.spans.push(Span::styled(
                format!("{} ", fit(&from_short(s), c.from)),
                dim,
            ));
        }
        if c.latency > 0 {
            line.spans.push(Span::styled(
                format!("{:>w$} ", latency(s), w = c.latency),
                dim,
            ));
        }
        if i == sel {
            line = line.patch_style(Style::new().add_modifier(Modifier::REVERSED));
        }
        line.render(Rect::new(rows_area.x, y, rows_area.width, 1), buf);
        y += 1;
    }
    let bottom = rows_area.y + rows_area.height;
    for (y, l) in (y + 1..bottom).zip(error_lines) {
        l.render(Rect::new(rows_area.x, y, rows_area.width, 1), buf);
    }
}

/// Lines of the detail view (before scrolling).
pub fn detail_lines(s: &McpServerInfo, d: &ScreenData, width: usize) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let (glyph, label, style) = status(s);
    let mut head = vec![
        Span::styled(format!(" {}  ", s.name), bold),
        Span::styled(format!("{glyph} {label}"), style),
    ];
    if let Some(n) = tool_count(s) {
        head.push(Span::raw(format!(
            " · {n} tool{}",
            if n == 1 { "" } else { "s" }
        )));
    }
    let lat = latency(s);
    if !lat.is_empty() {
        head.push(Span::raw(format!(" · {lat}")));
    }
    if s.checking {
        head.push(Span::styled(" · checking now…", dim));
    } else if let Some(at) = s.checked_at {
        head.push(Span::styled(
            format!(" · checked {} ago", format_age(d.now.saturating_sub(at))),
            dim,
        ));
    }
    let mut lines = vec![Line::from(head), Line::raw("")];
    let field = |name: &str, value: String| {
        Line::from(vec![
            Span::styled(format!(" {name:<8} "), dim),
            Span::raw(value),
        ])
    };
    lines.push(field("Type", s.kind.clone()));
    for (i, chunk) in wrap(&s.target, width.saturating_sub(10))
        .into_iter()
        .enumerate()
    {
        lines.push(field(if i == 0 { "Target" } else { "" }, chunk));
    }
    for (i, o) in s.origins.iter().enumerate() {
        lines.push(field(
            if i == 0 { "From" } else { "" },
            origin_label(o, d.home),
        ));
    }
    let used: Vec<String> = s
        .sessions
        .iter()
        .map(|id| {
            d.sessions
                .iter()
                .find(|x| &x.id == id)
                .map(|x| x.name.clone())
                .unwrap_or_else(|| id.clone())
        })
        .collect();
    lines.push(field(
        "Used by",
        if used.is_empty() {
            "no session right now".into()
        } else {
            used.join(", ")
        },
    ));
    lines.push(Line::raw(""));
    let text_w = width.saturating_sub(2);
    match &s.health {
        McpHealth::Ok { tools, .. } => {
            lines.push(Line::styled(" TOOLS", bold));
            if tools.is_empty() {
                lines.push(Line::styled(" (this server offers no tools)", dim));
            }
            let name_w = tools
                .iter()
                .map(|t| t.name.chars().count())
                .max()
                .unwrap_or(0)
                .min(32);
            for t in tools {
                let desc = t.description.lines().next().unwrap_or("").to_string();
                lines.push(Line::from(vec![
                    Span::raw(format!(" {} ", fit(&t.name, name_w))),
                    Span::styled(desc, dim),
                ]));
            }
        }
        McpHealth::Failing { error, .. } => {
            lines.push(Line::styled(
                " ERROR",
                Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
            ));
            for l in wrap(error, text_w) {
                lines.push(Line::raw(format!(" {l}")));
            }
        }
        McpHealth::NeedsAuth { detail } => {
            lines.push(Line::styled(
                " NEEDS AUTH",
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ));
            for l in wrap(detail, text_w) {
                lines.push(Line::raw(format!(" {l}")));
            }
        }
        McpHealth::Disabled => {
            lines.push(Line::styled(
                " Turned off in the tool's config, so harness doesn't check it.",
                dim,
            ));
        }
        McpHealth::Checking => lines.push(Line::styled(" Checking…", dim)),
    }
    lines
}

fn render_detail(buf: &mut Buffer, area: Rect, s: &McpServerInfo, scroll: u16, d: &ScreenData) {
    let lines = detail_lines(s, d, area.width as usize);
    let max_scroll = lines.len().saturating_sub(area.height as usize);
    let start = (scroll as usize).min(max_scroll);
    for (i, l) in lines
        .into_iter()
        .skip(start)
        .take(area.height as usize)
        .enumerate()
    {
        l.render(Rect::new(area.x, area.y + i as u16, area.width, 1), buf);
    }
}

/// Wrap text to `width` columns, keeping its own line breaks.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut out = Vec::new();
    for para in text.lines() {
        let indent: String = para
            .chars()
            .take_while(|c| *c == ' ')
            .take(width / 2)
            .collect();
        let mut cur = indent.clone();
        for word in para.trim_start_matches(' ').split(' ') {
            let mut word = word.to_string();
            while word.chars().count() > width {
                if cur.len() > indent.len() {
                    out.push(std::mem::replace(&mut cur, indent.clone()));
                }
                let head: String = word.chars().take(width).collect();
                word = word.chars().skip(width).collect();
                out.push(head);
            }
            let has_text = cur.len() > indent.len();
            let needed = cur.chars().count() + usize::from(has_text) + word.chars().count();
            if has_text && needed > width {
                out.push(std::mem::replace(&mut cur, indent.clone()));
            }
            if cur.len() > indent.len() {
                cur.push(' ');
            }
            cur.push_str(&word);
        }
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_long_words_and_keeps_newlines() {
        assert_eq!(
            wrap("aaaa bbbb cccc\nhttps://example.com/very/long/path", 10),
            [
                "aaaa bbbb",
                "cccc",
                "https://ex",
                "ample.com/",
                "very/long/",
                "path"
            ]
        );
        assert_eq!(
            wrap("    at foo bar baz", 12),
            ["    at foo", "    bar baz"]
        );
        assert_eq!(wrap("a\n\nb", 12), ["a", "", "b"]);
    }

    #[test]
    fn tilde_only_on_path_boundaries() {
        assert_eq!(
            tilde(Path::new("/home/u/.claude.json"), "/home/u"),
            "~/.claude.json"
        );
        assert_eq!(
            tilde(Path::new("/home/user2/x"), "/home/u"),
            "/home/user2/x"
        );
    }
}
