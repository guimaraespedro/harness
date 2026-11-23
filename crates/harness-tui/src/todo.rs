//! The to-do screen (`T`): the current project's to-do list, each with its state and the
//! session started for it. Rendering only; keys are handled by the dashboard's `App`.

use crate::dashboard::{fit, hline};
use harness_core::todo::{linked_session, project_todos, todo_state, TodoState};
use harness_core::{SessionInfo, Todo};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use std::path::Path;

/// Where the user is on the to-do screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TodoView {
    /// Id of the selected to-do.
    pub selected: Option<i64>,
}

/// A project's to-dos in the order they're shown (and walked with ↑↓): not done, then done.
pub fn items<'a>(todos: &'a [Todo], project: &Path) -> Vec<&'a Todo> {
    let (open, done) = project_todos(todos, project);
    open.into_iter().chain(done).collect()
}

/// Colour of a state's glyph.
pub fn state_style(s: TodoState) -> Style {
    match s {
        TodoState::Open => Style::new(),
        TodoState::InProgress => Style::new().fg(Color::Green),
        TodoState::ToReview => Style::new().fg(Color::Yellow),
        TodoState::Done => Style::new().fg(Color::DarkGray),
    }
}

/// What the screen shows.
pub struct ScreenData<'a> {
    pub todos: &'a [Todo],
    pub sessions: &'a [SessionInfo],
    /// The current project (`None`: no projects at all).
    pub project: Option<&'a Path>,
    /// Project tabs: name, is it the current one.
    pub tabs: Vec<(String, bool)>,
    /// Can't reach the daemon.
    pub error: Option<&'a str>,
}

pub fn render(
    buf: &mut Buffer,
    area: Rect,
    view: &TodoView,
    d: &ScreenData,
    message: Option<&str>,
) {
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

    // Title + project tabs.
    let mut title = vec![Span::styled(" harness ─ to do ", bold), Span::raw("─ ")];
    for (name, current) in &d.tabs {
        let style = if *current {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::new()
        };
        title.push(Span::styled(format!("[{name}]"), style));
        title.push(Span::raw(" "));
    }
    Line::from(title).render(Rect::new(x0 + 1, y0, inner_w.saturating_sub(1), 1), buf);

    let body = Rect::new(x0 + 1, y0 + 1, inner_w, sep1_y - y0 - 1);
    let row = |i: u16| Rect::new(body.x, body.y + i, body.width, 1);
    if let Some(err) = d.error {
        Line::styled(
            format!(" Can't reach the harness daemon: {err}"),
            Style::new().fg(Color::Red),
        )
        .render(row(0), buf);
        return render_keys(buf, Rect::new(x0 + 1, keys_y, inner_w, 1), view, d, message);
    }
    let Some(project) = d.project else {
        Line::styled(" No projects yet: start a session, or run", dim).render(row(0), buf);
        Line::styled("   harness todo add \"…\"", bold).render(row(1), buf);
        Line::styled(" in a project's folder.", dim).render(row(2), buf);
        return render_keys(buf, Rect::new(x0 + 1, keys_y, inner_w, 1), view, d, message);
    };
    let (open, done) = project_todos(d.todos, project);

    // Lines: heading, open to-dos, [blank, done heading, done to-dos]. `Some(todo)` rows
    // can be selected.
    enum L<'a> {
        Heading(String),
        Blank,
        Item(&'a Todo),
        Note(&'static str),
    }
    let mut lines = vec![L::Heading(format!("TO DO ({})", open.len()))];
    if open.is_empty() {
        lines.push(L::Note(if done.is_empty() {
            "Nothing yet. Press a to add a to-do."
        } else {
            "All done. Press a to add another."
        }));
    }
    lines.extend(open.iter().map(|t| L::Item(t)));
    if !done.is_empty() {
        lines.push(L::Blank);
        lines.push(L::Heading(format!("DONE ({})", done.len())));
        lines.extend(done.iter().map(|t| L::Item(t)));
    }
    let n = body.height as usize;
    let sel = lines
        .iter()
        .position(|l| matches!(l, L::Item(t) if Some(t.id) == view.selected))
        .unwrap_or(0);
    let first = sel.saturating_sub(n.saturating_sub(1));
    // " ○ text…  ▸ session-name  to review "
    let (sess_w, state_w) = (22usize, 11usize);
    let w = body.width as usize;
    let side = if w >= 60 { sess_w + state_w + 2 } else { 0 };
    let text_w = w.saturating_sub(4 + side);
    for (i, l) in lines.iter().skip(first).take(n).enumerate() {
        let r = row(i as u16);
        match l {
            L::Heading(h) => Line::styled(format!(" {h}"), bold).render(r, buf),
            L::Blank => {}
            L::Note(s) => Line::styled(format!("   {s}"), dim).render(r, buf),
            L::Item(t) => {
                let state = todo_state(t, d.sessions);
                let text_style = if t.done { dim } else { Style::new() };
                let mut spans = vec![
                    Span::raw(" "),
                    Span::styled(
                        state.glyph(),
                        state_style(state).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                    Span::styled(fit(&t.text, text_w), text_style),
                ];
                if side > 0 {
                    let session = linked_session(t, d.sessions)
                        .map(|s| format!("▸ {}", s.name))
                        .unwrap_or_default();
                    let label = match state {
                        TodoState::Open | TodoState::Done => "",
                        s => s.label(),
                    };
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(
                        fit(&session, sess_w),
                        Style::new().fg(Color::Cyan),
                    ));
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(fit(label, state_w), state_style(state)));
                }
                let mut line = Line::from(spans);
                if Some(t.id) == view.selected {
                    line = line.patch_style(Style::new().add_modifier(Modifier::REVERSED));
                }
                line.render(r, buf);
            }
        }
    }

    // Summary.
    let count = |s: TodoState| {
        open.iter()
            .filter(|t| todo_state(t, d.sessions) == s)
            .count()
    };
    let summary = format!(
        " {} open · {} in progress · {} to review · {} done",
        count(TodoState::Open),
        count(TodoState::InProgress),
        count(TodoState::ToReview),
        done.len()
    );
    Line::styled(fit(&summary, inner_w as usize), dim)
        .render(Rect::new(x0 + 1, summary_y, inner_w, 1), buf);
    render_keys(buf, Rect::new(x0 + 1, keys_y, inner_w, 1), view, d, message);
}

