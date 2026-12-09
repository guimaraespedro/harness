//! PR reviews (`P`, M12): my open pull requests in two groups ("For me to review",
//! "Mine"), each with its review's verdict; the review itself (`⏎`); posting it on GitHub
//! (`p`, with a confirm); choosing a repo's local folder (`f`). Rendering and key handling
//! are plain functions of [`ReviewsView`] and the daemon's [`ReviewsReport`]; the dashboard
//! carries out what [`on_key`] asks for.

use crate::dashboard::{fit, hline};
use crate::dialog::{tilde, untilde, TextField};
use crate::mcp::wrap;
use crossterm::event::{KeyCode, KeyEvent};
use harness_core::format_age;
use harness_core::review::{post_body, PrGroup, PrReview, ReviewState, ReviewsReport};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use std::path::{Path, PathBuf};

/// Where the user is on the Reviews screen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReviewsView {
    /// The selected PR (`owner/name#n`).
    pub selected: Option<String>,
    pub mode: Mode,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Mode {
    /// The list of PRs.
    #[default]
    List,
    /// `⏎`: the selected PR's review, scrolled down `scroll` lines.
    Detail { scroll: usize },
    /// `p`: what would be posted; `keep[i]`: finding `i` is included.
    Post { keep: Vec<bool>, cursor: usize },
    /// `f`: the local folder of `repo`; `error`: why the last one was refused.
    Folder {
        repo: String,
        field: TextField,
        error: Option<String>,
    },
}

/// What a key on the Reviews screen asks the dashboard to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    /// Back to the session list.
    Back,
    /// Fetch the PR list again now.
    Refresh,
    ReviewAll,
    /// Review this PR (again).
    Review(String),
    /// Open (or go to) the session discussing this PR's review.
    Discuss(String),
    /// Open this URL in the browser.
    Open(String),
    Post {
        pr: String,
        body: String,
    },
    Folder {
        repo: String,
        folder: PathBuf,
    },
    /// A one-line message.
    Message(String),
}

impl ReviewsView {
    /// The selected PR in `report`.
    pub fn current<'a>(&self, report: Option<&'a ReviewsReport>) -> Option<&'a PrReview> {
        let key = self.selected.as_deref()?;
        report?.find(key)
    }
}

/// The selection after the list changed: the same PR if it's still listed, else the one
/// now at the same place (or the last), else none.
pub fn fix_selection(
    selected: Option<&str>,
    old: Option<&ReviewsReport>,
    new: &ReviewsReport,
) -> Option<String> {
    if let Some(key) = selected {
        if new.find(key).is_some() {
            return Some(key.to_string());
        }
    }
    let at = selected
        .and_then(|key| old?.prs.iter().position(|r| r.pr.key() == key))
        .unwrap_or(0);
    new.prs
        .get(at.min(new.prs.len().saturating_sub(1)))
        .map(|r| r.pr.key())
}

/// One line of the list: a group's title, or a PR (its index in `report.prs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Group(PrGroup),
    Pr(usize),
    Blank,
}

/// The list's lines: each group with a PR in it, its title then its PRs.
pub fn rows(report: &ReviewsReport) -> Vec<Row> {
    let mut out = Vec::new();
    for group in [PrGroup::ToReview, PrGroup::Mine] {
        let prs: Vec<usize> = report
            .prs
            .iter()
            .enumerate()
            .filter(|(_, r)| r.pr.group == group)
            .map(|(i, _)| i)
            .collect();
        if prs.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(Row::Blank);
        }
        out.push(Row::Group(group));
        out.extend(prs.into_iter().map(Row::Pr));
    }
    out
}

