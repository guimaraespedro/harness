//! Catch up (M10) in the app: which sessions the summary panel is about and what it shows,
//! and the resizable left pane (how wide it may be, and remembering it).

use crate::model::glyph;
use crate::panes::Layout;
use harness_core::listing::{display_order, matches_filter, project_name, project_root};
use harness_core::summary::{for_session, panel_order, SessionSummary, SummaryLine, SummaryState};
use harness_core::{format_age, SessionInfo};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The open summary panel: a project's sessions (the button above the list) or one
/// session (the button in its header).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Panel {
    pub title: String,
    pub single: bool,
    /// Newest activity first, fixed when it was opened (so nothing jumps).
    pub ids: Vec<String>,
}

impl Panel {
    /// The sessions shown in the list for the project at `root` (with `filter`).
    pub fn project(sessions: &[SessionInfo], root: &Path, filter: &str) -> Option<Self> {
        let needle = filter.trim().to_lowercase();
        let mut shown: Vec<&SessionInfo> = sessions
            .iter()
            // Terminals belong to no project.
            .filter(|s| !s.is_terminal() && project_root(&s.cwd) == root)
            .filter(|s| needle.is_empty() || matches_filter(s, &needle))
            .collect();
        if shown.is_empty() {
            return None;
        }
        shown.sort_by(|a, b| display_order(a, b));
        Some(Self {
            title: project_name(root),
            single: false,
            ids: panel_order(shown).iter().map(|s| s.id.clone()).collect(),
        })
    }

    pub fn session(s: &SessionInfo) -> Self {
        Self {
            title: s.name.clone(),
            single: true,
            ids: vec![s.id.clone()],
        }
    }
}

/// One session in the panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PanelItem {
    pub id: String,
    pub name: String,
    /// `claude · waiting · 2m`
    pub meta: String,
    pub glyph: &'static str,
    pub class: &'static str,
    /// `none`, `working`, `ready`, `failed`.
    pub state: &'static str,
    /// `written 1m ago`, `updating…`, `it has printed more since`.
    pub note: String,
    /// The summary is older than what the session did since (shown dimmed).
    pub stale: bool,
    pub lines: Vec<SummaryLine>,
    pub error: Option<String>,
    pub needs_you: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PanelView {
    pub title: String,
    pub single: bool,
    pub items: Vec<PanelItem>,
    /// Sessions whose summary says they need you.
    pub need_you: usize,
    /// Summaries still being written.
    pub working: usize,
}

/// What the panel shows, from the sessions and their summaries.
pub fn panel_view(
    panel: &Panel,
    sessions: &[SessionInfo],
    summaries: &HashMap<String, SessionSummary>,
    now: u64,
) -> PanelView {
    let mut items = Vec::new();
    for id in &panel.ids {
        let Some(s) = sessions.iter().find(|s| &s.id == id) else {
            continue; // gone (killed meanwhile)
        };
        let (glyph, class) = glyph(s);
        let tool = if s.is_terminal() {
            s.program()
        } else {
            s.tool.clone()
        };
        let age = format_age(now.saturating_sub(s.status_since));
        let sm = summaries.get(id);
        let state = sm.map(|x| x.state).unwrap_or_default();
        let has_text = sm.is_some_and(|x| x.text.is_some());
        let outdated = sm.is_some_and(|x| x.outdated);
        let note = match state {
            SummaryState::Working if has_text => "updating…".to_string(),
            SummaryState::Working | SummaryState::None => "summarizing…".to_string(),
            SummaryState::Failed => "couldn't summarize".to_string(),
            SummaryState::Ready if outdated => "it has printed more since".to_string(),
            SummaryState::Ready => format!(
                "written {} ago",
                format_age(now.saturating_sub(sm.map(|x| x.at).unwrap_or(now)))
            ),
        };
        let parsed = sm
            .and_then(|x| x.text.as_deref())
            .map(|t| for_session(t, s))
            .unwrap_or_default();
        items.push(PanelItem {
            id: s.id.clone(),
            name: s.name.clone(),
            meta: format!("{tool} · {} · {age}", s.status_label()),
            glyph,
            class,
            state: match state {
                SummaryState::None => "none",
                SummaryState::Working => "working",
                SummaryState::Ready => "ready",
                SummaryState::Failed => "failed",
            },
            note,
            stale: has_text && (state == SummaryState::Working || outdated),
            needs_you: parsed.needs_you.is_some(),
            lines: parsed.lines,
            error: sm
                .filter(|x| x.state == SummaryState::Failed)
                .and_then(|x| x.error.clone()),
        });
    }
    PanelView {
        title: panel.title.clone(),
        single: panel.single,
        need_you: items.iter().filter(|i| i.needs_you).count(),
        working: items.iter().filter(|i| i.state == "working").count(),
        items,
    }
}

// ---------------------------------------------------------------------------------------
// The left pane's width

/// The list's width when it was never dragged (or after a double-click on its edge).
pub const DEFAULT_SIDEBAR: f64 = 310.0;

/// How wide the list is: the width you dragged it to (else the default), but never
/// narrower than `min` (what the Sessions/Board tabs need) nor wider than half the window.
/// The saved width is kept as is, so a window made small and then big again gets it back.
pub fn sidebar_width(saved: Option<f64>, min: f64, window: f64) -> f64 {
    let want = saved.filter(|w| w.is_finite()).unwrap_or(DEFAULT_SIDEBAR);
    let max = (window / 2.0).floor().max(min);
    want.clamp(min, max).round()
}

