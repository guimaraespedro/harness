//! The board (M9): cards in four columns (to do, in progress, to review, done), each
//! optionally tagged with a project. A card can be a plain note to self, or start an agent:
//! then it moves along by itself as the agent works and finishes. Shared by the daemon, the
//! terminal dashboard, the Mac app and `harness todo`, so they can't disagree.
//!
//! (Cards are called "to-dos" in the code and the protocol: `Todo`, `TodoOp`.)

use crate::listing::project_name;
use crate::session::{SessionInfo, SessionState, Status};
use crate::title::title_from_prompt;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A column of the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    #[default]
    Todo,
    Doing,
    Review,
    Done,
}

impl Column {
    pub const ALL: [Column; 4] = [Column::Todo, Column::Doing, Column::Review, Column::Done];

    /// Its heading.
    pub fn label(self) -> &'static str {
        match self {
            Column::Todo => "To do",
            Column::Doing => "In progress",
            Column::Review => "To review",
            Column::Done => "Done",
        }
    }

    /// Its name on the command line and in JSON.
    pub fn key(self) -> &'static str {
        match self {
            Column::Todo => "todo",
            Column::Doing => "doing",
            Column::Review => "review",
            Column::Done => "done",
        }
    }

    /// From a command-line name (`todo`, `doing`/`progress`, `review`, `done`).
    pub fn parse(s: &str) -> Option<Column> {
        match s
            .trim()
            .to_lowercase()
            .replace(['-', '_', ' '], "")
            .as_str()
        {
            "todo" | "open" => Some(Column::Todo),
            "doing" | "inprogress" | "progress" => Some(Column::Doing),
            "review" | "toreview" => Some(Column::Review),
            "done" => Some(Column::Done),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        Column::ALL.iter().position(|c| *c == self).unwrap_or(0)
    }
}

/// What a card's agent was last seen doing. When it changes, the card moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStep {
    /// Working, or waiting for the user: the card belongs in "In progress".
    Working,
    /// Finished its turn, or not running any more: "To review".
    Finished,
}

impl AgentStep {
    pub fn column(self) -> Column {
        match self {
            AgentStep::Working => Column::Doing,
            AgentStep::Finished => Column::Review,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            AgentStep::Working => "working",
            AgentStep::Finished => "finished",
        }
    }

    pub fn parse(s: &str) -> Option<AgentStep> {
        match s {
            "working" => Some(AgentStep::Working),
            "finished" => Some(AgentStep::Finished),
            _ => None,
        }
    }
}

/// One card. Stored in harness's database, never in a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub id: i64,
    /// The project it's tagged with (a project's root folder), if any.
    #[serde(default)]
    pub project: Option<PathBuf>,
    /// Its title.
    pub text: String,
    /// More details (several lines), sent to the agent with the title.
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub column: Column,
    /// Order within its column (lower first).
    pub position: i64,
    /// Unix time (seconds).
    pub created_at: u64,
    /// When it went to "Done".
    #[serde(default)]
    pub done_at: Option<u64>,
    /// The session started for it ("Start"). Cleared when that session is killed.
    #[serde(default)]
    pub session: Option<String>,
    /// What its agent was doing when the card last moved by itself.
    #[serde(default)]
    pub agent: Option<AgentStep>,
}

impl Todo {
    pub fn done(&self) -> bool {
        self.column == Column::Done
    }
}

/// The session a card was started in, if it's still around.
pub fn linked_session<'a>(t: &Todo, sessions: &'a [SessionInfo]) -> Option<&'a SessionInfo> {
    let id = t.session.as_deref()?;
    sessions.iter().find(|s| s.id == id)
}

/// What a session started for a card is doing:
/// - working or waiting for the user → *working*;
/// - finished its turn (unread or already seen), or not running any more (ended, or
///   stopped by a daemon restart) → *finished*.
///
/// A session that has just started and not finished anything yet counts as working.
pub fn session_step(s: &SessionInfo) -> AgentStep {
    match (&s.state, s.status) {
        (SessionState::Running, Status::Running | Status::Waiting) => AgentStep::Working,
        (SessionState::Running, Status::Done) => AgentStep::Finished,
        (SessionState::Running, Status::Idle) if s.finished_turn => AgentStep::Finished,
        (SessionState::Running, Status::Idle) => AgentStep::Working,
        (SessionState::Exited { .. } | SessionState::Stopped, _) => AgentStep::Finished,
    }
}

