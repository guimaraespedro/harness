//! The dashboard: project tabs, session list with status, the right pane (a live preview
//! of the selected session, or the session itself to type into), the MCP bar and screen,
//! full-screen attach, and the dialogs to start, rename and kill sessions.
//!
//! Rendering is a pure function of [`App`] (see [`render`]) so it can be snapshot-tested
//! with ratatui's `TestBackend`; [`run`] is the interactive loop around it.

use crate::board::{self as board_screen, BoardView};
use crate::catchup::{self, CatchUpView};
use crate::dialog::{
    tilde, CardDialog, Dialog, DialogResult, KillItem, NewDialog, NewSessionSpec, ProjectChoice,
    TextField,
};
use crate::keys::{Input, KeyParser, Mouse, PaneChunk, PaneInput};
use crate::mcp::{self, McpView};
use crate::pane::{PaneTerm, DASHBOARD_MODES};
use crate::reviews::{self as reviews_screen, ReviewsView};
use crate::terminal;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use harness_core::config::EnterOpens;
use harness_core::review::ReviewsReport;
use harness_core::todo::{board_projects, can_start, linked_session};
use harness_core::{
    format_age, BoardFilter, Column, McpReport, ScreenSnapshot, SessionInfo, SessionState,
    SessionSummary, Status, Todo, TodoOp, TERMINAL_TOOL,
};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use ratatui::Frame;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How often the session list and preview refresh.
const REFRESH: Duration = Duration::from_millis(100);
/// Shortest time between two redraws while the pane's agent is printing.
const FRAME: Duration = Duration::from_millis(12);
/// Lines the mouse wheel scrolls.
const WHEEL_LINES: isize = 3;
/// Colour of the pane's border and labels while you're typing into it.
const ACCENT: Color = Color::Cyan;
/// How long a one-line message stays in the key bar.
const MESSAGE_TIME: Duration = Duration::from_secs(4);
/// How often MCP status is fetched (the daemon does the checking).
const MCP_REFRESH: Duration = Duration::from_secs(1);
/// How often the Reviews screen asks the daemon where the reviews are.
const REVIEWS_REFRESH: Duration = Duration::from_secs(1);

/// What the dashboard needs from the daemon.
pub trait DaemonApi {
    fn sessions(&self) -> anyhow::Result<Vec<SessionInfo>>;
    /// A session's screen, or the view `scroll` lines up in its scrollback.
    fn screen(&self, id: &str, scroll: usize) -> anyhow::Result<ScreenSnapshot>;
    /// Attach full-screen until the user detaches or the session ends. Called with the
    /// terminal in its normal state (main screen, not raw).
    fn attach(&self, id: &str) -> anyhow::Result<()>;
    /// Attach for the pane: the session is sized `cols` x `rows` (and resumed if it isn't
    /// running); the stream carries its output one way and typed bytes the other.
    fn open_pane(&self, id: &str, cols: u16, rows: u16) -> anyhow::Result<UnixStream>;
    fn resize(&self, id: &str, cols: u16, rows: u16) -> anyhow::Result<()>;
    /// MCP servers for every session's folder plus `folders`; `recheck` re-runs all
    /// health checks.
    fn mcp(&self, folders: &[PathBuf], recheck: bool) -> anyhow::Result<McpReport>;
    /// Tools sessions can be started with.
    fn tools(&self) -> anyhow::Result<Vec<String>>;
    /// Start a session with a `cols` x `rows` terminal.
    fn new_session(
        &self,
        spec: &NewSessionSpec,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<SessionInfo>;
    fn rename(&self, id: &str, name: &str) -> anyhow::Result<()>;
    /// Kill (if running) and remove from the list.
    fn kill(&self, id: &str, delete_worktree: bool) -> anyhow::Result<()>;
    /// Every card on the board.
    fn todos(&self) -> anyhow::Result<Vec<Todo>>;
    /// Change the board; returns the card added or changed.
    fn todo(&self, op: TodoOp) -> anyhow::Result<Option<Todo>>;
    /// Session summaries; `start` (re)writes the missing and changed ones in the
    /// background.
    fn summarize(&self, ids: &[String], start: bool) -> anyhow::Result<Vec<SessionSummary>>;
    /// PR reviews (M12); `refresh` fetches the PR list again in the background.
    fn reviews(&self, _refresh: bool) -> anyhow::Result<ReviewsReport> {
        anyhow::bail!("PR reviews aren't available")
    }
    /// Review `prs` (`owner/name#n`), or with `all` every PR that needs it.
    fn review(&self, _prs: &[String], _all: bool) -> anyhow::Result<ReviewsReport> {
        anyhow::bail!("PR reviews aren't available")
    }
    /// Remember `folder` as the local clone of `repo`.
    fn review_folder(&self, _repo: &str, _folder: &Path) -> anyhow::Result<ReviewsReport> {
        anyhow::bail!("PR reviews aren't available")
    }
    /// The session discussing a PR's review (opened at `cols` x `rows` if needed).
    fn review_discuss(&self, _pr: &str, _cols: u16, _rows: u16) -> anyhow::Result<SessionInfo> {
        anyhow::bail!("PR reviews aren't available")
    }
    /// Post `body` on PR `pr` as a review comment.
    fn review_post(&self, _pr: &str, _body: &str) -> anyhow::Result<()> {
        anyhow::bail!("PR reviews aren't available")
    }
}

pub use harness_core::listing::project_root;
use harness_core::listing::{
    cleanup_candidate, display_order, kill_needs_confirm, matches_filter, project_name,
};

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
    /// `T`: the board (where on it: [`App::board`]).
    Board,
    /// `S` / `s`: catch up on what sessions did.
    CatchUp(CatchUpView),
    /// `P`: PR reviews.
    Reviews(ReviewsView),
}

pub struct App {
    pub sessions: Vec<SessionInfo>,
    /// Every card on the board.
    pub todos: Vec<Todo>,
    /// Session summaries the catch-up screen shows, by session id.
    pub summaries: HashMap<String, SessionSummary>,
    /// Where the user is on the board (kept when leaving it).
    pub board: BoardView,
    /// The Reviews screen's PRs, as the daemon last reported them.
    pub reviews: Option<ReviewsReport>,
    /// Couldn't ask the daemon about reviews.
    pub reviews_error: Option<String>,
    reviews_fetched: Option<Instant>,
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
    /// A dialog on top of the dashboard.
    pub dialog: Option<Dialog>,
    /// `/`: only sessions matching this are listed.
    pub filter: TextField,
    /// Typing into the filter (vs. moving through the filtered list).
    pub filter_editing: bool,
    /// Sessions marked with `Space`: `x` kills them all.
    pub marked: BTreeSet<String>,
    /// Last seen status per session, to ring the bell when one starts waiting or finishes.
    last_status: Option<HashMap<String, Status>>,
    /// The session you're typing into in the right pane (it has the keyboard). `None`:
    /// the list has it.
    pub pane: Option<PaneTerm>,
    /// `Ctrl-]` just left the pane and no key has been pressed since (`Ctrl-]` `f` zooms
    /// and comes back to typing).
    just_left: bool,
    /// What `Enter` does (`config.json` `"enter"`).
    pub enter_opens: EnterOpens,
    /// Size of the pane's terminal area (cols, rows), if the window is big enough.
    pub pane_size: Option<(u16, u16)>,
    /// Lines the preview is scrolled up (mouse wheel), and for which session.
    pub preview_scroll: usize,
    preview_scroll_of: Option<String>,
    /// The session (and pane size) last sized to the pane for the preview, so it's done
    /// once per change rather than fought over (e.g. by two dashboards).
    sized_for: Option<(String, (u16, u16))>,
}

pub enum Action {
    None,
    Quit,
    /// Type into the session in the right pane.
    Focus(String),
    /// Attach full screen; `Ctrl-]` comes back to the list.
    Attach(String),
    /// Attach full screen; `Ctrl-]` comes back to typing into it in the pane.
    Zoom(String),
    /// Open the new-session dialog (`true` = in a worktree); needs the tool list.
    OpenNew(bool),
    Create(NewSessionSpec),
    Rename(String, String),
    Kill {
        id: String,
        delete_worktree: bool,
    },
    KillMany {
        ids: Vec<String>,
        delete_worktrees: bool,
    },
    /// Open the new-session dialog for a card (`true` = in a worktree); needs the tools.
    StartTodo(i64, bool),
    /// Change the board.
    Todo(Vec<TodoOp>),
    /// (Re)write these sessions' summaries.
    Summarize(Vec<String>),
    /// Ask where the PR reviews are (`true`: fetch the PR list again).
    FetchReviews(bool),
    /// Review these PRs, or (`all`) every one that needs it.
    Review {
        prs: Vec<String>,
        all: bool,
    },
    /// Remember a repo's local folder.
    ReviewFolder {
        repo: String,
        folder: PathBuf,
    },
    /// Open the session discussing a PR's review.
    Discuss(String),
    /// Post a review on GitHub.
    PostReview {
        pr: String,
        body: String,
    },
    /// Open a URL in the browser.
    OpenUrl(String),
}

impl App {
    /// `start_dir`: the folder the dashboard was opened in; its project's tab is selected
    /// first.
    pub fn new(start_dir: &Path) -> Self {
        Self {
            sessions: Vec::new(),
            todos: Vec::new(),
            summaries: HashMap::new(),
            board: BoardView::default(),
            reviews: None,
            reviews_error: None,
            reviews_fetched: None,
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
            dialog: None,
            filter: TextField::default(),
            filter_editing: false,
            marked: BTreeSet::new(),
            last_status: None,
            pane: None,
            just_left: false,
            enter_opens: EnterOpens::default(),
            pane_size: None,
            preview_scroll: 0,
            preview_scroll_of: None,
            sized_for: None,
        }
    }

    /// Is the right pane taking your keys?
    pub fn typing(&self) -> bool {
        self.pane.is_some()
    }

    /// The session being typed into.
    pub fn typing_into(&self) -> Option<&str> {
        self.pane.as_ref().map(|p| p.id.as_str())
    }

    /// `Ctrl-]` left the pane: the list has the keys again.
    pub fn leave_pane(&mut self) {
        self.pane = None;
        self.just_left = true;
    }

    /// The session's stream ended while you were typing into it.
    pub fn pane_ended(&mut self) {
        if let Some(p) = self.pane.take() {
            let s = self.sessions.iter().find(|s| s.id == p.id);
            let name = s.map(|s| s.name.clone()).unwrap_or(p.id);
            if s.is_some_and(|s| s.is_terminal()) {
                self.show_message(format!("{name}: the shell exited (x removes it)"));
            } else {
                self.show_message(format!("{name} ended"));
            }
        }
    }

    /// What `Enter` on session `id` does.
    fn open(&self, id: String) -> Action {
        match self.enter_opens {
            EnterOpens::Pane => Action::Focus(id),
            EnterOpens::FullScreen => Action::Attach(id),
        }
    }

    /// Did a session start waiting for me, or finish, since the last call? (Never on the
    /// first call, so opening the dashboard doesn't ring; never for the session being
    /// typed into.)
    pub fn take_bell(&mut self) -> bool {
        let typing = self.typing_into();
        let now: HashMap<String, Status> = self
            .sessions
            .iter()
            .filter(|s| s.is_running() && !s.is_terminal() && Some(s.id.as_str()) != typing)
            .map(|s| (s.id.clone(), s.status))
            .collect();
        let ring = self.last_status.as_ref().is_some_and(|before| {
            now.iter().any(|(id, st)| {
                matches!(st, Status::Waiting | Status::Done)
                    && before.get(id).is_some_and(|b| b != st)
            })
        });
        self.last_status = Some(now);
        ring
    }

    /// Forget what was seen before (after an attach: the bell already rang in there).
    pub fn reset_bell(&mut self) {
        self.last_status = None;
    }

    /// The folder new sessions start in: the selected project, else where the dashboard
    /// was opened.
    fn new_session_folder(&self) -> PathBuf {
        self.project
            .clone()
            .unwrap_or_else(|| project_root(&self.start_dir))
    }

    pub fn open_new_dialog(&mut self, worktree: bool, tools: Vec<String>) {
        let folder = self.new_session_folder();
        let projects = self
            .projects()
            .into_iter()
            .map(|p| ProjectChoice {
                name: p.name,
                root: p.root,
            })
            .collect();
        self.dialog = Some(Dialog::New(Box::new(NewDialog::new(
            worktree, tools, &folder, projects, &self.home,
        ))));
    }

    /// `t`: a terminal in the selected project.
    pub fn terminal_spec(&self) -> NewSessionSpec {
        NewSessionSpec {
            tool: TERMINAL_TOOL.to_string(),
            name: None,
            model: None,
            prompt: None,
            cwd: self.new_session_folder(),
            worktree: false,
            branch: None,
            todo: None,
        }
    }

    /// The daemon answered a `Create`. Without a first prompt you'll want to type, so it
    /// attaches; with one the agent is already working: stay here (it shows up as done when
    /// it's finished). A new terminal always opens in the pane, ready to type into.
    pub fn created(&mut self, result: anyhow::Result<SessionInfo>, had_prompt: bool) -> Action {
        match result {
            Ok(s) => {
                self.dialog = None;
                self.filter = TextField::default();
                self.filter_editing = false;
                let root = project_root(&s.cwd);
                self.roots.insert(s.cwd.clone(), root.clone());
                self.project = Some(root);
                self.selected = Some(s.id.clone());
                if self.sessions.iter().all(|x| x.id != s.id) {
                    self.sessions.push(s.clone());
                }
                if s.is_terminal() {
                    self.view = View::Sessions;
                    return Action::Focus(s.id);
                }
                if !had_prompt {
                    self.view = View::Sessions;
                    return self.open(s.id);
                }
                self.show_message(format!("started {}", s.name));
                Action::None
            }
            Err(e) => {
                if let Some(Dialog::New(d)) = &mut self.dialog {
                    d.busy = false;
                    d.error = Some(format!("{e:#}"));
                } else {
                    self.show_message(format!("{e:#}")); // `t`: no dialog to show it in
                }
                Action::None
            }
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
        let ids: HashSet<&str> = self.sessions.iter().map(|s| s.id.as_str()).collect();
        self.marked.retain(|id| ids.contains(id.as_str()));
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
            let waiting = s.is_running() && !s.is_terminal() && s.status == Status::Waiting;
            if let Some(p) = out.iter_mut().find(|p| p.root == root) {
                p.waiting |= waiting;
                continue;
            }
            let name = project_name(&root);
            out.push(Project {
                root,
                name,
                waiting,
            });
        }
        out
    }

