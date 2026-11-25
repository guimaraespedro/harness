//! Catch up (`S` for the project, `s` for the selected session): a short summary per
//! session — what it was asked, what it did, where it is now, and whether it needs you —
//! written in the background by the summarizing CLI. Rendering only; keys are handled by
//! the dashboard's `App`.

use crate::dashboard::{fit, glyph, hline};
use harness_core::summary::{for_session, SessionSummary, SummaryState};
use harness_core::{format_age, SessionInfo};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use std::collections::HashMap;

/// What the catch-up screen shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatchUpView {
    /// What it's about: the project's name, or the session's.
    pub title: String,
    /// One session (`s`) rather than the project (`S`).
    pub single: bool,
    /// The sessions, newest activity first (fixed when it was opened, so nothing jumps).
    pub ids: Vec<String>,
    /// Index of the selected session in `ids`.
    pub selected: usize,
}

impl CatchUpView {
    pub fn selected_id(&self) -> Option<&str> {
        self.ids.get(self.selected).map(String::as_str)
    }
}

pub struct ScreenData<'a> {
    pub sessions: &'a [SessionInfo],
    pub summaries: &'a HashMap<String, SessionSummary>,
    pub now: u64,
}

/// Width of the label column (`! Needs you`).
const LABEL_W: usize = 11;

/// One line of the screen, and the session it belongs to.
struct Row<'a> {
    of: usize,
    spans: Vec<Span<'a>>,
}

pub fn render(
    buf: &mut Buffer,
    area: Rect,
    view: &CatchUpView,
    d: &ScreenData,
    message: Option<&str>,
) {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let red = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
    let (x0, y0) = (area.x, area.y);
    let x1 = area.x + area.width - 1;
    let ybot = area.y + area.height - 1;
    let keys_y = ybot - 1;
    let sep_y = ybot - 2;
    let inner_w = area.width - 2;
    hline(buf, y0, x0, x1, "┌", "┐");
    hline(buf, ybot, x0, x1, "└", "┘");
    hline(buf, sep_y, x0, x1, "├", "┤");
    for y in (y0 + 1)..ybot {
        if y != sep_y {
            buf[(x0, y)].set_symbol("│");
            buf[(x1, y)].set_symbol("│");
        }
    }
    let waiting = view
        .ids
        .iter()
        .filter(|id| {
            let session = d.sessions.iter().find(|s| &s.id == *id);
            let text = d.summaries.get(*id).and_then(|s| s.text.as_deref());
            matches!((session, text), (Some(s), Some(t)) if for_session(t, s).needs_you.is_some())
        })
        .count();
    let mut title = vec![
        Span::styled(" harness ─ catch up ", bold),
        Span::raw("─ "),
        Span::styled(view.title.clone(), bold),
        Span::raw(" "),
    ];
    if waiting > 0 {
        title.push(Span::styled(format!("─ {waiting} need you "), red));
    }
    Line::from(title).render(Rect::new(x0 + 1, y0, inner_w.saturating_sub(1), 1), buf);

    // Every session's block, then the part that fits (with the selected one in view).
    let width = inner_w as usize;
    let mut rows: Vec<Row> = Vec::new();
    for (i, id) in view.ids.iter().enumerate() {
        if i > 0 {
            rows.push(Row {
                of: i,
                spans: vec![],
            });
        }
        let Some(s) = d.sessions.iter().find(|s| &s.id == id) else {
            rows.push(Row {
                of: i,
                spans: vec![Span::styled(" · (this session is gone)", dim)],
            });
            continue;
        };
        let summary = d.summaries.get(id);
        rows.push(Row {
            of: i,
            spans: head(s, summary, i == view.selected, d.now, width),
        });
        rows.extend(
            body(s, summary, width, dim, red)
                .into_iter()
                .map(|spans| Row { of: i, spans }),
        );
    }
    let body_area = Rect::new(x0 + 1, y0 + 1, inner_w, sep_y - y0 - 1);
    let h = body_area.height as usize;
    let first = rows.iter().position(|r| r.of == view.selected).unwrap_or(0);
    let last = rows
        .iter()
        .rposition(|r| r.of == view.selected)
        .unwrap_or(0)
        + 1;
    let offset = if last <= h { 0 } else { first.min(last - h) };
    for (n, row) in rows.into_iter().skip(offset).take(h).enumerate() {
        Line::from(row.spans).render(
            Rect::new(body_area.x, body_area.y + n as u16, body_area.width, 1),
            buf,
        );
    }

    let keys_area = Rect::new(x0 + 1, keys_y, inner_w, 1);
    if let Some(msg) = message {
        Line::styled(format!(" {msg}"), Style::new().fg(Color::Yellow)).render(keys_area, buf);
        return;
    }
    let again = if view.single { "s" } else { "S" };
    let mut spans = Vec::new();
    for (k, what) in [
        ("↑↓", "select"),
        ("⏎", "open it"),
        (again, "summarize again"),
        ("esc", "back"),
    ] {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(k, bold));
        spans.push(Span::raw(format!(" {what} ")));
    }
    Line::from(spans).render(keys_area, buf);
}