/// A key on the Reviews screen. `default_folder`: what "choose folder" starts with when
/// the repo has none yet; `home` is shown as `~`.
pub fn on_key(
    view: &mut ReviewsView,
    report: Option<&ReviewsReport>,
    key: KeyEvent,
    default_folder: &Path,
    home: &str,
) -> Outcome {
    let current = view.current(report).cloned();
    match &mut view.mode {
        Mode::Folder { repo, field, error } => {
            match key.code {
                KeyCode::Esc => view.mode = Mode::List,
                KeyCode::Enter => {
                    let text = field.text.trim();
                    if text.is_empty() {
                        *error = Some("type the folder the repo is cloned in".into());
                        return Outcome::None;
                    }
                    return Outcome::Folder {
                        repo: repo.clone(),
                        folder: untilde(text, home),
                    };
                }
                _ => {
                    field.on_key(key);
                    *error = None;
                }
            }
            return Outcome::None;
        }
        Mode::Post { keep, cursor } => {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('n') => view.mode = Mode::List,
                KeyCode::Up | KeyCode::Char('k') => *cursor = cursor.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *cursor = (*cursor + 1).min(keep.len().saturating_sub(1))
                }
                KeyCode::Char(' ') => {
                    if let Some(k) = keep.get_mut(*cursor) {
                        *k = !*k;
                    }
                }
                KeyCode::Enter | KeyCode::Char('y') => {
                    let Some(r) = &current else {
                        view.mode = Mode::List;
                        return Outcome::Message("that PR is no longer listed".into());
                    };
                    let body = post_body_of(r, keep);
                    view.mode = Mode::List;
                    return match body {
                        Some(body) => Outcome::Post {
                            pr: r.pr.key(),
                            body,
                        },
                        None => Outcome::Message("it has no review to post".into()),
                    };
                }
                _ => {}
            }
            return Outcome::None;
        }
        Mode::Detail { scroll } => {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Left | KeyCode::Backspace => {
                    view.mode = Mode::List;
                    return Outcome::None;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    *scroll = scroll.saturating_sub(1);
                    return Outcome::None;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll += 1;
                    return Outcome::None;
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(10);
                    return Outcome::None;
                }
                KeyCode::PageDown => {
                    *scroll += 10;
                    return Outcome::None;
                }
                // The PR's actions work from its review too.
                _ => {}
            }
        }
        Mode::List => {}
    }

    let keys: Vec<String> = report
        .map(|r| r.prs.iter().map(|p| p.pr.key()).collect())
        .unwrap_or_default();
    let cur = view
        .selected
        .as_ref()
        .and_then(|k| keys.iter().position(|x| x == k));
    let in_list = view.mode == Mode::List;
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('P') => Outcome::Back,
        KeyCode::Up | KeyCode::Char('k') if in_list => {
            if let Some(i) = cur {
                view.selected = keys.get(i.saturating_sub(1)).cloned();
            }
            Outcome::None
        }
        KeyCode::Down | KeyCode::Char('j') if in_list => {
            view.selected = match cur {
                Some(i) => keys.get((i + 1).min(keys.len().saturating_sub(1))).cloned(),
                None => keys.first().cloned(),
            };
            Outcome::None
        }
        KeyCode::Char('R') => Outcome::Refresh,
        KeyCode::Char('a') => match report.map(ReviewsReport::to_review) {
            Some(n) if n > 0 => Outcome::ReviewAll,
            _ => Outcome::Message("every PR is reviewed at its latest commit".into()),
        },
        KeyCode::Enter | KeyCode::Right if in_list => {
            if current.is_some() {
                view.mode = Mode::Detail { scroll: 0 };
            }
            Outcome::None
        }
        _ => {
            let Some(r) = current else {
                return Outcome::None;
            };
            match key.code {
                KeyCode::Char('r') => match &r.folder {
                    None => Outcome::Message(format!(
                        "no folder for {} yet: press f to choose one",
                        r.pr.repo
                    )),
                    Some(_) if matches!(r.state, ReviewState::Waiting | ReviewState::Working) => {
                        Outcome::Message(format!("{} is being reviewed", r.pr.short()))
                    }
                    Some(_) => Outcome::Review(r.pr.key()),
                },
                KeyCode::Char('d') => {
                    if r.text.is_none() {
                        Outcome::Message(format!("{} hasn't been reviewed yet", r.pr.short()))
                    } else {
                        Outcome::Discuss(r.pr.key())
                    }
                }
                KeyCode::Char('o') => Outcome::Open(r.pr.url.clone()),
                KeyCode::Char('p') => match &r.review {
                    Some(rev) => {
                        view.mode = Mode::Post {
                            keep: vec![true; rev.findings.len()],
                            cursor: 0,
                        };
                        Outcome::None
                    }
                    None => Outcome::Message(format!("{} hasn't been reviewed yet", r.pr.short())),
                },
                KeyCode::Char('f') => {
                    let start = r.folder.clone().unwrap_or_else(|| default_folder.into());
                    view.mode = Mode::Folder {
                        repo: r.pr.repo.clone(),
                        field: TextField::new(&tilde(&start, home)),
                        error: None,
                    };
                    Outcome::None
                }
                _ => Outcome::None,
            }
        }
    }
}

