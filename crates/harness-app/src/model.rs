//! What the app's window shows, computed from the daemon's session list: sessions grouped
//! by project, the selected session's header and its MCP bar. The web page only draws
//! this; every rule (order, grouping, filter, selection) lives here so it can be tested.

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
    pub terminals: Vec<Row>,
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
    pub projects: Vec<ProjectView>,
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectRef {
    pub root: String,
    pub name: String,
}

/// Sessions to kill together, for the confirm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KillList {
    pub title: String,
    pub items: Vec<KillItem>,
    /// Ask first (false: only exited terminals, nothing to lose).
    pub confirm: bool,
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
        let mut by_age: Vec<&SessionInfo> = sessions.iter().collect();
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

    /// Ids in the order they're shown (folded projects left out): what ⌘↑/⌘↓ and ⌘1–⌘9
    /// go through.
    pub fn order(&mut self, sessions: &[SessionInfo]) -> Vec<String> {
        let collapsed = self.collapsed.clone();
        self.groups(sessions)
            .into_iter()
            .filter(|(root, _, _)| !collapsed.contains(root))
            .flat_map(|(_, _, shown)| shown.into_iter().map(|s| s.id.clone()))
            .collect()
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
                self.selected = Some(id.clone());
                true
            }
            None => false,
        }
    }

    /// A plain click: select one session, dropping the multi-selection.
    pub fn select(&mut self, id: &str) {
        self.selected = Some(id.to_string());
        self.marked.clear();
    }

    /// ⌘-click: add or remove `id` (the session already selected joins in, as in Finder).
    pub fn mark_toggle(&mut self, id: &str) {
        if self.marked.is_empty() {
            if let Some(sel) = self.selected.clone() {
                self.marked.insert(sel);
            }
        }
        if !self.marked.remove(id) {
            self.marked.insert(id.to_string());
        }
    }

    /// Shift-click: everything shown from the selected session to `id`.
    pub fn mark_range(&mut self, sessions: &[SessionInfo], id: &str) {
        let order = self.order(sessions);
        let Some(to) = order.iter().position(|x| x == id) else {
            return;
        };
        let from = self
            .selected
            .as_ref()
            .and_then(|s| order.iter().position(|x| x == s))
            .unwrap_or(to);
        let (a, b) = (from.min(to), from.max(to));
        self.marked = order[a..=b].iter().cloned().collect();
    }

    /// ⌘A: every session shown in the selected session's project.
    pub fn mark_all(&mut self, sessions: &[SessionInfo]) {
        let Some(root) = self
            .selected
            .as_ref()
            .and_then(|id| sessions.iter().find(|s| &s.id == id))
            .map(|s| s.cwd.clone())
        else {
            return;
        };
        let root = self.root_of(&root);
        let shown: Vec<String> = self
            .groups(sessions)
            .into_iter()
            .filter(|(r, _, _)| *r == root)
            .flat_map(|(_, _, shown)| shown.into_iter().map(|s| s.id.clone()))
            .collect();
        self.marked = shown.into_iter().collect();
    }

    /// What "Kill" on session `id` kills: the whole multi-selection if `id` is in it, else
    /// just `id`. In list order.
    pub fn kill_list(&mut self, sessions: &[SessionInfo], id: &str) -> Option<KillList> {
        let ids: Vec<String> = if self.marked.len() > 1 && self.marked.contains(id) {
            self.order(sessions)
                .into_iter()
                .filter(|x| self.marked.contains(x))
                .collect()
        } else {
            vec![id.to_string()]
        };
        let found: Vec<&SessionInfo> = ids
            .iter()
            .filter_map(|id| sessions.iter().find(|s| &s.id == id))
            .collect();
        if found.is_empty() {
            return None;
        }
        let n = found.len();
        Some(KillList {
            title: if n == 1 {
                format!("Kill {}?", found[0].name)
            } else {
                format!("Kill {n} sessions?")
            },
            confirm: found.iter().any(|s| kill_needs_confirm(s)),
            items: found.into_iter().map(KillItem::of).collect(),
        })
    }

    /// "Clean up" for the project at `root`: what it proposes, in list order.
    pub fn cleanup_list(&mut self, sessions: &[SessionInfo], root: &Path) -> KillList {
        let mut found: Vec<&SessionInfo> = sessions
            .iter()
            .filter(|s| cleanup_candidate(s) && self.root_of(&s.cwd) == root)
            .collect();
        found.sort_by(|a, b| display_order(a, b));
        KillList {
            title: format!("Clean up {}", project_name(root)),
            confirm: true,
            items: found.into_iter().map(KillItem::of).collect(),
        }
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
        }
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
        self.fix_selection(sessions);
        self.marked
            .retain(|id| sessions.iter().any(|s| &s.id == id));
        let marked = self.marked.clone();
        let mut all_projects = Vec::new();
        let collapsed = self.collapsed.clone();
        let mut shortcut = 0usize;
        let mut projects = Vec::new();
        let filtering = !self.filter.trim().is_empty();
        let groups = self.groups(sessions);
        for (root, all, shown) in groups {
            all_projects.push(ProjectRef {
                root: root.display().to_string(),
                name: project_name(&root),
            });
            if filtering && shown.is_empty() {
                continue;
            }
            let folded = collapsed.contains(&root);
            let mut row = |s: &SessionInfo| {
                let (glyph, class) = glyph(s);
                let key = if folded {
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
                }
            };
            let (terms, agents): (Vec<&SessionInfo>, Vec<&SessionInfo>) =
                shown.iter().partition(|s| s.is_terminal());
            let agents: Vec<Row> = agents.into_iter().map(&mut row).collect();
            let terminals: Vec<Row> = terms.into_iter().map(&mut row).collect();
            projects.push(ProjectView {
                root: root.display().to_string(),
                name: project_name(&root),
                collapsed: folded,
                waiting: all.iter().filter(|s| is_waiting(s)).count(),
                count: all.len(),
                cleanable: all.iter().filter(|s| cleanup_candidate(s)).count(),
                agents,
                terminals,
            });
        }
        let current_session = self
            .selected
            .as_ref()
            .and_then(|id| sessions.iter().find(|s| &s.id == id));
        let current = current_session.map(|s| self.current(s));
        let folder = match current_session {
            Some(s) => self.root_of(&s.cwd).display().to_string(),
            None => dirs::home_dir()
                .map(|h| h.display().to_string())
                .unwrap_or_else(|| "/".into()),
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
        ListView {
            projects,
            selected: self.selected.clone(),
            current,
            waiting: sessions.iter().filter(|s| is_waiting(s)).count(),
            total: sessions.len(),
            folder,
            all_projects,
            marked: self.marked.len(),
            home: self.home.clone(),
        }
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
        assert_eq!(k.title, "Kill 2 sessions?");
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
        assert_eq!(l.marked, ["a1", "a2", "a3", "t1"].map(String::from).into());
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
        assert_eq!(v.projects[0].cleanable, 3);
        assert_eq!(v.projects[1].cleanable, 0);
        let c = l.cleanup_list(&sessions, Path::new("/nonexistent/hevy"));
        assert_eq!(c.title, "Clean up hevy");
        let ids: Vec<&str> = c.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["a1", "a4", "t1"]);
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
    fn groups_by_project_needs_me_first_terminals_last() {
        let mut st = ListState::new("/nonexistent");
        let v = st.view(&sample(), 100);
        assert_eq!(v.projects.len(), 2);
        let hevy = &v.projects[0];
        assert_eq!(hevy.name, "hevy");
        assert_eq!(ids(&hevy.agents), ["a2", "a3", "a1"]);
        assert_eq!(ids(&hevy.terminals), ["t1"]);
        assert_eq!(hevy.waiting, 1);
        assert_eq!(hevy.agents[0].glyph, "!");
        assert_eq!(hevy.terminals[0].glyph, "❯");
        assert_eq!(hevy.terminals[0].tool, "zsh");
        assert_eq!(v.projects[1].agents[0].class, "done");
        // Shortcuts number the rows top to bottom across projects.
        let keys: Vec<_> = hevy
            .agents
            .iter()
            .chain(&hevy.terminals)
            .chain(&v.projects[1].agents)
            .map(|r| r.shortcut)
            .collect();
        assert_eq!(keys, [Some(1), Some(2), Some(3), Some(4), Some(5)]);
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
        assert_eq!(st.selected.as_deref(), Some("b1"));
        assert!(!st.step(&sessions, 1));
        assert!(st.nth(&sessions, 4));
        assert_eq!(st.selected.as_deref(), Some("t1"));
        assert!(!st.nth(&sessions, 9));

        st.toggle_project(Path::new("/nonexistent/hevy"));
        let v = st.view(&sessions, 100);
        assert!(v.projects[0].collapsed);
        assert_eq!(v.projects[1].agents[0].shortcut, Some(1));
        assert_eq!(st.order(&sessions), ["b1"]);
        st.toggle_project(Path::new("/nonexistent/hevy"));

        st.filter = "TERMINAL".into();
        let v = st.view(&sessions, 100);
        assert_eq!(v.projects.len(), 1);
        assert_eq!(ids(&v.projects[0].terminals), ["t1"]);
        assert!(v.projects[0].agents.is_empty());
        assert_eq!(v.projects[0].count, 4);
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
            (p.terminals[0].class, p.terminals[0].label.as_str()),
            ("ended", "exited (0)")
        );
        assert!(v.current.unwrap().stopped);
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