/// `› ● fix-login  claude · 2m · written 1m ago`
fn head<'a>(
    s: &SessionInfo,
    summary: Option<&SessionSummary>,
    selected: bool,
    now: u64,
    width: usize,
) -> Vec<Span<'a>> {
    let dim = Style::new().fg(Color::DarkGray);
    let (g, gstyle) = glyph(s);
    let name_style = if selected {
        Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    };
    let what = if s.is_terminal() {
        format!("{} · {}", s.program(), s.status_label())
    } else {
        format!("{} · {}", s.tool, s.status_label())
    };
    let age = format_age(now.saturating_sub(s.status_since));
    let state = match summary.map(|x| (x.state, x.text.is_some(), x.outdated)) {
        Some((SummaryState::Working, true, _)) => ("updating…".to_string(), dim),
        Some((SummaryState::Working, false, _)) | None | Some((SummaryState::None, _, _)) => {
            (String::new(), dim)
        }
        Some((SummaryState::Failed, _, _)) => (
            "couldn't summarize".to_string(),
            Style::new().fg(Color::Red),
        ),
        Some((SummaryState::Ready, _, true)) => (
            "it has printed more since".to_string(),
            Style::new().fg(Color::Yellow),
        ),
        Some((SummaryState::Ready, _, false)) => {
            let at = summary.map(|x| x.at).unwrap_or(now);
            (
                format!("written {} ago", format_age(now.saturating_sub(at))),
                dim,
            )
        }
    };
    let name = fit(&s.name, width.saturating_sub(40).clamp(8, 40))
        .trim_end()
        .to_string();
    let mut spans = vec![
        Span::raw(if selected { "›" } else { " " }),
        Span::styled(g, gstyle),
        Span::raw(" "),
        Span::styled(name, name_style),
        Span::styled(format!("  {what} · {age}"), dim),
    ];
    if !state.0.is_empty() {
        spans.push(Span::styled(format!(" · {}", state.0), state.1));
    }
    spans
}

/// The summary's lines, label column then text wrapped under itself.
fn body<'a>(
    s: &SessionInfo,
    summary: Option<&SessionSummary>,
    width: usize,
    dim: Style,
    red: Style,
) -> Vec<Vec<Span<'a>>> {
    let indent = 3;
    let mut out = Vec::new();
    let Some(sm) = summary else {
        out.push(vec![Span::styled("   Summarizing…", dim)]);
        return out;
    };
    if sm.state == SummaryState::Failed {
        let why = format!("✗ {}", sm.error.as_deref().unwrap_or("it failed"));
        for l in wrap(&why, width.saturating_sub(indent + 1)) {
            out.push(vec![
                Span::raw("   "),
                Span::styled(l, Style::new().fg(Color::Red)),
            ]);
        }
        if sm.text.is_none() {
            return out;
        }
    }
    let Some(text) = sm.text.as_deref() else {
        out.push(vec![Span::styled("   Summarizing…", dim)]);
        return out;
    };
    let text_style = if sm.state == SummaryState::Working || sm.outdated {
        dim
    } else {
        Style::new()
    };
    for line in for_session(text, s).lines {
        let (label, style, lstyle) = if line.alert {
            (format!("! {}", line.label), red, red)
        } else {
            (line.label.clone(), text_style, dim)
        };
        let label_w = if line.label.is_empty() {
            0
        } else {
            LABEL_W + 1
        };
        let wrapped = wrap(&line.text, width.saturating_sub(indent + label_w + 1));
        for (k, w) in wrapped.into_iter().enumerate() {
            let lab = if k == 0 && label_w > 0 {
                format!("{label:<LABEL_W$} ")
            } else {
                " ".repeat(label_w)
            };
            out.push(vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(lab, lstyle),
                Span::styled(w, style),
            ]);
        }
    }
    out
}

/// Word-wrap `text` to `width` columns (long words are cut).
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        while word.chars().count() > width {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            let head: String = word.chars().take(width).collect();
            word = word.chars().skip(width).collect();
            lines.push(head);
        }
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&word);
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_words_and_cuts_long_ones() {
        assert_eq!(wrap("aaa bbb ccc", 8), ["aaa bbb", "ccc"]);
        assert_eq!(wrap("", 10), [""]);
        assert_eq!(wrap("abcdefghijkl", 8), ["abcdefgh", "ijkl"]);
    }
}