/// What the app remembers between runs (`~/.harness/app.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UiState {
    /// The list's width, if it was dragged.
    #[serde(default)]
    pub sidebar_width: Option<f64>,
    /// The sessions side by side, and their sizes (M11).
    #[serde(default)]
    pub layout: Layout,
    /// The sidebar folded to a strip of icons.
    #[serde(default)]
    pub sidebar_collapsed: bool,
}

impl UiState {
    pub fn file(home: &Path) -> PathBuf {
        home.join("app.json")
    }

    /// Missing or unreadable: the defaults.
    pub fn load(home: &Path) -> Self {
        std::fs::read_to_string(Self::file(home))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, home: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(home)?;
        let file = Self::file(home);
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, &file)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::{SessionKind, SessionState, Status};

    fn session(id: &str, cwd: &str, status: Status, since: u64) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            name: format!("name-{id}"),
            tool: "claude".into(),
            cwd: cwd.into(),
            command: vec!["claude".into()],
            created_at: 1,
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

    fn summary(id: &str, state: SummaryState, text: Option<&str>) -> SessionSummary {
        SessionSummary {
            session: id.into(),
            state,
            text: text.map(String::from),
            error: None,
            at: 940,
            outdated: false,
        }
    }

    #[test]
    fn a_project_panel_is_newest_activity_first_and_follows_the_filter() {
        let mut term = session("t", "/nonexistent/hevy", Status::Running, 60);
        term.kind = harness_core::SessionKind::Terminal;
        let sessions = vec![
            session("a", "/nonexistent/hevy", Status::Idle, 10),
            session("b", "/nonexistent/hevy", Status::Waiting, 30),
            session("c", "/nonexistent/other", Status::Running, 50),
            session("d", "/nonexistent/hevy", Status::Running, 20),
            term, // a terminal belongs to no project
        ];
        let p = Panel::project(&sessions, Path::new("/nonexistent/hevy"), "").unwrap();
        assert_eq!(p.title, "hevy");
        assert!(!p.single);
        assert_eq!(p.ids, ["b", "d", "a"]);
        let p = Panel::project(&sessions, Path::new("/nonexistent/hevy"), "NAME-D").unwrap();
        assert_eq!(p.ids, ["d"]);
        assert!(Panel::project(&sessions, Path::new("/nonexistent/x"), "").is_none());
        let one = Panel::session(&sessions[2]);
        assert_eq!((one.title.as_str(), one.single), ("name-c", true));
    }

    #[test]
    fn panel_items_say_where_each_summary_is() {
        let sessions = vec![
            session("a", "/p", Status::Waiting, 900),
            session("b", "/p", Status::Running, 990),
            session("c", "/p", Status::Idle, 100),
            session("d", "/p", Status::Done, 500),
        ];
        let panel = Panel {
            title: "p".into(),
            single: false,
            ids: vec![
                "a".into(),
                "b".into(),
                "gone".into(),
                "c".into(),
                "d".into(),
            ],
        };
        let mut sums = HashMap::new();
        sums.insert(
            "a".into(),
            summary(
                "a",
                SummaryState::Ready,
                Some("Asked: x\nNeeds you: pick a database"),
            ),
        );
        let mut b = summary("b", SummaryState::Working, Some("Asked: y\nNeeds you: no"));
        b.outdated = true;
        sums.insert("b".into(), b);
        let mut c = summary("c", SummaryState::Failed, None);
        c.error = Some("`claude` isn't installed".into());
        sums.insert("c".into(), c);
        let v = panel_view(&panel, &sessions, &sums, 1000);
        let ids: Vec<&str> = v.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c", "d"], "gone sessions are left out");
        assert_eq!((v.need_you, v.working), (1, 1));
        let a = &v.items[0];
        assert_eq!(a.note, "written 1m ago");
        assert_eq!(a.meta, "claude · waiting · 1m");
        assert!(a.needs_you && !a.stale);
        assert!(a.lines[1].alert);
        let b = &v.items[1];
        assert_eq!(
            (b.state, b.note.as_str(), b.stale),
            ("working", "updating…", true)
        );
        let c = &v.items[2];
        assert_eq!(c.state, "failed");
        assert_eq!(c.error.as_deref(), Some("`claude` isn't installed"));
        let d = &v.items[3];
        assert_eq!((d.state, d.note.as_str()), ("none", "summarizing…"));
        assert!(d.lines.is_empty());
    }

    #[test]
    fn sidebar_width_limits() {
        // Default, then what was dragged, within the tabs' minimum and half the window.
        assert_eq!(sidebar_width(None, 250.0, 1400.0), DEFAULT_SIDEBAR);
        assert_eq!(sidebar_width(Some(420.4), 250.0, 1400.0), 420.0);
        assert_eq!(sidebar_width(Some(100.0), 250.0, 1400.0), 250.0);
        assert_eq!(sidebar_width(Some(900.0), 250.0, 1400.0), 700.0);
        // A small window: half of it, but never below the minimum.
        assert_eq!(sidebar_width(Some(420.0), 250.0, 600.0), 300.0);
        assert_eq!(sidebar_width(Some(420.0), 250.0, 400.0), 250.0);
        assert_eq!(
            sidebar_width(Some(f64::NAN), 250.0, 1400.0),
            DEFAULT_SIDEBAR
        );
    }

    #[test]
    fn ui_state_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(UiState::load(dir.path()), UiState::default());
        let s = UiState {
            sidebar_width: Some(444.0),
            layout: Layout {
                panes: vec!["a".into(), "b".into()],
                focused: 1,
                ..Layout::default()
            },
            sidebar_collapsed: true,
        };
        s.save(dir.path()).unwrap();
        assert_eq!(UiState::load(dir.path()), s);
        std::fs::write(UiState::file(dir.path()), "{ broken").unwrap();
        assert_eq!(UiState::load(dir.path()), UiState::default());
    }
}
