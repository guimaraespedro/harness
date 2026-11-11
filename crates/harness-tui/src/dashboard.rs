//! The dashboard: project tabs, session list with status, live preview of the selected
//! session, the MCP bar and screen, and attach/detach.
//!
//! Rendering is a pure function of [`App`] (see [`render`]) so it can be snapshot-tested
//! with ratatui's `TestBackend`; [`run`] is the interactive loop around it.

use crate::mcp::{self, McpView};
use crate::terminal;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use harness_core::{format_age, McpReport, ScreenSnapshot, SessionInfo, SessionState, Status};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use ratatui::Frame;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How often the session list and preview refresh.
const REFRESH: Duration = Duration::from_millis(100);
/// How long a one-line message stays in the key bar.
const MESSAGE_TIME: Duration = Duration::from_secs(4);
/// How often MCP status is fetched (the daemon does the checking).
const MCP_REFRESH: Duration = Duration::from_secs(1);

/// What the dashboard needs from the daemon.
pub trait DaemonApi {
    fn sessions(&self) -> anyhow::Result<Vec<SessionInfo>>;
    fn screen(&self, id: &str) -> anyhow::Result<ScreenSnapshot>;
    /// Attach full-screen until the user detaches or the session ends. Called with the
    /// terminal in its normal state (main screen, not raw).
    fn attach(&self, id: &str) -> anyhow::Result<()>;
    /// MCP servers for every session's folder plus `folders`; `recheck` re-runs all
    /// health checks.
    fn mcp(&self, folders: &[PathBuf], recheck: bool) -> anyhow::Result<McpReport>;
}

/// A project = the git repository a session's folder is in, or else the folder itself.
pub fn project_root(cwd: &Path) -> PathBuf {
    cwd.ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd)
        .to_path_buf()
}

pub struct Project {
    pub root: PathBuf,
    pub name: String,
    pub waiting: bool,
}

/// Which screen is showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    Sessions,
    Mcp(McpView),
}

pub struct App {
    pub sessions: Vec<SessionInfo>,
    /// Root of the selected project tab.
    pub project: Option<PathBuf>,
    pub selected: Option<String>,
    pub preview: Option<ScreenSnapshot>,
    /// Daemon unreachable etc.
    pub error: Option<String>,
    message: Option<(String, Instant)>,
    roots: HashMap<PathBuf, PathBuf>,
    pub view: View,
    pub mcp: Option<McpReport>,
    pub mcp_error: Option<String>,
    mcp_fetched: Option<Instant>,
    /// The user asked to re-run every MCP health check.
    mcp_recheck: bool,
    /// The folder the dashboard was opened in (its MCP config is shown too).
    start_dir: PathBuf,
    /// The user's home folder, shown as `~`.
    pub home: String,
}

pub enum Action {
    None,
    Quit,
    Attach(String),
}

/// Sort order: needs me first (waiting, then done), then most recent activity.
fn rank(s: &SessionInfo) -> u8 {
    match (&s.state, s.status) {
        (SessionState::Running, Status::Waiting) => 0,
        (SessionState::Running, Status::Done) => 1,
        (SessionState::Running, _) => 2,
        _ => 3,
    }
}

impl App {
    /// `start_dir`: the folder the dashboard was opened in; its project's tab is selected
    /// first.
    pub fn new(start_dir: &Path) -> Self {
        Self {
            sessions: Vec::new(),
            project: Some(project_root(start_dir)),
            selected: None,
            preview: None,
            error: None,
            message: None,
            roots: HashMap::new(),
            view: View::Sessions,
            mcp: None,
            mcp_error: None,
            mcp_fetched: None,
            mcp_recheck: false,
            start_dir: start_dir.to_path_buf(),
            home: std::env::var("HOME").unwrap_or_default(),
        }
    }

    fn root_of(&self, s: &SessionInfo) -> PathBuf {
        self.roots
            .get(&s.cwd)
            .cloned()
            .unwrap_or_else(|| s.cwd.clone())
    }

    /// Replace the session list, keeping the selected tab and session where possible.
    pub fn set_sessions(&mut self, sessions: Vec<SessionInfo>) {
        for s in &sessions {
            if !self.roots.contains_key(&s.cwd) {
                self.roots.insert(s.cwd.clone(), project_root(&s.cwd));
            }
        }
        self.sessions = sessions;
        let projects = self.projects();
        let tab_exists = |p: &Option<PathBuf>| {
            p.as_ref()
                .is_some_and(|p| projects.iter().any(|x| &x.root == p))
        };
        if !tab_exists(&self.project) {
            self.project = projects.first().map(|p| p.root.clone());
        }
        let visible = self.visible();
        if !self
            .selected
            .as_ref()
            .is_some_and(|id| visible.iter().any(|s| &s.id == id))
        {
            self.selected = visible.first().map(|s| s.id.clone());
        }
    }

