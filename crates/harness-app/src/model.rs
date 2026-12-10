//! What the app's window shows, computed from the daemon's session list: sessions grouped
//! by project, the selected session's header and its MCP bar. The web page only draws
//! this; every rule (order, grouping, filter, selection) lives here so it can be tested.

use harness_core::checkout::{is_older, listed_under, Checkout, PastChat, ProjectCheckouts};
use harness_core::listing::{
    cleanup_candidate, display_order, is_waiting, kill_needs_confirm, matches_filter, project_name,
    project_root,
};
use harness_core::todo::{
    agent_label, board_projects, can_start, column_cards, linked_session, session_name,
    start_prompt, tag_color,
};
use harness_core::{
    format_age, BoardFilter, Column, McpHealth, McpReport, SessionInfo, SessionState, Status, Todo,
};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Tools whose sessions can run as a chat (M13). The daemon has the final word: it runs a
/// tool that can't chat in its terminal view.
pub const CHAT_TOOLS: &[&str] = &["claude"];

pub fn can_chat(tool: &str) -> bool {
    CHAT_TOOLS.contains(&tool)
}

/// One session in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub id: String,
    pub name: String,
    /// `claude`, `codex`… (or the shell's name for a terminal).
    pub tool: String,
    pub glyph: &'static str,
    /// CSS class for the glyph: running, done, idle, waiting, stopped, terminal, ended.
    pub class: &'static str,
    /// `running`, `waiting`, `exited (1)`, `stopped`, `alive`…
    pub label: String,
    /// `2m`, `1h`: how long it's been in this status.
    pub age: String,
    pub terminal: bool,
    pub running: bool,
    /// Worktree branch, if harness made one for it.
    pub branch: Option<String>,
    /// ⌘1–⌘9 reaches it.
    pub shortcut: Option<usize>,
    /// Part of a multi-selection (⌘-click / Shift-click / ⌘A).
    pub marked: bool,
    /// Shown as a chat (M13).
    pub chat: bool,
}

/// A past chat in the list (an ended or killed session that can be continued).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PastRow {
    pub id: String,
    pub name: String,
    pub tool: String,
    /// When it ended: `2h`, `Tue`, `3 Dec`.
    pub when: String,
    /// It ran as a chat (else in its terminal view).
    pub chat: bool,
    /// It's the one shown.
    pub selected: bool,
    /// Part of a multi-selection.
    pub marked: bool,
}

/// One checkout of a project (its main folder or a git worktree) in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckoutView {
    pub path: String,
    /// Its branch (or folder name).
    pub label: String,
    /// A git checkout, drawn with a header (else the project isn't a git repo, or its
    /// checkouts aren't known yet: its sessions are listed right under the project).
    pub head: bool,
    pub main: bool,
    /// `+42 −7`: changes not on the base branch yet (empty: none).
    pub changes: String,
    /// Commits not pushed yet.
    pub ahead: u64,
    /// Uncommitted changes.
    pub dirty: bool,
    /// The confirm for "Delete worktree…" (none for the main folder).
    pub delete: Option<DeletePrompt>,
    pub open: bool,
    /// Live sessions in it (before the filter).
    pub count: usize,
    pub agents: Vec<Row>,
    /// Past chats, newest first; those over 30 days old are under "Older".
    pub past: Vec<PastRow>,
    pub older: Vec<PastRow>,
    pub older_open: bool,
}

/// Which checkout a session is in: the project's own folder ("local") or a git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Place {
    pub worktree: bool,
    /// Its branch (or the folder's name for a detached HEAD).
    pub label: String,
}

impl Place {
    fn of(c: &Checkout) -> Self {
        Self {
            worktree: !c.main,
            label: c.label(),
        }
    }
}

/// What "Delete worktree…" says before it deletes one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeletePrompt {
    pub title: String,
    /// What happens, one sentence per line.
    pub lines: Vec<String>,
    /// Work that would be lost (shown in red), if any.
    pub warning: Option<String>,
    /// The destructive button.
    pub button: String,
    /// Delete even with uncommitted changes (the user was told they're lost).
    pub force: bool,
}

/// The confirm for deleting worktree `c`, which has `sessions` live sessions in it.
pub fn delete_prompt(c: &Checkout, sessions: usize) -> DeletePrompt {
    let label = c.label();
    let mut lines = vec![match &c.branch {
        Some(b) => format!("Its folder is removed; the branch {b} and its commits are kept."),
        None => "Its folder is removed (it isn't on a branch: its commits stay in git's history)."
            .to_string(),
    }];
    if sessions > 0 {
        lines.push(format!(
            "{sessions} session{} running in it will be closed (kept as {}).",
            if sessions == 1 { "" } else { "s" },
            if sessions == 1 {
                "a past chat"
            } else {
                "past chats"
            }
        ));
    }
    if c.ahead > 0 {
        lines.push(format!(
            "{} commit{} pushed ({} on the branch).",
            c.ahead,
            if c.ahead == 1 { " isn't" } else { "s aren't" },
            if c.ahead == 1 {
                "it stays"
            } else {
                "they stay"
            }
        ));
    }
    let warning = c.dirty.then(|| {
        let changes = c.changes();
        if changes.is_empty() {
            "It has uncommitted changes (new files): they will be lost.".to_string()
        } else {
            format!(
                "It has uncommitted changes ({changes}, maybe new files too): they will be lost."
            )
        }
    });
    DeletePrompt {
        title: format!("Delete worktree {label}?"),
        lines,
        button: if c.dirty {
            "Delete and lose changes".into()
        } else {
            "Delete worktree".into()
        },
        force: c.dirty,
        warning,
    }
}

/// The past chat shown in the main area (read-only until something is typed into it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PastView {
    pub id: String,
    pub name: String,
    pub tool: String,
    pub folder: String,
    pub branch: Option<String>,
    /// Its checkout: "local · main" or "worktree · fix-login".
    pub place: Option<Place>,
    pub when: String,
    pub chat: bool,
    /// Typing into it continues it as a chat.
    pub can_chat: bool,
}

/// One card on the board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Card {
    pub id: i64,
    pub text: String,
    pub notes: String,
    pub column: Column,
    pub done: bool,
    /// Its project's root and name, if it has one.
    pub project: Option<String>,
    pub tag: Option<String>,
    /// Its tag's colour (0..8).
    pub color: usize,
    /// The session started for it, if it's still around: id, name, glyph and CSS class
    /// (like in the list), and what it's doing (`working`, `needs you`, `finished`…).
    pub session: Option<String>,
    pub session_name: Option<String>,
    pub glyph: &'static str,
    pub class: &'static str,
    pub agent: Option<&'static str>,
    /// "Start" is offered.
    pub can_start: bool,
    /// What a session started for it is called, and its first prompt.
    pub title: String,
    pub prompt: String,
}