fn render_keys(
    buf: &mut Buffer,
    area: Rect,
    view: &TodoView,
    d: &ScreenData,
    message: Option<&str>,
) {
    if let Some(msg) = message {
        Line::styled(format!(" {msg}"), Style::new().fg(Color::Yellow)).render(area, buf);
        return;
    }
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let selected = d.project.and_then(|p| {
        items(d.todos, p)
            .into_iter()
            .find(|t| Some(t.id) == view.selected)
    });
    let state = selected.map(|t| todo_state(t, d.sessions));
    let mut keys: Vec<(&str, &str)> = Vec::new();
    match state {
        Some(TodoState::Open) => {
            keys.push(("⏎", "start"));
            keys.push(("w", "in worktree"));
        }
        Some(_) if selected.is_some_and(|t| linked_session(t, d.sessions).is_some()) => {
            keys.push(("⏎", "go to session"))
        }
        _ => {}
    }
    keys.push(("a", "add"));
    if selected.is_some() {
        let tick = if state == Some(TodoState::Done) {
            "undo"
        } else {
            "done"
        };
        keys.extend([
            ("space", tick),
            ("e", "edit"),
            ("K/J", "move"),
            ("x", "delete"),
        ]);
    }
    keys.extend([("esc", "back"), ("C", "clear done")]);
    let mut spans = Vec::new();
    let mut used = 0usize;
    for (k, what) in keys {
        let w = 1 + k.chars().count() + 1 + what.chars().count() + 1;
        if used + w > area.width as usize {
            break;
        }
        used += w;
        spans.push(Span::raw(" "));
        spans.push(Span::styled(k, bold));
        spans.push(Span::raw(format!(" {what} ")));
    }
    Line::from(spans).render(area, buf);
}
