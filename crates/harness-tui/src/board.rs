//! The board (`T`): cards in four columns — to do, in progress, to review, done — each
//! optionally tagged with a project, and the agent started for it. Rendering only; keys
//! are handled by the dashboard's `App`.

use crate::dashboard::{fit, glyph, hline};
use harness_core::listing::project_name;
use harness_core::todo::{board_projects, column_cards, linked_session};
use harness_core::{BoardFilter, Column, SessionInfo, Todo};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

/// Where the user is on the board.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardView {
    pub column: Column,
    /// Id of the selected card (in `column`).
    pub selected: Option<i64>,
    /// Which cards are shown (`p` cycles it).
    pub filter: BoardFilter,
}

impl BoardView {
    /// The cards of the current column, as shown.
    pub fn cards<'a>(&self, todos: &'a [Todo]) -> Vec<&'a Todo> {
        column_cards(todos, self.column, &self.filter)
    }

    /// The selected card, if it's shown.
    pub fn current<'a>(&self, todos: &'a [Todo]) -> Option<&'a Todo> {
        let id = self.selected?;
        self.cards(todos).into_iter().find(|t| t.id == id)
    }

    /// Keep the selection on a card that's shown: the same one, else the one at the same
    /// place (`at`), else the column's first.
    pub fn fix_selection(&mut self, todos: &[Todo], at: usize) {
        let cards = self.cards(todos);
        if self
            .selected
            .is_some_and(|id| cards.iter().any(|t| t.id == id))
        {
            return;
        }
        self.selected = cards
            .get(at.min(cards.len().saturating_sub(1)))
            .map(|t| t.id);
    }
}

/// Colour of a project's tag.
pub fn tag_style(project: &std::path::Path) -> Style {
    const COLORS: [Color; harness_core::todo::TAG_COLORS] = [
        Color::Cyan,
        Color::Magenta,
        Color::Blue,
        Color::Green,
        Color::Yellow,
        Color::LightRed,
        Color::LightCyan,
        Color::LightMagenta,
    ];
    Style::new().fg(COLORS[harness_core::todo::tag_color(project)])
}

/// What the screen shows.
pub struct ScreenData<'a> {
    pub todos: &'a [Todo],
    pub sessions: &'a [SessionInfo],
    /// Can't reach the daemon.
    pub error: Option<&'a str>,
}