impl Card {
    fn of(t: &Todo, sessions: &[SessionInfo]) -> Self {
        let s = linked_session(t, sessions);
        let (glyph, class) = match s {
            _ if t.done() => ("✓", "ended"),
            Some(s) => glyph(s),
            None => ("○", "idle"),
        };
        Self {
            id: t.id,
            text: t.text.clone(),
            notes: t.notes.clone(),
            column: t.column,
            done: t.done(),
            project: t.project.as_ref().map(|p| p.display().to_string()),
            tag: t.project.as_deref().map(project_name),
            color: t.project.as_deref().map(tag_color).unwrap_or(0),
            session: s.map(|s| s.id.clone()),
            session_name: s.map(|s| s.name.clone()),
            glyph,
            class,
            agent: s.map(agent_label),
            can_start: can_start(t, sessions),
            title: session_name(&t.text),
            prompt: start_prompt(t),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BoardColumn {
    /// `todo`, `doing`, `review`, `done`.
    pub key: Column,
    pub label: &'static str,
    pub cards: Vec<Card>,
}

/// A project cards are tagged with (a filter button on the board).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tag {
    pub root: String,
    pub name: String,
    pub color: usize,
    /// Its cards that aren't done.
    pub count: usize,
}

/// The Board tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BoardView {
    pub filter: BoardFilter,
    pub tags: Vec<Tag>,
    /// Cards without a project, not done (`None`: there are none at all).
    pub personal: Option<usize>,
    pub columns: Vec<BoardColumn>,
    /// Cards not done (the tab's count).
    pub open: usize,
    /// Cards whose agent finished (to look at).
    pub review: usize,
}

/// The board: every column's cards that match `filter`.
pub fn board_view(todos: &[Todo], sessions: &[SessionInfo], filter: &BoardFilter) -> BoardView {
    let open = |t: &&Todo| !t.done();
    let tags = board_projects(todos)
        .into_iter()
        .map(|p| Tag {
            root: p.display().to_string(),
            name: project_name(&p),
            color: tag_color(&p),
            count: todos
                .iter()
                .filter(open)
                .filter(|t| t.project.as_ref() == Some(&p))
                .count(),
        })
        .collect();
    let personal = todos.iter().any(|t| t.project.is_none()).then(|| {
        todos
            .iter()
            .filter(open)
            .filter(|t| t.project.is_none())
            .count()
    });
    BoardView {
        filter: filter.clone(),
        tags,
        personal,
        columns: Column::ALL
            .iter()
            .map(|c| BoardColumn {
                key: *c,
                label: c.label(),
                cards: column_cards(todos, *c, filter)
                    .into_iter()
                    .map(|t| Card::of(t, sessions))
                    .collect(),
            })
            .collect(),
        open: todos.iter().filter(open).count(),
        review: todos.iter().filter(|t| t.column == Column::Review).count(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectView {
    pub root: String,
    pub name: String,
    pub collapsed: bool,
    /// Sessions in it waiting for the user.
    pub waiting: usize,
    /// Sessions in it (before the filter).
    pub count: usize,
    /// Sessions "Clean up" would propose.
    pub cleanable: usize,
    pub agents: Vec<Row>,
    /// Its checkouts with their sessions and past chats, in the order they're drawn.
    pub checkouts: Vec<CheckoutView>,
    /// A git repo ("+ New worktree…" is offered).
    pub git: bool,
}

/// The selected session, for the header above the terminal view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Current {
    pub id: String,
    pub name: String,
    pub tool: String,
    pub model: Option<String>,
    /// Worktree branch, if harness made one for it.
    pub branch: Option<String>,
    /// Its folder, with `~`.
    pub folder: String,
    pub glyph: &'static str,
    pub class: &'static str,
    pub label: String,
    pub running: bool,
    pub terminal: bool,
    /// Not running because the daemon restarted (vs. it exited by itself).
    pub stopped: bool,
    /// Shown as a chat (M13).
    pub chat: bool,
    /// Can switch to a chat ("Open as chat").
    pub can_chat: bool,
    /// Its checkout: "local · main" or "worktree · fix-login".
    pub place: Option<Place>,
}

/// One server in the MCP bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BarItem {
    pub glyph: &'static str,
    pub class: &'static str,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpBar {
    pub items: Vec<BarItem>,
    /// Shown when there are no servers.
    pub empty: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListView {
    /// Sessions waiting for the user or done and not looked at, above the projects.
    pub needs: Vec<Row>,
    pub projects: Vec<ProjectView>,
    /// Terminals: not part of any project, listed after them.
    pub terminals: Vec<Row>,
    pub selected: Option<String>,
    pub current: Option<Current>,
    /// Sessions waiting for the user (the Dock badge).
    pub waiting: usize,
    pub total: usize,
    /// Where a new session starts by default: the selected session's project.
    pub folder: String,
    /// Every project with sessions (whatever the filter), for the new-session dialog.
    pub all_projects: Vec<ProjectRef>,
    /// Sessions in the multi-selection.
    pub marked: usize,
    /// The user's home folder (`~` in a typed folder).
    pub home: String,
    /// The past chat shown instead of the panes, if one is.
    pub past: Option<PastView>,
    /// Where "+ New chat" starts one: the selected session's checkout.
    pub chat_folder: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectRef {
    pub root: String,
    pub name: String,
}

/// Sessions to close (and past chats to delete) together, for the confirm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KillList {
    pub title: String,
    pub items: Vec<KillItem>,
    /// Past chats to delete for good.
    pub past: Vec<PastItem>,
    /// Ask first (false: only exited terminals, nothing to lose).
    pub confirm: bool,
    /// What happens, one sentence per line.
    pub lines: Vec<String>,
    /// `2 are still working`.
    pub warning: Option<String>,
}

impl KillList {
    fn new(title: String, live: &[&SessionInfo], past: &[PastChat], now: u64) -> Self {
        let mut lines = Vec::new();
        if !live.is_empty() {
            lines.push(
                "Closed sessions stop; agents are kept as past chats you can reopen.".to_string(),
            );
        }
        if !past.is_empty() {
            lines.push("Deleting past chats can't be undone: their history is gone.".to_string());
        }
        let working = live.iter().filter(|s| is_working(s)).count();
        KillList {
            title,
            confirm: !past.is_empty() || live.iter().any(|s| kill_needs_confirm(s)),
            items: live.iter().map(|s| KillItem::of(s)).collect(),
            past: past.iter().map(|p| PastItem::of(p, now)).collect(),
            lines,
            warning: match working {
                0 => None,
                1 => Some("1 is still working.".into()),
                n => Some(format!("{n} are still working.")),
            },
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.past.is_empty()
    }
}

/// An agent busy on something, or waiting for the user's answer.
fn is_working(s: &SessionInfo) -> bool {
    s.is_running() && !s.is_terminal() && matches!(s.status, Status::Running | Status::Waiting)
}

/// "Close idle and finished here": not working, not waiting for the user, not a live
/// terminal. Like "Clean up", plus agents that finished (even if their result is unread).
pub fn idle_or_finished(s: &SessionInfo) -> bool {
    cleanup_candidate(s) || (s.is_running() && !s.is_terminal() && s.status == Status::Done)
}

/// What "… here" on a project or checkout picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Here {
    /// Every session.
    All,
    /// Sessions that are idle or finished ([`idle_or_finished`]).
    Idle,
    /// Past chats (deleted for good).
    Past,
}

/// A past chat in a close / delete list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PastItem {
    pub id: String,
    pub name: String,
    /// `claude · ended 2h`.
    pub detail: String,
}

impl PastItem {
    fn of(p: &PastChat, now: u64) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            detail: format!("{} · ended {}", p.tool, past_when(p.ended_at, now)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KillItem {
    pub id: String,
    pub name: String,
    /// `claude · idle`, `zsh · exited (0)`…
    pub detail: String,
    pub branch: Option<String>,
    pub terminal: bool,
    pub running: bool,
}

impl KillItem {
    fn of(s: &SessionInfo) -> Self {
        let tool = if s.is_terminal() {
            s.program()
        } else {
            s.tool.clone()
        };
        Self {
            id: s.id.clone(),
            name: s.name.clone(),
            detail: format!("{tool} · {}", s.status_label()),
            branch: s.worktree.as_ref().map(|w| w.branch.clone()),
            terminal: s.is_terminal(),
            running: s.is_running(),
        }
    }
}

/// The list's state: filter, folded projects, selection.
#[derive(Debug, Default)]
pub struct ListState {
    pub filter: String,
    pub collapsed: HashSet<PathBuf>,
    pub selected: Option<String>,
    /// The multi-selection (empty: just the selected session).
    pub marked: BTreeSet<String>,
    /// Which cards the Board tab shows.
    pub board_filter: BoardFilter,
    /// Project root per session folder (looking it up touches the disk).
    roots: HashMap<PathBuf, PathBuf>,
    /// The user's home folder, shown as `~`.
    pub home: String,
    /// Each project's checkouts (from the daemon), by project root.
    pub checkouts: HashMap<PathBuf, Vec<Checkout>>,
    /// The same, with their folders' real paths (to find which one a folder is in).
    real_checkouts: HashMap<PathBuf, Vec<Checkout>>,
    /// Past chats (from the daemon).
    pub past: Vec<PastChat>,
    /// Checkouts opened or closed by hand (else open when it has sessions).
    pub checkout_open: HashMap<PathBuf, bool>,
    /// Checkouts whose "Older" past chats are shown.
    pub older_open: HashSet<PathBuf>,
    /// The past chat shown instead of the panes.
    pub past_open: Option<String>,
    /// Real path per folder (`/var` → `/private/var`).
    real: HashMap<PathBuf, PathBuf>,
}

/// A project's sessions and past chats, laid out by checkout.
struct ProjectLayout<'a> {
    root: PathBuf,
    all: Vec<&'a SessionInfo>,
    checkouts: Vec<CheckoutLayout<'a>>,
    git: bool,
}

struct CheckoutLayout<'a> {
    checkout: Option<Checkout>,
    open: bool,
    count: usize,
    shown: Vec<&'a SessionInfo>,
    past: Vec<PastChat>,
    older: Vec<PastChat>,
}

/// "Close 3 sessions?", "Delete 2 past chats?", "Close 3 sessions and delete 2 past
/// chats?".
fn bulk_title(live: &[&SessionInfo], past: &[PastChat]) -> String {
    let n = |k: usize, one: &str, many: &str| {
        if k == 1 {
            format!("1 {one}")
        } else {
            format!("{k} {many}")
        }
    };
    match (live.len(), past.len()) {
        (1, 0) => format!("Close {}?", live[0].name),
        (0, 1) => format!("Delete the past chat {}?", past[0].name),
        (l, 0) => format!("Close {}?", n(l, "session", "sessions")),
        (0, p) => format!("Delete {}?", n(p, "past chat", "past chats")),
        (l, p) => format!(
            "Close {} and delete {}?",
            n(l, "session", "sessions"),
            n(p, "past chat", "past chats")
        ),
    }
}

/// When a past chat ended: `5m`, `3h` today-ish, the weekday within a week, else the date.
pub fn past_when(ended_at: u64, now: u64) -> String {
    let ago = now.saturating_sub(ended_at);
    if ago < 20 * 3600 {
        return format_age(ago);
    }
    let Some(tm) = local_time(ended_at) else {
        return format_age(ago);
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if ago < 6 * 86_400 {
        DAYS[tm.0 % 7].to_string()
    } else {
        format!("{} {}", tm.1, MONTHS[tm.2 % 12])
    }
}

/// (weekday 0 = Sunday, day of the month, month 0 = January) in local time.
fn local_time(secs: u64) -> Option<(usize, i32, usize)> {
    let t = libc::time_t::try_from(secs).ok()?;
    // SAFETY: `localtime_r` only writes the `tm` we pass it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    ok.then_some((tm.tm_wday as usize, tm.tm_mday, tm.tm_mon as usize))
}

pub fn glyph(s: &SessionInfo) -> (&'static str, &'static str) {
    if s.is_terminal() {
        return if s.is_running() {
            ("❯", "terminal")
        } else {
            ("❯", "ended")
        };
    }
    if !s.is_running() {
        return ("·", "stopped");
    }
    match s.status {
        Status::Running => ("●", "running"),
        Status::Done => ("◐", "done"),
        Status::Idle => ("○", "idle"),
        Status::Waiting => ("!", "waiting"),
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn age(s: &SessionInfo, now: u64) -> String {
    match &s.state {
        SessionState::Running if s.is_terminal() => format_age(now.saturating_sub(s.created_at)),
        SessionState::Running => format_age(now.saturating_sub(s.status_since)),
        SessionState::Stopped => "stopped".into(),
        SessionState::Exited { .. } => "ended".into(),
    }
}

impl ListState {
    pub fn new(home: impl Into<String>) -> Self {
        Self {
            home: home.into(),
            ..Default::default()
        }
    }

    pub fn root_of(&mut self, cwd: &Path) -> PathBuf {
        self.roots
            .entry(cwd.to_path_buf())
            .or_insert_with(|| project_root(cwd))
            .clone()
    }

    /// Sessions grouped by project: projects in order of their oldest session, each with
    /// its sessions in display order (filtered).
    fn groups<'a>(
        &mut self,
        sessions: &'a [SessionInfo],
    ) -> Vec<(PathBuf, Vec<&'a SessionInfo>, Vec<&'a SessionInfo>)> {
        // Terminals belong to no project: they're listed on their own.
        let mut by_age: Vec<&SessionInfo> = sessions.iter().filter(|s| !s.is_terminal()).collect();
        by_age.sort_by_key(|s| (s.created_at, s.id.clone()));
        let mut out: Vec<(PathBuf, Vec<&SessionInfo>, Vec<&SessionInfo>)> = Vec::new();
        for s in by_age {
            let root = self.root_of(&s.cwd);
            match out.iter_mut().find(|(r, _, _)| *r == root) {
                Some((_, all, _)) => all.push(s),
                None => out.push((root, vec![s], Vec::new())),
            }
        }
        let needle = self.filter.trim().to_lowercase();
        for (_, all, shown) in &mut out {
            *shown = all
                .iter()
                .copied()
                .filter(|s| needle.is_empty() || matches_filter(s, &needle))
                .collect();
            shown.sort_by(|a, b| display_order(a, b));
        }
        out
    }

    /// A folder's real path (cached; symlinks like `/var` → `/private/var` resolved).
    fn real_of(&mut self, p: &Path) -> PathBuf {
        self.real
            .entry(p.to_path_buf())
            .or_insert_with(|| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
            .clone()
    }

    /// The daemon's checkouts per project and the past chats (fetched every few seconds).
    pub fn set_projects(&mut self, projects: Vec<ProjectCheckouts>, past: Vec<PastChat>) {
        self.checkouts.clear();
        self.real_checkouts.clear();
        for p in projects {
            let real: Vec<Checkout> = p
                .checkouts
                .iter()
                .map(|c| Checkout {
                    path: self.real_of(&c.path),
                    ..c.clone()
                })
                .collect();
            self.real_checkouts.insert(p.root.clone(), real);
            self.checkouts.insert(p.root, p.checkouts);
        }
        self.past = past;
    }

    /// The projects to ask the daemon about: those with sessions.
    pub fn roots(&mut self, sessions: &[SessionInfo]) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = Vec::new();
        for s in sessions {
            let r = self.root_of(&s.cwd);
            if !roots.contains(&r) {
                roots.push(r);
            }
        }
        roots
    }

    /// Projects in order (those with sessions, then those with only past chats), each
    /// with its sessions (filtered, in display order) and past chats split by checkout.
    fn layout<'a>(&mut self, sessions: &'a [SessionInfo], now: u64) -> Vec<ProjectLayout<'a>> {
        let needle = self.filter.trim().to_lowercase();
        let live: HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        let mut projects: Vec<(PathBuf, Vec<&SessionInfo>, Vec<&SessionInfo>)> =
            self.groups(sessions);
        let mut reals: Vec<PathBuf> = projects
            .iter()
            .map(|(r, _, _)| r.clone())
            .collect::<Vec<_>>()
            .iter()
            .map(|r| self.real_of(r))
            .collect();
        // Past chats not back in the list, with their project's real path.
        let past: Vec<(PathBuf, PastChat)> = self
            .past
            .clone()
            .into_iter()
            .filter(|p| !live.contains(p.id.as_str()))
            .map(|p| (self.real_of(&p.project), p))
            .collect();
        // Projects with only past chats, by name.
        let mut extra: Vec<PathBuf> = self.checkouts.keys().cloned().collect();
        extra.sort_by_key(|r| project_name(r).to_lowercase());
        for root in extra {
            let real = self.real_of(&root);
            if !reals.contains(&real) && past.iter().any(|(pr, _)| *pr == real) {
                reals.push(real);
                projects.push((root, Vec::new(), Vec::new()));
            }
        }
        let mut out = Vec::new();
        for ((root, all, mut shown), real) in projects.into_iter().zip(reals) {
            let cos = self.real_checkouts.get(&root).cloned().unwrap_or_default();
            let index = |me: &mut Self, cwd: &Path| -> usize {
                if cos.is_empty() {
                    return 0;
                }
                listed_under(&me.real_of(cwd), &cos).unwrap_or(0)
            };
            let mut here: Vec<(usize, PastChat)> = Vec::new();
            for (pr, p) in &past {
                if *pr == real && (needle.is_empty() || p.name.to_lowercase().contains(&needle)) {
                    here.push((index(self, &p.cwd), p.clone()));
                }
            }
            here.sort_by_key(|a| std::cmp::Reverse(a.1.ended_at));
            let shown_at: Vec<usize> = shown.iter().map(|s| index(self, &s.cwd)).collect();
            let all_at: Vec<usize> = all.iter().map(|s| index(self, &s.cwd)).collect();
            let mut paired: Vec<(usize, &SessionInfo)> =
                shown_at.into_iter().zip(shown.drain(..)).collect();
            paired.sort_by_key(|(i, _)| *i); // stable: display order within a checkout
            let slots: Vec<Option<Checkout>> = if cos.is_empty() {
                vec![None]
            } else {
                self.checkouts
                    .get(&root)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(Some)
                    .collect()
            };
            let checkouts = slots
                .into_iter()
                .enumerate()
                .map(|(i, checkout)| {
                    let shown: Vec<&SessionInfo> = paired
                        .iter()
                        .filter(|(at, _)| *at == i)
                        .map(|(_, s)| *s)
                        .collect();
                    let (older, past): (Vec<PastChat>, Vec<PastChat>) = here
                        .iter()
                        .filter(|(at, _)| *at == i)
                        .map(|(_, p)| p.clone())
                        .partition(|p| is_older(p, now));
                    let showing_past = self
                        .past_open
                        .as_ref()
                        .is_some_and(|id| past.iter().chain(&older).any(|p| &p.id == id));
                    let open = match &checkout {
                        None => true,
                        Some(c) => self
                            .checkout_open
                            .get(&c.path)
                            .copied()
                            .unwrap_or(!shown.is_empty() || !past.is_empty() || showing_past),
                    };
                    CheckoutLayout {
                        count: all_at.iter().filter(|at| **at == i).count(),
                        checkout,
                        open,
                        shown,
                        past,
                        older,
                    }
                })
                .collect();
            out.push(ProjectLayout {
                git: !cos.is_empty(),
                root,
                all,
                checkouts,
            });
        }
        out
    }

    /// Ids in the order they're shown (folded projects and checkouts left out): what
    /// ⌘↑/⌘↓ and ⌘1–⌘9 go through.
    pub fn order(&mut self, sessions: &[SessionInfo]) -> Vec<String> {
        let collapsed = self.collapsed.clone();
        self.layout(sessions, now_secs())
            .into_iter()
            .filter(|p| !collapsed.contains(&p.root))
            .flat_map(|p| {
                p.checkouts
                    .into_iter()
                    .filter(|c| c.open)
                    .flat_map(|c| c.shown.into_iter().map(|s| s.id.clone()))
            })
            .chain(self.terminals(sessions).into_iter().map(|s| s.id.clone()))
            .collect()
    }

    /// The terminals, oldest first (those matching the search).
    fn terminals<'a>(&self, sessions: &'a [SessionInfo]) -> Vec<&'a SessionInfo> {
        let needle = self.filter.trim().to_lowercase();
        let mut t: Vec<&SessionInfo> = sessions
            .iter()
            .filter(|s| s.is_terminal() && (needle.is_empty() || matches_filter(s, &needle)))
            .collect();
        t.sort_by_key(|s| (s.created_at, s.id.clone()));
        t
    }