/// What a card shows about its agent: `working`, `needs you`, `finished`, `ended`…
pub fn agent_label(s: &SessionInfo) -> &'static str {
    match (&s.state, s.status) {
        (SessionState::Running, Status::Waiting) => "needs you",
        (SessionState::Running, _) if session_step(s) == AgentStep::Working => "working",
        (SessionState::Running, _) => "finished",
        (SessionState::Exited { .. }, _) => "ended",
        (SessionState::Stopped, _) => "stopped",
    }
}

/// What a card's agent is doing now (`None`: it has none).
pub fn agent_step(t: &Todo, sessions: &[SessionInfo]) -> Option<AgentStep> {
    linked_session(t, sessions).map(session_step)
}

/// Where a card should move by itself, if anywhere: when its agent starts working again
/// it goes to "In progress", when the agent finishes to "To review". It only moves when
/// what the agent does *changes*, so a card the user dragged elsewhere stays there until
/// the agent's next step. Done cards never move by themselves.
pub fn auto_move(t: &Todo, sessions: &[SessionInfo]) -> Option<(Column, AgentStep)> {
    if t.done() {
        return None;
    }
    let step = agent_step(t, sessions)?;
    (t.agent != Some(step)).then_some((step.column(), step))
}

/// "Start" is offered for cards that aren't done and have no agent yet.
pub fn can_start(t: &Todo, sessions: &[SessionInfo]) -> bool {
    !t.done() && linked_session(t, sessions).is_none()
}

/// Which cards the board shows.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", content = "project", rename_all = "snake_case")]
pub enum BoardFilter {
    #[default]
    All,
    /// Cards without a project.
    NoProject,
    /// Cards tagged with this project.
    Project(PathBuf),
}

impl BoardFilter {
    pub fn matches(&self, t: &Todo) -> bool {
        match self {
            BoardFilter::All => true,
            BoardFilter::NoProject => t.project.is_none(),
            BoardFilter::Project(p) => t.project.as_deref() == Some(p.as_path()),
        }
    }

    /// The project a card added under this filter gets.
    pub fn project(&self) -> Option<PathBuf> {
        match self {
            BoardFilter::Project(p) => Some(p.clone()),
            _ => None,
        }
    }

    /// Next / previous in `All`, each project (as listed), `No project`.
    pub fn step(&self, projects: &[PathBuf], delta: isize) -> BoardFilter {
        let mut all = vec![BoardFilter::All];
        all.extend(projects.iter().cloned().map(BoardFilter::Project));
        all.push(BoardFilter::NoProject);
        let i = all.iter().position(|f| f == self).unwrap_or(0) as isize;
        let n = all.len() as isize;
        all.swap_remove(((i + delta).rem_euclid(n)) as usize)
    }

    /// `All`, `No project`, or the project's name.
    pub fn label(&self) -> String {
        match self {
            BoardFilter::All => "All".into(),
            BoardFilter::NoProject => "No project".into(),
            BoardFilter::Project(p) => project_name(p),
        }
    }
}

/// A column's cards, in order, that match `filter`.
pub fn column_cards<'a>(todos: &'a [Todo], column: Column, filter: &BoardFilter) -> Vec<&'a Todo> {
    let mut out: Vec<&Todo> = todos
        .iter()
        .filter(|t| t.column == column && filter.matches(t))
        .collect();
    out.sort_by_key(|t| (t.position, t.id));
    out
}

/// The projects cards are tagged with, by name.
pub fn board_projects(todos: &[Todo]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in todos.iter().filter_map(|t| t.project.as_ref()) {
        if !out.contains(p) {
            out.push(p.clone());
        }
    }
    out.sort_by_key(|p| (project_name(p).to_lowercase(), p.clone()));
    out
}

/// A project tag's colour: one of [`TAG_COLORS`], the same for a project everywhere.
pub fn tag_color(project: &Path) -> usize {
    // FNV-1a: stable across runs and platforms.
    let mut h: u32 = 0x811c_9dc5;
    for b in project.to_string_lossy().bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    (h as usize) % TAG_COLORS
}

/// How many tag colours there are.
pub const TAG_COLORS: usize = 8;

/// `ids` (in order) with `id` moved before `before` (`None`: to the end).
pub fn reorder(ids: &[i64], id: i64, before: Option<i64>) -> Vec<i64> {
    let mut out: Vec<i64> = ids.iter().copied().filter(|x| *x != id).collect();
    let at = before
        .and_then(|b| out.iter().position(|x| *x == b))
        .unwrap_or(out.len());
    out.insert(at, id);
    out
}

/// What a session started for a card is called: a short title from its text.
pub fn session_name(text: &str) -> String {
    title_from_prompt(text).unwrap_or_else(|| {
        let t: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() {
            "to-do".into()
        } else {
            t
        }
    })
}