/// The text "Post…" would post for this PR, with the findings ticked in `keep`.
pub fn post_body_of(r: &PrReview, keep: &[bool]) -> Option<String> {
    let review = r.review.as_ref()?;
    let kept: Vec<usize> = keep
        .iter()
        .enumerate()
        .filter(|(_, k)| **k)
        .map(|(i, _)| i)
        .collect();
    Some(post_body(review, &kept))
}

/// Style of a PR's mark in the list.
fn mark_style(r: &PrReview, mark: &str) -> Style {
    match mark {
        "✓" if r.review.as_ref().is_some_and(|x| x.has_issues()) => {
            Style::new().fg(Color::Yellow)
        }
        "✓" => Style::new().fg(Color::Green),
        "◐" => Style::new().fg(Color::Cyan),
        "!" => Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        "↻" => Style::new().fg(Color::Yellow),
        _ => Style::new().fg(Color::DarkGray),
    }
}

pub struct ScreenData<'a> {
    pub report: Option<&'a ReviewsReport>,
    /// Couldn't ask the daemon.
    pub error: Option<&'a str>,
    pub home: &'a str,
    pub now: u64,
}

/// Draw the Reviews screen (list, review, post confirm or folder input).
pub fn render(
    buf: &mut Buffer,
    area: Rect,
    view: &ReviewsView,
    d: &ScreenData,
    message: Option<&str>,
) {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let red = Style::new().fg(Color::Red);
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

    // Title: who, how fresh.
    let mut title = vec![Span::styled(" harness ─ PR reviews ", bold)];
    if let Some(r) = d.report {
        if let Some(login) = &r.login {
            title.push(Span::raw(format!("─ @{login} ")));
        }
        let fresh = if r.checking {
            "checking…".to_string()
        } else if r.checked_at == 0 {
            String::new()
        } else {
            format!(
                "checked {} ago",
                format_age(d.now.saturating_sub(r.checked_at))
            )
        };
        if !fresh.is_empty() {
            title.push(Span::styled(format!("─ {fresh} "), dim));
        }
    }
    Line::from(title).render(Rect::new(x0 + 1, y0, inner_w.saturating_sub(1), 1), buf);

    let body = Rect::new(x0 + 1, y0 + 1, inner_w, sep_y - y0 - 1);
    let width = body.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    if let Some(e) = d.error {
        lines.push(Line::styled(format!(" {e}"), red));
    }
    if let Some(p) = d.report.and_then(|r| r.problem.as_deref()) {
        for l in wrap(p, width.saturating_sub(2)) {
            lines.push(Line::styled(format!(" {l}"), red));
        }
    }
    let current = view.current(d.report);
    let mut keep_in_view: Option<usize> = None;
    match (&view.mode, current) {
        (Mode::Detail { scroll }, Some(r)) => {
            let mut all = head_line(r, width);
            all.extend(detail(r, width, d.now));
            let h = (body.height as usize).saturating_sub(lines.len());
            let max = all.len().saturating_sub(h);
            lines.extend(all.into_iter().skip((*scroll).min(max)));
        }
        (Mode::Post { keep, cursor }, Some(r)) => {
            lines.extend(head_line(r, width));
            lines.extend(post_lines(r, keep, *cursor, width));
        }
        (Mode::Folder { repo, field, error }, _) => {
            lines.push(Line::from(vec![
                Span::raw(" The folder "),
                Span::styled(repo.clone(), bold),
                Span::raw(" is cloned in (any folder inside the clone works):"),
            ]));
            lines.push(Line::raw(""));
            let y = body.y + lines.len() as u16;
            if y < body.y + body.height {
                Line::raw(" ›").render(Rect::new(body.x, y, 3, 1), buf);
                field.render(
                    buf,
                    Rect::new(body.x + 3, y, body.width.saturating_sub(4), 1),
                    true,
                    "",
                );
            }
            lines.push(Line::raw(""));
            if let Some(e) = error {
                lines.push(Line::raw(""));
                for l in wrap(e, width.saturating_sub(2)) {
                    lines.push(Line::styled(format!(" {l}"), red));
                }
            }
        }
        _ => {
            let Some(report) = d.report else {
                lines.push(Line::styled(" Looking for your PRs…", dim));
                return finish(buf, body, lines, None, view, d, message, keys_y, inner_w);
            };
            if report.prs.is_empty() && report.problem.is_none() {
                lines.push(Line::styled(
                    if report.checking || report.checked_at == 0 {
                        " Looking for your PRs…"
                    } else {
                        " No open PRs waiting for your review, and none of yours."
                    },
                    dim,
                ));
            }
            let start = lines.len();
            for row in rows(report) {
                match row {
                    Row::Blank => lines.push(Line::raw("")),
                    Row::Group(g) => lines.push(Line::styled(format!(" {}", g.title()), bold)),
                    Row::Pr(i) => {
                        let r = &report.prs[i];
                        let selected = view.selected.as_deref() == Some(r.pr.key().as_str());
                        if selected {
                            keep_in_view = Some(lines.len() - start);
                        }
                        lines.push(list_line(r, selected, width, d.now));
                    }
                }
            }
            return finish(
                buf,
                body,
                lines,
                keep_in_view.map(|k| (k, start)),
                view,
                d,
                message,
                keys_y,
                inner_w,
            );
        }
    }
    finish(buf, body, lines, None, view, d, message, keys_y, inner_w);
}