    /// Open or close a checkout in the list.
    pub fn toggle_checkout(&mut self, sessions: &[SessionInfo], path: &Path) {
        let open = self
            .layout(sessions, now_secs())
            .into_iter()
            .flat_map(|p| p.checkouts)
            .find(|c| c.checkout.as_ref().is_some_and(|x| x.path == path))
            .map(|c| c.open);
        if let Some(open) = open {
            self.checkout_open.insert(path.to_path_buf(), !open);
        }
    }

    /// Show or hide a checkout's past chats over 30 days old.
    pub fn toggle_older(&mut self, path: &Path) {
        if !self.older_open.remove(path) {
            self.older_open.insert(path.to_path_buf());
        }
    }

    /// Show past chat `id` instead of the panes.
    pub fn open_past(&mut self, id: &str) {
        self.past_open = Some(id.to_string());
        self.marked.clear();
    }

    /// Keep the selection on a session that still exists (else the first one shown).
    pub fn fix_selection(&mut self, sessions: &[SessionInfo]) {
        let exists = |id: &String| sessions.iter().any(|s| &s.id == id);
        if !self.selected.as_ref().is_some_and(exists) {
            self.selected = self
                .order(sessions)
                .into_iter()
                .next()
                .or_else(|| sessions.first().map(|s| s.id.clone()));
        }
    }