/// The first prompt of a session started for a card: its title, then its notes.
pub fn start_prompt(t: &Todo) -> String {
    let notes = t.notes.trim();
    if notes.is_empty() {
        t.text.clone()
    } else {
        format!("{}\n\n{notes}", t.text)
    }
}

/// A card's title, cleaned up: one line, trimmed. `None` if nothing is left.
pub fn clean_text(text: &str) -> Option<String> {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!t.is_empty()).then_some(t)
}

/// A card's notes, cleaned up: trailing spaces and blank lines at the ends removed.
pub fn clean_notes(notes: &str) -> String {
    let lines: Vec<&str> = notes.lines().map(str::trim_end).collect();
    lines.join("\n").trim_matches('\n').to_string()
}

/// What can be done to the board (`Request::Todo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TodoOp {
    /// Add a card at the end of a column.
    Add {
        #[serde(default)]
        project: Option<PathBuf>,
        text: String,
        #[serde(default)]
        notes: String,
        #[serde(default)]
        column: Column,
    },
    /// Change its title and notes.
    Edit {
        id: i64,
        text: String,
        notes: String,
    },
    /// Tag it with a project (`None`: no project).
    Tag {
        id: i64,
        #[serde(default)]
        project: Option<PathBuf>,
    },
    /// Move it into `column`, before card `before` (`None`: at the end).
    Move {
        id: i64,
        column: Column,
        #[serde(default)]
        before: Option<i64>,
    },
    /// Done: to the top of "Done". Not done: back to the end of "To do".
    Done { id: i64, done: bool },
    /// Delete it (no confirm).
    Delete { id: i64 },
    /// Delete these cards, if they're done ("Clear" on the Done column).
    ClearDone { ids: Vec<i64> },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionKind;

    fn card(id: i64, column: Column, pos: i64, session: Option<&str>) -> Todo {
        Todo {
            id,
            project: Some(PathBuf::from("/p")),
            text: format!("t{id}"),
            notes: String::new(),
            column,
            position: pos,
            created_at: id as u64,
            done_at: None,
            session: session.map(String::from),
            agent: None,
        }
    }

    fn session(state: SessionState, status: Status, finished_turn: bool) -> SessionInfo {
        SessionInfo {
            id: "s1".into(),
            name: "fix-login".into(),
            tool: "claude".into(),
            cwd: PathBuf::from("/p"),
            command: vec!["claude".into()],
            created_at: 0,
            state,
            attached: 0,
            status,
            status_since: 0,
            native_id: None,
            model: None,
            args: Vec::new(),
            auto_title: false,
            worktree: None,
            kind: SessionKind::Agent,
            finished_turn,
            chat: false,
        }
    }

    #[test]
    fn what_the_agent_is_doing() {
        use SessionState::*;
        use Status as S;
        let st = |state, status, fin| session_step(&session(state, status, fin));
        // Just started with its prompt: working.
        assert_eq!(st(Running, S::Idle, false), AgentStep::Working);
        assert_eq!(st(Running, S::Running, false), AgentStep::Working);
        assert_eq!(st(Running, S::Waiting, true), AgentStep::Working);
        // Finished: unread, or already looked at.
        assert_eq!(st(Running, S::Done, true), AgentStep::Finished);
        assert_eq!(st(Running, S::Idle, true), AgentStep::Finished);
        // Asked to do more: working again.
        assert_eq!(st(Running, S::Running, true), AgentStep::Working);
        // Not running any more.
        assert_eq!(
            st(Exited { code: Some(0) }, S::Idle, false),
            AgentStep::Finished
        );
        assert_eq!(st(Stopped, S::Running, false), AgentStep::Finished);
        let label = |state, status, fin| agent_label(&session(state, status, fin));
        assert_eq!(label(Running, S::Idle, false), "working");
        assert_eq!(label(Running, S::Waiting, true), "needs you");
        assert_eq!(label(Running, S::Idle, true), "finished");
        assert_eq!(label(Exited { code: None }, S::Idle, true), "ended");
    }

    #[test]
    fn a_card_moves_when_its_agent_changes_step() {
        use Status as S;
        let working = [session(SessionState::Running, S::Running, false)];
        let finished = [session(SessionState::Running, S::Done, true)];
        // Just started: it was put in "In progress" as working; nothing to do.
        let mut t = card(1, Column::Doing, 0, Some("s1"));
        t.agent = Some(AgentStep::Working);
        assert_eq!(auto_move(&t, &working), None);
        // The agent finished: to review.
        assert_eq!(
            auto_move(&t, &finished),
            Some((Column::Review, AgentStep::Finished))
        );
        t.column = Column::Review;
        t.agent = Some(AgentStep::Finished);
        // The user dragged it back to "To do": it stays there…
        t.column = Column::Todo;
        assert_eq!(auto_move(&t, &finished), None);
        // …until the agent works again.
        assert_eq!(
            auto_move(&t, &working),
            Some((Column::Doing, AgentStep::Working))
        );
        // Done cards never move; cards without an agent neither.
        t.column = Column::Done;
        assert_eq!(auto_move(&t, &working), None);
        assert_eq!(auto_move(&card(2, Column::Todo, 0, None), &working), None);
        // Its session was killed (gone from the list): nothing to follow.
        assert_eq!(auto_move(&card(3, Column::Doing, 0, Some("s1")), &[]), None);
    }

    #[test]
    fn starting() {
        let running = [session(SessionState::Running, Status::Running, false)];
        assert!(can_start(&card(1, Column::Todo, 0, None), &running));
        assert!(can_start(
            &card(1, Column::Review, 0, Some("gone")),
            &running
        ));
        assert!(!can_start(&card(1, Column::Doing, 0, Some("s1")), &running));
        assert!(!can_start(&card(1, Column::Done, 0, None), &running));
        let mut t = card(1, Column::Todo, 0, None);
        t.text = "fix login".into();
        assert_eq!(start_prompt(&t), "fix login");
        t.notes = "only the redirect\nnot the form".into();
        assert_eq!(
            start_prompt(&t),
            "fix login\n\nonly the redirect\nnot the form"
        );
    }

    #[test]
    fn columns_filters_and_tags() {
        let mut personal = card(5, Column::Todo, 1, None);
        personal.project = None;
        let mut other = card(6, Column::Todo, 2, None);
        other.project = Some(PathBuf::from("/a/zeta"));
        let todos = vec![
            card(1, Column::Todo, 3, None),
            card(2, Column::Todo, 0, None),
            card(3, Column::Done, 0, None),
            personal,
            other,
        ];
        let ids = |v: Vec<&Todo>| v.iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(
            ids(column_cards(&todos, Column::Todo, &BoardFilter::All)),
            [2, 5, 6, 1]
        );
        let p = BoardFilter::Project("/p".into());
        assert_eq!(ids(column_cards(&todos, Column::Todo, &p)), [2, 1]);
        assert_eq!(
            ids(column_cards(&todos, Column::Todo, &BoardFilter::NoProject)),
            [5]
        );
        assert_eq!(ids(column_cards(&todos, Column::Done, &p)), [3]);
        let projects = board_projects(&todos);
        assert_eq!(projects, [PathBuf::from("/p"), "/a/zeta".into()]);
        // Cycling the filter: All, each project, No project, back to All.
        let f = BoardFilter::All.step(&projects, 1);
        assert_eq!(f, p);
        assert_eq!(f.label(), "p");
        let f = f.step(&projects, 1).step(&projects, 1);
        assert_eq!(f, BoardFilter::NoProject);
        assert_eq!(f.step(&projects, 1), BoardFilter::All);
        assert_eq!(BoardFilter::All.step(&projects, -1), BoardFilter::NoProject);
        assert_eq!(p.project(), Some(PathBuf::from("/p")));
        assert_eq!(BoardFilter::All.project(), None);
        // Tag colours are stable.
        assert_eq!(tag_color(Path::new("/p")), tag_color(Path::new("/p")));
        assert!(tag_color(Path::new("/a/zeta")) < TAG_COLORS);
    }

    #[test]
    fn reordering() {
        assert_eq!(reorder(&[1, 2, 3], 3, Some(1)), [3, 1, 2]);
        assert_eq!(reorder(&[1, 2, 3], 1, Some(3)), [2, 1, 3]);
        assert_eq!(reorder(&[1, 2, 3], 1, None), [2, 3, 1]);
        // From another column.
        assert_eq!(reorder(&[1, 2, 3], 7, Some(2)), [1, 7, 2, 3]);
        assert_eq!(reorder(&[1, 2], 7, Some(99)), [1, 2, 7]);
    }

    #[test]
    fn names_and_text() {
        assert_eq!(session_name("fix login redirect"), "fix login redirect");
        assert_eq!(
            session_name("make the login page redirect to the dashboard after signing in"),
            "make the login page redirect to the…"
        );
        assert_eq!(session_name("??"), "??");
        assert_eq!(clean_text("  two\n lines "), Some("two lines".into()));
        assert_eq!(clean_text(" \n "), None);
        assert_eq!(clean_notes("\n a  \nb\n\n"), " a\nb");
        assert_eq!(Column::parse("In progress"), Some(Column::Doing));
        assert_eq!(Column::parse("to-review"), Some(Column::Review));
        assert_eq!(Column::parse("nope"), None);
    }
}