/// Draw the body (scrolled so line `keep.0 + keep.1` is visible) and the key bar.
#[allow(clippy::too_many_arguments)]
fn finish(
    buf: &mut Buffer,
    body: Rect,
    lines: Vec<Line>,
    keep: Option<(usize, usize)>,
    view: &ReviewsView,
    d: &ScreenData,
    message: Option<&str>,
    keys_y: u16,
    inner_w: u16,
) {
    let h = body.height as usize;
    let offset = match keep {
        Some((k, start)) if start + k >= h => start + k + 1 - h,
        _ => 0,
    };
    for (n, line) in lines.into_iter().skip(offset).take(h).enumerate() {
        line.render(Rect::new(body.x, body.y + n as u16, body.width, 1), buf);
    }
    let keys_area = Rect::new(body.x, keys_y, inner_w, 1);
    if let Some(msg) = message {
        Line::styled(format!(" {msg}"), Style::new().fg(Color::Yellow)).render(keys_area, buf);
        return;
    }
    let n = d.report.map(ReviewsReport::to_review).unwrap_or(0);
    let all = format!("review all ({n})");
    let keys: Vec<(&str, &str)> = match &view.mode {
        Mode::List => vec![
            ("a", all.as_str()),
            ("⏎", "read"),
            ("r", "review"),
            ("d", "discuss"),
            ("p", "post…"),
            ("o", "open"),
            ("f", "folder"),
            ("R", "refresh"),
            ("esc", "back"),
        ],
        Mode::Detail { .. } => vec![
            ("↑↓", "scroll"),
            ("d", "discuss"),
            ("p", "post…"),
            ("r", "review again"),
            ("o", "open on GitHub"),
            ("esc", "back"),
        ],
        Mode::Post { .. } => vec![
            ("space", "tick/untick"),
            ("⏎ y", "post as a comment"),
            ("esc", "cancel"),
        ],
        Mode::Folder { .. } => vec![("⏎", "use this folder"), ("esc", "cancel")],
    };
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    for (k, what) in keys {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(k.to_string(), bold));
        spans.push(Span::raw(format!(" {what} ")));
    }
    Line::from(spans).render(keys_area, buf);
}