    /// ⌘↓ / ⌘↑: the next / previous session shown. Returns whether it moved.
    pub fn step(&mut self, sessions: &[SessionInfo], delta: isize) -> bool {
        self.past_open = None;
        let order = self.order(sessions);
        if order.is_empty() {
            return false;
        }
        let pos = self
            .selected
            .as_ref()
            .and_then(|id| order.iter().position(|x| x == id));
        let next = match pos {
            Some(p) => (p as isize + delta).clamp(0, order.len() as isize - 1) as usize,
            None if delta < 0 => order.len() - 1,
            None => 0,
        };
        let changed = self.selected.as_deref() != Some(order[next].as_str());
        self.selected = Some(order[next].clone());
        changed
    }

    /// ⌘1–⌘9: the nth session shown (1-based).
    pub fn nth(&mut self, sessions: &[SessionInfo], n: usize) -> bool {
        match self.order(sessions).get(n.wrapping_sub(1)) {
            Some(id) => {
                self.past_open = None;
                self.selected = Some(id.clone());
                true
            }
            None => false,
        }
    }

    /// A plain click: select one session, dropping the multi-selection (and leaving a
    /// past chat that was shown).
    pub fn select(&mut self, id: &str) {
        self.selected = Some(id.to_string());
        self.marked.clear();
        self.past_open = None;
    }

    /// ⌘-click: add or remove `id` (the session already selected joins in, as in Finder).
    pub fn mark_toggle(&mut self, id: &str) {
        if self.marked.is_empty() {
            if let Some(sel) = self.past_open.clone().or_else(|| self.selected.clone()) {
                self.marked.insert(sel);
            }
        }
        if !self.marked.remove(id) {
            self.marked.insert(id.to_string());
        }
    }

    /// Shift-click: everything shown from the selected session (or past chat) to `id`.
    pub fn mark_range(&mut self, sessions: &[SessionInfo], id: &str) {
        let order = self.display_ids(sessions);
        let Some(to) = order.iter().position(|x| x == id) else {
            return;
        };
        let from = self
            .past_open
            .as_ref()
            .or(self.selected.as_ref())
            .and_then(|s| order.iter().position(|x| x == s))
            .unwrap_or(to);
        let (a, b) = (from.min(to), from.max(to));
        self.marked = order[a..=b].iter().cloned().collect();
    }

    /// ⌘A: every session shown in the selected session's project (every terminal, when
    /// a terminal is selected).
    pub fn mark_all(&mut self, sessions: &[SessionInfo]) {
        let Some(selected) = self
            .selected
            .as_ref()
            .and_then(|id| sessions.iter().find(|s| &s.id == id))
        else {
            return;
        };
        if selected.is_terminal() {
            self.marked = self
                .terminals(sessions)
                .into_iter()
                .map(|s| s.id.clone())
                .collect();
            return;
        }
        let root = selected.cwd.clone();
        let root = self.root_of(&root);
        let shown: Vec<String> = self
            .groups(sessions)
            .into_iter()
            .filter(|(r, _, _)| *r == root)
            .flat_map(|(_, _, shown)| shown.into_iter().map(|s| s.id.clone()))
            .collect();
        self.marked = shown.into_iter().collect();
    }

    /// What "Kill" / "Delete" on session or past chat `id` removes: the whole
    /// multi-selection if `id` is in it, else just `id`. In list order.
    pub fn kill_list(&mut self, sessions: &[SessionInfo], id: &str) -> Option<KillList> {
        if self.marked.len() > 1 && self.marked.contains(id) {
            return Some(self.marked_list(sessions, true, true)).filter(|l| !l.is_empty());
        }
        let now = now_secs();
        if let Some(s) = sessions.iter().find(|s| s.id == id) {
            return Some(KillList::new(format!("Kill {}?", s.name), &[s], &[], now));
        }
        let p = self.past.iter().find(|p| p.id == id)?.clone();
        Some(KillList::new(
            format!("Delete the past chat {}?", p.name),
            &[],
            &[p],
            now,
        ))
    }

    /// The multi-selection: its sessions (`live`) and / or past chats (`past`).
    pub fn marked_list(&mut self, sessions: &[SessionInfo], live: bool, past: bool) -> KillList {
        let order = self.display_ids(sessions);
        let marked: Vec<&String> = order.iter().filter(|x| self.marked.contains(*x)).collect();
        let found: Vec<&SessionInfo> = if live {
            marked
                .iter()
                .filter_map(|id| sessions.iter().find(|s| &s.id == *id))
                .collect()
        } else {
            Vec::new()
        };
        let old: Vec<PastChat> = if past {
            marked
                .iter()
                .filter(|id| !sessions.iter().any(|s| &s.id == **id))
                .filter_map(|id| self.past.iter().find(|p| &p.id == *id).cloned())
                .collect()
        } else {
            Vec::new()
        };
        KillList::new(bulk_title(&found, &old), &found, &old, now_secs())
    }

    /// "Clean up" for the project at `root`: what it proposes, in list order.
    pub fn cleanup_list(&mut self, sessions: &[SessionInfo], root: &Path) -> KillList {
        let mut found: Vec<&SessionInfo> = sessions
            .iter()
            .filter(|s| cleanup_candidate(s) && !s.is_terminal() && self.root_of(&s.cwd) == root)
            .collect();
        found.sort_by(|a, b| display_order(a, b));
        let mut l = KillList::new(
            format!("Clean up {}", project_name(root)),
            &found,
            &[],
            now_secs(),
        );
        l.confirm = true;
        l
    }

    /// "Close all sessions here…", "Close idle and finished here…", "Delete past chats
    /// here…" on a project (`path` is its root) or one of its checkouts. Whatever the
    /// filter, in list order.
    pub fn here_list(&mut self, sessions: &[SessionInfo], path: &Path, what: Here) -> KillList {
        let filter = std::mem::take(&mut self.filter);
        let layout = self.layout(sessions, now_secs());
        self.filter = filter;
        let mut live: Vec<&SessionInfo> = Vec::new();
        let mut old: Vec<PastChat> = Vec::new();
        let mut place = None;
        for p in layout {
            let whole = p.root == path;
            for c in p.checkouts {
                let this = c.checkout.as_ref().is_some_and(|co| co.path == path);
                if !(whole || this) {
                    continue;
                }
                if this {
                    place = c.checkout.as_ref().map(|co| {
                        if co.main {
                            format!("local · {}", co.label())
                        } else {
                            format!("worktree {}", co.label())
                        }
                    });
                }
                live.extend(c.shown);
                old.extend(c.past);
                old.extend(c.older);
            }
            if whole {
                place = Some(project_name(&p.root));
            }
        }
        let place = place.unwrap_or_else(|| project_name(path));
        match what {
            Here::All => old.clear(),
            Here::Idle => {
                old.clear();
                live.retain(|s| idle_or_finished(s));
            }
            Here::Past => live.clear(),
        }
        let title = match what {
            Here::All => format!("Close every session in {place}?"),
            Here::Idle => format!("Close the idle and finished sessions in {place}?"),
            Here::Past => format!("Delete the past chats in {place}?"),
        };
        KillList::new(title, &live, &old, now_secs())
    }

    /// Ids in the order they're shown, past chats included (folded projects and checkouts
    /// left out): what Shift-click selects through.
    fn display_ids(&mut self, sessions: &[SessionInfo]) -> Vec<String> {
        let collapsed = self.collapsed.clone();
        let filtering = !self.filter.trim().is_empty();
        let older_open = self.older_open.clone();
        let mut out = Vec::new();
        for p in self.layout(sessions, now_secs()) {
            if collapsed.contains(&p.root) {
                continue;
            }
            for c in p.checkouts.into_iter().filter(|c| c.open) {
                out.extend(c.shown.iter().map(|s| s.id.clone()));
                out.extend(c.past.iter().map(|p| p.id.clone()));
                let path = c.checkout.as_ref().map(|co| co.path.clone());
                if filtering || path.is_some_and(|p| older_open.contains(&p)) {
                    out.extend(c.older.iter().map(|p| p.id.clone()));
                }
            }
        }
        out.extend(self.terminals(sessions).into_iter().map(|s| s.id.clone()));
        out
    }

    pub fn toggle_project(&mut self, root: &Path) {
        if !self.collapsed.remove(root) {
            self.collapsed.insert(root.to_path_buf());
        }
    }

    /// A session's header (above its terminal).
    pub fn current(&self, s: &SessionInfo) -> Current {
        let (glyph, class) = glyph(s);
        Current {
            id: s.id.clone(),
            name: s.name.clone(),
            tool: if s.is_terminal() {
                s.program()
            } else {
                s.tool.clone()
            },
            model: s.model.clone(),
            branch: s.worktree.as_ref().map(|w| w.branch.clone()),
            folder: self.tilde(&s.cwd),
            glyph,
            class,
            label: s.status_label(),
            running: s.is_running(),
            terminal: s.is_terminal(),
            stopped: s.state == SessionState::Stopped,
            chat: s.chat,
            can_chat: !s.is_terminal() && can_chat(&s.tool),
            place: (!s.is_terminal())
                .then(|| self.place_of(&s.cwd))
                .flatten()
                .or_else(|| {
                    s.worktree.as_ref().map(|w| Place {
                        worktree: true,
                        label: w.branch.clone(),
                    })
                }),
        }
    }