/// One line of a column.
enum L<'a> {
    Title(&'a Todo),
    Meta(&'a Todo),
}

pub fn render(
    buf: &mut Buffer,
    area: Rect,
    view: &BoardView,
    d: &ScreenData,
    message: Option<&str>,
) {
    let bold = Style::new().add_modifier(Modifier::BOLD);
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

    // Title + project filter.
    let mut title = vec![Span::styled(" harness ─ board ", bold), Span::raw("─ ")];
    let mut filters = vec![BoardFilter::All];
    filters.extend(
        board_projects(d.todos)
            .into_iter()
            .map(BoardFilter::Project),
    );
    if d.todos.iter().any(|t| t.project.is_none()) || view.filter == BoardFilter::NoProject {
        filters.push(BoardFilter::NoProject);
    }
    for f in filters {
        let style = if f == view.filter {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::new()
        };
        title.push(Span::styled(format!("[{}]", f.label()), style));
        title.push(Span::raw(" "));
    }
    Line::from(title).render(Rect::new(x0 + 1, y0, inner_w.saturating_sub(1), 1), buf);

    let body = Rect::new(x0 + 1, y0 + 1, inner_w, sep_y - y0 - 1);
    if let Some(err) = d.error {
        Line::styled(
            format!(" Can't reach the harness daemon: {err}"),
            Style::new().fg(Color::Red),
        )
        .render(Rect::new(body.x, body.y, body.width, 1), buf);
        return render_keys(buf, Rect::new(x0 + 1, keys_y, inner_w, 1), view, d, message);
    }

    // Four columns, split by `│`.
    let n = Column::ALL.len() as u16;
    let col_w = (body.width + 1) / n; // each column + its separator
    for (i, column) in Column::ALL.into_iter().enumerate() {
        let i = i as u16;
        let cx = body.x + i * col_w;
        let w = if i == n - 1 {
            body.x + body.width - cx
        } else {
            col_w - 1
        };
        if i < n - 1 {
            for y in body.y..body.y + body.height {
                buf[(cx + w, y)].set_symbol("│");
            }
        }
        render_column(buf, Rect::new(cx, body.y, w, body.height), column, view, d);
    }
    render_keys(buf, Rect::new(x0 + 1, keys_y, inner_w, 1), view, d, message);
}

fn render_column(buf: &mut Buffer, area: Rect, column: Column, view: &BoardView, d: &ScreenData) {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let current = view.column == column;
    let cards = column_cards(d.todos, column, &view.filter);
    let head = format!(" {} ({})", column.label().to_uppercase(), cards.len());
    let head_style = if current { bold.fg(Color::Cyan) } else { bold };
    Line::styled(fit(&head, area.width as usize), head_style)
        .render(Rect::new(area.x, area.y, area.width, 1), buf);
    let rows = area.height.saturating_sub(1) as usize;
    if cards.is_empty() {
        let note = match column {
            Column::Todo if d.todos.is_empty() => "Press a to add a card.",
            _ => "",
        };
        Line::styled(fit(&format!(" {note}"), area.width as usize), dim)
            .render(Rect::new(area.x, area.y + 1, area.width, 1), buf);
        return;
    }

    // Each card: its title, then (if it has any) its project and agent.
    let mut lines: Vec<L> = Vec::new();
    for t in &cards {
        lines.push(L::Title(t));
        if t.project.is_some() || linked_session(t, d.sessions).is_some() {
            lines.push(L::Meta(t));
        }
    }
    // Scroll so the selected card is in view.
    let sel_last = lines
        .iter()
        .rposition(
            |l| matches!(l, L::Title(t) | L::Meta(t) if current && Some(t.id) == view.selected),
        )
        .unwrap_or(0);
    let first = (sel_last + 1).saturating_sub(rows);
    let w = area.width as usize;
    for (i, l) in lines.iter().skip(first).take(rows).enumerate() {
        let r = Rect::new(area.x, area.y + 1 + i as u16, area.width, 1);
        let t = match l {
            L::Title(t) | L::Meta(t) => *t,
        };
        let mut line = match l {
            L::Title(t) => {
                let (mark, style) = card_glyph(t, d.sessions);
                let text_style = if t.done() { dim } else { Style::new() };
                Line::from(vec![
                    Span::raw(" "),
                    Span::styled(mark, style),
                    Span::raw(" "),
                    Span::styled(fit(&t.text, w.saturating_sub(3)), text_style),
                ])
            }
            L::Meta(t) => {
                let mut spans = vec![Span::raw("   ")];
                let mut used = 3usize;
                if let Some(p) = &t.project {
                    let name = project_name(p);
                    used += name.chars().count() + 1;
                    spans.push(Span::styled(name, tag_style(p)));
                    spans.push(Span::raw(" "));
                }
                if let Some(s) = linked_session(t, d.sessions) {
                    // Its status shows in the card's mark.
                    let text = format!("▸ {}", s.name);
                    spans.push(Span::styled(
                        fit(&text, w.saturating_sub(used)).trim_end().to_string(),
                        dim,
                    ));
                }
                Line::from(spans)
            }
        };
        if current && Some(t.id) == view.selected {
            line = line.patch_style(Style::new().add_modifier(Modifier::REVERSED));
            // The whole width, so the card stands out.
            let pad = w.saturating_sub(line.width());
            line.push_span(Span::raw(" ".repeat(pad)));
        }
        line.render(r, buf);
    }
}

/// The mark in front of a card: its agent's status, `✓` when done, `○` otherwise.
pub fn card_glyph(t: &Todo, sessions: &[SessionInfo]) -> (&'static str, Style) {
    if t.done() {
        return ("✓", Style::new().fg(Color::DarkGray));
    }
    match linked_session(t, sessions) {
        Some(s) => glyph(s),
        None => ("○", Style::new()),
    }
}

fn render_keys(
    buf: &mut Buffer,
    area: Rect,
    view: &BoardView,
    d: &ScreenData,
    message: Option<&str>,
) {
    if let Some(msg) = message {
        Line::styled(format!(" {msg}"), Style::new().fg(Color::Yellow)).render(area, buf);
        return;
    }
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let selected = view.current(d.todos);
    let mut keys: Vec<(&str, &str)> = Vec::new();
    if let Some(t) = selected {
        if harness_core::todo::can_start(t, d.sessions) {
            keys.push(("⏎", "start agent"));
            keys.push(("w", "worktree"));
        } else if linked_session(t, d.sessions).is_some() {
            keys.push(("⏎", "go to agent"));
        }
    }
    keys.push(("a", "add"));
    if let Some(t) = selected {
        keys.extend([
            ("e", "edit"),
            ("space", if t.done() { "not done" } else { "done" }),
            ("H/L", "move"),
            ("K/J", "reorder"),
            ("x", "delete"),
        ]);
    }
    keys.push(("p", "project"));
    keys.push(("esc", "back"));
    if view.column == Column::Done {
        keys.push(("C", "clear done"));
    }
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