    /// Sessions in the selected project (matching the filter), in display order: agents
    /// ("needs me" first, then most recent), then terminals (oldest first; they don't take
    /// part in "needs me" sorting).
    pub fn visible(&self) -> Vec<&SessionInfo> {
        let needle = self.filter.text.trim().to_lowercase();
        let mut v: Vec<&SessionInfo> = self
            .sessions
            .iter()
            .filter(|s| self.project.as_ref() == Some(&self.root_of(s)))
            .filter(|s| needle.is_empty() || matches_filter(s, &needle))
            .collect();
        v.sort_by(|a, b| display_order(a, b));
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
        self.marked.clear(); // marks are per project: `x` never kills what isn't shown
        self.selected = self.visible().first().map(|s| s.id.clone());
        self.preview = None;
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        // `Ctrl-]` `f`: full screen for the session you were typing into, and back to typing
        // afterwards. Every other key after `Ctrl-]` (arrows included) is a plain list key.
        if std::mem::take(&mut self.just_left)
            && self.dialog.is_none()
            && key.code == KeyCode::Char('f')
        {
            if let Some(s) = self.selected_visible() {
                return Action::Zoom(s.id.clone());
            }
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return Action::Quit;
        }
        if let Some(dialog) = &mut self.dialog {
            return match dialog.on_key(key) {
                DialogResult::Stay => Action::None,
                DialogResult::Close => {
                    self.dialog = None;
                    Action::None
                }
                DialogResult::Create(spec) => Action::Create(spec),
                DialogResult::Rename(id, name) => {
                    self.dialog = None;
                    Action::Rename(id, name)
                }
                DialogResult::Kill {
                    id,
                    delete_worktree,
                } => {
                    self.dialog = None;
                    Action::Kill {
                        id,
                        delete_worktree,
                    }
                }
                DialogResult::KillMany {
                    ids,
                    delete_worktrees,
                } => {
                    self.dialog = None;
                    self.marked.clear();
                    Action::KillMany {
                        ids,
                        delete_worktrees,
                    }
                }
                DialogResult::Todo(ops) => {
                    self.dialog = None;
                    Action::Todo(ops)
                }
            };
        }
        if self.view == View::Board {
            let mut view = self.board.clone();
            let action = self.on_board_key(&mut view, key);
            self.board = view;
            return action;
        }
        if let View::CatchUp(view) = &self.view {
            let mut view = view.clone();
            return self.on_catch_up_key(&mut view, key);
        }
        if let View::Reviews(view) = &self.view {
            let mut view = view.clone();
            return self.on_reviews_key(&mut view, key);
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
        if self.filter_editing {
            match key.code {
                KeyCode::Esc => {
                    self.filter = TextField::default();
                    self.filter_editing = false;
                }
                KeyCode::Enter => self.filter_editing = false,
                KeyCode::Up => self.move_selection(-1),
                KeyCode::Down => self.move_selection(1),
                _ => {
                    self.filter.on_key(key);
                }
            }
            self.keep_selection_visible();
            return Action::None;
        }
        match key.code {
            KeyCode::Char('q') => Action::Quit,
            KeyCode::Esc if !self.marked.is_empty() => {
                self.marked.clear();
                Action::None
            }
            KeyCode::Char(' ') => {
                if let Some(id) = self.selected_visible().map(|s| s.id.clone()) {
                    if !self.marked.remove(&id) {
                        self.marked.insert(id);
                    }
                }
                Action::None
            }
            KeyCode::Char('x') if !self.marked_visible().is_empty() => {
                let marked = self.marked_visible();
                if !marked.iter().any(|s| kill_needs_confirm(s)) {
                    // Only exited terminals: nothing to lose, no confirm.
                    let ids = marked.iter().map(|s| s.id.clone()).collect();
                    self.marked.clear();
                    return Action::KillMany {
                        ids,
                        delete_worktrees: false,
                    };
                }
                let n = marked.len();
                let items = kill_items(&marked);
                self.dialog = Some(Dialog::KillMany {
                    title: format!(" Kill {n} sessions "),
                    items,
                    cursor: 0,
                    delete_worktrees: true,
                });
                Action::None
            }
            KeyCode::Char('C') => {
                let project = self.project.clone();
                let mut found: Vec<&SessionInfo> = self
                    .sessions
                    .iter()
                    .filter(|s| project.as_ref() == Some(&self.root_of(s)))
                    .filter(|s| cleanup_candidate(s))
                    .collect();
                found.sort_by(|a, b| display_order(a, b));
                let name = project.as_deref().map(project_name).unwrap_or_default();
                if found.is_empty() {
                    self.show_message(format!("nothing to clean up in {name}"));
                    return Action::None;
                }
                let items = kill_items(&found);
                self.dialog = Some(Dialog::KillMany {
                    title: format!(" Clean up {name} "),
                    items,
                    cursor: 0,
                    delete_worktrees: true,
                });
                Action::None
            }
            KeyCode::Esc if !self.filter.text.is_empty() => {
                self.filter = TextField::default();
                self.keep_selection_visible();
                Action::None
            }
            KeyCode::Char('/') => {
                self.filter_editing = true;
                Action::None
            }
            KeyCode::Char('?') => {
                self.dialog = Some(Dialog::Help {
                    enter_full_screen: self.enter_opens == EnterOpens::FullScreen,
                });
                Action::None
            }
            KeyCode::Char('n') => Action::OpenNew(false),
            KeyCode::Char('t') => Action::Create(self.terminal_spec()),
            KeyCode::Char('w') => Action::OpenNew(true),
            KeyCode::Char('r') => {
                if let Some(s) = self.selected_visible() {
                    self.dialog = Some(Dialog::Rename {
                        id: s.id.clone(),
                        field: TextField::new(&s.name),
                    });
                }
                Action::None
            }
            KeyCode::Char('x') => {
                if let Some(s) = self.selected_visible() {
                    if !kill_needs_confirm(s) {
                        // The shell has exited: nothing to lose, no confirm.
                        return Action::Kill {
                            id: s.id.clone(),
                            delete_worktree: false,
                        };
                    }
                    self.dialog = Some(Dialog::Kill {
                        id: s.id.clone(),
                        name: s.name.clone(),
                        running: s.is_running(),
                        worktree: s.worktree.as_ref().map(|w| w.branch.clone()),
                    });
                }
                Action::None
            }
            KeyCode::Char('m') => {
                self.view = View::Mcp(McpView::default());
                self.mcp_fetched = None; // fetch right away
                Action::None
            }
            KeyCode::Char('T') => {
                self.open_board();
                Action::None
            }
            KeyCode::Char('P') => self.open_reviews(),
            KeyCode::Char('S') => self.open_catch_up(false),
            KeyCode::Char('s') => self.open_catch_up(true),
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
            // Opening a session that isn't running resumes it.
            KeyCode::Enter => match self.selected_visible() {
                Some(s) => self.open(s.id.clone()),
                None => Action::None,
            },
            KeyCode::Char('i') => match self.selected_visible() {
                Some(s) => Action::Focus(s.id.clone()),
                None => Action::None,
            },
            KeyCode::Char('f') => match self.selected_visible() {
                Some(s) => Action::Attach(s.id.clone()),
                None => Action::None,
            },
            _ => Action::None,
        }
    }

    /// A mouse event while the list has the keys: the wheel over the pane scrolls the
    /// preview through the session's scrollback. `pane`: where the pane's terminal is.
    pub fn on_mouse(&mut self, m: Mouse, pane: Option<Rect>) {
        let over = pane.is_some_and(|r| r.contains(Position::new(m.col, m.row)));
        if !over || self.dialog.is_some() || self.view != View::Sessions {
            return;
        }
        if m.wheel_up() {
            self.preview_scroll += WHEEL_LINES as usize;
        } else if m.wheel_down() {
            self.preview_scroll = self.preview_scroll.saturating_sub(WHEEL_LINES as usize);
        }
    }

    /// Marked sessions in the (filtered) list, in display order.
    fn marked_visible(&self) -> Vec<&SessionInfo> {
        self.visible()
            .into_iter()
            .filter(|s| self.marked.contains(&s.id))
            .collect()
    }

    /// The selected session, if it's in the (filtered) list.
    fn selected_visible(&self) -> Option<&SessionInfo> {
        let id = self.selected.as_ref()?;
        self.visible().into_iter().find(|s| &s.id == id)
    }

    /// After the filter changed: select the first match if the selection was filtered out.
    fn keep_selection_visible(&mut self) {
        if self.selected_visible().is_none() {
            self.selected = self.visible().first().map(|s| s.id.clone());
            self.preview = None;
        }
    }

    /// `S` (the project's sessions, as listed) / `s` (the selected one): the catch-up
    /// screen, and summaries for those that need one.
    pub fn open_catch_up(&mut self, single: bool) -> Action {
        let sessions: Vec<&SessionInfo> = if single {
            self.selected_visible().into_iter().collect()
        } else {
            self.visible()
        };
        if sessions.is_empty() {
            self.show_message("no sessions to summarize here");
            return Action::None;
        }
        let ids: Vec<String> = harness_core::summary::panel_order(sessions)
            .iter()
            .map(|s| s.id.clone())
            .collect();
        let title = match (single, ids.first()) {
            (true, Some(id)) => self
                .sessions
                .iter()
                .find(|s| &s.id == id)
                .map(|s| s.name.clone())
                .unwrap_or_default(),
            _ => self
                .project
                .as_deref()
                .map(project_name)
                .unwrap_or_default(),
        };
        self.view = View::CatchUp(CatchUpView {
            title,
            single,
            ids: ids.clone(),
            selected: 0,
        });
        Action::Summarize(ids)
    }

    /// Keys on the catch-up screen.
    fn on_catch_up_key(&mut self, view: &mut CatchUpView, key: KeyEvent) -> Action {
        let last = view.ids.len().saturating_sub(1);
        let mut action = Action::None;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.view = View::Sessions;
                return Action::None;
            }
            KeyCode::Up | KeyCode::Char('k') => view.selected = view.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => view.selected = (view.selected + 1).min(last),
            KeyCode::Char('S') | KeyCode::Char('s') => action = Action::Summarize(view.ids.clone()),
            KeyCode::Enter => {
                if let Some(id) = view.selected_id().map(String::from) {
                    if self.sessions.iter().any(|s| s.id == id) {
                        self.go_to_session(&id);
                        return self.open(id);
                    }
                }
            }
            _ => {}
        }
        self.view = View::CatchUp(view.clone());
        action
    }

    /// `P`: the Reviews screen; the PR list is fetched again.
    pub fn open_reviews(&mut self) -> Action {
        let selected = self
            .reviews
            .as_ref()
            .and_then(|r| reviews_screen::fix_selection(None, None, r));
        self.view = View::Reviews(ReviewsView {
            selected,
            ..Default::default()
        });
        Action::FetchReviews(true)
    }

    /// Keys on the Reviews screen.
    fn on_reviews_key(&mut self, view: &mut ReviewsView, key: KeyEvent) -> Action {
        let default_folder = self
            .project
            .clone()
            .unwrap_or_else(|| self.start_dir.clone());
        let outcome = reviews_screen::on_key(
            view,
            self.reviews.as_ref(),
            key,
            &default_folder,
            &self.home,
        );
        self.view = View::Reviews(view.clone());
        use reviews_screen::Outcome;
        match outcome {
            Outcome::None => Action::None,
            Outcome::Back => {
                self.view = View::Sessions;
                Action::None
            }
            Outcome::Refresh => {
                self.show_message("checking GitHub for your PRs…");
                Action::FetchReviews(true)
            }
            Outcome::ReviewAll => Action::Review {
                prs: Vec::new(),
                all: true,
            },
            Outcome::Review(key) => Action::Review {
                prs: vec![key],
                all: false,
            },
            Outcome::Discuss(key) => Action::Discuss(key),
            Outcome::Open(url) => Action::OpenUrl(url),
            Outcome::Post { pr, body } => Action::PostReview { pr, body },
            Outcome::Folder { repo, folder } => Action::ReviewFolder { repo, folder },
            Outcome::Message(m) => {
                self.show_message(m);
                Action::None
            }
        }
    }

    /// The daemon's latest PR reviews, keeping the selection on the Reviews screen.
    pub fn set_reviews(&mut self, report: ReviewsReport) {
        if let View::Reviews(view) = &mut self.view {
            let sel = reviews_screen::fix_selection(
                view.selected.as_deref(),
                self.reviews.as_ref(),
                &report,
            );
            if sel != view.selected && !matches!(view.mode, reviews_screen::Mode::Folder { .. }) {
                view.mode = reviews_screen::Mode::List;
            }
            view.selected = sel;
        }
        self.reviews = Some(report);
        self.reviews_error = None;
    }

    /// The daemon refused a folder for a repo: say why under the input.
    pub fn folder_refused(&mut self, why: String) {
        if let View::Reviews(ReviewsView {
            mode: reviews_screen::Mode::Folder { error, .. },
            ..
        }) = &mut self.view
        {
            *error = Some(why);
        } else {
            self.show_message(why);
        }
    }

    /// A folder was accepted: back to the list.
    pub fn folder_accepted(&mut self) {
        if let View::Reviews(view) = &mut self.view {
            view.mode = reviews_screen::Mode::List;
        }
    }

    /// Fresh summaries from the daemon.
    pub fn set_summaries(&mut self, summaries: Vec<SessionSummary>) {
        for s in summaries {
            self.summaries.insert(s.session.clone(), s);
        }
    }

    /// `T`: the board.
    pub fn open_board(&mut self) {
        self.board.fix_selection(&self.todos, 0);
        self.view = View::Board;
    }

    /// Show session `id` in the session list (from its card).
    fn go_to_session(&mut self, id: &str) {
        let Some(s) = self.sessions.iter().find(|s| s.id == id) else {
            return;
        };
        self.project = Some(self.root_of(s));
        self.filter = TextField::default();
        self.filter_editing = false;
        self.marked.clear();
        self.selected = Some(id.to_string());
        self.preview = None;
        self.view = View::Sessions;
    }

    /// Projects a card can be tagged with: the ones with sessions, then the ones only on
    /// the board.
    fn tag_choices(&self) -> Vec<(String, PathBuf)> {
        let mut out: Vec<(String, PathBuf)> = self
            .projects()
            .into_iter()
            .map(|p| (p.name, p.root))
            .collect();
        for root in board_projects(&self.todos) {
            if !out.iter().any(|(_, r)| *r == root) {
                out.push((project_name(&root), root));
            }
        }
        out
    }

    /// Keys on the board.
    fn on_board_key(&mut self, view: &mut BoardView, key: KeyEvent) -> Action {
        let cards: Vec<Todo> = view.cards(&self.todos).into_iter().cloned().collect();
        let cur = view
            .selected
            .and_then(|id| cards.iter().position(|t| t.id == id));
        let selected = cur.map(|i| cards[i].clone());
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let col = view.column.index();
        let column_at = |i: usize| Column::ALL[i.min(Column::ALL.len() - 1)];
        // The card at `i` goes away from this column: select its neighbour.
        let select_neighbour = |view: &mut BoardView, i: usize| {
            view.selected = cards
                .get(i + 1)
                .or_else(|| i.checked_sub(1).and_then(|j| cards.get(j)))
                .map(|t| t.id);
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('T') => {
                self.view = View::Sessions;
            }
            // Move the card: H/L (or Shift-←/→) to another column, K/J (Shift-↑/↓) within.
            KeyCode::Char('H') | KeyCode::Char('L') | KeyCode::Left | KeyCode::Right
                if shift || matches!(key.code, KeyCode::Char(_)) =>
            {
                let left = matches!(key.code, KeyCode::Char('H') | KeyCode::Left);
                let to = if left {
                    col.checked_sub(1)
                } else {
                    (col + 1 < Column::ALL.len()).then_some(col + 1)
                };
                if let (Some(t), Some(to)) = (&selected, to) {
                    view.column = column_at(to);
                    return Action::Todo(vec![TodoOp::Move {
                        id: t.id,
                        column: view.column,
                        before: None,
                    }]);
                }
            }
            KeyCode::Char('K') | KeyCode::Char('J') | KeyCode::Up | KeyCode::Down
                if shift || matches!(key.code, KeyCode::Char(_)) =>
            {
                let (Some(t), Some(i)) = (&selected, cur) else {
                    return Action::None;
                };
                let up = matches!(key.code, KeyCode::Char('K') | KeyCode::Up);
                let before = if up {
                    match i.checked_sub(1) {
                        Some(j) => Some(cards[j].id),
                        None => return Action::None,
                    }
                } else if i + 1 < cards.len() {
                    cards.get(i + 2).map(|c| c.id)
                } else {
                    return Action::None;
                };
                return Action::Todo(vec![TodoOp::Move {
                    id: t.id,
                    column: view.column,
                    before,
                }]);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(i) = cur {
                    view.selected = cards.get(i.saturating_sub(1)).map(|t| t.id);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                view.selected = match cur {
                    Some(i) => cards.get((i + 1).min(cards.len() - 1)).map(|t| t.id),
                    None => cards.first().map(|t| t.id),
                };
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') => {
                let left = matches!(key.code, KeyCode::Left | KeyCode::Char('h'));
                let to = if left {
                    col.saturating_sub(1)
                } else {
                    (col + 1).min(Column::ALL.len() - 1)
                };
                if to != col {
                    view.column = column_at(to);
                    view.selected = None;
                    view.fix_selection(&self.todos, cur.unwrap_or(0));
                }
            }
            KeyCode::Char('p') | KeyCode::Char('P') => {
                let delta = if key.code == KeyCode::Char('p') {
                    1
                } else {
                    -1
                };
                view.filter = view.filter.step(&board_projects(&self.todos), delta);
                view.selected = None;
                view.fix_selection(&self.todos, 0);
            }
            KeyCode::Char('a') => {
                self.dialog = Some(Dialog::Card(Box::new(CardDialog::new(
                    None,
                    view.column,
                    "",
                    "",
                    view.filter.project(),
                    self.tag_choices(),
                ))));
            }
            KeyCode::Char('e') => {
                if let Some(t) = &selected {
                    self.dialog = Some(Dialog::Card(Box::new(CardDialog::new(
                        Some(t.id),
                        t.column,
                        &t.text,
                        &t.notes,
                        t.project.clone(),
                        self.tag_choices(),
                    ))));
                }
            }
            KeyCode::Char(' ') => {
                if let (Some(t), Some(i)) = (&selected, cur) {
                    select_neighbour(view, i);
                    return Action::Todo(vec![TodoOp::Done {
                        id: t.id,
                        done: !t.done(),
                    }]);
                }
            }
            KeyCode::Char('x') | KeyCode::Delete | KeyCode::Backspace => {
                if let (Some(t), Some(i)) = (&selected, cur) {
                    select_neighbour(view, i);
                    return Action::Todo(vec![TodoOp::Delete { id: t.id }]);
                }
            }
            KeyCode::Char('C') => {
                let ids: Vec<i64> =
                    harness_core::todo::column_cards(&self.todos, Column::Done, &view.filter)
                        .iter()
                        .map(|t| t.id)
                        .collect();
                if ids.is_empty() {
                    self.show_message("no done cards to clear");
                } else {
                    return Action::Todo(vec![TodoOp::ClearDone { ids }]);
                }
            }
            KeyCode::Enter | KeyCode::Char('w') => {
                let Some(t) = &selected else {
                    return Action::None;
                };
                if can_start(t, &self.sessions) {
                    return Action::StartTodo(t.id, key.code == KeyCode::Char('w'));
                }
                if key.code == KeyCode::Enter {
                    match linked_session(t, &self.sessions) {
                        Some(s) => {
                            let id = s.id.clone();
                            self.go_to_session(&id);
                        }
                        None => self.show_message("this card is done"),
                    }
                }
            }
            _ => {}
        }
        Action::None
    }

    /// The new-session dialog for card `id` (its title and notes as the first prompt,
    /// named after it, in its project's folder).
    pub fn open_todo_dialog(&mut self, id: i64, worktree: bool, tools: Vec<String>) {
        let Some(t) = self.todos.iter().find(|t| t.id == id).cloned() else {
            self.show_message("that card no longer exists");
            return;
        };
        let projects = self
            .projects()
            .into_iter()
            .map(|p| ProjectChoice {
                name: p.name,
                root: p.root,
            })
            .collect();
        // A card without a project starts in the current project's folder.
        let folder = t
            .project
            .clone()
            .or_else(|| self.project.clone())
            .unwrap_or_else(|| PathBuf::from(&self.home));
        self.dialog = Some(Dialog::New(Box::new(
            NewDialog::new(worktree, tools, &folder, projects, &self.home).for_todo(&t),
        )));
    }

    /// The daemon answered a board change: an added card gets selected.
    pub fn todo_changed(&mut self, op: &TodoOp, result: anyhow::Result<Option<Todo>>) {
        match result {
            Ok(Some(t)) => {
                if let Some(i) = self.todos.iter().position(|x| x.id == t.id) {
                    self.todos[i] = t.clone();
                } else {
                    self.todos.push(t.clone());
                }
                if let TodoOp::Add { .. } = op {
                    self.board.column = t.column;
                    self.board.selected = Some(t.id);
                    if !self.board.filter.matches(&t) {
                        self.board.filter = BoardFilter::All;
                    }
                }
            }
            Ok(None) => {
                if let TodoOp::ClearDone { .. } = op {
                    self.show_message("cleared the done cards");
                }
            }
            Err(e) => self.show_message(format!("{e:#}")),
        }
    }

    /// Replace the board's cards, keeping the selection on one that's shown.
    pub fn set_todos(&mut self, todos: Vec<Todo>) {
        let at = self
            .board
            .selected
            .and_then(|id| {
                self.board
                    .cards(&self.todos)
                    .iter()
                    .position(|t| t.id == id)
            })
            .unwrap_or(0);
        self.todos = todos;
        self.board.fix_selection(&self.todos, at);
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
        if let View::CatchUp(view) = &self.view {
            if let Ok(s) = api.summarize(&view.ids, false) {
                self.set_summaries(s);
            }
        }
        if matches!(self.view, View::Reviews(_))
            && self
                .reviews_fetched
                .is_none_or(|t| t.elapsed() >= REVIEWS_REFRESH)
        {
            self.reviews_fetched = Some(Instant::now());
            match api.reviews(false) {
                Ok(r) => self.set_reviews(r),
                Err(e) => self.reviews_error = Some(format!("{e:#}")),
            }
        }
        if let Ok(t) = api.todos() {
            self.set_todos(t);
        }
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
        self.refresh_preview(api);
    }

    /// Fetch the selected session's screen for the preview (not needed while typing: the
    /// pane has the live screen), and size the session to the pane.
    pub fn refresh_preview(&mut self, api: &dyn DaemonApi) {
        if self.typing() {
            self.preview = None;
            return;
        }
        let Some(s) = self.selected_session().cloned() else {
            self.preview = None;
            return;
        };
        if self.preview_scroll_of.as_deref() != Some(s.id.as_str()) {
            self.preview_scroll = 0;
            self.preview_scroll_of = Some(s.id.clone());
        }
        self.preview = api.screen(&s.id, self.preview_scroll).ok();
        let Some(p) = &self.preview else { return };
        self.preview_scroll = p.scrolled;
        // The agent lives in the pane, so it's sized to it when selected — unless a client
        // is attached to it somewhere (it would shrink under them), or Enter attaches full
        // screen anyway.
        let Some(size) = self.pane_size else { return };
        let target = Some((s.id.clone(), size));
        if self.enter_opens == EnterOpens::Pane
            && s.is_running()
            && s.attached == 0
            && (p.cols, p.rows) != size
            && self.sized_for != target
        {
            let _ = api.resize(&s.id, size.0, size.1);
            self.sized_for = target;
        }
    }
}