    /// Project tabs, in order of their oldest session.
    pub fn projects(&self) -> Vec<Project> {
        let mut by_age: Vec<&SessionInfo> = self.sessions.iter().collect();
        by_age.sort_by_key(|s| (s.created_at, s.id.clone()));
        let mut out: Vec<Project> = Vec::new();
        for s in by_age {
            let root = self.root_of(s);
            let waiting = s.is_running() && s.status == Status::Waiting;
            if let Some(p) = out.iter_mut().find(|p| p.root == root) {
                p.waiting |= waiting;
                continue;
            }
            let name = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| root.display().to_string());
            out.push(Project {
                root,
                name,
                waiting,
            });
        }
        out
    }

    /// Sessions in the selected project, in display order.
    pub fn visible(&self) -> Vec<&SessionInfo> {
        let mut v: Vec<&SessionInfo> = self
            .sessions
            .iter()
            .filter(|s| self.project.as_ref() == Some(&self.root_of(s)))
            .collect();
        v.sort_by(|a, b| {
            (rank(a), std::cmp::Reverse(a.status_since), &a.id).cmp(&(
                rank(b),
                std::cmp::Reverse(b.status_since),
                &b.id,
            ))
        });
        v
    }

    pub fn selected_session(&self) -> Option<&SessionInfo> {
        let id = self.selected.as_ref()?;
        self.sessions.iter().find(|s| &s.id == id)
    }

    pub fn show_message(&mut self, msg: impl Into<String>) {
        self.message = Some((msg.into(), Instant::now()));
    }

    fn current_message(&self) -> Option<&str> {
        self.message
            .as_ref()
            .filter(|(_, at)| at.elapsed() < MESSAGE_TIME)
            .map(|(m, _)| m.as_str())
    }

    fn move_selection(&mut self, delta: isize) {
        let visible = self.visible();
        if visible.is_empty() {
            return;
        }
        let cur = self
            .selected
            .as_ref()
            .and_then(|id| visible.iter().position(|s| &s.id == id))
            .unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, visible.len() as isize - 1) as usize;
        self.selected = Some(visible[next].id.clone());
    }

    fn switch_tab(&mut self, delta: isize) {
        let projects = self.projects();
        if projects.is_empty() {
            return;
        }
        let cur = projects
            .iter()
            .position(|p| Some(&p.root) == self.project.as_ref())
            .unwrap_or(0) as isize;
        let n = projects.len() as isize;
        let next = ((cur + delta) % n + n) % n;
        self.project = Some(projects[next as usize].root.clone());
        self.selected = self.visible().first().map(|s| s.id.clone());
        self.preview = None;
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return Action::Quit;
        }
        if let View::Mcp(view) = &self.view {
            let mut view = view.clone();
            let back = self.on_mcp_key(&mut view, key);
            self.view = if back {
                View::Sessions
            } else {
                View::Mcp(view)
            };
            return Action::None;
        }
        match key.code {
            KeyCode::Char('q') => Action::Quit,
            KeyCode::Char('m') => {
                self.view = View::Mcp(McpView::default());
                self.mcp_fetched = None; // fetch right away
                Action::None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_selection(-1);
                Action::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_selection(1);
                Action::None
            }
            KeyCode::Right | KeyCode::Tab => {
                self.switch_tab(1);
                Action::None
            }
            KeyCode::Left | KeyCode::BackTab => {
                self.switch_tab(-1);
                Action::None
            }
            KeyCode::Enter => match self.selected_session() {
                Some(s) if s.is_running() => Action::Attach(s.id.clone()),
                Some(s) => {
                    let msg = format!(
                        "{} has {} — its last screen is in the preview",
                        s.name,
                        if s.state == SessionState::Stopped {
                            "stopped"
                        } else {
                            "ended"
                        }
                    );
                    self.show_message(msg);
                    Action::None
                }
                None => Action::None,
            },
            _ => Action::None,
        }
    }

    /// Keys on the MCP screen. Returns true to go back to the sessions.
    fn on_mcp_key(&mut self, view: &mut McpView, key: KeyEvent) -> bool {
        let keys: Vec<String> = self
            .mcp
            .as_ref()
            .map(|r| r.servers.iter().map(|s| s.key.clone()).collect())
            .unwrap_or_default();
        let cur = view
            .selected
            .as_ref()
            .and_then(|k| keys.iter().position(|x| x == k))
            .unwrap_or(0);
        let mut select = |delta: isize| {
            if !keys.is_empty() {
                let i = (cur as isize + delta).clamp(0, keys.len() as isize - 1) as usize;
                view.selected = Some(keys[i].clone());
            }
        };
        match key.code {
            KeyCode::Char('R') => {
                self.mcp_recheck = true;
                self.mcp_fetched = None;
                self.show_message("re-checking MCP servers…");
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Left | KeyCode::Backspace
                if view.detail =>
            {
                view.detail = false;
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('m') => return true,
            KeyCode::Up | KeyCode::Char('k') if view.detail => {
                view.scroll = view.scroll.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') if view.detail => view.scroll += 1,
            KeyCode::PageUp if view.detail => view.scroll = view.scroll.saturating_sub(10),
            KeyCode::PageDown if view.detail => view.scroll += 10,
            KeyCode::Up | KeyCode::Char('k') => select(-1),
            KeyCode::Down | KeyCode::Char('j') => select(1),
            KeyCode::PageUp => select(-10),
            KeyCode::PageDown => select(10),
            KeyCode::Enter | KeyCode::Right if !keys.is_empty() => {
                select(0);
                view.detail = true;
                view.scroll = 0;
            }
            _ => {}
        }
        false
    }

    /// Fetch MCP status if it's due (or `force`).
    pub fn refresh_mcp(&mut self, api: &dyn DaemonApi) {
        if self.mcp_fetched.is_some_and(|t| t.elapsed() < MCP_REFRESH) {
            return;
        }
        self.mcp_fetched = Some(Instant::now());
        let recheck = std::mem::take(&mut self.mcp_recheck);
        match api.mcp(std::slice::from_ref(&self.start_dir), recheck) {
            Ok(r) => {
                self.set_mcp(r);
                self.mcp_error = None;
            }
            Err(e) => self.mcp_error = Some(format!("{e:#}")),
        }
    }

    /// Replace the MCP report, keeping the selection on the MCP screen.
    pub fn set_mcp(&mut self, report: McpReport) {
        if let View::Mcp(view) = &mut self.view {
            let exists = |k: &String| report.servers.iter().any(|s| &s.key == k);
            if !view.selected.as_ref().is_some_and(exists) {
                view.selected = report.servers.first().map(|s| s.key.clone());
                view.detail = false;
            }
        }
        self.mcp = Some(report);
    }

    /// Fetch sessions and the selected session's screen.
    pub fn refresh(&mut self, api: &dyn DaemonApi) {
        self.refresh_mcp(api);
        match api.sessions() {
            Ok(s) => {
                self.error = None;
                self.set_sessions(s);
            }
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                self.preview = None;
                return;
            }
        }
        self.preview = self.selected.as_ref().and_then(|id| api.screen(id).ok());
    }
}

// ---------------------------------------------------------------------------------------
// Rendering

fn glyph(s: &SessionInfo) -> (&'static str, Style) {
    if !s.is_running() {
        return ("·", Style::new().fg(Color::DarkGray));
    }
    match s.status {
        Status::Running => ("●", Style::new().fg(Color::Green)),
        Status::Done => ("◐", Style::new().fg(Color::Yellow)),
        Status::Idle => ("○", Style::new().fg(Color::DarkGray)),
        Status::Waiting => (
            "!",
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
    }
}

fn age_label(s: &SessionInfo, now: u64) -> String {
    match (&s.state, s.status) {
        (SessionState::Running, Status::Waiting) => "⚠".into(),
        (SessionState::Running, _) => format_age(now.saturating_sub(s.status_since)),
        (SessionState::Stopped, _) => "stop".into(),
        _ => "end".into(),
    }
}

/// Pad or cut `s` to exactly `w` columns (cut text ends with `…`).
pub(crate) fn fit(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w {
        format!("{s:<w$}")
    } else if w == 0 {
        String::new()
    } else {
        let mut out: String = s.chars().take(w - 1).collect();
        out.push('…');
        out
    }
}

pub(crate) fn hline(buf: &mut Buffer, y: u16, x0: u16, x1: u16, left: &str, right: &str) {
    for x in x0..=x1 {
        let sym = if x == x0 {
            left
        } else if x == x1 {
            right
        } else {
            "─"
        };
        buf[(x, y)].set_symbol(sym);
    }
}

/// Draw the whole dashboard. `now` is the current Unix time (seconds), passed in so
/// snapshots are deterministic.
pub fn render(frame: &mut Frame, app: &App, now: u64) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    if area.width < 40 || area.height < 10 {
        Line::from("harness: window too small").render(area, buf);
        return;
    }
    if let View::Mcp(view) = &app.view {
        let data = mcp::ScreenData {
            report: app.mcp.as_ref(),
            error: app.mcp_error.as_deref(),
            sessions: &app.sessions,
            home: &app.home,
            now,
        };
        mcp::render(buf, area, view, &data, app.current_message());
        return;
    }
    let dim = Style::new().fg(Color::DarkGray);
    let bold = Style::new().add_modifier(Modifier::BOLD);

    // Outer box leaves the last row for the legend.
    let (x0, y0) = (area.x, area.y);
    let x1 = area.x + area.width - 1;
    let ybot = area.y + area.height - 2; // bottom border
    let legend_y = ybot + 1;
    let keys_y = ybot - 1;
    let sep2_y = ybot - 2;
    let mcp_y = ybot - 3;
    let sep1_y = ybot - 4;
    let body_top = y0 + 1;
    let body_h = sep1_y - body_top;
    let inner_w = area.width - 2;
    let left_w = (inner_w * 2 / 5).clamp(30.min(inner_w / 2), 44);
    let div_x = x0 + 1 + left_w;

    // Borders.
    hline(buf, y0, x0, x1, "┌", "┐");
    hline(buf, ybot, x0, x1, "└", "┘");
    hline(buf, sep1_y, x0, x1, "├", "┤");
    buf[(div_x, sep1_y)].set_symbol("┴");
    hline(buf, sep2_y, x0, x1, "├", "┤");
    for y in (y0 + 1)..ybot {
        if y != sep1_y && y != sep2_y {
            buf[(x0, y)].set_symbol("│");
            buf[(x1, y)].set_symbol("│");
        }
    }
    for y in body_top..sep1_y {
        buf[(div_x, y)].set_symbol("│");
    }
    buf[(div_x, y0)].set_symbol("┬");

    // Title + project tabs.
    let projects = app.projects();
    let mut title = vec![Span::styled(" harness ", bold)];
    if !projects.is_empty() {
        title.push(Span::raw("─ "));
    }
    for p in projects {
        let label = if p.waiting {
            format!("[{} !]", p.name)
        } else {
            format!("[{}]", p.name)
        };
        let style = if Some(&p.root) == app.project.as_ref() {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else if p.waiting {
            Style::new().fg(Color::Red)
        } else {
            Style::new()
        };
        title.push(Span::styled(label, style));
        title.push(Span::raw(" "));
    }
    Line::from(title).render(Rect::new(x0 + 1, y0, inner_w.saturating_sub(1), 1), buf);

    // Session list.
    let list = Rect::new(x0 + 1, body_top, left_w, body_h);
    render_sessions(buf, list, app, now, bold, dim);

    // Preview.
    let preview = Rect::new(div_x + 1, body_top, x1 - div_x - 1, body_h);
    render_preview(buf, preview, app, bold, dim);

    // MCP bar: servers the selected session's tool loads in its folder.
    let mut bar = vec![Span::styled(" MCP  ", bold)];
    let bar_w = (inner_w as usize).saturating_sub(7);
    match (&app.mcp, &app.mcp_error) {
        _ if app.error.is_some() => bar.push(Span::styled("unavailable", dim)),
        (_, Some(_)) => bar.push(Span::styled("unavailable", dim)),
        (None, None) => bar.push(Span::styled("checking…", dim)),
        (Some(r), None) => bar.extend(mcp::bar_spans(r, app.selected_session(), bar_w)),
    }
    Line::from(bar).render(Rect::new(x0 + 1, mcp_y, inner_w, 1), buf);
    let keys_area = Rect::new(x0 + 1, keys_y, inner_w, 1);
    match app.current_message() {
        Some(msg) => {
            Line::styled(format!(" {msg}"), Style::new().fg(Color::Yellow)).render(keys_area, buf)
        }
        None => {
            let mut spans = Vec::new();
            for (k, what) in [
                ("⏎", "attach"),
                ("↑↓", "select"),
                ("←→", "project"),
                ("m", "mcp"),
                ("q", "quit"),
            ] {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(k, bold));
                spans.push(Span::raw(format!(" {what} ")));
            }
            Line::from(spans).render(keys_area, buf);
        }
    }

    // Legend.
    Line::from(vec![
        Span::styled("●", Style::new().fg(Color::Green)),
        Span::raw(" running  "),
        Span::styled("◐", Style::new().fg(Color::Yellow)),
        Span::raw(" done, unread  "),
        Span::styled("○", dim),
        Span::raw(" idle (seen)  "),
        Span::styled(
            "!",
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" waiting for me"),
    ])
    .render(Rect::new(x0, legend_y, area.width, 1), buf);
}

fn render_sessions(buf: &mut Buffer, area: Rect, app: &App, now: u64, bold: Style, dim: Style) {
    if area.height == 0 {
        return;
    }
    Line::styled(" SESSIONS", bold).render(Rect::new(area.x, area.y, area.width, 1), buf);
    let rows = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    if let Some(err) = &app.error {
        let msg = format!(" Can't reach the harness daemon: {err}");
        render_wrapped(buf, rows, &msg, Style::new().fg(Color::Red));
        return;
    }
    let visible = app.visible();
    if visible.is_empty() {
        let lines = [
            Line::styled(" No sessions yet.", dim),
            Line::styled(" In a project folder, run:", dim),
            Line::styled("   harness new claude", bold),
        ];
        for (i, l) in lines.into_iter().take(rows.height as usize).enumerate() {
            l.render(Rect::new(rows.x, rows.y + i as u16, rows.width, 1), buf);
        }
        return;
    }
    // " ● name… tool   age "
    let (tool_w, age_w) = (7usize, 4usize);
    let name_w = (area.width as usize).saturating_sub(3 + 1 + tool_w + age_w + 1);
    // Keep the selection on screen.
    let n = rows.height as usize;
    let sel = visible
        .iter()
        .position(|s| Some(&s.id) == app.selected.as_ref())
        .unwrap_or(0);
    let first = sel.saturating_sub(n.saturating_sub(1));
    for (i, s) in visible.iter().skip(first).take(n).enumerate() {
        let y = rows.y + i as u16;
        let (g, gstyle) = glyph(s);
        let ended = !s.is_running();
        let text_style = if ended { dim } else { Style::new() };
        let mut line = Line::from(vec![
            Span::raw(" "),
            Span::styled(g, gstyle),
            Span::raw(" "),
            Span::styled(fit(&s.name, name_w), text_style),
            Span::raw(" "),
            Span::styled(fit(&s.tool, tool_w), dim),
            Span::styled(format!("{:>age_w$} ", age_label(s, now)), text_style),
        ]);
        if Some(&s.id) == app.selected.as_ref() {
            line = line.patch_style(Style::new().add_modifier(Modifier::REVERSED));
        }
        line.render(Rect::new(rows.x, y, rows.width, 1), buf);
    }
}

fn render_wrapped(buf: &mut Buffer, area: Rect, text: &str, style: Style) {
    // One space of indent on every line.
    let width = area.width.saturating_sub(2).max(1) as usize;
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > width {
            lines.push(format!(" {}", std::mem::take(&mut cur)));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    lines.push(format!(" {cur}"));
    for (i, l) in lines.iter().take(area.height as usize).enumerate() {
        Line::styled(l.clone(), style)
            .render(Rect::new(area.x, area.y + i as u16, area.width, 1), buf);
    }
}

fn render_preview(buf: &mut Buffer, area: Rect, app: &App, bold: Style, dim: Style) {
    if area.height == 0 || area.width < 2 {
        return;
    }
    let Some(s) = app.selected_session() else {
        return;
    };
    Line::from(vec![
        Span::styled(" PREVIEW: ", bold),
        Span::styled(s.name.clone(), bold),
        Span::styled(format!(" ({} · {})", s.tool, s.status_label()), dim),
    ])
    .render(Rect::new(area.x, area.y, area.width, 1), buf);
    let Some(snap) = &app.preview else { return };
    let body = Rect::new(area.x + 1, area.y + 1, area.width - 1, area.height - 1);
    draw_screen(buf, body, snap);
}

fn vt_color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Draw the bottom of a session's screen (the part with the latest output and the cursor)
/// into `area`, clipped on the right.
pub fn draw_screen(buf: &mut Buffer, area: Rect, snap: &ScreenSnapshot) {
    let (rows, cols) = (snap.rows.max(1), snap.cols.max(1));
    let mut parser = vt100::Parser::new(
        std::num::NonZeroU16::new(rows).unwrap_or(std::num::NonZeroU16::MIN),
        std::num::NonZeroU16::new(cols).unwrap_or(std::num::NonZeroU16::MIN),
        0,
    );
    parser.process(snap.formatted.as_bytes());
    let screen = parser.screen();
    let last_text = screen
        .rows(0, cols)
        .enumerate()
        .filter(|(_, r)| !r.trim().is_empty())
        .map(|(i, _)| i as u16)
        .last()
        .unwrap_or(0);
    let end = last_text.max(snap.cursor.0.min(rows - 1)) + 1;
    let start = end.saturating_sub(area.height);
    for (dy, r) in (start..end).enumerate() {
        let y = area.y + dy as u16;
        let mut x = 0u16;
        for c in 0..cols {
            if x >= area.width {
                break;
            }
            let Some(cell) = screen.cell(r, c) else { break };
            if cell.is_wide_continuation() {
                continue;
            }
            let width = if cell.is_wide() { 2 } else { 1 };
            if x + width > area.width {
                break;
            }
            let mut style = Style::new()
                .fg(vt_color(cell.fgcolor()))
                .bg(vt_color(cell.bgcolor()));
            for (on, m) in [
                (cell.bold(), Modifier::BOLD),
                (cell.dim(), Modifier::DIM),
                (cell.italic(), Modifier::ITALIC),
                (cell.underline(), Modifier::UNDERLINED),
                (cell.inverse(), Modifier::REVERSED),
            ] {
                if on {
                    style = style.add_modifier(m);
                }
            }
            let text = cell.contents();
            let sym = if text.is_empty() { " " } else { text };
            buf[(area.x + x, y)].set_symbol(sym).set_style(style);
            x += width;
        }
    }
}

// ---------------------------------------------------------------------------------------
// Interactive loop

/// The dashboard owns the terminal (raw mode + alternate screen) while this lives.
struct Screen {
    term: Term,
}

fn enter_tui() -> anyhow::Result<()> {
    terminal::install_panic_hook();
    crossterm::terminal::enable_raw_mode()
        .map_err(|e| anyhow::anyhow!("the dashboard needs an interactive terminal ({e})"))?;
    let mut out = std::io::stdout();
    // Alternate screen, cleared, cursor hidden.
    out.write_all(b"\x1b[?1049h\x1b[H\x1b[2J\x1b[?25l")?;
    out.flush()?;
    Ok(())
}

fn leave_tui() {
    let mut out = std::io::stdout();
    let _ = out.write_all(b"\x1b[?25h\x1b[?1049l");
    let _ = out.flush();
    let _ = crossterm::terminal::disable_raw_mode();
}

type Term = ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>;

/// A fresh ratatui terminal on a just-cleared screen. (Not `Terminal::clear`, which asks
/// the terminal for the cursor position and can swallow keystrokes doing so.)
fn new_term() -> anyhow::Result<Term> {
    match ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(std::io::stdout())) {
        Ok(t) => Ok(t),
        Err(e) => {
            leave_tui();
            Err(e.into())
        }
    }
}

impl Screen {
    fn enter() -> anyhow::Result<Self> {
        enter_tui()?;
        Ok(Self { term: new_term()? })
    }

    /// Hand the terminal to something else (attach), then take it back.
    fn suspended<T>(&mut self, f: impl FnOnce() -> T) -> anyhow::Result<T> {
        leave_tui();
        let out = f();
        enter_tui()?;
        self.term = new_term()?;
        Ok(out)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        leave_tui();
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Run the dashboard until the user quits. Agents keep running afterwards.
pub fn run(api: &dyn DaemonApi, start_dir: &Path) -> anyhow::Result<()> {
    let mut app = App::new(start_dir);
    let mut screen = Screen::enter()?;
    let mut last_refresh: Option<Instant> = None;
    loop {
        if last_refresh.is_none_or(|t| t.elapsed() >= REFRESH) {
            app.refresh(api);
            last_refresh = Some(Instant::now());
        }
        screen.term.draw(|f| render(f, &app, now_secs()))?;

        let wait = REFRESH.saturating_sub(last_refresh.map(|t| t.elapsed()).unwrap_or_default());
        if !event::poll(wait)? {
            continue;
        }
        // Handle everything queued before drawing again.
        loop {
            let action = match event::read()? {
                Event::Key(k) => app.on_key(k),
                _ => Action::None,
            };
            match action {
                Action::Quit => return Ok(()),
                Action::Attach(id) => {
                    let res = screen.suspended(|| api.attach(&id))?;
                    if let Err(e) = res {
                        app.show_message(format!("{e:#}"));
                    }
                    last_refresh = None;
                    break;
                }
                Action::None => {}
            }
            if !event::poll(Duration::ZERO)? {
                break;
            }
        }
        // `m` / `R` ask for MCP status right away (otherwise it's fetched once a second).
        app.refresh_mcp(api);
        // Selection may have changed: refresh the preview right away.
        if last_refresh.is_some() {
            app.preview = app.selected.as_ref().and_then(|id| api.screen(id).ok());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::mcp::{McpOrigin, McpTool};
    use harness_core::{McpHealth, McpScope, McpServerInfo};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    const NOW: u64 = 1_000_000;

    fn session(id: &str, name: &str, cwd: &str, status: Status, ago: u64) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            name: name.into(),
            tool: "claude".into(),
            cwd: cwd.into(),
            command: vec!["claude".into()],
            created_at: NOW - 7200 + id.len() as u64,
            state: SessionState::Running,
            attached: 0,
            status,
            status_since: NOW - ago,
            native_id: None,
        }
    }

    fn snapshot_of(rows: u16, cols: u16, text: &str) -> ScreenSnapshot {
        let mut p = vt100::Parser::new(
            std::num::NonZeroU16::new(rows).unwrap(),
            std::num::NonZeroU16::new(cols).unwrap(),
            0,
        );
        p.process(text.as_bytes());
        ScreenSnapshot {
            rows,
            cols,
            formatted: p.screen().contents_formatted(),
            cursor: p.screen().cursor_position(),
        }
    }

    fn draw(app: &App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, app, NOW)).unwrap();
        t.backend().to_string()
    }

    fn server(
        name: &str,
        kind: &str,
        target: &str,
        health: McpHealth,
        sessions: &[&str],
    ) -> McpServerInfo {
        McpServerInfo {
            key: format!("{name}#0"),
            name: name.into(),
            kind: kind.into(),
            target: target.into(),
            origins: vec![McpOrigin {
                tool: "claude".into(),
                file: "/home/u/.claude.json".into(),
                scope: McpScope::User,
            }],
            health,
            checking: false,
            checked_at: Some(NOW - 120),
            sessions: sessions.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn ok(n: usize, ms: u64) -> McpHealth {
        McpHealth::Ok {
            tools: (1..=n)
                .map(|i| McpTool {
                    name: format!("tool_{i}"),
                    description: format!("Does thing number {i}"),
                })
                .collect(),
            latency_ms: ms,
        }
    }

    fn sample_mcp() -> McpReport {
        let all = ["a1", "b22", "c333", "d4444"];
        let mut github = server(
            "github",
            "http",
            "https://api.githubcopilot.com/mcp/",
            ok(42, 312),
            &all,
        );
        github.origins.push(McpOrigin {
            tool: "codex".into(),
            file: "/home/u/.codex/config.toml".into(),
            scope: McpScope::User,
        });
        let mut db = server(
            "local-db",
            "stdio",
            "npx -y @acme/db-mcp --url postgres://localhost/dev",
            McpHealth::Failing {
                error: "the server exited or closed its output before answering (connection \
                        closed: initialize response)\n\nWhat it printed (stderr):\n\
                        Error: connect ECONNREFUSED 127.0.0.1:5432\n    at TCPConnectWrap"
                    .into(),
                latency_ms: Some(1840),
            },
            &["d4444"],
        );
        db.origins[0] = McpOrigin {
            tool: "claude".into(),
            file: "/nonexistent/hevy/.mcp.json".into(),
            scope: McpScope::Project,
        };
        McpReport {
            servers: vec![
                server(
                    "exa",
                    "http",
                    "https://mcp.exa.ai/mcp",
                    McpHealth::NeedsAuth {
                        detail: "the server asks for a login".into(),
                    },
                    &all,
                ),
                github,
                db,
                server("old", "stdio", "old-mcp", McpHealth::Disabled, &[]),
                {
                    let mut s = server("slow", "stdio", "uvx slow-mcp", McpHealth::Checking, &all);
                    s.checking = true;
                    s.checked_at = None;
                    s
                },
                server(
                    "trello",
                    "sse",
                    "https://trello.example.com/sse",
                    ok(18, 95),
                    &all,
                ),
            ],
            config_errors: vec![],
        }
    }

    fn sample_app() -> App {
        let mut app = App::new(Path::new("/nonexistent/hevy"));
        app.home = "/home/u".into();
        app.mcp = Some(sample_mcp());
        let mut exited = session("e1", "old-run", "/nonexistent/hevy", Status::Idle, 9000);
        exited.state = SessionState::Exited { code: Some(0) };
        app.set_sessions(vec![
            session("a1", "fix-login", "/nonexistent/hevy", Status::Running, 120),
            session(
                "b22",
                "refactor-api",
                "/nonexistent/hevy",
                Status::Done,
                720,
            ),
            session("c333", "docs-pass", "/nonexistent/hevy", Status::Idle, 3600),
            session(
                "d4444",
                "migrate-db",
                "/nonexistent/hevy",
                Status::Waiting,
                30,
            ),
            exited,
            session(
                "f1",
                "landing",
                "/nonexistent/side-proj",
                Status::Running,
                5,
            ),
        ]);
        app
    }

    #[test]
    fn dashboard_with_sessions() {
        let mut app = sample_app();
        // Waiting sorts first, so it's selected; show its screen.
        assert_eq!(app.selected.as_deref(), Some("d4444"));
        app.preview = Some(snapshot_of(
            12,
            60,
            "> Reading src/auth/login.ts…\r\n> Editing 3 files\r\n\r\n\
             Bash(rm -rf build)\r\n\x1b[1mDo you want to proceed?\x1b[0m\r\n\
             \x1b[36m❯ 1. Yes\x1b[0m\r\n  2. No",
        ));
        insta::assert_snapshot!(draw(&app, 80, 20));
    }

    #[test]
    fn dashboard_second_tab_selected() {
        let mut app = sample_app();
        app.on_key(KeyEvent::from(KeyCode::Right));
        assert_eq!(app.selected.as_deref(), Some("f1"));
        insta::assert_snapshot!(draw(&app, 80, 14));
    }

    #[test]
    fn dashboard_empty() {
        let mut app = App::new(Path::new("/nonexistent"));
        app.set_sessions(Vec::new());
        app.mcp = Some(McpReport::default());
        insta::assert_snapshot!(draw(&app, 80, 14));
    }

    #[test]
    fn dashboard_daemon_unreachable() {
        let mut app = App::new(Path::new("/nonexistent"));
        app.error = Some("connection refused".into());
        insta::assert_snapshot!(draw(&app, 60, 12));
    }

    #[test]
    fn dashboard_too_small() {
        let app = sample_app();
        insta::assert_snapshot!(draw(&app, 30, 6));
    }

    #[test]
    fn keys_move_selection_and_attach_only_running_sessions() {
        let mut app = sample_app();
        let order: Vec<_> = app.visible().iter().map(|s| s.name.clone()).collect();
        assert_eq!(
            order,
            [
                "migrate-db",
                "refactor-api",
                "fix-login",
                "docs-pass",
                "old-run"
            ]
        );
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.on_key(KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.selected.as_deref(), Some("a1"));
        assert!(
            matches!(app.on_key(KeyEvent::from(KeyCode::Enter)), Action::Attach(id) if id == "a1")
        );
        for _ in 0..10 {
            app.on_key(KeyEvent::from(KeyCode::Down));
        }
        assert_eq!(app.selected.as_deref(), Some("e1"));
        assert!(matches!(
            app.on_key(KeyEvent::from(KeyCode::Enter)),
            Action::None
        ));
        assert!(app.current_message().unwrap().contains("ended"));
        app.on_key(KeyEvent::from(KeyCode::Char('k')));
        assert_eq!(app.selected.as_deref(), Some("c333"));
        assert!(matches!(
            app.on_key(KeyEvent::from(KeyCode::Char('q'))),
            Action::Quit
        ));
    }

    #[test]
    fn selection_follows_session_when_order_changes() {
        let mut app = sample_app();
        app.on_key(KeyEvent::from(KeyCode::Down)); // refactor-api
        let mut sessions = app.sessions.clone();
        for s in &mut sessions {
            if s.id == "c333" {
                s.status = Status::Waiting;
            }
        }
        app.set_sessions(sessions);
        assert_eq!(app.selected.as_deref(), Some("b22"));
        assert_eq!(app.visible()[0].id, "d4444");
    }

    fn open_mcp(app: &mut App) {
        app.on_key(KeyEvent::from(KeyCode::Char('m')));
        let report = app.mcp.take().unwrap();
        app.set_mcp(report); // what the next refresh does
    }

    #[test]
    fn mcp_bar_follows_selected_session() {
        let mut app = sample_app();
        // migrate-db (selected) has the failing local-db too.
        let text = draw(&app, 100, 20);
        assert!(text.contains("✗ local-db"), "{text}");
        app.on_key(KeyEvent::from(KeyCode::Down));
        let text = draw(&app, 100, 20);
        assert!(!text.contains("local-db"), "{text}");
        assert!(text.contains("✓ github (42)"));
        assert!(text.contains("⚠ exa (needs auth)"));
        assert!(
            !text.contains("– old"),
            "disabled servers stay out of the bar"
        );
    }

    #[test]
    fn mcp_bar_cuts_to_width() {
        let app = sample_app();
        let spans = mcp::bar_spans(app.mcp.as_ref().unwrap(), app.selected_session(), 40);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.chars().count() <= 40, "{text}");
        assert!(text.ends_with("more"), "{text}");
    }

    #[test]
    fn mcp_screen_list() {
        let mut app = sample_app();
        open_mcp(&mut app);
        insta::assert_snapshot!(draw(&app, 110, 16));
    }

    #[test]
    fn mcp_screen_narrow() {
        let mut app = sample_app();
        open_mcp(&mut app);
        insta::assert_snapshot!(draw(&app, 64, 14));
    }

    #[test]
    fn mcp_screen_detail_ok() {
        let mut app = sample_app();
        open_mcp(&mut app);
        app.on_key(KeyEvent::from(KeyCode::Down)); // github
        app.on_key(KeyEvent::from(KeyCode::Enter));
        insta::assert_snapshot!(draw(&app, 80, 22));
    }

    #[test]
    fn mcp_screen_detail_failing() {
        let mut app = sample_app();
        open_mcp(&mut app);
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.on_key(KeyEvent::from(KeyCode::Down)); // local-db
        app.on_key(KeyEvent::from(KeyCode::Enter));
        insta::assert_snapshot!(draw(&app, 80, 22));
    }

    #[test]
    fn mcp_screen_empty_and_config_error() {
        let mut app = sample_app();
        app.mcp = Some(McpReport {
            servers: vec![],
            config_errors: vec![harness_core::mcp::McpConfigError {
                tool: "gemini".into(),
                file: "/home/u/.gemini/settings.json".into(),
                error: "not valid JSON: expected value at line 3 column 5".into(),
            }],
        });
        open_mcp(&mut app);
        insta::assert_snapshot!(draw(&app, 80, 12));
        app.mcp = Some(McpReport::default());
        insta::assert_snapshot!("mcp_screen_nothing_configured", draw(&app, 80, 12));
    }

    #[test]
    fn mcp_keys() {
        let mut app = sample_app();
        open_mcp(&mut app);
        let view = |app: &App| match &app.view {
            View::Mcp(v) => v.clone(),
            View::Sessions => panic!("left the MCP screen"),
        };
        assert_eq!(view(&app).selected.as_deref(), Some("exa#0"));
        for _ in 0..20 {
            app.on_key(KeyEvent::from(KeyCode::Char('j')));
        }
        assert_eq!(view(&app).selected.as_deref(), Some("trello#0"));
        app.on_key(KeyEvent::from(KeyCode::Enter));
        assert!(view(&app).detail);
        app.on_key(KeyEvent::from(KeyCode::Down));
        assert_eq!(view(&app).scroll, 1);
        // R re-checks from anywhere on the MCP screen.
        app.on_key(KeyEvent::from(KeyCode::Char('R')));
        assert!(app.mcp_recheck);
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert!(!view(&app).detail);
        // A refresh keeps the selection.
        let r = app.mcp.clone().unwrap();
        app.set_mcp(r);
        assert_eq!(view(&app).selected.as_deref(), Some("trello#0"));
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.view, View::Sessions);
        // q on the MCP screen goes back rather than quitting.
        open_mcp(&mut app);
        assert!(matches!(
            app.on_key(KeyEvent::from(KeyCode::Char('q'))),
            Action::None
        ));
        assert_eq!(app.view, View::Sessions);
    }

    #[test]
    fn preview_shows_bottom_of_tall_screens() {
        let mut text = String::new();
        for i in 1..=30 {
            text.push_str(&format!("row {i}\r\n"));
        }
        text.push_str("> ");
        let snap = snapshot_of(40, 30, &text);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 4));
        let area = buf.area;
        draw_screen(&mut buf, area, &snap);
        let lines: Vec<String> = (0..4)
            .map(|y| (0..10).map(|x| buf[(x, y)].symbol().to_string()).collect())
            .collect();
        assert_eq!(
            lines,
            ["row 28    ", "row 29    ", "row 30    ", ">         "]
        );
    }
}