/// `›✓ app#1423  Add workout streaks   @ana   2 issues · 1 question   12m`
fn list_line(r: &PrReview, selected: bool, width: usize, now: u64) -> Line<'static> {
    let dim = Style::new().fg(Color::DarkGray);
    let (mark, status) = r.status();
    let short_w = 12;
    let author = if r.pr.group == PrGroup::ToReview {
        format!("@{}", r.pr.author)
    } else {
        String::new()
    };
    let age = if r.text.is_some() && r.at > 0 && r.state == ReviewState::Ready {
        format_age(now.saturating_sub(r.at))
    } else {
        String::new()
    };
    // Status gets what's left after the fixed columns; the title shares with it.
    let fixed = 3 + short_w + 1 + 12 + 1 + 5;
    let rest = width.saturating_sub(fixed);
    let title_w = (rest * 9 / 20).max(8);
    let status_w = rest.saturating_sub(title_w + 1);
    let short_style = if selected {
        Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    };
    let status_style = match mark {
        "!" => Style::new().fg(Color::Red),
        "↻" => Style::new().fg(Color::Yellow),
        "◐" => Style::new().fg(Color::Cyan),
        "✓" if r.review.as_ref().is_some_and(|x| x.has_issues()) => {
            Style::new().fg(Color::Yellow)
        }
        "✓" => Style::new().fg(Color::Green),
        _ => dim,
    };
    let mut title = r.pr.title.clone();
    if r.pr.draft {
        title = format!("[draft] {title}");
    }
    let mut status = status;
    if r.posted_at.is_some() {
        status.push_str(" · posted");
    }
    if r.session.is_some() {
        status.push_str(" · discussing");
    }
    Line::from(vec![
        Span::raw(if selected { "›" } else { " " }),
        Span::styled(mark.to_string(), mark_style(r, mark)),
        Span::raw(" "),
        Span::styled(fit(&r.pr.short(), short_w), short_style),
        Span::raw(" "),
        Span::raw(fit(&title, title_w)),
        Span::raw(" "),
        Span::styled(fit(&author, 12), dim),
        Span::raw(" "),
        Span::styled(fit(&status, status_w), status_style),
        Span::styled(format!("{age:>5}"), dim),
    ])
}

/// `acme/app#1423 — Add workout streaks · @ana` and a blank line.
fn head_line(r: &PrReview, width: usize) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let text = format!(" {} — {}", r.pr.key(), r.pr.title);
    vec![
        Line::from(vec![
            Span::styled(
                fit(&text, width.saturating_sub(20)).trim_end().to_string(),
                bold,
            ),
            Span::styled(format!("  @{}", r.pr.author), dim),
        ]),
        Line::styled(format!(" {}", r.pr.url), dim),
        Line::raw(""),
    ]
}