// ---------------------------------------------------------------------------------------
// Rendering

/// Marker of plain terminals (instead of a status dot).
const TERMINAL_MARK: &str = "❯";

/// Rows of the "kill several" dialog, all ticked.
fn kill_items(sessions: &[&SessionInfo]) -> Vec<KillItem> {
    sessions
        .iter()
        .map(|s| KillItem {
            id: s.id.clone(),
            name: s.name.clone(),
            detail: format!("{} · {}", tool_column(s), s.status_label()),
            worktree: s.worktree.is_some(),
            ticked: true,
        })
        .collect()
}

pub(crate) fn glyph(s: &SessionInfo) -> (&'static str, Style) {
    if s.is_terminal() {
        return if s.is_running() {
            (TERMINAL_MARK, Style::new().add_modifier(Modifier::BOLD))
        } else {
            (TERMINAL_MARK, Style::new().fg(Color::DarkGray))
        };
    }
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
        (SessionState::Running, _) if s.is_terminal() => {
            format_age(now.saturating_sub(s.created_at))
        }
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

/// Where everything goes on a `area`-sized screen.
#[derive(Debug, Clone, Copy)]
struct Geometry {
    x0: u16,
    y0: u16,
    x1: u16,
    /// Bottom border row.
    ybot: u16,
    /// Rows of the separators, MCP bar and key bar.
    sep1_y: u16,
    mcp_y: u16,
    sep2_y: u16,
    keys_y: u16,
    legend_y: u16,
    body_top: u16,
    inner_w: u16,
    /// Column of the list | pane divider.
    div_x: u16,
    list: Rect,
    /// The pane, header row included.
    pane: Rect,
    /// The pane's terminal: where the agent's screen is drawn.
    term: Rect,
}

fn geometry(area: Rect) -> Option<Geometry> {
    if area.width < 40 || area.height < 10 {
        return None;
    }
    // Outer box leaves the last row for the legend.
    let (x0, y0) = (area.x, area.y);
    let x1 = area.x + area.width - 1;
    let ybot = area.y + area.height - 2;
    let sep1_y = ybot - 4;
    let body_top = y0 + 1;
    let body_h = sep1_y - body_top;
    let inner_w = area.width - 2;
    let left_w = (inner_w * 2 / 5).clamp(30.min(inner_w / 2), 44);
    let div_x = x0 + 1 + left_w;
    let pane = Rect::new(div_x + 1, body_top, x1 - div_x - 1, body_h);
    // One column of margin next to the divider, one row for the header.
    let term = Rect::new(pane.x + 1, pane.y + 1, pane.width - 1, pane.height - 1);
    Some(Geometry {
        x0,
        y0,
        x1,
        ybot,
        sep1_y,
        mcp_y: ybot - 3,
        sep2_y: ybot - 2,
        keys_y: ybot - 1,
        legend_y: ybot + 1,
        body_top,
        inner_w,
        div_x,
        list: Rect::new(x0 + 1, body_top, left_w, body_h),
        pane,
        term,
    })
}

/// Where the pane's terminal is on a screen of `area` (`None`: window too small).
pub fn pane_area(area: Rect) -> Option<Rect> {
    geometry(area).map(|g| g.term)
}

/// The size (cols, rows) sessions get in the pane, on a `cols` x `rows` terminal.
pub fn pane_size(cols: u16, rows: u16) -> Option<(u16, u16)> {
    pane_area(Rect::new(0, 0, cols, rows)).map(|r| (r.width, r.height))
}

/// Where the pane's terminal is on a `cols` x `rows` terminal: (x, y, width, height),
/// 0-based.
pub fn pane_bounds(cols: u16, rows: u16) -> Option<(u16, u16, u16, u16)> {
    pane_area(Rect::new(0, 0, cols, rows)).map(|r| (r.x, r.y, r.width, r.height))
}

/// Draw the whole dashboard. `now` is the current Unix time (seconds), passed in so
/// snapshots are deterministic.
pub fn render(frame: &mut Frame, app: &App, now: u64) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    let Some(g) = geometry(area) else {
        Line::from("harness: window too small").render(area, buf);
        return;
    };
    if let View::Mcp(view) = &app.view {
        let data = mcp::ScreenData {
            report: app.mcp.as_ref(),
            error: app.mcp_error.as_deref(),
            sessions: &app.sessions,
            home: &app.home,
            now,
        };
        mcp::render(buf, area, view, &data, app.current_message());
        if let Some(d) = &app.dialog {
            d.render(buf, area);
        }
        return;
    }
    if let View::CatchUp(view) = &app.view {
        let data = catchup::ScreenData {
            sessions: &app.sessions,
            summaries: &app.summaries,
            now,
        };
        catchup::render(buf, area, view, &data, app.current_message());
        if let Some(d) = &app.dialog {
            d.render(buf, area);
        }
        return;
    }
    if let View::Reviews(view) = &app.view {
        let data = reviews_screen::ScreenData {
            report: app.reviews.as_ref(),
            error: app.reviews_error.as_deref(),
            home: &app.home,
            now,
        };
        reviews_screen::render(buf, area, view, &data, app.current_message());
        if let Some(d) = &app.dialog {
            d.render(buf, area);
        }
        return;
    }
    if app.view == View::Board {
        let data = board_screen::ScreenData {
            todos: &app.todos,
            sessions: &app.sessions,
            error: app.error.as_deref(),
        };
        board_screen::render(buf, area, &app.board, &data, app.current_message());
        if let Some(d) = &app.dialog {
            d.render(buf, area);
        }
        return;
    }
    let dim = Style::new().fg(Color::DarkGray);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let Geometry {
        x0,
        y0,
        x1,
        ybot,
        sep1_y,
        mcp_y,
        sep2_y,
        keys_y,
        legend_y,
        body_top,
        inner_w,
        div_x,
        ..
    } = g;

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
    if app.typing() {
        // Heavy, coloured lines around the pane: keys go to the agent.
        let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        for x in div_x..=x1 {
            let (top, bottom) = match x {
                x if x == div_x => ("┲", "┺"),
                x if x == x1 => ("┓", "┩"),
                _ => ("━", "━"),
            };
            buf[(x, y0)].set_symbol(top).set_style(accent);
            buf[(x, sep1_y)].set_symbol(bottom).set_style(accent);
        }
        for y in body_top..sep1_y {
            buf[(div_x, y)].set_symbol("┃").set_style(accent);
            buf[(x1, y)].set_symbol("┃").set_style(accent);
        }
    }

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
    // The tabs stop at the pane while typing (its top border is highlighted).
    let title_w = if app.typing() {
        div_x - x0 - 1
    } else {
        inner_w.saturating_sub(1)
    };
    Line::from(title).render(Rect::new(x0 + 1, y0, title_w, 1), buf);

    // Session list.
    render_sessions(buf, g.list, app, now, bold, dim);

    // The pane: preview, or the session being typed into.
    let cursor = render_pane(buf, &g, app, bold, dim);

    // MCP bar: servers the selected session's tool loads in its folder.
    let mut bar = vec![Span::styled(" MCP  ", bold)];
    let bar_w = (inner_w as usize).saturating_sub(7);
    match (&app.mcp, &app.mcp_error) {
        _ if app.error.is_some() => bar.push(Span::styled("unavailable", dim)),
        _ if app.selected_session().is_some_and(|s| s.is_terminal()) => {
            bar.push(Span::styled("— a terminal has no MCP servers", dim))
        }
        (_, Some(_)) => bar.push(Span::styled("unavailable", dim)),
        (None, None) => bar.push(Span::styled("checking…", dim)),
        (Some(r), None) => bar.extend(mcp::bar_spans(r, app.selected_session(), bar_w)),
    }
    Line::from(bar).render(Rect::new(x0 + 1, mcp_y, inner_w, 1), buf);
    let keys_area = Rect::new(x0 + 1, keys_y, inner_w, 1);
    match app.current_message() {
        _ if app.typing() => {
            let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
            let name = app
                .selected_session()
                .map(|s| s.name.as_str())
                .unwrap_or("");
            Line::from(vec![
                Span::styled(" ✎ typing into ", accent),
                Span::styled(name.to_string(), accent),
                Span::raw(" · "),
                Span::styled("Ctrl-]", bold),
                Span::raw(" back to list · "),
                Span::styled("Ctrl-] f", bold),
                Span::raw(" full screen"),
            ])
            .render(keys_area, buf);
        }
        _ if app.filter_editing => {
            let label = " / filter: ";
            let hint = "  ⏎ done  esc clear ";
            Line::styled(label, bold).render(keys_area, buf);
            let lw = label.chars().count() as u16;
            let hw = (hint.chars().count() as u16).min(keys_area.width.saturating_sub(lw + 10));
            let field_w = keys_area.width.saturating_sub(lw + hw);
            app.filter.render(
                buf,
                Rect::new(keys_area.x + lw, keys_y, field_w, 1),
                true,
                "",
            );
            Line::styled(hint, dim)
                .render(Rect::new(keys_area.x + lw + field_w, keys_y, hw, 1), buf);
        }
        Some(msg) => {
            Line::styled(format!(" {msg}"), Style::new().fg(Color::Yellow)).render(keys_area, buf)
        }
        None if !app.marked.is_empty() => {
            let n = app.marked.len();
            Line::from(vec![
                Span::styled(format!(" {n} marked "), Style::new().fg(Color::Cyan)),
                Span::raw(" "),
                Span::styled("x", bold),
                Span::raw(" kill them  "),
                Span::styled("space", bold),
                Span::raw(" mark/unmark  "),
                Span::styled("esc", bold),
                Span::raw(" clear marks"),
            ])
            .render(keys_area, buf);
        }
        None => {
            // As many as fit, most important first.
            let enter = match app.selected_session() {
                Some(s) if !s.is_running() && s.is_terminal() => "new shell",
                Some(s) if !s.is_running() => "resume",
                _ if app.enter_opens == EnterOpens::FullScreen => "attach",
                _ => "type",
            };
            let mut spans = Vec::new();
            let mut used = 0usize;
            for (k, what) in [
                ("⏎", enter),
                ("f", "full"),
                ("t", "terminal"),
                ("n", "new"),
                ("w", "worktree"),
                ("r", "rename"),
                ("x", "kill"),
                ("/", "filter"),
                ("m", "mcp"),
                ("T", "board"),
                ("S", "catch up"),
                ("q", "quit"),
            ] {
                let w = 1 + k.chars().count() + 1 + what.chars().count() + 1;
                if used + w > inner_w as usize {
                    break;
                }
                used += w;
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
    // `?` on the right of the legend (the key bar is full at 80 columns).
    let help = "? all keys ";
    let help_w = help.chars().count() as u16;
    if area.width >= 58 + help_w {
        Line::from(vec![Span::styled("?", bold), Span::styled(&help[1..], dim)]).render(
            Rect::new(x0 + area.width - help_w, legend_y, help_w, 1),
            buf,
        );
    }

    if let Some(d) = &app.dialog {
        d.render(buf, area);
    }
    if let Some(c) = cursor {
        frame.set_cursor_position(c);
    }
}

fn render_sessions(buf: &mut Buffer, area: Rect, app: &App, now: u64, bold: Style, dim: Style) {
    if area.height == 0 {
        return;
    }
    let mut header = vec![Span::styled(" SESSIONS", bold)];
    if !app.filter.text.is_empty() {
        header.push(Span::styled(
            format!("  /{}", app.filter.text),
            Style::new().fg(Color::Cyan),
        ));
    }
    Line::from(header).render(Rect::new(area.x, area.y, area.width, 1), buf);
    // How many cards on the board aren't done, on the right (`T` shows them).
    let open = app.todos.iter().filter(|t| !t.done()).count();
    if open > 0 {
        let hint = format!("T board ({open}) ");
        let w = hint.chars().count() as u16;
        if area.width > w + 20 {
            Line::from(vec![
                Span::styled("T", bold),
                Span::styled(hint[1..].to_string(), dim),
            ])
            .render(Rect::new(area.x + area.width - w, area.y, w, 1), buf);
        }
    }
    let rows = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    if let Some(err) = &app.error {
        let msg = format!(" Can't reach the harness daemon: {err}");
        render_wrapped(buf, rows, &msg, Style::new().fg(Color::Red));
        return;
    }
    let visible = app.visible();
    if visible.is_empty() && !app.filter.text.is_empty() {
        Line::styled(" No session matches the filter.", dim)
            .render(Rect::new(rows.x, rows.y, rows.width, 1), buf);
        return;
    }
    if visible.is_empty() {
        let lines = [
            Line::styled(" No sessions yet.", dim),
            Line::from(vec![
                Span::styled(" Press ", dim),
                Span::styled("n", bold),
                Span::styled(" to start one,", dim),
            ]),
            Line::from(vec![
                Span::styled(" ", dim),
                Span::styled("t", bold),
                Span::styled(" for a terminal, or run", dim),
            ]),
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
    // Agents, then a "terminals" heading (`None`) and the terminals.
    let mut lines: Vec<Option<&SessionInfo>> = Vec::new();
    for s in &visible {
        if s.is_terminal()
            && lines
                .last()
                .is_none_or(|l| l.is_some_and(|p| !p.is_terminal()))
        {
            lines.push(None);
        }
        lines.push(Some(s));
    }
    // Keep the selection on screen.
    let n = rows.height as usize;
    let sel = lines
        .iter()
        .position(|l| l.is_some_and(|s| Some(&s.id) == app.selected.as_ref()))
        .unwrap_or(0);
    let first = sel.saturating_sub(n.saturating_sub(1));
    for (i, line) in lines.iter().skip(first).take(n).enumerate() {
        let y = rows.y + i as u16;
        let Some(s) = line else {
            let label = " terminals ";
            let rule = (rows.width as usize).saturating_sub(label.chars().count() + 2);
            Line::styled(format!(" ─{label}{}", "─".repeat(rule)), dim)
                .render(Rect::new(rows.x, y, rows.width, 1), buf);
            continue;
        };
        let (g, gstyle) = glyph(s);
        let ended = !s.is_running();
        let text_style = if ended { dim } else { Style::new() };
        let mark = if app.marked.contains(&s.id) {
            Span::styled(
                "✓",
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw(" ")
        };
        let mut line = Line::from(vec![
            mark,
            Span::styled(g, gstyle),
            Span::raw(" "),
            Span::styled(fit(&s.name, name_w), text_style),
            Span::raw(" "),
            Span::styled(fit(&tool_column(s), tool_w), dim),
            Span::styled(format!("{:>age_w$} ", age_label(s, now)), text_style),
        ]);
        if Some(&s.id) == app.selected.as_ref() {
            line = line.patch_style(Style::new().add_modifier(Modifier::REVERSED));
        }
        line.render(Rect::new(rows.x, y, rows.width, 1), buf);
    }
}

/// The tool column: the agent's tool, or a terminal's shell (`zsh`).
fn tool_column(s: &SessionInfo) -> String {
    if s.is_terminal() {
        s.program()
    } else {
        s.tool.clone()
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

/// The right pane: header, then the session's screen — the live terminal you're typing
/// into, or a preview. Returns where the terminal cursor goes (only while typing).
fn render_pane(
    buf: &mut Buffer,
    g: &Geometry,
    app: &App,
    bold: Style,
    dim: Style,
) -> Option<Position> {
    let area = g.pane;
    if area.height == 0 || area.width < 2 {
        return None;
    }
    let s = app.selected_session()?;
    let mut what = vec![tool_column(s)];
    if s.is_terminal() {
        what.push(tilde(&s.cwd, &app.home));
    }
    what.extend(s.model.clone());
    if let Some(w) = &s.worktree {
        what.push(format!("⎇ {}", w.branch));
    }
    what.push(s.status_label());
    let header = Rect::new(area.x, area.y, area.width, 1);
    let scrolled = match (&app.pane, &app.preview) {
        (Some(p), _) => p.scroll(),
        (None, Some(snap)) => snap.scrolled,
        _ => 0,
    };
    // Right side: what the keys do / where in the scrollback we are.
    let mut right: Vec<Span> = Vec::new();
    if scrolled > 0 {
        right.push(Span::styled(
            format!(" ↑ {scrolled} lines up "),
            Style::new().fg(Color::Yellow),
        ));
    }
    if app.typing() {
        right.push(Span::styled(
            " ✎ TYPING ",
            Style::new()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let right_w: u16 = right.iter().map(|s| s.width() as u16).sum();
    let right_w = right_w.min(header.width);
    let left = if app.typing() {
        vec![
            Span::styled(format!(" {}", s.name), bold),
            Span::styled(format!(" ({})", what.join(" · ")), dim),
        ]
    } else {
        vec![
            Span::styled(" PREVIEW: ", bold),
            Span::styled(s.name.clone(), bold),
            Span::styled(format!(" ({})", what.join(" · ")), dim),
        ]
    };
    Line::from(left).render(
        Rect::new(header.x, header.y, header.width - right_w, 1),
        buf,
    );
    Line::from(right).render(
        Rect::new(header.x + header.width - right_w, header.y, right_w, 1),
        buf,
    );

    let term = g.term;
    if let Some(p) = &app.pane {
        draw_vt(buf, term, p.screen());
        let (row, col) = p.cursor()?;
        return (row < term.height && col < term.width)
            .then(|| Position::new(term.x + col, term.y + row));
    }
    if let Some(snap) = &app.preview {
        draw_screen(buf, term, snap);
    }
    None
}

fn vt_color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Draw a session's screen from a snapshot (see [`draw_vt`]).
pub fn draw_screen(buf: &mut Buffer, area: Rect, snap: &ScreenSnapshot) {
    let (rows, cols) = (snap.rows.max(1), snap.cols.max(1));
    let mut parser = vt100::Parser::new(
        std::num::NonZeroU16::new(rows).unwrap_or(std::num::NonZeroU16::MIN),
        std::num::NonZeroU16::new(cols).unwrap_or(std::num::NonZeroU16::MIN),
        0,
    );
    parser.process(snap.formatted.as_bytes());
    draw_vt(buf, area, parser.screen());
}

/// Draw a terminal screen into `area`, cell for cell: colours, attributes, wide
/// characters. A screen taller than `area` (sized for a bigger window) shows its bottom
/// part (the latest output and the cursor); a wider one is clipped on the right.
pub fn draw_vt(buf: &mut Buffer, area: Rect, screen: &vt100::Screen) {
    let (rows, cols) = screen.size();
    let (rows, cols) = (rows.get(), cols.get());
    let (start, end) = if rows <= area.height {
        (0, rows)
    } else {
        let last_text = screen
            .rows(0, cols)
            .enumerate()
            .filter(|(_, r)| !r.trim().is_empty())
            .map(|(i, _)| i as u16)
            .last()
            .unwrap_or(0);
        let end = last_text.max(screen.cursor_position().0.min(rows - 1)) + 1;
        (end.saturating_sub(area.height), end)
    };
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
            if width == 2 {
                // Hidden under the wide character.
                buf[(area.x + x + 1, y)].reset();
            }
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
    // Alternate screen, cleared, cursor hidden, the dashboard's input modes (mouse on).
    out.write_all(b"\x1b[?1049h\x1b[H\x1b[2J\x1b[?25l")?;
    out.write_all(DASHBOARD_MODES.as_bytes())?;
    out.flush()?;
    Ok(())
}

fn leave_tui() {
    let mut out = std::io::stdout();
    let _ = out.write_all(terminal::RESET_MODES.as_bytes());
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

fn write_out(bytes: &[u8]) {
    let mut out = std::io::stdout();
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

/// Write all of `bytes` to a non-blocking socket.
fn write_all_nb(stream: &mut UnixStream, mut bytes: &[u8]) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match stream.write(bytes) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let mut pfd = libc::pollfd {
                    fd: stream.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                unsafe { libc::poll(&mut pfd, 1, 100) };
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The live connection behind the pane while you type into a session.
struct Link {
    stream: UnixStream,
    /// Size the session was given (cols, rows).
    size: (u16, u16),
    /// The agent's input modes currently applied to the real terminal.
    modes: String,
    /// Nothing received yet: the first output is the screen replay, after which the agent
    /// is told it has focus (if it asked for focus events).
    fresh: bool,
}

/// Dashboard settings from `config.json`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Ring the terminal bell when a session starts waiting for you or finishes.
    pub bell: bool,
    pub enter: EnterOpens,
}

struct Ui<'a> {
    api: &'a dyn DaemonApi,
    opts: Options,
    app: App,
    screen: Screen,
    keys: KeyParser,
    pane_in: PaneInput,
    link: Option<Link>,
    dirty: bool,
    last_refresh: Option<Instant>,
}

/// Run the dashboard until the user quits. Agents keep running afterwards.
pub fn run(api: &dyn DaemonApi, start_dir: &Path, opts: Options) -> anyhow::Result<()> {
    let mut app = App::new(start_dir);
    app.enter_opens = opts.enter;
    let screen = Screen::enter()?;
    crate::attach::install_winch_handler();
    let mut ui = Ui {
        api,
        opts,
        app,
        screen,
        keys: KeyParser::default(),
        pane_in: PaneInput::default(),
        link: None,
        dirty: true,
        last_refresh: None,
    };
    let res = ui.run();
    ui.close_pane();
    res
}

impl Ui<'_> {
    fn term_size(&self) -> (u16, u16) {
        terminal::size()
    }

    fn pane_rect(&self) -> Option<Rect> {
        let (cols, rows) = self.term_size();
        pane_area(Rect::new(0, 0, cols, rows))
    }

    fn run(&mut self) -> anyhow::Result<()> {
        let mut last_draw: Option<Instant> = None;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if self.last_refresh.is_none_or(|t| t.elapsed() >= REFRESH) {
                let (cols, rows) = self.term_size();
                self.app.pane_size = pane_size(cols, rows);
                self.app.refresh(self.api);
                if self.app.take_bell() && self.opts.bell {
                    write_out(b"\x07");
                }
                self.last_refresh = Some(Instant::now());
                self.dirty = true;
            }
            if crate::attach::WINCH.swap(false, std::sync::atomic::Ordering::SeqCst) {
                self.dirty = true;
            }
            if self.dirty && last_draw.is_none_or(|t| t.elapsed() >= FRAME) {
                self.draw()?;
                last_draw = Some(Instant::now());
            }

            let until_refresh =
                REFRESH.saturating_sub(self.last_refresh.map(|t| t.elapsed()).unwrap_or_default());
            let wait = if self.dirty {
                until_refresh
                    .min(FRAME.saturating_sub(last_draw.map(|t| t.elapsed()).unwrap_or_default()))
            } else {
                until_refresh
            };
            let mut fds = vec![libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            }];
            if let Some(l) = &self.link {
                fds.push(libc::pollfd {
                    fd: l.stream.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            let rc = unsafe {
                libc::poll(
                    fds.as_mut_ptr(),
                    fds.len() as libc::nfds_t,
                    wait.as_millis().max(1) as libc::c_int,
                )
            };
            if rc < 0 {
                continue; // EINTR (e.g. a window resize)
            }
            if rc == 0 {
                // A sequence that never completed isn't coming.
                self.keys.clear();
                continue;
            }
            if fds.len() > 1 && fds[1].revents != 0 {
                self.read_pane();
            }
            let stdin = fds[0].revents;
            if stdin & libc::POLLIN != 0 {
                let n =
                    unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
                if n == 0 {
                    return Ok(()); // the terminal went away; agents keep running
                }
                if n < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Ok(());
                }
                let data = buf[..n as usize].to_vec();
                if self.on_input(&data)? {
                    return Ok(());
                }
                self.dirty = true;
                // `m` / `R` ask for MCP status right away; the selection may have changed.
                self.app.refresh_mcp(self.api);
                self.app.refresh_preview(self.api);
            } else if stdin & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                return Ok(());
            }
        }
    }

    fn draw(&mut self) -> anyhow::Result<()> {
        let app = &self.app;
        self.screen.term.draw(|f| render(f, app, now_secs()))?;
        self.dirty = false;
        // The pane may have changed size (window resized): the agent follows it.
        let (cols, rows) = self.term_size();
        self.app.pane_size = pane_size(cols, rows);
        if let (Some(link), Some(pane), Some(size)) =
            (&mut self.link, &mut self.app.pane, self.app.pane_size)
        {
            if link.size != size {
                link.size = size;
                pane.resize(size.1, size.0);
                let _ = self.api.resize(&pane.id, size.0, size.1);
                self.dirty = true;
            }
        }
        Ok(())
    }

    /// Bytes from the terminal. Returns true to quit.
    fn on_input(&mut self, data: &[u8]) -> anyhow::Result<bool> {
        let mut pending = data.to_vec();
        loop {
            if self.link.is_some() {
                for chunk in self.pane_in.feed(&pending) {
                    match chunk {
                        PaneChunk::Bytes(b) => {
                            if let Some(p) = &mut self.app.pane {
                                p.scroll_to_bottom(); // typing jumps back to the bottom
                            }
                            self.send_to_agent(&b);
                        }
                        PaneChunk::Mouse(m) => self.pane_mouse(m),
                        PaneChunk::Detach(rest) => {
                            self.close_pane();
                            self.app.leave_pane();
                            self.keys.push(&rest);
                        }
                    }
                }
                pending.clear();
                if self.link.is_some() {
                    return Ok(false);
                }
            } else {
                self.keys.push(&pending);
                pending.clear();
            }
            // The list has the keys.
            while let Some(ev) = self.keys.next_event() {
                let action = match ev {
                    Input::Key(k) => self.app.on_key(k),
                    Input::Mouse(m) => {
                        let pane = self.pane_rect();
                        self.app.on_mouse(m, pane);
                        Action::None
                    }
                };
                if self.perform(action)? {
                    return Ok(true);
                }
                if self.link.is_some() {
                    // Typed ahead after the key that focused the pane: for the agent.
                    pending = self.keys.take_raw();
                    break;
                }
            }
            if pending.is_empty() {
                return Ok(false);
            }
        }
    }

    /// Carry out an action (and those it leads to). Returns true to quit.
    fn perform(&mut self, mut action: Action) -> anyhow::Result<bool> {
        loop {
            action = match action {
                Action::None => return Ok(false),
                Action::Quit => return Ok(true),
                Action::OpenNew(worktree) => match self.api.tools() {
                    Ok(tools) => {
                        self.app.open_new_dialog(worktree, tools);
                        Action::None
                    }
                    Err(e) => {
                        self.app.show_message(format!("{e:#}"));
                        Action::None
                    }
                },
                Action::Create(spec) => {
                    // Show "starting…" while the daemon works (a worktree takes a moment).
                    self.draw()?;
                    let had_prompt = spec.prompt.is_some();
                    // Started at the size it'll be shown at (a terminal opens in the pane).
                    let in_pane = self.opts.enter == EnterOpens::Pane || spec.tool == TERMINAL_TOOL;
                    let (cols, rows) = match (in_pane, self.app.pane_size) {
                        (true, Some(size)) => size,
                        _ => self.term_size(),
                    };
                    let res = self.api.new_session(&spec, cols, rows);
                    self.last_refresh = None;
                    self.app.created(res, had_prompt)
                }
                Action::Rename(id, name) => {
                    if let Err(e) = self.api.rename(&id, &name) {
                        self.app.show_message(format!("{e:#}"));
                    }
                    self.last_refresh = None;
                    Action::None
                }
                Action::Kill {
                    id,
                    delete_worktree,
                } => {
                    if let Err(e) = self.api.kill(&id, delete_worktree) {
                        self.app.show_message(format!("{e:#}"));
                    }
                    self.last_refresh = None;
                    Action::None
                }
                Action::KillMany {
                    ids,
                    delete_worktrees,
                } => {
                    let names: HashMap<String, String> = self
                        .app
                        .sessions
                        .iter()
                        .map(|s| (s.id.clone(), s.name.clone()))
                        .collect();
                    let mut failed = Vec::new();
                    for id in &ids {
                        if let Err(e) = self.api.kill(id, delete_worktrees) {
                            let name = names.get(id).unwrap_or(id);
                            failed.push(format!("{name}: {e:#}"));
                        }
                    }
                    let n = ids.len();
                    let what = if n == 1 { "session" } else { "sessions" };
                    if failed.is_empty() {
                        self.app.show_message(format!("removed {n} {what}"));
                    } else {
                        self.app.show_message(failed.join("; "));
                    }
                    self.last_refresh = None;
                    Action::None
                }
                Action::StartTodo(id, worktree) => match self.api.tools() {
                    Ok(tools) => {
                        self.app.open_todo_dialog(id, worktree, tools);
                        Action::None
                    }
                    Err(e) => {
                        self.app.show_message(format!("{e:#}"));
                        Action::None
                    }
                },
                Action::Todo(ops) => {
                    for op in ops {
                        let res = self.api.todo(op.clone());
                        let failed = res.is_err();
                        self.app.todo_changed(&op, res);
                        if failed {
                            break;
                        }
                    }
                    if let Ok(t) = self.api.todos() {
                        self.app.set_todos(t);
                    }
                    Action::None
                }
                Action::Summarize(ids) => {
                    match self.api.summarize(&ids, true) {
                        Ok(s) => self.app.set_summaries(s),
                        Err(e) => self.app.show_message(format!("{e:#}")),
                    }
                    Action::None
                }
                Action::FetchReviews(refresh) => {
                    match self.api.reviews(refresh) {
                        Ok(r) => self.app.set_reviews(r),
                        Err(e) => self.app.reviews_error = Some(format!("{e:#}")),
                    }
                    Action::None
                }
                Action::Review { prs, all } => {
                    match self.api.review(&prs, all) {
                        Ok(r) => {
                            let n = if all { r.busy() } else { prs.len() };
                            self.app.set_reviews(r);
                            let what = if n == 1 { "PR" } else { "PRs" };
                            self.app.show_message(format!("reviewing {n} {what}…"));
                        }
                        Err(e) => self.app.show_message(format!("{e:#}")),
                    }
                    Action::None
                }
                Action::ReviewFolder { repo, folder } => {
                    match self.api.review_folder(&repo, &folder) {
                        Ok(r) => {
                            self.app.folder_accepted();
                            self.app.set_reviews(r);
                            self.app
                                .show_message(format!("{repo}: using {}", folder.display()));
                        }
                        Err(e) => self.app.folder_refused(format!("{e:#}")),
                    }
                    Action::None
                }
                Action::Discuss(pr) => {
                    self.draw()?;
                    let (cols, rows) = match (self.opts.enter, self.app.pane_size) {
                        (EnterOpens::Pane, Some(size)) => size,
                        _ => self.term_size(),
                    };
                    match self.api.review_discuss(&pr, cols, rows) {
                        Ok(s) => {
                            if let Ok(list) = self.api.sessions() {
                                self.app.set_sessions(list);
                            }
                            self.app.go_to_session(&s.id);
                            self.last_refresh = None;
                            self.app.open(s.id)
                        }
                        Err(e) => {
                            self.app.show_message(format!("{e:#}"));
                            Action::None
                        }
                    }
                }
                Action::PostReview { pr, body } => {
                    self.draw()?;
                    match self.api.review_post(&pr, &body) {
                        Ok(()) => {
                            self.app.show_message("posted on GitHub as a comment");
                            self.app.reviews_fetched = None;
                        }
                        Err(e) => self.app.show_message(format!("{e:#}")),
                    }
                    Action::None
                }
                Action::OpenUrl(url) => {
                    let opened = std::process::Command::new("open")
                        .arg(&url)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn();
                    if opened.is_err() {
                        self.app.show_message(url);
                    }
                    Action::None
                }
                Action::Focus(id) => {
                    self.open_pane(&id);
                    Action::None
                }
                Action::Attach(id) => {
                    self.full_screen(&id, false)?;
                    Action::None
                }
                Action::Zoom(id) => {
                    self.full_screen(&id, true)?;
                    Action::None
                }
            };
        }
    }

    /// Start typing into session `id` in the pane.
    fn open_pane(&mut self, id: &str) {
        self.close_pane();
        let Some((cols, rows)) = self.app.pane_size else {
            self.app
                .show_message("the window is too small to type into the pane");
            return;
        };
        let stream = self
            .api
            .open_pane(id, cols, rows)
            .and_then(|s| s.set_nonblocking(true).map(|_| s).map_err(Into::into));
        match stream {
            Ok(stream) => {
                self.app.selected = Some(id.to_string());
                self.app.preview = None;
                self.app.just_left = false;
                self.app.pane = Some(PaneTerm::new(id, rows, cols));
                self.pane_in = PaneInput::default();
                self.link = Some(Link {
                    stream,
                    size: (cols, rows),
                    modes: String::new(),
                    fresh: true,
                });
                self.last_refresh = None;
            }
            Err(e) => self.app.show_message(format!("{e:#}")),
        }
        self.dirty = true;
    }

    /// Stop typing into the pane (detach its stream) and give the terminal back the
    /// dashboard's own input modes.
    fn close_pane(&mut self) {
        let Some(mut link) = self.link.take() else {
            return;
        };
        if self.app.pane.as_ref().is_some_and(|p| p.focus_reporting()) {
            let _ = write_all_nb(&mut link.stream, b"\x1b[O"); // focus out
        }
        let _ = link.stream.shutdown(std::net::Shutdown::Both);
        write_out(DASHBOARD_MODES.as_bytes());
        self.dirty = true;
    }

    fn send_to_agent(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Some(link) = &mut self.link {
            if write_all_nb(&mut link.stream, bytes).is_err() {
                self.close_pane();
                self.app.pane_ended();
            }
        }
    }

    /// The agent printed something (or its stream ended).
    fn read_pane(&mut self) {
        let mut buf = vec![0u8; 64 * 1024];
        let mut budget: usize = 1024 * 1024; // then draw, and come back for the rest
        let mut ended = false;
        while budget > 0 {
            let Some(link) = &mut self.link else { return };
            match link.stream.read(&mut buf) {
                Ok(0) => {
                    ended = true;
                    break;
                }
                Ok(n) => {
                    budget = budget.saturating_sub(n);
                    let Some(pane) = &mut self.app.pane else {
                        return;
                    };
                    let fx = pane.process(&buf[..n]);
                    if !fx.to_agent.is_empty()
                        && write_all_nb(&mut link.stream, &fx.to_agent).is_err()
                    {
                        ended = true;
                        break;
                    }
                    if !fx.to_terminal.is_empty() {
                        write_out(&fx.to_terminal);
                    }
                    if fx.bell {
                        write_out(b"\x07");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => {
                    ended = true;
                    break;
                }
            }
        }
        self.dirty = true;
        if ended {
            if let Some(link) = self.link.take() {
                let _ = link.stream.shutdown(std::net::Shutdown::Both);
            }
            write_out(DASHBOARD_MODES.as_bytes());
            self.app.pane_ended();
            self.last_refresh = None;
            return;
        }
        self.sync_modes();
    }

    /// Mirror the agent's input modes onto the real terminal when they change; on the
    /// first output, tell the agent it has focus if it asked for focus events.
    fn sync_modes(&mut self) {
        let (Some(link), Some(pane)) = (&mut self.link, &self.app.pane) else {
            return;
        };
        let want = pane.terminal_modes();
        if want != link.modes {
            let mut out = DASHBOARD_MODES.to_string();
            out.push_str(&want);
            write_out(out.as_bytes());
            link.modes = want;
        }
        if std::mem::take(&mut link.fresh) && pane.focus_reporting() {
            let _ = write_all_nb(&mut link.stream, b"\x1b[I"); // focus in
        }
    }

    /// A mouse event while typing: inside the pane it goes to the agent if it asked for the
    /// mouse; otherwise the wheel scrolls the pane's scrollback.
    fn pane_mouse(&mut self, m: Mouse) {
        let Some(area) = self.pane_rect() else { return };
        if !area.contains(Position::new(m.col, m.row)) {
            return;
        }
        let (col, row) = (m.col - area.x, m.row - area.y);
        let Some(pane) = &mut self.app.pane else {
            return;
        };
        if pane.wants_mouse() {
            if let Some(bytes) = pane.encode_mouse(&m, col, row) {
                self.send_to_agent(&bytes);
            }
        } else if m.wheel_up() {
            pane.scroll_by(WHEEL_LINES);
        } else if m.wheel_down() {
            pane.scroll_by(-WHEEL_LINES);
        }
        self.dirty = true;
    }

    /// Attach full screen; afterwards come back to the list, or (`back_to_pane`) to typing
    /// into it in the pane.
    fn full_screen(&mut self, id: &str, back_to_pane: bool) -> anyhow::Result<()> {
        self.close_pane();
        self.app.just_left = false;
        let api = self.api;
        let res = self.screen.suspended(|| api.attach(id))?;
        self.keys.clear();
        self.app.sized_for = None; // it's full size now: back to the pane's size
                                   // Bells for what happened meanwhile rang in the attached session.
        self.app.reset_bell();
        self.last_refresh = None;
        self.dirty = true;
        match res {
            Err(e) => self.app.show_message(format!("{e:#}")),
            Ok(()) if back_to_pane => {
                let (cols, rows) = self.term_size();
                self.app.pane_size = pane_size(cols, rows);
                self.open_pane(id);
            }
            Ok(()) => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::mcp::{McpOrigin, McpTool};
    use harness_core::SummaryState;
    use harness_core::{McpHealth, McpScope, McpServerInfo, SessionKind};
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
            model: None,
            args: vec![],
            auto_title: false,
            worktree: None,
            kind: SessionKind::Agent,
            finished_turn: false,
            chat: false,
        }
    }

    /// A terminal opened `ago` seconds before `NOW`.
    fn terminal(id: &str, name: &str, cwd: &str, ago: u64) -> SessionInfo {
        let mut s = session(id, name, cwd, Status::Idle, ago);
        s.kind = SessionKind::Terminal;
        s.tool = TERMINAL_TOOL.into();
        s.command = vec!["/bin/zsh".into(), "-l".into()];
        s.created_at = NOW - ago;
        s
    }

    /// The sample sessions plus three terminals in "hevy" (one whose shell exited).
    fn terminals_app() -> App {
        let mut app = sample_app();
        let mut sessions = app.sessions.clone();
        sessions.push(terminal("t22", "dev-server", "/nonexistent/hevy", 3600));
        sessions.push(terminal("t1", "hevy", "/nonexistent/hevy", 300));
        let mut ended = terminal("t333", "scratch", "/nonexistent/hevy", 60);
        ended.state = SessionState::Exited { code: Some(0) };
        sessions.push(ended);
        app.set_sessions(sessions);
        app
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
            scrolled: 0,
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
    fn keys_move_selection_and_attach_or_resume() {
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
        // Enter (or i) types into it in the pane; f attaches full screen.
        assert!(
            matches!(app.on_key(KeyEvent::from(KeyCode::Enter)), Action::Focus(id) if id == "a1")
        );
        assert!(matches!(app.on_key(key('i')), Action::Focus(id) if id == "a1"));
        assert!(matches!(app.on_key(key('f')), Action::Attach(id) if id == "a1"));
        // `"enter": "full-screen"` in config.json.
        app.enter_opens = EnterOpens::FullScreen;
        assert!(
            matches!(app.on_key(KeyEvent::from(KeyCode::Enter)), Action::Attach(id) if id == "a1")
        );
        assert!(matches!(app.on_key(key('i')), Action::Focus(id) if id == "a1"));
        app.enter_opens = EnterOpens::Pane;
        for _ in 0..10 {
            app.on_key(KeyEvent::from(KeyCode::Down));
        }
        assert_eq!(app.selected.as_deref(), Some("e1"));
        // An ended session is resumed by opening it.
        assert!(
            matches!(app.on_key(KeyEvent::from(KeyCode::Enter)), Action::Focus(id) if id == "e1")
        );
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
            _ => panic!("left the MCP screen"),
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

    fn key(c: char) -> KeyEvent {
        KeyEvent::from(KeyCode::Char(c))
    }

    fn type_str(app: &mut App, s: &str) {
        for c in s.chars() {
            app.on_key(key(c));
        }
    }

    #[test]
    fn new_session_dialog() {
        let mut app = sample_app();
        assert!(matches!(app.on_key(key('n')), Action::OpenNew(false)));
        app.open_new_dialog(
            false,
            vec!["claude".into(), "codex".into(), "gemini".into()],
        );
        app.on_key(KeyEvent::from(KeyCode::Right)); // codex
        app.on_key(KeyEvent::from(KeyCode::Tab));
        type_str(&mut app, "login");
        app.on_key(KeyEvent::from(KeyCode::Tab));
        type_str(&mut app, "gpt-5.5");
        app.on_key(KeyEvent::from(KeyCode::Tab));
        type_str(&mut app, "fix the login bug");
        insta::assert_snapshot!(draw(&app, 80, 22));
        let spec = match app.on_key(KeyEvent::from(KeyCode::Enter)) {
            Action::Create(spec) => spec,
            _ => panic!("expected Create"),
        };
        assert_eq!(spec.tool, "codex");
        assert_eq!(spec.name.as_deref(), Some("login"));
        assert_eq!(spec.cwd, PathBuf::from("/nonexistent/hevy"));
        // The daemon refuses: the dialog stays open with the error.
        app.created(Err(anyhow::anyhow!("codex is not installed")), true);
        insta::assert_snapshot!("new_session_dialog_error", draw(&app, 80, 22));
        app.on_key(KeyEvent::from(KeyCode::Enter));
        // It worked, with a prompt: stay on the dashboard, new session selected.
        let mut s = session(
            "n1",
            "fix the login bug",
            "/nonexistent/hevy",
            Status::Idle,
            0,
        );
        s.tool = "codex".into();
        assert!(matches!(app.created(Ok(s.clone()), true), Action::None));
        assert!(app.dialog.is_none());
        assert_eq!(app.selected.as_deref(), Some("n1"));
        // Without a prompt you type into it right away.
        app.open_new_dialog(false, vec!["claude".into()]);
        app.on_key(KeyEvent::from(KeyCode::Enter));
        s.id = "n2".into();
        assert!(matches!(app.created(Ok(s), false), Action::Focus(id) if id == "n2"));
        // Esc cancels.
        app.open_new_dialog(false, vec!["claude".into()]);
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn worktree_dialog() {
        let mut app = sample_app();
        assert!(matches!(app.on_key(key('w')), Action::OpenNew(true)));
        app.open_new_dialog(true, vec!["claude".into(), "codex".into()]);
        for _ in 0..4 {
            app.on_key(KeyEvent::from(KeyCode::Tab));
        }
        // Project: the other project fills in its folder.
        app.on_key(KeyEvent::from(KeyCode::Right));
        app.on_key(KeyEvent::from(KeyCode::Tab));
        app.on_key(KeyEvent::from(KeyCode::Tab));
        type_str(&mut app, "feature/login");
        insta::assert_snapshot!(draw(&app, 80, 22));
        match app.on_key(KeyEvent::from(KeyCode::Enter)) {
            Action::Create(spec) => {
                assert!(spec.worktree);
                assert_eq!(spec.cwd, PathBuf::from("/nonexistent/side-proj"));
                assert_eq!(spec.name, None);
                assert_eq!(spec.branch.as_deref(), Some("feature/login"));
                assert_eq!(spec.prompt, None);
            }
            _ => panic!("expected Create"),
        }
    }

    #[test]
    fn rename_dialog() {
        let mut app = sample_app();
        app.on_key(key('r'));
        insta::assert_snapshot!(draw(&app, 80, 20));
        app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        // Empty names aren't accepted.
        assert!(matches!(
            app.on_key(KeyEvent::from(KeyCode::Enter)),
            Action::None
        ));
        type_str(&mut app, "db migration");
        assert!(
            matches!(app.on_key(KeyEvent::from(KeyCode::Enter)), Action::Rename(id, n) if id == "d4444" && n == "db migration")
        );
        assert!(app.dialog.is_none());
    }

    #[test]
    fn mark_several_and_kill_them_with_one_confirm() {
        let mut app = sample_app();
        // Order: migrate-db, refactor-api, fix-login, docs-pass, old-run.
        app.on_key(key(' '));
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.on_key(key(' '));
        let mut sessions = app.sessions.clone();
        sessions[0].worktree = Some(harness_core::WorktreeInfo {
            repo: "/nonexistent/hevy".into(),
            branch: "harness/a1".into(),
        });
        app.set_sessions(sessions);
        insta::assert_snapshot!("marked", draw(&app, 80, 20));
        // Esc clears the marks; mark again.
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert!(app.marked.is_empty());
        app.on_key(key(' '));
        app.on_key(KeyEvent::from(KeyCode::Up));
        app.on_key(KeyEvent::from(KeyCode::Up));
        app.on_key(key(' '));
        app.on_key(key('x'));
        insta::assert_snapshot!("kill_marked_dialog", draw(&app, 80, 20));
        // Untick the first, keep worktrees.
        app.on_key(key(' '));
        app.on_key(key('w'));
        match app.on_key(KeyEvent::from(KeyCode::Enter)) {
            Action::KillMany {
                ids,
                delete_worktrees,
            } => {
                assert_eq!(ids, ["a1"]);
                assert!(!delete_worktrees);
            }
            _ => panic!("expected KillMany"),
        }
        assert!(app.marked.is_empty());
        // Switching project drops the marks: x never kills what isn't shown.
        app.on_key(key(' '));
        app.on_key(KeyEvent::from(KeyCode::Right));
        assert!(app.marked.is_empty());
    }

    #[test]
    fn exited_terminals_marked_go_without_a_confirm() {
        let mut app = terminals_app();
        let mut sessions = app.sessions.clone();
        for s in &mut sessions {
            if s.is_terminal() {
                s.state = SessionState::Exited { code: Some(0) };
            }
        }
        app.set_sessions(sessions);
        let terms: Vec<String> = app
            .visible()
            .iter()
            .filter(|s| s.is_terminal())
            .map(|s| s.id.clone())
            .collect();
        app.marked = terms.iter().cloned().collect();
        match app.on_key(key('x')) {
            Action::KillMany { ids, .. } => assert_eq!(ids, terms),
            _ => panic!("expected KillMany without a confirm"),
        }
    }

    #[test]
    fn clean_up_proposes_ended_and_idle_sessions() {
        let mut app = sample_app();
        app.on_key(key('C'));
        insta::assert_snapshot!("clean_up_dialog", draw(&app, 80, 20));
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.on_key(key(' ')); // keep old-run
        match app.on_key(key('y')) {
            Action::KillMany { ids, .. } => assert_eq!(ids, ["c333"]),
            _ => panic!("expected KillMany"),
        }
        // Nothing to clean up in side-proj (one running session).
        app.on_key(KeyEvent::from(KeyCode::Right));
        app.on_key(key('C'));
        assert!(app.dialog.is_none());
        assert!(draw(&app, 80, 20).contains("nothing to clean up in side-proj"));
        // Esc cancels.
        app.on_key(KeyEvent::from(KeyCode::Left));
        app.on_key(key('C'));
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn kill_dialog() {
        let mut app = sample_app();
        let mut sessions = app.sessions.clone();
        sessions[3].worktree = Some(harness_core::WorktreeInfo {
            repo: "/nonexistent/hevy".into(),
            branch: "harness/d4444".into(),
        });
        app.set_sessions(sessions);
        app.on_key(key('x'));
        insta::assert_snapshot!(draw(&app, 80, 20));
        assert!(matches!(app.on_key(key('n')), Action::None));
        assert!(app.dialog.is_none());
        app.on_key(key('x'));
        assert!(matches!(
            app.on_key(key('d')),
            Action::Kill { id, delete_worktree: true } if id == "d4444"
        ));
        // An ended session is only taken off the list.
        for _ in 0..10 {
            app.on_key(KeyEvent::from(KeyCode::Down));
        }
        app.on_key(key('x'));
        assert!(draw(&app, 80, 20).contains("Remove old-run from the list?"));
        assert!(matches!(
            app.on_key(key('y')),
            Action::Kill { id, delete_worktree: false } if id == "e1"
        ));
    }

    #[test]
    fn filter_sessions() {
        let mut app = sample_app();
        app.on_key(key('/'));
        type_str(&mut app, "LOG");
        // Matches are case-insensitive; the selection moves to a match.
        let names: Vec<_> = app.visible().iter().map(|s| s.name.clone()).collect();
        assert_eq!(names, ["fix-login"]);
        assert_eq!(app.selected.as_deref(), Some("a1"));
        insta::assert_snapshot!(draw(&app, 80, 16));
        // Enter keeps the filter; keys work on the filtered list again.
        app.on_key(KeyEvent::from(KeyCode::Enter));
        assert!(!app.filter_editing);
        assert!(draw(&app, 80, 16).contains("SESSIONS  /LOG"));
        assert!(
            matches!(app.on_key(KeyEvent::from(KeyCode::Enter)), Action::Focus(id) if id == "a1")
        );
        // Esc clears it.
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.visible().len(), 5);
        // No match.
        app.on_key(key('/'));
        type_str(&mut app, "zzz");
        assert!(app.visible().is_empty());
        assert!(draw(&app, 80, 16).contains("No session matches"));
        assert!(matches!(
            app.on_key(KeyEvent::from(KeyCode::Esc)),
            Action::None
        ));
        assert_eq!(app.visible().len(), 5);
    }

    #[test]
    fn help_screen() {
        let mut app = sample_app();
        app.on_key(key('?'));
        insta::assert_snapshot!(draw(&app, 80, 20));
        app.on_key(key('x'));
        assert!(app.dialog.is_none(), "any key closes help");
    }

    #[test]
    fn bell_when_a_session_starts_waiting_or_finishes() {
        let mut app = sample_app();
        assert!(!app.take_bell(), "no bell when the dashboard opens");
        assert!(!app.take_bell());
        let mut sessions = app.sessions.clone();
        sessions[0].status = Status::Done; // fix-login was running
        app.set_sessions(sessions.clone());
        assert!(app.take_bell());
        assert!(!app.take_bell(), "only once");
        sessions[0].status = Status::Idle;
        app.set_sessions(sessions.clone());
        assert!(!app.take_bell());
        // A new session that starts out waiting rings too only if it was seen before.
        let mut fresh = session("z9", "fresh", "/nonexistent/hevy", Status::Waiting, 0);
        fresh.created_at = NOW;
        sessions.push(fresh);
        app.set_sessions(sessions);
        assert!(!app.take_bell());
    }

    #[test]
    fn preview_header_shows_model_and_worktree() {
        let mut app = sample_app();
        let mut sessions = app.sessions.clone();
        sessions[3].model = Some("opus".into());
        sessions[3].worktree = Some(harness_core::WorktreeInfo {
            repo: "/nonexistent/hevy".into(),
            branch: "harness/d4444".into(),
        });
        app.set_sessions(sessions);
        let text = draw(&app, 120, 16);
        assert!(
            text.contains("PREVIEW: migrate-db (claude · opus · ⎇ harness/d4444 · waiting)"),
            "{text}"
        );
    }

    #[test]
    fn worktrees_share_their_repositorys_tab() {
        let dir = std::env::temp_dir().join(format!("harness-wt-{}", std::process::id()));
        let repo = dir.join("repo");
        let wt = dir.join("wt").join("feature");
        std::fs::create_dir_all(repo.join(".git").join("worktrees").join("feature")).unwrap();
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {}/.git/worktrees/feature\n", repo.display()),
        )
        .unwrap();
        assert_eq!(project_root(&wt.join("src")), repo);
        assert_eq!(project_root(&repo), repo);
        let _ = std::fs::remove_dir_all(&dir);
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

    // -----------------------------------------------------------------------------------
    // M5: the interactive pane

    /// What Claude Code's screen looks like mid-prompt: a coloured banner, wide
    /// characters, and the input box with the cursor in it.
    const CLAUDE_SCREEN: &str = "\x1b[38;5;174m✻\x1b[0m Welcome to \x1b[1mClaude Code\x1b[0m\r\n\
        \r\n\
        \x1b[32m⏺\x1b[0m Read 3 files — 認証 ok\r\n\
        \r\n\
        \x1b[2m╭──────────────────────────────────────╮\x1b[0m\r\n\
        \x1b[2m│\x1b[0m > add a test for the expired-token   \x1b[2m│\x1b[0m\r\n\
        \x1b[2m│\x1b[0m   case                               \x1b[2m│\x1b[0m\r\n\
        \x1b[2m╰──────────────────────────────────────╯\x1b[0m\r\n\
        \x1b[2m  ? for shortcuts\x1b[0m\x1b[7;9H";

    const W: u16 = 90;
    const H: u16 = 20;

    /// The sample app with fix-login selected, sized for a `W` x `H` window.
    fn pane_app() -> App {
        let mut app = sample_app();
        app.selected = Some("a1".into());
        let mut sessions = app.sessions.clone();
        sessions[0].model = Some("opus".into());
        app.set_sessions(sessions);
        app.pane_size = pane_size(W, H);
        app
    }

    fn typing_app() -> App {
        let mut app = pane_app();
        let (cols, rows) = app.pane_size.unwrap();
        let mut pane = PaneTerm::new("a1", rows, cols);
        pane.process(CLAUDE_SCREEN.as_bytes());
        app.pane = Some(pane);
        app
    }

    fn draw_with_cursor(app: &App, w: u16, h: u16) -> (String, Buffer, Option<Position>) {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let frame = t.draw(|f| render(f, app, NOW)).unwrap();
        let buf = frame.buffer.clone();
        let cursor = t.get_cursor_position().ok();
        let visible = t.backend().cursor_visible();
        (t.backend().to_string(), buf, cursor.filter(|_| visible))
    }

    #[test]
    fn pane_size_follows_the_window() {
        // 90 x 20: the list takes 2/5 of the inner width, the pane the rest minus a
        // margin column; rows minus borders, MCP bar, key bar, legend and the header.
        assert_eq!(pane_size(90, 20), Some((51, 12)));
        assert_eq!(pane_size(200, 50), Some((152, 42)));
        assert_eq!(pane_size(80, 24), Some((45, 16)));
        assert_eq!(pane_size(39, 24), None);
    }

    #[test]
    fn pane_focused() {
        let app = typing_app();
        let (text, buf, cursor) = draw_with_cursor(&app, W, H);
        insta::assert_snapshot!(text);
        // The cursor is where the agent left it, inside its input box: row 6, col 8 of
        // the pane's terminal, which starts below the header, one column right of the
        // divider.
        let term = pane_area(Rect::new(0, 0, W, H)).unwrap();
        assert_eq!(cursor, Some(Position::new(term.x + 8, term.y + 6)));
        // Colours and attributes are the agent's.
        let at = |x: u16, y: u16| &buf[(term.x + x, term.y + y)];
        assert_eq!(at(0, 0).symbol(), "✻");
        assert_eq!(at(0, 0).fg, Color::Indexed(174));
        assert_eq!(at(13, 0).symbol(), "C");
        assert!(at(13, 0).modifier.contains(Modifier::BOLD));
        assert_eq!(at(0, 2).fg, Color::Indexed(2));
        assert!(at(0, 4).modifier.contains(Modifier::DIM));
        // Wide characters take two cells.
        let row: Vec<&str> = (0..30).map(|x| at(x, 2).symbol()).collect();
        let i = row.iter().position(|s| *s == "認").unwrap();
        assert_eq!(row[i + 2], "証");
        // The pane is clearly marked: heavy coloured border, label, footer.
        let g = geometry(Rect::new(0, 0, W, H)).unwrap();
        assert_eq!(buf[(g.div_x, g.body_top)].symbol(), "┃");
        assert_eq!(buf[(g.div_x, g.body_top)].fg, ACCENT);
        assert!(text.contains("✎ TYPING"));
        assert!(text.contains("typing into fix-login"));
    }

    #[test]
    fn pane_unfocused() {
        let mut app = pane_app();
        let (cols, rows) = app.pane_size.unwrap();
        app.preview = Some(snapshot_of(rows, cols, CLAUDE_SCREEN));
        let (text, buf, cursor) = draw_with_cursor(&app, W, H);
        insta::assert_snapshot!(text);
        assert_eq!(cursor, None, "no cursor: keys go to the list");
        let g = geometry(Rect::new(0, 0, W, H)).unwrap();
        assert_eq!(buf[(g.div_x, g.body_top)].symbol(), "│");
        assert!(!text.contains("TYPING"));
        // Same screen, same place as when typing.
        let typing = draw_with_cursor(&typing_app(), W, H).1;
        for y in g.term.y..g.term.bottom() {
            for x in g.term.x..g.term.right() {
                assert_eq!(buf[(x, y)].symbol(), typing[(x, y)].symbol(), "({x},{y})");
            }
        }
    }

    #[test]
    fn pane_after_leaving_it() {
        let mut app = typing_app();
        app.leave_pane();
        assert!(!app.typing());
        let (cols, rows) = app.pane_size.unwrap();
        app.preview = Some(snapshot_of(rows, cols, CLAUDE_SCREEN));
        insta::assert_snapshot!(draw(&app, W, H));
    }

    #[test]
    fn pane_scrolled_up() {
        let mut app = pane_app();
        let (cols, rows) = app.pane_size.unwrap();
        let mut pane = PaneTerm::new("a1", rows, cols);
        for i in 1..=40 {
            pane.process(format!("output line {i}\r\n").as_bytes());
        }
        pane.process(b"> ");
        pane.scroll_by(5);
        app.pane = Some(pane);
        let (text, _, cursor) = draw_with_cursor(&app, W, H);
        insta::assert_snapshot!(text);
        assert_eq!(cursor, None, "no cursor while looking at the scrollback");
    }

    #[test]
    fn arrows_after_ctrl_bracket_only_move_the_selection() {
        let mut app = typing_app();
        let order: Vec<_> = app.visible().iter().map(|s| s.id.clone()).collect();
        assert_eq!(order, ["d4444", "b22", "a1", "c333", "e1"]);
        // Ctrl-] then ↓ / ↑, however quickly: the selection moves, nothing gets focus.
        app.leave_pane();
        assert!(matches!(
            app.on_key(KeyEvent::from(KeyCode::Down)),
            Action::None
        ));
        assert_eq!(app.selected.as_deref(), Some("c333"));
        app.leave_pane();
        assert!(matches!(
            app.on_key(KeyEvent::from(KeyCode::Up)),
            Action::None
        ));
        assert!(matches!(
            app.on_key(KeyEvent::from(KeyCode::Up)),
            Action::None
        ));
        assert_eq!(app.selected.as_deref(), Some("b22"));
        assert!(!app.typing());
        // Enter is what types into it.
        assert!(
            matches!(app.on_key(KeyEvent::from(KeyCode::Enter)), Action::Focus(id) if id == "b22")
        );
    }

    #[test]
    fn ctrl_bracket_f_zooms_and_comes_back_to_typing() {
        let mut app = typing_app();
        // Ctrl-] f: full screen, coming back to typing afterwards.
        app.leave_pane();
        assert!(matches!(app.on_key(key('f')), Action::Zoom(id) if id == "a1"));
        // f after anything else: full screen, coming back to the list.
        app.leave_pane();
        app.on_key(key('j'));
        app.on_key(key('k'));
        assert!(matches!(app.on_key(key('f')), Action::Attach(id) if id == "a1"));
        // Other dashboard keys work as usual right after Ctrl-].
        app.leave_pane();
        app.on_key(key('r'));
        assert!(matches!(app.dialog, Some(Dialog::Rename { .. })));
    }

    #[test]
    fn no_bell_for_the_session_being_typed_into() {
        let mut app = typing_app();
        assert!(!app.take_bell());
        let mut sessions = app.sessions.clone();
        sessions[0].status = Status::Waiting; // a1, being typed into
        app.set_sessions(sessions.clone());
        assert!(!app.take_bell());
        sessions[2].status = Status::Done; // c333
        app.set_sessions(sessions);
        assert!(app.take_bell());
    }

    #[test]
    fn wheel_over_the_preview_scrolls_it() {
        let mut app = pane_app();
        let term = pane_area(Rect::new(0, 0, W, H));
        let wheel = |code, col, row| Mouse {
            code,
            col,
            row,
            press: true,
        };
        let t = term.unwrap();
        app.on_mouse(wheel(64, t.x + 3, t.y + 2), term);
        app.on_mouse(wheel(64, t.x + 3, t.y + 2), term);
        assert_eq!(app.preview_scroll, 6);
        app.on_mouse(wheel(65, t.x, t.y), term);
        assert_eq!(app.preview_scroll, 3);
        // Not over the pane: nothing.
        app.on_mouse(wheel(64, 2, 3), term);
        assert_eq!(app.preview_scroll, 3);
    }

    /// Records what the dashboard asks the daemon for.
    struct FakeApi {
        sessions: Vec<SessionInfo>,
        /// Size of every session's screen.
        size: std::cell::Cell<(u16, u16)>,
        resized: std::cell::RefCell<Vec<(String, u16, u16)>>,
    }

    impl DaemonApi for FakeApi {
        fn sessions(&self) -> anyhow::Result<Vec<SessionInfo>> {
            Ok(self.sessions.clone())
        }
        fn screen(&self, _: &str, _: usize) -> anyhow::Result<ScreenSnapshot> {
            let (cols, rows) = self.size.get();
            Ok(snapshot_of(rows, cols, "> "))
        }
        fn attach(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        fn open_pane(&self, _: &str, _: u16, _: u16) -> anyhow::Result<UnixStream> {
            anyhow::bail!("not in unit tests")
        }
        fn resize(&self, id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
            self.resized.borrow_mut().push((id.into(), cols, rows));
            Ok(())
        }
        fn mcp(&self, _: &[PathBuf], _: bool) -> anyhow::Result<McpReport> {
            Ok(McpReport::default())
        }
        fn tools(&self) -> anyhow::Result<Vec<String>> {
            Ok(vec![])
        }
        fn new_session(&self, _: &NewSessionSpec, _: u16, _: u16) -> anyhow::Result<SessionInfo> {
            anyhow::bail!("not in unit tests")
        }
        fn rename(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        fn kill(&self, _: &str, _: bool) -> anyhow::Result<()> {
            Ok(())
        }
        fn todos(&self) -> anyhow::Result<Vec<Todo>> {
            Ok(vec![])
        }
        fn todo(&self, _: TodoOp) -> anyhow::Result<Option<Todo>> {
            Ok(None)
        }
        fn summarize(&self, _: &[String], _: bool) -> anyhow::Result<Vec<SessionSummary>> {
            Ok(vec![])
        }
    }

    #[test]
    fn selected_session_is_sized_to_the_pane_once() {
        let mut app = pane_app();
        let api = FakeApi {
            sessions: app.sessions.clone(),
            size: std::cell::Cell::new((150, 40)),
            resized: Default::default(),
        };
        let (cols, rows) = app.pane_size.unwrap();
        app.refresh(&api);
        assert_eq!(*api.resized.borrow(), [("a1".to_string(), cols, rows)]);
        // Something else (another dashboard, a bigger window) resizes it back: we don't
        // fight over it.
        app.refresh(&api);
        app.refresh(&api);
        assert_eq!(api.resized.borrow().len(), 1);
        // Another session selected, or a different pane size: sized again.
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.refresh(&api);
        assert_eq!(api.resized.borrow()[1], ("c333".to_string(), cols, rows));
        app.pane_size = Some((60, 20));
        app.refresh(&api);
        assert_eq!(api.resized.borrow()[2], ("c333".to_string(), 60, 20));
        // Already the right size: nothing to do.
        api.size.set((60, 20));
        app.on_key(KeyEvent::from(KeyCode::Up));
        app.refresh(&api);
        assert_eq!(api.resized.borrow().len(), 3);
        // Attached somewhere else, or Enter attaches full screen: left alone.
        api.size.set((150, 40));
        let mut sessions = api.sessions.clone();
        sessions[0].attached = 1;
        app.set_sessions(sessions);
        app.refresh_preview(&api);
        app.enter_opens = EnterOpens::FullScreen;
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.refresh_preview(&api);
        assert_eq!(api.resized.borrow().len(), 3);
    }

    #[test]
    fn list_with_terminals() {
        let mut app = terminals_app();
        // Agents first ("needs me" sorting), then terminals, oldest first.
        let order: Vec<&str> = app.visible().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            order,
            ["d4444", "b22", "a1", "c333", "e1", "t22", "t1", "t333"]
        );
        assert_eq!(app.selected.as_deref(), Some("d4444"));
        // Arrows step over the heading, from the last agent to the first terminal.
        app.selected = Some("e1".into());
        app.on_key(KeyEvent::from(KeyCode::Down));
        assert_eq!(app.selected.as_deref(), Some("t22"));
        app.on_key(KeyEvent::from(KeyCode::Up));
        assert_eq!(app.selected.as_deref(), Some("e1"));
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.on_key(KeyEvent::from(KeyCode::Down));
        assert_eq!(app.selected.as_deref(), Some("t1"));
        app.preview = Some(snapshot_of(
            12,
            60,
            "$ git status\r\nOn branch main\r\nnothing to commit\r\n$ ",
        ));
        let text = draw(&app, 80, 20);
        insta::assert_snapshot!(text);
        assert!(text.contains("─ terminals ─"));
        assert!(text.contains("❯ hevy"));
        assert!(text.contains("PREVIEW: hevy (zsh · /nonexistent/hevy · "));
        // No MCP bar for a terminal; `t` is on the key bar.
        assert!(text.contains("a terminal has no MCP servers"));
        assert!(!text.contains("github"));
        assert!(text.contains("t terminal"));
        // The filter finds terminals by shell name.
        app.on_key(key('/'));
        type_str(&mut app, "zsh");
        let found: Vec<&str> = app.visible().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(found, ["t22", "t1", "t333"]);
    }

    #[test]
    fn terminals_never_ring_or_need_me() {
        let mut app = terminals_app();
        assert!(!app.take_bell());
        let mut sessions = app.sessions.clone();
        for s in sessions.iter_mut().filter(|s| s.is_terminal()) {
            s.status = Status::Waiting;
            s.status_since = NOW;
        }
        app.set_sessions(sessions);
        assert!(!app.take_bell());
        assert!(
            !app.projects()[0].waiting
                || app
                    .sessions
                    .iter()
                    .any(|s| { !s.is_terminal() && s.status == Status::Waiting })
        );
        assert_eq!(app.visible()[5].id, "t22", "still listed below the agents");
    }

    #[test]
    fn terminal_keys() {
        let mut app = terminals_app();
        // `t`: a terminal in the selected project.
        match app.on_key(key('t')) {
            Action::Create(spec) => {
                assert_eq!(spec.tool, TERMINAL_TOOL);
                assert_eq!(spec.cwd, Path::new("/nonexistent/hevy"));
                assert_eq!((spec.model, spec.prompt), (None, None));
            }
            _ => panic!("t should start a terminal"),
        }
        // Once started, it's typed into in the pane straight away, whatever `enter` says.
        app.enter_opens = EnterOpens::FullScreen;
        let new = terminal("t4", "hevy", "/nonexistent/hevy", 0);
        assert!(matches!(app.created(Ok(new), false), Action::Focus(id) if id == "t4"));
        assert_eq!(app.selected.as_deref(), Some("t4"));
        // Failing to start says why on the key bar.
        assert!(matches!(
            app.created(Err(anyhow::anyhow!("no such shell")), false),
            Action::None
        ));
        assert!(draw(&app, 80, 20).contains("no such shell"));
        // `x` on a terminal whose shell exited removes it without asking...
        app.selected = Some("t333".into());
        assert!(matches!(
            app.on_key(key('x')),
            Action::Kill { id, delete_worktree: false } if id == "t333"
        ));
        assert!(app.dialog.is_none());
        // ...a live one asks first.
        app.selected = Some("t1".into());
        assert!(matches!(app.on_key(key('x')), Action::None));
        assert!(matches!(app.dialog, Some(Dialog::Kill { .. })));
        app.on_key(key('n'));
        // Enter on an ended terminal starts a new shell in it.
        app.selected = Some("t333".into());
        app.enter_opens = EnterOpens::Pane;
        app.message = None; // the error above would cover the key bar for a while
        assert!(draw(&app, 80, 20).contains("⏎ new shell"));
        assert!(
            matches!(app.on_key(KeyEvent::from(KeyCode::Enter)), Action::Focus(id) if id == "t333")
        );
        // The shell exiting while you type into it says so.
        app.pane = Some(PaneTerm::new("t1", 10, 40));
        app.pane_ended();
        assert!(draw(&app, 80, 20).contains("hevy: the shell exited (x removes it)"));
    }

    #[test]
    fn terminal_focused() {
        let mut app = terminals_app();
        app.selected = Some("t1".into());
        app.pane_size = pane_size(W, H);
        let (cols, rows) = app.pane_size.unwrap();
        let mut pane = PaneTerm::new("t1", rows, cols);
        pane.process(
            b"$ npm test\r\n \x1b[42;30m PASS \x1b[0m src/auth/login.test.ts\r\n\
              Tests: \x1b[32m42 passed\x1b[0m\r\n$ ",
        );
        app.pane = Some(pane);
        let (text, buf, cursor) = draw_with_cursor(&app, W, H);
        insta::assert_snapshot!(text);
        let term = pane_area(Rect::new(0, 0, W, H)).unwrap();
        assert_eq!(cursor, Some(Position::new(term.x + 2, term.y + 3)));
        assert_eq!(buf[(term.x + 2, term.y + 1)].bg, Color::Indexed(2));
        assert!(text.contains("✎ TYPING"));
        assert!(text.contains("typing into hevy"));
        assert!(text.contains("a terminal has no MCP servers"));
    }

    fn card(
        id: i64,
        project: Option<&str>,
        text: &str,
        column: Column,
        pos: i64,
        session: Option<&str>,
    ) -> Todo {
        Todo {
            id,
            project: project.map(PathBuf::from),
            text: text.into(),
            notes: String::new(),
            column,
            position: pos,
            created_at: NOW - 1000 + id as u64,
            done_at: (column == Column::Done).then_some(NOW - 60),
            session: session.map(String::from),
            agent: None,
        }
    }

    const HEVY: Option<&str> = Some("/nonexistent/hevy");

    /// The sample sessions, and a board: two cards to do (one personal), one in progress
    /// (fix-login is running), one to review (refactor-api finished), one done, and a card
    /// for a project without sessions.
    fn board_app() -> App {
        let mut app = sample_app();
        let mut notes = card(1, HEVY, "add expired-token test", Column::Todo, 0, None);
        notes.notes = "in auth.test.ts\nuse the fake clock".into();
        app.set_todos(vec![
            notes,
            card(6, None, "buy a birthday present", Column::Todo, 1, None),
            card(
                5,
                Some("/nonexistent/new-proj"),
                "set up CI",
                Column::Todo,
                2,
                None,
            ),
            card(2, HEVY, "fix login redirect", Column::Doing, 0, Some("a1")),
            card(3, HEVY, "bump RN to 0.80", Column::Review, 0, Some("b22")),
            card(4, HEVY, "write release notes", Column::Done, 0, None),
        ]);
        app
    }

    fn down() -> KeyEvent {
        KeyEvent::from(KeyCode::Down)
    }

    fn enter() -> KeyEvent {
        KeyEvent::from(KeyCode::Enter)
    }

    #[test]
    fn board_screen() {
        let mut app = board_app();
        app.on_key(key('T'));
        app.on_key(down());
        insta::assert_snapshot!("board_screen", draw(&app, 110, 20));
        // Narrow: the columns get narrower, titles are cut.
        insta::assert_snapshot!("board_screen_narrow", draw(&app, 80, 16));
        // A card dialog.
        app.on_key(key('e'));
        insta::assert_snapshot!("board_edit_card", draw(&app, 110, 20));
    }

    #[test]
    fn board_count_on_the_session_list() {
        let app = board_app();
        let text = draw(&app, 100, 20);
        assert!(text.contains("T board (5)"), "{text}");
        // The board doesn't add project tabs.
        assert!(!text.contains("new-proj"), "{text}");
    }

    #[test]
    fn board_keys() {
        let mut app = board_app();
        app.on_key(key('T'));
        assert_eq!(app.view, View::Board);
        assert_eq!(
            (app.board.column, app.board.selected),
            (Column::Todo, Some(1))
        );
        // Enter / w on a card without an agent: the new-session dialog for it.
        assert!(matches!(app.on_key(enter()), Action::StartTodo(1, false)));
        assert!(matches!(app.on_key(key('w')), Action::StartTodo(1, true)));
        // Space: done (the selection goes on to the next card).
        app.on_key(down());
        assert!(matches!(
            app.on_key(key(' ')),
            Action::Todo(ref ops) if ops == &[TodoOp::Done { id: 6, done: true }]
        ));
        assert_eq!(app.board.selected, Some(5));
        // K/J: up and down the column; H/L (or Shift-arrows): to another column.
        assert!(matches!(
            app.on_key(key('K')),
            Action::Todo(ref ops)
                if ops == &[TodoOp::Move { id: 5, column: Column::Todo, before: Some(6) }]
        ));
        assert!(matches!(app.on_key(key('J')), Action::None)); // already last
        app.on_key(KeyEvent::from(KeyCode::Up));
        assert!(matches!(
            app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)),
            Action::Todo(ref ops)
                if ops == &[TodoOp::Move { id: 6, column: Column::Todo, before: None }]
        ));
        assert!(matches!(
            app.on_key(key('L')),
            Action::Todo(ref ops)
                if ops == &[TodoOp::Move { id: 6, column: Column::Doing, before: None }]
        ));
        assert_eq!(app.board.column, Column::Doing);
        // → / ←: other columns.
        app.on_key(KeyEvent::from(KeyCode::Right));
        assert_eq!(
            (app.board.column, app.board.selected),
            (Column::Review, Some(3))
        );
        // Enter on a card with an agent jumps to it.
        assert!(matches!(app.on_key(enter()), Action::None));
        assert_eq!(app.view, View::Sessions);
        assert_eq!(app.selected.as_deref(), Some("b22"));
        // T again: back where we were.
        app.on_key(key('T'));
        assert_eq!(
            (app.board.column, app.board.selected),
            (Column::Review, Some(3))
        );
        app.on_key(key('h'));
        assert_eq!(app.board.selected, Some(2));
        assert!(matches!(
            app.on_key(key('x')),
            Action::Todo(ref ops) if ops == &[TodoOp::Delete { id: 2 }]
        ));
        // p: only one project's cards; a new card gets that project.
        app.on_key(key('p'));
        assert_eq!(
            app.board.filter,
            BoardFilter::Project("/nonexistent/hevy".into())
        );
        app.on_key(key('a'));
        type_str(&mut app, "update the docs");
        assert!(matches!(
            app.on_key(enter()),
            Action::Todo(ref ops) if ops == &[TodoOp::Add {
                project: Some("/nonexistent/hevy".into()),
                text: "update the docs".into(),
                notes: String::new(),
                column: Column::Doing,
            }]
        ));
        // e: title, notes (several lines), project.
        app.on_key(KeyEvent::from(KeyCode::Left));
        assert_eq!(app.board.selected, Some(1));
        app.on_key(key('e'));
        type_str(&mut app, "!");
        app.on_key(KeyEvent::from(KeyCode::Tab));
        type_str(&mut app, "↵ok");
        app.on_key(KeyEvent::from(KeyCode::Tab));
        app.on_key(KeyEvent::from(KeyCode::Left)); // hevy → no project
        assert!(matches!(
            app.on_key(enter()),
            Action::Todo(ref ops) if ops == &[
                TodoOp::Edit {
                    id: 1,
                    text: "add expired-token test!".into(),
                    notes: "in auth.test.ts\nuse the fake clock\nok".into(),
                },
                TodoOp::Tag { id: 1, project: None },
            ]
        ));
        // C clears the done cards that are shown.
        assert!(matches!(
            app.on_key(key('C')),
            Action::Todo(ref ops) if ops == &[TodoOp::ClearDone { ids: vec![4] }]
        ));
        // P back to All, Esc back to the sessions.
        app.on_key(key('P'));
        assert_eq!(app.board.filter, BoardFilter::All);
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.view, View::Sessions);
    }

    #[test]
    fn killing_a_cards_agent_lets_it_start_again() {
        let mut app = board_app();
        app.on_key(key('T'));
        for _ in 0..2 {
            app.on_key(KeyEvent::from(KeyCode::Right));
        }
        assert_eq!(app.board.selected, Some(3));
        assert!(matches!(app.on_key(enter()), Action::None)); // goes to its agent
        app.on_key(key('T'));
        let rest: Vec<SessionInfo> = app
            .sessions
            .iter()
            .filter(|s| s.id != "b22")
            .cloned()
            .collect();
        app.set_sessions(rest);
        assert!(matches!(app.on_key(enter()), Action::StartTodo(3, false)));
    }

    #[test]
    fn start_todo_dialog() {
        let mut app = board_app();
        app.on_key(key('T'));
        app.open_todo_dialog(1, true, vec!["claude".into(), "codex".into()]);
        let Some(Dialog::New(d)) = &app.dialog else {
            panic!("no dialog")
        };
        let spec = d.spec().unwrap();
        assert_eq!(
            spec.prompt.as_deref(),
            Some("add expired-token test\n\nin auth.test.ts\nuse the fake clock")
        );
        assert_eq!(spec.name.as_deref(), Some("add expired-token test"));
        assert_eq!(spec.cwd, Path::new("/nonexistent/hevy"));
        assert_eq!(spec.todo, Some(1));
        assert!(spec.worktree);
        insta::assert_snapshot!(draw(&app, 90, 24));
        // A card without a project starts in the current project's folder.
        app.open_todo_dialog(6, false, vec!["claude".into()]);
        let Some(Dialog::New(d)) = &app.dialog else {
            panic!("no dialog")
        };
        assert_eq!(d.spec().unwrap().cwd, Path::new("/nonexistent/hevy"));
    }

    fn summary(id: &str, state: SummaryState, text: Option<&str>) -> SessionSummary {
        SessionSummary {
            session: id.into(),
            state,
            text: text.map(String::from),
            error: None,
            at: NOW - 60,
            outdated: false,
        }
    }

    #[test]
    fn reviews_screen() {
        let mut app = sample_app();
        assert!(matches!(app.on_key(key('P')), Action::FetchReviews(true)));
        assert!(matches!(app.view, View::Reviews(_)));
        insta::assert_snapshot!("reviews_screen_loading", draw(&app, 100, 16));
        app.set_reviews(crate::reviews::tests::sample());
        // The first PR is selected once the list arrives.
        assert!(
            matches!(&app.view, View::Reviews(v) if v.selected.as_deref() == Some("hevyapp/hevy#1423"))
        );
        insta::assert_snapshot!("reviews_screen", draw(&app, 100, 16));
        assert!(matches!(
            app.on_key(key('a')),
            Action::Review { ref prs, all: true } if prs.is_empty()
        ));
        assert!(matches!(app.on_key(key('d')), Action::Discuss(ref k) if k == "hevyapp/hevy#1423"));
        app.on_key(KeyEvent::from(KeyCode::Enter));
        insta::assert_snapshot!("reviews_detail", draw(&app, 100, 20));
        app.on_key(KeyEvent::from(KeyCode::Esc));
        app.on_key(key('p'));
        insta::assert_snapshot!("reviews_post", draw(&app, 100, 24));
        app.on_key(KeyEvent::from(KeyCode::Esc));
        // A problem with gh is shown in red, the list stays.
        let mut r = crate::reviews::tests::sample();
        r.problem =
            Some("`gh` isn't logged in to GitHub. Run `gh auth login` in a terminal.".into());
        r.prs.truncate(1);
        app.set_reviews(r);
        insta::assert_snapshot!("reviews_problem", draw(&app, 100, 12));
        // Choose a folder.
        app.on_key(key('f'));
        app.folder_refused("/x isn't a clone of hevyapp/hevy".into());
        insta::assert_snapshot!("reviews_folder", draw(&app, 100, 12));
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert!(matches!(
            app.on_key(KeyEvent::from(KeyCode::Esc)),
            Action::None
        ));
        assert_eq!(app.view, View::Sessions);
    }

    #[test]
    fn catch_up_screen() {
        let mut app = sample_app();
        // `S`: every session of the project, newest activity first.
        let ids = match app.on_key(key('S')) {
            Action::Summarize(ids) => ids,
            _ => panic!("S should summarize"),
        };
        assert_eq!(ids, ["d4444", "a1", "b22", "c333", "e1"]);
        assert!(matches!(&app.view, View::CatchUp(v) if v.title == "hevy" && !v.single));
        let mut stale = summary(
            "b22",
            SummaryState::Ready,
            Some("Asked: move the API to v2\nDid: renamed 14 routes; the tests pass\nNow: finished its turn\nNeeds you: no"),
        );
        stale.outdated = true;
        let mut failed = summary("c333", SummaryState::Failed, None);
        failed.error = Some("`claude` isn't installed, or isn't on the PATH harness uses".into());
        app.set_summaries(vec![
            summary(
                "d4444",
                SummaryState::Ready,
                Some("Asked: migrate the users table to the new schema\nDid: wrote the migration and ran it on a copy of the database, which worked\nNow: about to run it for real\nNeeds you: yes, approve running `rm -rf build` first"),
            ),
            summary("a1", SummaryState::Working, None),
            stale,
            failed,
            summary("e1", SummaryState::Ready, Some("Asked: x\nDid: y\nNow: exited\nNeeds you: no")),
        ]);
        insta::assert_snapshot!("catch_up_screen", draw(&app, 110, 30));
        // Narrow: text wraps under its label; the selection stays in view.
        app.on_key(down());
        app.on_key(down());
        insta::assert_snapshot!("catch_up_screen_narrow", draw(&app, 80, 24));
        // `S` again: redo (the daemon only redoes what changed).
        assert!(matches!(app.on_key(key('S')), Action::Summarize(ref v) if v.len() == 5));
        // Enter: off to that session (type into it).
        assert!(matches!(app.on_key(enter()), Action::Focus(ref id) if id == "b22"));
        assert_eq!(app.view, View::Sessions);
        assert_eq!(app.selected.as_deref(), Some("b22"));
        // `s`: just the selected one; Esc goes back.
        assert!(matches!(app.on_key(key('s')), Action::Summarize(ref v) if v == &["b22"]));
        assert!(matches!(&app.view, View::CatchUp(v) if v.title == "refactor-api" && v.single));
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.view, View::Sessions);
    }

    #[test]
    fn catch_up_follows_the_daemon_while_open() {
        struct Api(std::cell::RefCell<Vec<(Vec<String>, bool)>>);
        impl DaemonApi for Api {
            fn sessions(&self) -> anyhow::Result<Vec<SessionInfo>> {
                Ok(vec![session(
                    "a1",
                    "x",
                    "/nonexistent/hevy",
                    Status::Idle,
                    5,
                )])
            }
            fn screen(&self, _: &str, _: usize) -> anyhow::Result<ScreenSnapshot> {
                anyhow::bail!("none")
            }
            fn attach(&self, _: &str) -> anyhow::Result<()> {
                Ok(())
            }
            fn open_pane(&self, _: &str, _: u16, _: u16) -> anyhow::Result<UnixStream> {
                anyhow::bail!("none")
            }
            fn resize(&self, _: &str, _: u16, _: u16) -> anyhow::Result<()> {
                Ok(())
            }
            fn mcp(&self, _: &[PathBuf], _: bool) -> anyhow::Result<McpReport> {
                Ok(McpReport::default())
            }
            fn tools(&self) -> anyhow::Result<Vec<String>> {
                Ok(vec![])
            }
            fn new_session(
                &self,
                _: &NewSessionSpec,
                _: u16,
                _: u16,
            ) -> anyhow::Result<SessionInfo> {
                anyhow::bail!("none")
            }
            fn rename(&self, _: &str, _: &str) -> anyhow::Result<()> {
                Ok(())
            }
            fn kill(&self, _: &str, _: bool) -> anyhow::Result<()> {
                Ok(())
            }
            fn todos(&self) -> anyhow::Result<Vec<Todo>> {
                Ok(vec![])
            }
            fn todo(&self, _: TodoOp) -> anyhow::Result<Option<Todo>> {
                Ok(None)
            }
            fn summarize(
                &self,
                ids: &[String],
                start: bool,
            ) -> anyhow::Result<Vec<SessionSummary>> {
                self.0.borrow_mut().push((ids.to_vec(), start));
                Ok(vec![summary("a1", SummaryState::Ready, Some("Asked: hi"))])
            }
        }
        let api = Api(Default::default());
        let mut app = App::new(Path::new("/nonexistent/hevy"));
        app.refresh(&api);
        assert!(
            api.0.borrow().is_empty(),
            "not asked while the screen is closed"
        );
        app.on_key(key('S'));
        app.refresh(&api);
        assert_eq!(*api.0.borrow(), [(vec!["a1".to_string()], false)]);
        assert_eq!(app.summaries["a1"].state, SummaryState::Ready);
    }
}