    /// The checkout `cwd` is in, if the daemon told us about it.
    fn place_of(&self, cwd: &Path) -> Option<Place> {
        let real =
            self.real.get(cwd).cloned().unwrap_or_else(|| {
                std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf())
            });
        self.real_checkouts
            .values()
            .flatten()
            .filter(|co| real.starts_with(&co.path))
            .max_by_key(|co| co.path.components().count())
            .map(Place::of)
    }

    fn tilde(&self, p: &Path) -> String {
        harness_tui::mcp::tilde(p, &self.home)
    }

    pub fn view(&mut self, sessions: &[SessionInfo], now: u64) -> ListView {
        self.view_with(sessions, &[], now)
    }

    /// The list. Projects only on the board (cards tagged with them) are offered in the
    /// new-session dialog too.
    pub fn view_with(&mut self, sessions: &[SessionInfo], todos: &[Todo], now: u64) -> ListView {
        // A past chat typed into is back in the list: it's the selected session now.
        if let Some(id) = self.past_open.clone() {
            if sessions.iter().any(|s| s.id == id) {
                self.past_open = None;
                self.selected = Some(id);
            } else if !self.past.iter().any(|p| p.id == id) && !self.past.is_empty() {
                self.past_open = None; // forgotten
            }
        }
        self.fix_selection(sessions);
        let past_ids: HashSet<&str> = self.past.iter().map(|p| p.id.as_str()).collect();
        self.marked
            .retain(|id| sessions.iter().any(|s| &s.id == id) || past_ids.contains(id.as_str()));
        let marked = self.marked.clone();
        let mut all_projects = Vec::new();
        let collapsed = self.collapsed.clone();
        let mut shortcut = 0usize;
        let mut projects = Vec::new();
        let filtering = !self.filter.trim().is_empty();
        let past_open = self.past_open.clone();
        let layout = self.layout(sessions, now);
        for p in layout {
            let root = p.root;
            all_projects.push(ProjectRef {
                root: root.display().to_string(),
                name: project_name(&root),
            });
            let any_past = p
                .checkouts
                .iter()
                .any(|c| !c.past.is_empty() || !c.older.is_empty());
            let any_shown = p.checkouts.iter().any(|c| !c.shown.is_empty());
            if filtering && !any_shown && !any_past {
                continue;
            }
            let folded = collapsed.contains(&root);
            let mut row = |s: &SessionInfo, open: bool| {
                let (glyph, class) = glyph(s);
                let key = if folded || !open {
                    None
                } else {
                    shortcut += 1;
                    (shortcut <= 9).then_some(shortcut)
                };
                Row {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    tool: if s.is_terminal() {
                        s.program()
                    } else {
                        s.tool.clone()
                    },
                    glyph,
                    class,
                    label: s.status_label(),
                    age: age(s, now),
                    terminal: s.is_terminal(),
                    running: s.is_running(),
                    branch: s.worktree.as_ref().map(|w| w.branch.clone()),
                    shortcut: key,
                    marked: marked.contains(&s.id),
                    chat: s.chat,
                }
            };
            let past_row = |c: &PastChat| PastRow {
                id: c.id.clone(),
                name: c.name.clone(),
                tool: c.tool.clone(),
                when: past_when(c.ended_at, now),
                chat: c.chat,
                selected: past_open.as_deref() == Some(c.id.as_str()),
                marked: marked.contains(&c.id),
            };
            let mut agents_all = Vec::new();
            let mut checkouts = Vec::new();
            for c in p.checkouts {
                let agents: Vec<Row> = c.shown.iter().map(|s| row(s, c.open)).collect();
                agents_all.extend(agents.iter().cloned());
                let (path, label, head, main, changes, ahead, dirty) = match &c.checkout {
                    Some(co) => (
                        co.path.display().to_string(),
                        co.label(),
                        true,
                        co.main,
                        co.changes(),
                        co.ahead,
                        co.dirty,
                    ),
                    None => (
                        root.display().to_string(),
                        String::new(),
                        false,
                        true,
                        String::new(),
                        0,
                        false,
                    ),
                };
                let delete = c
                    .checkout
                    .as_ref()
                    .filter(|co| !co.main)
                    .map(|co| delete_prompt(co, c.count));
                let older_open = filtering
                    || self.older_open.contains(Path::new(&path))
                    || c.older
                        .iter()
                        .any(|o| past_open.as_deref() == Some(o.id.as_str()));
                // Filtering: only the checkouts with something that matches.
                if filtering && head && agents.is_empty() && c.past.is_empty() && c.older.is_empty()
                {
                    continue;
                }
                checkouts.push(CheckoutView {
                    path,
                    label,
                    head,
                    main,
                    changes,
                    ahead,
                    dirty,
                    delete,
                    open: c.open,
                    count: c.count,
                    agents,
                    past: c.past.iter().map(past_row).collect(),
                    older: c.older.iter().map(past_row).collect(),
                    older_open,
                });
            }
            projects.push(ProjectView {
                root: root.display().to_string(),
                name: project_name(&root),
                collapsed: folded,
                waiting: p.all.iter().filter(|s| is_waiting(s)).count(),
                count: p.all.len(),
                cleanable: p.all.iter().filter(|s| cleanup_candidate(s)).count(),
                agents: agents_all,
                checkouts,
                git: p.git,
            });
        }
        let terminals: Vec<Row> = self
            .terminals(sessions)
            .into_iter()
            .map(|s| {
                let (glyph, class) = glyph(s);
                shortcut += 1;
                Row {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    tool: s.program(),
                    glyph,
                    class,
                    label: s.status_label(),
                    age: age(s, now),
                    terminal: true,
                    running: s.is_running(),
                    branch: None,
                    shortcut: (shortcut <= 9).then_some(shortcut),
                    marked: marked.contains(&s.id),
                    chat: false,
                }
            })
            .collect();
        let current_session = self
            .selected
            .as_ref()
            .and_then(|id| sessions.iter().find(|s| &s.id == id));
        let current = current_session.map(|s| self.current(s));
        let home = || {
            dirs::home_dir()
                .map(|h| h.display().to_string())
                .unwrap_or_else(|| "/".into())
        };
        // A terminal belongs to no project: nothing to start next to it.
        let folder = match current_session {
            Some(s) if !s.is_terminal() => self.root_of(&s.cwd).display().to_string(),
            _ => home(),
        };
        let chat_folder = match current_session {
            Some(s) if !s.is_terminal() => self.checkout_path(s),
            _ => home(),
        };
        for root in board_projects(todos) {
            let root_s = root.display().to_string();
            if !all_projects.iter().any(|p| p.root == root_s) {
                all_projects.push(ProjectRef {
                    root: root_s,
                    name: project_name(&root),
                });
            }
        }
        let past = self.past_open.clone().and_then(|id| {
            let c = self.past.iter().find(|p| p.id == id)?.clone();
            let real = self.real_of(&c.cwd);
            let co = self
                .real_checkouts
                .values()
                .flatten()
                .filter(|co| real.starts_with(&co.path))
                .max_by_key(|co| co.path.components().count());
            let branch = co.and_then(|co| co.branch.clone());
            let place = co.map(Place::of);
            Some(PastView {
                place,
                folder: self.tilde(&c.cwd),
                when: past_when(c.ended_at, now),
                can_chat: c.chat || can_chat(&c.tool),
                id: c.id,
                name: c.name,
                tool: c.tool,
                branch,
                chat: c.chat,
            })
        });
        let needs = projects
            .iter()
            .flat_map(|p| &p.agents)
            .filter(|r| r.class == "waiting" || r.class == "done")
            .cloned()
            .collect();
        ListView {
            needs,
            projects,
            terminals,
            selected: self.selected.clone(),
            current,
            waiting: sessions.iter().filter(|s| is_waiting(s)).count(),
            total: sessions.len(),
            folder,
            all_projects,
            marked: self.marked.len(),
            home: self.home.clone(),
            past,
            chat_folder,
        }
    }

    /// The checkout a session is in (its folder's checkout; else its project's folder).
    fn checkout_path(&mut self, s: &SessionInfo) -> String {
        let root = self.root_of(&s.cwd);
        let real = self.real_of(&s.cwd);
        let found = self.real_checkouts.get(&root).and_then(|cos| {
            let i = listed_under(&real, cos)?;
            self.checkouts.get(&root)?.get(i).map(|c| c.path.clone())
        });
        found.unwrap_or(root).display().to_string()
    }
}

/// The MCP bar for a session: the servers its tool loads in its folder (none for a
/// terminal).
pub fn mcp_bar(report: Option<&McpReport>, session: Option<&SessionInfo>) -> Option<McpBar> {
    let s = session.filter(|s| !s.is_terminal())?;
    let Some(report) = report else {
        return Some(McpBar {
            items: Vec::new(),
            empty: Some("checking MCP servers…".into()),
        });
    };
    let items: Vec<BarItem> = report
        .servers
        .iter()
        .filter(|m| m.health != McpHealth::Disabled && m.sessions.contains(&s.id))
        .map(|m| {
            let (glyph, class) = mcp_status(&m.health);
            let text = match &m.health {
                McpHealth::Ok { tools, .. } => format!("{} ({})", m.name, tools.len()),
                McpHealth::NeedsAuth { .. } => format!("{} (needs auth)", m.name),
                _ => m.name.clone(),
            };
            BarItem { glyph, class, text }
        })
        .collect();
    let empty = items
        .is_empty()
        .then(|| format!("no MCP servers for {} here", s.tool));
    Some(McpBar { items, empty })
}