/// The review: verdict, what it does, findings.
fn detail(r: &PrReview, width: usize, now: u64) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let mut out = Vec::new();
    let w = width.saturating_sub(4);
    match r.state {
        ReviewState::Working => {
            out.push(Line::styled(" ◐ reviewing…", Style::new().fg(Color::Cyan)))
        }
        ReviewState::Waiting => out.push(Line::styled(" · waiting for a free slot", dim)),
        ReviewState::Failed => {
            for l in wrap(
                &format!("✗ {}", r.error.as_deref().unwrap_or("it failed")),
                w,
            ) {
                out.push(Line::styled(format!(" {l}"), Style::new().fg(Color::Red)));
            }
        }
        _ => {}
    }
    if r.folder.is_none() {
        out.push(Line::styled(
            format!(" No folder for {} yet: press f to choose one.", r.pr.repo),
            Style::new().fg(Color::Red),
        ));
    }
    let (Some(review), Some(text)) = (&r.review, &r.text) else {
        if r.state == ReviewState::None {
            out.push(Line::styled(
                " Not reviewed yet: press r to review it.",
                dim,
            ));
        }
        return out;
    };
    let mut when = format!("reviewed {} ago", format_age(now.saturating_sub(r.at)));
    if r.outdated() {
        when.push_str(" · it has new commits since");
    }
    if let Some(sha) = &r.reviewed_sha {
        when.push_str(&format!(" · at {}", &sha[..sha.len().min(7)]));
    }
    out.push(Line::styled(format!(" {when}"), dim));
    out.push(Line::raw(""));
    let verdict = review.verdict.map(|v| v.label()).unwrap_or("—");
    let vstyle = if review.has_issues() {
        Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)
    };
    out.push(Line::from(vec![
        Span::styled(" Verdict  ", dim),
        Span::styled(verdict.to_string(), vstyle),
    ]));
    if !review.what.is_empty() {
        for (k, l) in wrap(&review.what, w.saturating_sub(9))
            .into_iter()
            .enumerate()
        {
            let label = if k == 0 { " What     " } else { "          " };
            out.push(Line::from(vec![Span::styled(label, dim), Span::raw(l)]));
        }
    }
    out.push(Line::raw(""));
    if review.findings.is_empty() {
        out.push(Line::styled(" No findings.", dim));
    } else {
        out.push(Line::styled(" Findings", bold));
        for f in &review.findings {
            let sev = format!("[{}]", f.severity.label());
            let mut text = String::new();
            if let Some(p) = f.place() {
                text.push_str(&p);
                text.push_str(" — ");
            }
            text.push_str(&f.text);
            let sev_style = match f.severity {
                harness_core::review::Severity::Bug => Style::new().fg(Color::Red),
                harness_core::review::Severity::Risk => Style::new().fg(Color::Yellow),
                _ => dim,
            };
            for (k, l) in wrap(&text, w.saturating_sub(11)).into_iter().enumerate() {
                let label = if k == 0 {
                    format!(" {sev:<10} ")
                } else {
                    " ".repeat(12)
                };
                out.push(Line::from(vec![
                    Span::styled(label, sev_style),
                    Span::raw(l),
                ]));
            }
        }
    }
    if !review.other.is_empty() {
        out.push(Line::raw(""));
        for l in wrap(&review.other, w) {
            out.push(Line::styled(format!(" {l}"), dim));
        }
    }
    if review.verdict.is_none() && review.findings.is_empty() && review.what.is_empty() {
        out.push(Line::raw(""));
        for l in wrap(text, w) {
            out.push(Line::raw(format!(" {l}")));
        }
    }
    out
}

/// The post confirm: the findings to tick, then exactly what will be posted.
fn post_lines(r: &PrReview, keep: &[bool], cursor: usize, width: usize) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut out = vec![Line::styled(
        " Post this on GitHub as a comment (never an approval or \"request changes\"):",
        bold,
    )];
    let Some(review) = &r.review else {
        return out;
    };
    if !review.findings.is_empty() {
        out.push(Line::raw(""));
        for (i, f) in review.findings.iter().enumerate() {
            let tick = if keep.get(i).copied().unwrap_or(false) {
                "[x]"
            } else {
                "[ ]"
            };
            let what = match f.place() {
                Some(p) => format!("{} {p} — {}", f.severity.label(), f.text),
                None => format!("{} {}", f.severity.label(), f.text),
            };
            let style = if i == cursor {
                Style::new().add_modifier(Modifier::REVERSED)
            } else {
                Style::new()
            };
            out.push(Line::from(vec![
                Span::raw(if i == cursor { " ›" } else { "  " }),
                Span::styled(format!("{tick} "), style),
                Span::raw(fit(&what, width.saturating_sub(8)).trim_end().to_string()),
            ]));
        }
    }
    out.push(Line::raw(""));
    out.push(Line::styled(" ─ what will be posted ─", dim));
    let body = post_body_of(r, keep).unwrap_or_default();
    for l in body.lines() {
        for w in wrap(l, width.saturating_sub(4)) {
            out.push(Line::styled(format!("   {w}"), dim));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use harness_core::review::{parse, PullRequest};

    pub fn sample() -> ReviewsReport {
        let pr = |repo: &str, n: u64, title: &str, author: &str, group| PullRequest {
            repo: repo.into(),
            number: n,
            title: title.into(),
            url: format!("https://github.com/{repo}/pull/{n}"),
            author: author.into(),
            head_sha: format!("h{n}"),
            group,
            ..Default::default()
        };
        let text = "Verdict: has issues\nWhat it does: Adds workout streaks to the profile.\n\
            Findings:\n- [bug] src/streaks.ts:42 — Off by one at midnight. Users lose a day.\n\
            - [question] Why drop the old endpoint?\n";
        let good = "Verdict: looks good\nWhat it does: Fixes the login redirect.\nFindings: none";
        let folder = Some(PathBuf::from("/src/hevy"));
        ReviewsReport {
            login: Some("me".into()),
            problem: None,
            checked_at: 1_000_000 - 120,
            checking: false,
            prs: vec![
                PrReview {
                    pr: pr(
                        "hevyapp/hevy",
                        1423,
                        "Add workout streaks",
                        "ana",
                        PrGroup::ToReview,
                    ),
                    state: ReviewState::Ready,
                    text: Some(text.into()),
                    review: Some(parse(text)),
                    reviewed_sha: Some("h1423".into()),
                    at: 1_000_000 - 720,
                    folder: folder.clone(),
                    ..Default::default()
                },
                PrReview {
                    pr: pr(
                        "hevyapp/hevy",
                        1431,
                        "Bump RN to 0.80",
                        "joao",
                        PrGroup::ToReview,
                    ),
                    state: ReviewState::Working,
                    folder: folder.clone(),
                    ..Default::default()
                },
                PrReview {
                    pr: pr(
                        "hevyapp/web",
                        301,
                        "New pricing page",
                        "ana",
                        PrGroup::ToReview,
                    ),
                    ..Default::default()
                },
                PrReview {
                    pr: pr(
                        "hevyapp/hevy",
                        1419,
                        "Fix login redirect",
                        "me",
                        PrGroup::Mine,
                    ),
                    state: ReviewState::Ready,
                    text: Some(good.into()),
                    review: Some(parse(good)),
                    reviewed_sha: Some("h1419".into()),
                    at: 1_000_000 - 3600,
                    folder: folder.clone(),
                    posted_at: Some(1),
                    ..Default::default()
                },
                PrReview {
                    pr: pr("hevyapp/hevy", 1402, "Streak widget", "me", PrGroup::Mine),
                    state: ReviewState::Ready,
                    text: Some(good.into()),
                    review: Some(parse(good)),
                    reviewed_sha: Some("old".into()),
                    at: 1_000_000 - 7200,
                    folder,
                    ..Default::default()
                },
            ],
        }
    }

    fn k(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn code(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn press(view: &mut ReviewsView, r: &ReviewsReport, key: KeyEvent) -> Outcome {
        on_key(
            view,
            Some(r),
            key,
            Path::new("/Users/me/src/hevy"),
            "/Users/me",
        )
    }

    #[test]
    fn rows_group_the_prs() {
        let r = sample();
        assert_eq!(
            rows(&r),
            [
                Row::Group(PrGroup::ToReview),
                Row::Pr(0),
                Row::Pr(1),
                Row::Pr(2),
                Row::Blank,
                Row::Group(PrGroup::Mine),
                Row::Pr(3),
                Row::Pr(4),
            ]
        );
        assert!(rows(&ReviewsReport::default()).is_empty());
    }

    #[test]
    fn selection_survives_list_changes() {
        let old = sample();
        let mut new = old.clone();
        assert_eq!(
            fix_selection(Some("hevyapp/web#301"), Some(&old), &new).as_deref(),
            Some("hevyapp/web#301")
        );
        new.prs.remove(2);
        // Gone: the one now at its place.
        assert_eq!(
            fix_selection(Some("hevyapp/web#301"), Some(&old), &new).as_deref(),
            Some("hevyapp/hevy#1419")
        );
        assert_eq!(
            fix_selection(None, None, &new).as_deref(),
            Some("hevyapp/hevy#1423")
        );
        assert_eq!(
            fix_selection(Some("x"), Some(&old), &ReviewsReport::default()),
            None
        );
    }

    #[test]
    fn keys() {
        let r = sample();
        let mut v = ReviewsView {
            selected: Some("hevyapp/hevy#1423".into()),
            ..Default::default()
        };
        assert_eq!(press(&mut v, &r, k('a')), Outcome::ReviewAll);
        assert_eq!(
            press(&mut v, &r, k('r')),
            Outcome::Review("hevyapp/hevy#1423".into())
        );
        assert_eq!(
            press(&mut v, &r, k('d')),
            Outcome::Discuss("hevyapp/hevy#1423".into())
        );
        assert_eq!(
            press(&mut v, &r, k('o')),
            Outcome::Open("https://github.com/hevyapp/hevy/pull/1423".into())
        );
        assert_eq!(press(&mut v, &r, k('R')), Outcome::Refresh);
        press(&mut v, &r, k('j'));
        assert_eq!(v.selected.as_deref(), Some("hevyapp/hevy#1431"));
        assert!(
            matches!(press(&mut v, &r, k('r')), Outcome::Message(m) if m.contains("being reviewed"))
        );
        assert!(
            matches!(press(&mut v, &r, k('d')), Outcome::Message(m) if m.contains("hasn't been reviewed"))
        );
        press(&mut v, &r, code(KeyCode::Down));
        assert_eq!(v.selected.as_deref(), Some("hevyapp/web#301"));
        assert!(matches!(press(&mut v, &r, k('r')), Outcome::Message(m) if m.contains("press f")));
        // Choose a folder: starts at the dashboard's folder, `~` for home.
        assert_eq!(press(&mut v, &r, k('f')), Outcome::None);
        assert!(matches!(&v.mode, Mode::Folder { field, .. } if field.text == "~/src/hevy"));
        for _ in 0.."hevy".len() {
            press(&mut v, &r, code(KeyCode::Backspace));
        }
        for c in "web".chars() {
            press(&mut v, &r, k(c));
        }
        assert_eq!(
            press(&mut v, &r, code(KeyCode::Enter)),
            Outcome::Folder {
                repo: "hevyapp/web".into(),
                folder: "/Users/me/src/web".into()
            }
        );
        press(&mut v, &r, code(KeyCode::Esc));
        assert_eq!(v.mode, Mode::List);
        // Esc leaves; `q` too.
        assert_eq!(press(&mut v, &r, code(KeyCode::Esc)), Outcome::Back);
        // Nothing to review: says so.
        let mut done = r.clone();
        done.prs.retain(|p| !p.needs_review());
        assert!(matches!(press(&mut v, &done, k('a')), Outcome::Message(_)));
    }

    #[test]
    fn detail_and_post() {
        let r = sample();
        let mut v = ReviewsView {
            selected: Some("hevyapp/hevy#1423".into()),
            ..Default::default()
        };
        press(&mut v, &r, code(KeyCode::Enter));
        assert_eq!(v.mode, Mode::Detail { scroll: 0 });
        press(&mut v, &r, k('j'));
        assert_eq!(v.mode, Mode::Detail { scroll: 1 });
        assert_eq!(
            press(&mut v, &r, k('d')),
            Outcome::Discuss("hevyapp/hevy#1423".into())
        );
        press(&mut v, &r, code(KeyCode::Esc));
        assert_eq!(v.mode, Mode::List);
        // Post: both findings ticked; untick the question.
        press(&mut v, &r, k('p'));
        assert_eq!(
            v.mode,
            Mode::Post {
                keep: vec![true, true],
                cursor: 0
            }
        );
        press(&mut v, &r, k('j'));
        press(&mut v, &r, k(' '));
        match press(&mut v, &r, k('y')) {
            Outcome::Post { pr, body } => {
                assert_eq!(pr, "hevyapp/hevy#1423");
                assert!(body.contains("Off by one"));
                assert!(!body.contains("old endpoint"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(v.mode, Mode::List);
        // Esc cancels.
        press(&mut v, &r, k('p'));
        press(&mut v, &r, code(KeyCode::Esc));
        assert_eq!(v.mode, Mode::List);
    }
}