/// Glyph and CSS class of a server's health.
pub fn mcp_status(h: &McpHealth) -> (&'static str, &'static str) {
    match h {
        McpHealth::Checking => ("…", "checking"),
        McpHealth::Ok { .. } => ("✓", "ok"),
        McpHealth::NeedsAuth { .. } => ("⚠", "auth"),
        McpHealth::Failing { .. } => ("✗", "failing"),
        McpHealth::Disabled => ("–", "off"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::{McpServerInfo, SessionKind};

    fn session(id: &str, cwd: &str, status: Status, since: u64) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            name: format!("name-{id}"),
            tool: "claude".into(),
            cwd: cwd.into(),
            command: vec!["claude".into()],
            created_at: since,
            state: SessionState::Running,
            attached: 0,
            status,
            status_since: since,
            native_id: None,
            model: None,
            args: Vec::new(),
            auto_title: false,
            worktree: None,
            kind: SessionKind::Agent,
            finished_turn: false,
            chat: false,
        }
    }

    fn terminal(id: &str, cwd: &str, created: u64) -> SessionInfo {
        let mut s = session(id, cwd, Status::Idle, created);
        s.tool = "shell".into();
        s.command = vec!["/bin/zsh".into(), "-l".into()];
        s.kind = SessionKind::Terminal;
        s
    }

    fn sample() -> Vec<SessionInfo> {
        vec![
            session("a1", "/nonexistent/hevy", Status::Idle, 10),
            session("a2", "/nonexistent/hevy", Status::Waiting, 20),
            terminal("t1", "/nonexistent/hevy", 15),
            session("a3", "/nonexistent/hevy", Status::Running, 30),
            session("b1", "/nonexistent/side", Status::Done, 40),
        ]
    }

    fn ids(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn select_several_and_kill_them_together() {
        let sessions = sample();
        let mut l = ListState::new("/home/u");
        // hevy shows: a2 (waiting), a3 (running), a1 (idle), t1; then side: b1.
        l.select("a2");
        // ⌘-click: the selected session joins in.
        l.mark_toggle("a1");
        assert_eq!(l.marked, ["a1", "a2"].map(String::from).into());
        let v = l.view(&sessions, 100);
        assert_eq!(v.marked, 2);
        assert!(
            v.projects[0]
                .agents
                .iter()
                .find(|r| r.id == "a1")
                .unwrap()
                .marked
        );
        assert!(
            !v.projects[0]
                .agents
                .iter()
                .find(|r| r.id == "a3")
                .unwrap()
                .marked
        );
        // Killing one of the marked kills them all, in list order.
        let k = l.kill_list(&sessions, "a1").unwrap();
        assert_eq!(k.title, "Close 2 sessions?");
        assert_eq!(k.warning.as_deref(), Some("1 is still working."));
        assert!(k.confirm);
        let ids: Vec<&str> = k.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["a2", "a1"]);
        assert_eq!(k.items[1].detail, "claude · idle");
        // Killing one that isn't marked kills just it.
        let k = l.kill_list(&sessions, "b1").unwrap();
        assert_eq!(k.items.len(), 1);
        assert_eq!(k.title, "Kill name-b1?");
        // ⌘-click again unmarks.
        l.mark_toggle("a1");
        assert_eq!(l.marked.len(), 1);
        // Shift-click: a range across what's shown, from the selected session.
        l.mark_range(&sessions, "t1");
        assert_eq!(
            l.marked,
            ["a1", "a2", "a3", "b1", "t1"].map(String::from).into(),
            "terminals come after the projects"
        );
        // ⌘A: the selected session's project only.
        l.marked.clear();
        l.select("b1");
        l.mark_all(&sessions);
        assert_eq!(l.marked, ["b1"].map(String::from).into());
        // A plain click drops the selection.
        l.select("a1");
        assert!(l.marked.is_empty());
        // Marks of sessions that are gone are dropped.
        l.mark_toggle("a2");
        let fewer: Vec<SessionInfo> = sessions.iter().filter(|s| s.id != "a2").cloned().collect();
        assert_eq!(l.view(&fewer, 100).marked, 1);
    }

    #[test]
    fn exited_terminals_go_without_a_confirm() {
        let mut sessions = sample();
        sessions[2].state = SessionState::Exited { code: Some(0) };
        let mut l = ListState::new("/home/u");
        assert!(!l.kill_list(&sessions, "t1").unwrap().confirm);
        l.select("t1");
        l.mark_toggle("a1");
        assert!(l.kill_list(&sessions, "t1").unwrap().confirm);
    }

    #[test]
    fn clean_up_lists_ended_and_idle_sessions_of_one_project() {
        let mut sessions = sample();
        sessions[2].state = SessionState::Exited { code: Some(0) };
        let mut stopped = session("a4", "/nonexistent/hevy", Status::Waiting, 50);
        stopped.state = SessionState::Stopped;
        stopped.worktree = Some(harness_core::WorktreeInfo {
            repo: "/nonexistent/hevy".into(),
            branch: "harness/a4".into(),
        });
        sessions.push(stopped);
        let mut l = ListState::new("/home/u");
        let v = l.view(&sessions, 100);
        assert_eq!(
            v.projects[0].cleanable, 2,
            "terminals aren't part of a project"
        );
        assert_eq!(v.projects[1].cleanable, 0);
        let c = l.cleanup_list(&sessions, Path::new("/nonexistent/hevy"));
        assert_eq!(c.title, "Clean up hevy");
        let ids: Vec<&str> = c.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["a1", "a4"]);
        assert_eq!(c.items[1].branch.as_deref(), Some("harness/a4"));
        // Every project is offered to the new-session dialog, whatever the filter.
        l.filter = "name-b1".into();
        let v = l.view(&sessions, 100);
        assert_eq!(v.projects.len(), 1);
        let names: Vec<&str> = v.all_projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["hevy", "side"]);
    }

    fn card(
        id: i64,
        project: Option<&str>,
        text: &str,
        column: Column,
        session: Option<&str>,
    ) -> Todo {
        Todo {
            id,
            project: project.map(PathBuf::from),
            text: text.into(),
            notes: String::new(),
            column,
            position: id,
            created_at: id as u64,
            done_at: None,
            session: session.map(String::from),
            agent: None,
        }
    }

    #[test]
    fn the_board_by_column_with_tags_and_agents() {
        let sessions = sample();
        let hevy = Some("/nonexistent/hevy");
        let mut noted = card(1, hevy, "add a test", Column::Todo, None);
        noted.notes = "for the expired token".into();
        let todos = vec![
            noted,
            card(7, None, "call the bank", Column::Todo, None),
            // a3 is running: working; b1 finished (done, unread).
            card(2, hevy, "fix login redirect", Column::Doing, Some("a3")),
            card(
                3,
                Some("/nonexistent/side"),
                "bump RN",
                Column::Review,
                Some("b1"),
            ),
            card(4, hevy, "ship it", Column::Done, None),
            // Its session was killed: can be started again.
            card(5, hevy, "gone", Column::Review, Some("zzz")),
            // A project with no sessions at all.
            card(6, Some("/nonexistent/new"), "set up CI", Column::Todo, None),
        ];
        let b = board_view(&todos, &sessions, &BoardFilter::All);
        let ids = |c: usize| b.columns[c].cards.iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(b.columns.len(), 4);
        assert_eq!(b.columns[0].label, "To do");
        assert_eq!(ids(0), [1, 6, 7]);
        assert_eq!(ids(1), [2]);
        assert_eq!(ids(2), [3, 5]);
        assert_eq!(ids(3), [4]);
        assert_eq!((b.open, b.review, b.personal), (6, 2, Some(1)));
        let tags: Vec<(&str, usize)> = b.tags.iter().map(|t| (t.name.as_str(), t.count)).collect();
        assert_eq!(tags, [("hevy", 3), ("new", 1), ("side", 1)]);
        let c = &b.columns[0].cards[0];
        assert_eq!(c.tag.as_deref(), Some("hevy"));
        assert_eq!(c.prompt, "add a test\n\nfor the expired token");
        assert!(c.can_start && c.session.is_none());
        assert_eq!(b.columns[0].cards[2].tag, None);
        let working = &b.columns[1].cards[0];
        assert_eq!(working.session_name.as_deref(), Some("name-a3"));
        assert_eq!((working.agent, working.class), (Some("working"), "running"));
        assert!(!working.can_start);
        assert_eq!(b.columns[2].cards[0].agent, Some("finished"));
        assert!(b.columns[2].cards[1].can_start);
        assert_eq!(b.columns[3].cards[0].glyph, "✓");
        // One project's cards, or the personal ones.
        let b = board_view(
            &todos,
            &sessions,
            &BoardFilter::Project("/nonexistent/hevy".into()),
        );
        assert_eq!(b.columns[0].cards.len(), 1);
        assert_eq!(b.columns[2].cards.len(), 1);
        let b = board_view(&todos, &sessions, &BoardFilter::NoProject);
        assert_eq!(b.columns[0].cards[0].id, 7);
        // The sidebar doesn't list board-only projects, but the new-session dialog does.
        let mut l = ListState::new("/home/u");
        let v = l.view_with(&sessions, &todos, 100);
        assert!(v.projects.iter().all(|p| p.name != "new"));
        assert!(v.all_projects.iter().any(|p| p.name == "new"));
    }

    #[test]
    fn groups_by_project_needs_me_first_terminals_on_their_own() {
        let mut st = ListState::new("/nonexistent");
        let sessions = sample();
        let v = st.view(&sessions, 100);
        assert_eq!(v.projects.len(), 2);
        let hevy = &v.projects[0];
        assert_eq!(hevy.name, "hevy");
        assert_eq!(ids(&hevy.agents), ["a2", "a3", "a1"]);
        assert_eq!(
            hevy.count, 3,
            "a terminal isn't part of its folder's project"
        );
        assert_eq!(hevy.waiting, 1);
        assert_eq!(hevy.agents[0].glyph, "!");
        // Terminals: their own section, after the projects.
        assert_eq!(ids(&v.terminals), ["t1"]);
        assert_eq!(v.terminals[0].glyph, "❯");
        assert_eq!(v.terminals[0].tool, "zsh");
        assert_eq!(v.terminals[0].branch, None);
        assert_eq!(v.projects[1].agents[0].class, "done");
        // Shortcuts number the rows top to bottom: projects, then terminals.
        let keys: Vec<_> = hevy
            .agents
            .iter()
            .chain(&v.projects[1].agents)
            .chain(&v.terminals)
            .map(|r| r.shortcut)
            .collect();
        assert_eq!(keys, [Some(1), Some(2), Some(3), Some(4), Some(5)]);
        assert_eq!(st.order(&sessions), ["a2", "a3", "a1", "b1", "t1"]);
        // A terminal selected: no project to offer, nothing about its folder's checkout.
        st.select("t1");
        let v = st.view(&sessions, 100);
        assert_ne!(v.folder, "/nonexistent/hevy");
        assert_ne!(v.chat_folder, "/nonexistent/hevy");
        assert!(v.current.unwrap().place.is_none());
        st.select("a2");
        let v = st.view(&sessions, 100);
        assert_eq!(v.waiting, 1);
        // The first session shown is selected.
        assert_eq!(v.selected.as_deref(), Some("a2"));
        assert_eq!(v.folder, "/nonexistent/hevy");
        assert_eq!(v.current.unwrap().folder, "~/hevy");
    }

    #[test]
    fn filter_folding_and_navigation() {
        let sessions = sample();
        let mut st = ListState::new("");
        st.view(&sessions, 100);
        assert!(st.step(&sessions, 1));
        assert_eq!(st.selected.as_deref(), Some("a3"));
        st.step(&sessions, 10);
        assert_eq!(st.selected.as_deref(), Some("t1"), "terminals come last");
        assert!(!st.step(&sessions, 1));
        assert!(st.nth(&sessions, 4));
        assert_eq!(st.selected.as_deref(), Some("b1"));
        assert!(!st.nth(&sessions, 9));

        st.toggle_project(Path::new("/nonexistent/hevy"));
        let v = st.view(&sessions, 100);
        assert!(v.projects[0].collapsed);
        assert_eq!(v.projects[1].agents[0].shortcut, Some(1));
        assert_eq!(st.order(&sessions), ["b1", "t1"]);
        st.toggle_project(Path::new("/nonexistent/hevy"));

        st.filter = "TERMINAL".into();
        let v = st.view(&sessions, 100);
        assert!(v.projects.is_empty());
        assert_eq!(ids(&v.terminals), ["t1"]);
    }

    #[test]
    fn selection_moves_on_when_the_session_goes() {
        let mut sessions = sample();
        let mut st = ListState::new("");
        st.selected = Some("b1".into());
        st.view(&sessions, 100);
        assert_eq!(st.selected.as_deref(), Some("b1"));
        sessions.retain(|s| s.id != "b1");
        let v = st.view(&sessions, 100);
        assert_eq!(v.selected.as_deref(), Some("a2"));
        let v = st.view(&[], 100);
        assert_eq!(v.selected, None);
        assert!(v.current.is_none());
    }

    #[test]
    fn stopped_and_ended_sessions() {
        let mut a = session("a1", "/nonexistent/p", Status::Running, 1);
        a.state = SessionState::Stopped;
        let mut t = terminal("t1", "/nonexistent/p", 2);
        t.state = SessionState::Exited { code: Some(0) };
        let mut st = ListState::new("");
        let v = st.view(&[a, t], 100);
        let p = &v.projects[0];
        assert_eq!((p.agents[0].glyph, p.agents[0].class), ("·", "stopped"));
        assert_eq!(p.agents[0].age, "stopped");
        assert_eq!(
            (v.terminals[0].class, v.terminals[0].label.as_str()),
            ("ended", "exited (0)")
        );
        assert!(v.current.unwrap().stopped);
    }

    #[test]
    fn checkouts_with_their_sessions_and_past_chats() {
        let now = 100 * 86_400;
        let mut sessions = sample();
        sessions.push(session("w1", "/nonexistent/wt/fix", Status::Running, 50));
        let mut l = ListState::new("/home/u");
        // The worktree's project is hevy (found from its `.git` file on a real disk).
        l.roots.insert(
            PathBuf::from("/nonexistent/wt/fix"),
            PathBuf::from("/nonexistent/hevy"),
        );
        let co = |path: &str, branch: &str, main: bool| Checkout {
            path: path.into(),
            branch: Some(branch.into()),
            main,
            added: 0,
            removed: 0,
            ahead: 0,
            dirty: false,
        };
        let mut fix = co("/nonexistent/wt/fix", "fix-login", false);
        (fix.added, fix.removed, fix.ahead) = (42, 7, 2);
        let past = |id: &str, cwd: &str, project: &str, ended_at: u64| PastChat {
            id: id.into(),
            name: format!("past-{id}"),
            tool: "claude".into(),
            cwd: cwd.into(),
            project: project.into(),
            native_id: Some("n".into()),
            chat: true,
            model: None,
            ended_at,
        };
        let hevy = "/nonexistent/hevy";
        l.set_projects(
            vec![
                ProjectCheckouts {
                    root: hevy.into(),
                    checkouts: vec![
                        co(hevy, "main", true),
                        fix,
                        co("/nonexistent/wt/streaks", "streaks", false),
                    ],
                },
                ProjectCheckouts {
                    root: "/nonexistent/side".into(),
                    checkouts: Vec::new(),
                },
                ProjectCheckouts {
                    root: "/nonexistent/old".into(),
                    checkouts: vec![co("/nonexistent/old", "main", true)],
                },
            ],
            vec![
                past("p1", "/nonexistent/wt/fix", hevy, now - 3600),
                past("p2", "/nonexistent/wt/fix", hevy, now - 60),
                // Its worktree is gone: under the main folder.
                past("p3", "/nonexistent/wt/gone", hevy, now - 7200),
                past("p4", "/nonexistent/hevy/sub", hevy, now - 40 * 86_400),
                past("p5", "/nonexistent/old", "/nonexistent/old", now - 600),
            ],
        );
        let v = l.view(&sessions, now);
        let names: Vec<&str> = v.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["hevy", "side", "old"]);
        let h = &v.projects[0];
        assert!(h.git);
        let labels: Vec<&str> = h.checkouts.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["main", "fix-login", "streaks"]);
        let (main, wt, streaks) = (&h.checkouts[0], &h.checkouts[1], &h.checkouts[2]);
        assert_eq!(ids(&main.agents), ["a2", "a3", "a1"]);
        assert_eq!(ids(&v.terminals), ["t1"]);
        let past_ids = |rows: &[PastRow]| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        assert_eq!(past_ids(&main.past), ["p3"]);
        assert_eq!(past_ids(&main.older), ["p4"]);
        assert!(!main.older_open);
        assert_eq!((wt.changes.as_str(), wt.ahead), ("+42 −7", 2));
        assert_eq!(ids(&wt.agents), ["w1"]);
        assert_eq!(past_ids(&wt.past), ["p2", "p1"]);
        assert_eq!(wt.past[0].when, "1m");
        assert!(main.open && wt.open && !streaks.open);
        // Numbered top to bottom, checkout by checkout.
        assert_eq!(wt.agents[0].shortcut, Some(4));
        assert_eq!(v.projects[1].agents[0].shortcut, Some(5));
        assert_eq!(v.terminals[0].shortcut, Some(6));
        assert_eq!(l.order(&sessions), ["a2", "a3", "a1", "w1", "b1", "t1"]);
        // Only worktrees can be deleted.
        assert!(main.delete.is_none());
        let d = wt.delete.as_ref().unwrap();
        assert_eq!(d.title, "Delete worktree fix-login?");
        assert!(!d.force);
        // Waiting / done sessions are also listed on top, under "Needs you".
        assert_eq!(ids(&v.needs), ["a2", "b1"]);
        // Where a session is: the main folder ("local") or a worktree.
        let place = |l: &ListState, id: &str| {
            let s = sessions.iter().find(|s| s.id == id).unwrap();
            l.current(s).place.unwrap()
        };
        assert_eq!(
            place(&l, "a1"),
            Place {
                worktree: false,
                label: "main".into()
            }
        );
        assert_eq!(
            place(&l, "w1"),
            Place {
                worktree: true,
                label: "fix-login".into()
            }
        );
        // Not a git repo: no checkout header.
        assert!(!v.projects[1].git && !v.projects[1].checkouts[0].head);
        // A project with only past chats.
        assert_eq!(past_ids(&v.projects[2].checkouts[0].past), ["p5"]);
        // "+ New chat" goes to the selected session's checkout.
        l.select("w1");
        assert_eq!(l.view(&sessions, now).chat_folder, "/nonexistent/wt/fix");

        // Folding a checkout takes its sessions out of the order.
        l.toggle_checkout(&sessions, Path::new("/nonexistent/wt/fix"));
        let v = l.view(&sessions, now);
        assert!(!v.projects[0].checkouts[1].open);
        assert_eq!(v.projects[0].checkouts[1].agents[0].shortcut, None);
        assert_eq!(l.order(&sessions), ["a2", "a3", "a1", "b1", "t1"]);
        l.toggle_checkout(&sessions, Path::new("/nonexistent/wt/fix"));
        l.toggle_older(Path::new(hevy));
        assert!(l.view(&sessions, now).projects[0].checkouts[0].older_open);

        // A past chat is shown instead of the panes; a session click leaves it.
        l.open_past("p1");
        let v = l.view(&sessions, now);
        let p = v.past.unwrap();
        assert_eq!(
            (p.name.as_str(), p.branch.as_deref()),
            ("past-p1", Some("fix-login"))
        );
        assert!(p.can_chat);
        assert!(v.projects[0].checkouts[1].past[1].selected);
        l.select("a1");
        assert!(l.view(&sessions, now).past.is_none());

        // Typed into, it's back in the list: selected, and no longer a past chat.
        l.open_past("p1");
        sessions.push(session("p1", "/nonexistent/wt/fix", Status::Running, 60));
        let v = l.view(&sessions, now);
        assert!(v.past.is_none());
        assert_eq!(v.selected.as_deref(), Some("p1"));
        assert_eq!(past_ids(&v.projects[0].checkouts[1].past), ["p2"]);

        // The filter finds past chats too.
        l.filter = "past-p5".into();
        let v = l.view(&sessions, now);
        let names: Vec<&str> = v.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["old"]);
    }

    #[test]
    fn closing_and_deleting_in_bulk() {
        let now = now_secs(); // the lists use the clock (what's "Older" depends on it)
        let hevy = "/nonexistent/hevy";
        let mut sessions = sample();
        sessions.push(session("w1", "/nonexistent/wt/fix", Status::Done, 50));
        sessions.push(session("w2", "/nonexistent/wt/fix", Status::Running, 55));
        let mut l = ListState::new("/home/u");
        l.roots
            .insert(PathBuf::from("/nonexistent/wt/fix"), PathBuf::from(hevy));
        let co = |path: &str, branch: &str, main: bool| Checkout {
            path: path.into(),
            branch: Some(branch.into()),
            main,
            added: 0,
            removed: 0,
            ahead: 0,
            dirty: false,
        };
        let past = |id: &str, cwd: &str, ended_at: u64| PastChat {
            id: id.into(),
            name: format!("past-{id}"),
            tool: "claude".into(),
            cwd: cwd.into(),
            project: hevy.into(),
            native_id: Some("n".into()),
            chat: true,
            model: None,
            ended_at,
        };
        l.set_projects(
            vec![ProjectCheckouts {
                root: hevy.into(),
                checkouts: vec![
                    co(hevy, "main", true),
                    co("/nonexistent/wt/fix", "fix-login", false),
                ],
            }],
            vec![
                past("p1", "/nonexistent/wt/fix", now - 60),
                past("p2", hevy, now - 3600),
            ],
        );
        let ids = |k: &KillList| {
            let mut v: Vec<String> = k.items.iter().map(|i| i.id.clone()).collect();
            v.extend(k.past.iter().map(|p| format!("past:{}", p.id)));
            v
        };

        // ⌘-click past chats and sessions together.
        l.select("a1");
        l.mark_toggle("p2");
        l.mark_toggle("w1");
        let v = l.view(&sessions, now);
        assert_eq!(v.marked, 3);
        assert!(v.projects[0].checkouts[0].past[0].marked);
        let k = l.kill_list(&sessions, "p2").unwrap();
        assert_eq!(ids(&k), ["a1", "w1", "past:p2"]);
        assert_eq!(k.title, "Close 2 sessions and delete 1 past chat?");
        assert_eq!(k.lines.len(), 2);
        assert!(k.lines[1].contains("can't be undone"));
        assert_eq!(k.warning, None);
        // Just the sessions, or just the past chats, of the selection.
        assert_eq!(ids(&l.marked_list(&sessions, true, false)), ["a1", "w1"]);
        let k = l.marked_list(&sessions, false, true);
        assert_eq!(
            (ids(&k), k.title.as_str()),
            (vec!["past:p2".to_string()], "Delete the past chat past-p2?")
        );
        // Shift-click goes through past chats too: from a1 (main) to w1 (the worktree).
        l.marked.clear();
        l.mark_range(&sessions, "p1");
        assert_eq!(
            l.marked,
            ["a1", "p2", "w2", "w1", "p1"].map(String::from).into()
        );
        // A past chat alone.
        l.marked.clear();
        let k = l.kill_list(&sessions, "p1").unwrap();
        assert_eq!(ids(&k), ["past:p1"]);
        assert!(k.confirm);

        // On a checkout, and on the whole project.
        let fix = Path::new("/nonexistent/wt/fix");
        let k = l.here_list(&sessions, fix, Here::All);
        assert_eq!(ids(&k), ["w1", "w2"]);
        assert_eq!(k.title, "Close every session in worktree fix-login?");
        assert_eq!(k.warning.as_deref(), Some("1 is still working."));
        let k = l.here_list(&sessions, fix, Here::Idle);
        assert_eq!(
            ids(&k),
            ["w1"],
            "finished, even unread; never one that's working"
        );
        assert_eq!(ids(&l.here_list(&sessions, fix, Here::Past)), ["past:p1"]);
        let k = l.here_list(&sessions, Path::new(hevy), Here::Idle);
        assert_eq!(
            ids(&k),
            ["a1", "w1"],
            "never waiting, running or a live terminal"
        );
        assert_eq!(k.title, "Close the idle and finished sessions in hevy?");
        let k = l.here_list(&sessions, Path::new(hevy), Here::Past);
        assert_eq!(ids(&k), ["past:p2", "past:p1"]);
        assert_eq!(
            l.here_list(&sessions, Path::new(hevy), Here::All)
                .warning
                .as_deref(),
            Some("3 are still working.")
        );
        // The filter doesn't hide anything from them.
        l.filter = "nothing matches".into();
        assert_eq!(ids(&l.here_list(&sessions, fix, Here::All)), ["w1", "w2"]);
    }

    #[test]
    fn deleting_a_worktree_says_what_happens() {
        let mut c = Checkout {
            path: "/w/fix".into(),
            branch: Some("fix-login".into()),
            main: false,
            added: 0,
            removed: 0,
            ahead: 0,
            dirty: false,
        };
        let d = delete_prompt(&c, 0);
        assert_eq!(
            d.lines,
            ["Its folder is removed; the branch fix-login and its commits are kept."]
        );
        assert_eq!(
            (d.warning, d.button.as_str(), d.force),
            (None, "Delete worktree", false)
        );

        (c.added, c.removed, c.ahead, c.dirty) = (12, 3, 2, true);
        let d = delete_prompt(&c, 1);
        assert_eq!(
            d.lines[1..],
            [
                "1 session running in it will be closed (kept as a past chat).",
                "2 commits aren't pushed (they stay on the branch).",
            ]
        );
        assert_eq!(
            d.warning.as_deref(),
            Some("It has uncommitted changes (+12 −3, maybe new files too): they will be lost.")
        );
        assert_eq!(
            (d.button.as_str(), d.force),
            ("Delete and lose changes", true)
        );

        // Only new files; a detached HEAD.
        (c.added, c.removed, c.ahead, c.branch) = (0, 0, 1, None);
        let d = delete_prompt(&c, 3);
        assert_eq!(d.title, "Delete worktree fix?");
        assert!(d.lines[0].contains("isn't on a branch"));
        assert!(d.lines[1].starts_with("3 sessions"));
        assert_eq!(
            d.lines[2],
            "1 commit isn't pushed (it stays on the branch)."
        );
        assert_eq!(
            d.warning.as_deref(),
            Some("It has uncommitted changes (new files): they will be lost.")
        );
    }

    #[test]
    fn when_a_past_chat_ended() {
        let now = 1_000 * 86_400;
        assert_eq!(past_when(now - 300, now), "5m");
        assert_eq!(past_when(now - 3 * 3600, now), "3h");
        let day = past_when(now - 3 * 86_400, now);
        assert!(["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"].contains(&day.as_str()));
        let date = past_when(now - 30 * 86_400, now);
        assert!(date.split(' ').count() == 2, "{date}");
    }

    #[test]
    fn mcp_bar_lists_the_sessions_servers() {
        let s = session("a1", "/nonexistent/p", Status::Idle, 1);
        let server = |name: &str, health: McpHealth, sessions: &[&str]| McpServerInfo {
            key: name.into(),
            name: name.into(),
            kind: "stdio".into(),
            target: "x".into(),
            origins: Vec::new(),
            health,
            checking: false,
            checked_at: None,
            sessions: sessions.iter().map(|s| s.to_string()).collect(),
        };
        let report = McpReport {
            servers: vec![
                server(
                    "github",
                    McpHealth::Ok {
                        tools: Vec::new(),
                        latency_ms: 5,
                    },
                    &["a1"],
                ),
                server(
                    "exa",
                    McpHealth::NeedsAuth {
                        detail: "401".into(),
                    },
                    &["a1"],
                ),
                server("other", McpHealth::Disabled, &["a1"]),
                server(
                    "elsewhere",
                    McpHealth::Failing {
                        error: "x".into(),
                        latency_ms: None,
                    },
                    &["zz"],
                ),
            ],
            config_errors: Vec::new(),
        };
        let bar = mcp_bar(Some(&report), Some(&s)).unwrap();
        let texts: Vec<_> = bar
            .items
            .iter()
            .map(|i| (i.glyph, i.text.as_str()))
            .collect();
        assert_eq!(texts, [("✓", "github (0)"), ("⚠", "exa (needs auth)")]);
        let t = terminal("t1", "/nonexistent/p", 1);
        assert!(mcp_bar(Some(&report), Some(&t)).is_none());
        let other = session("b9", "/nonexistent/p", Status::Idle, 1);
        let bar = mcp_bar(Some(&report), Some(&other)).unwrap();
        assert_eq!(bar.empty.as_deref(), Some("no MCP servers for claude here"));
    }
}
