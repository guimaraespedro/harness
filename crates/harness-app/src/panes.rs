//! Side by side (M11): which sessions are open in panes, which pane gets the keys, how the
//! space is shared, and what happens when sessions come and go. The page only draws it.
//!
//! Up to [`MAX_PANES`] panes: 1, 2 side by side, 3 in a row, 4 in a 2×2 grid (filled row by
//! row). The focused pane is always the selected session in the list: picking a session
//! (click, ⌘1–⌘9, ⌘↑/⌘↓, a new session, a notification) shows it in the focused pane, or
//! just focuses its pane if it's already showing.

use crate::model::{mcp_bar, Current, ListState, McpBar};
use harness_core::{McpReport, SessionInfo};
use serde::{Deserialize, Serialize};

pub const MAX_PANES: usize = 4;
/// The smallest share of the width (or height) a pane can be dragged down to.
pub const MIN_SHARE: f64 = 0.15;

/// The panes, in order (row by row), with the focused one and the dragged sizes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    /// Session ids, one per pane, never twice.
    #[serde(default)]
    pub panes: Vec<String>,
    #[serde(default)]
    pub focused: usize,
    /// Column widths as shares of the whole (adding up to 1); empty: equal.
    #[serde(default)]
    pub cols: Vec<f64>,
    /// Row heights, the same way (only the 2×2 grid has two rows).
    #[serde(default)]
    pub rows: Vec<f64>,
}

/// Which way to move the focus (⌥⌘ + arrow).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// Columns (`cols`) or rows (`rows`), for dragging the lines between panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    Cols,
    Rows,
}

/// The grid for `n` panes: (columns, rows).
pub fn shape(n: usize) -> (usize, usize) {
    match n {
        0 | 1 => (1, 1),
        2 => (2, 1),
        3 => (3, 1),
        _ => (2, 2),
    }
}

fn equal(n: usize) -> Vec<f64> {
    vec![1.0 / n as f64; n]
}

impl Layout {
    pub fn len(&self) -> usize {
        self.panes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.panes.len() >= MAX_PANES
    }

    pub fn contains(&self, id: &str) -> bool {
        self.panes.iter().any(|p| p == id)
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.panes.iter().position(|p| p == id)
    }

    pub fn focused_id(&self) -> Option<&str> {
        self.panes.get(self.focused).map(String::as_str)
    }

    pub fn shape(&self) -> (usize, usize) {
        shape(self.panes.len())
    }

    /// Column widths (shares adding up to 1).
    pub fn col_shares(&self) -> Vec<f64> {
        let (c, _) = self.shape();
        if self.cols.len() == c {
            self.cols.clone()
        } else {
            equal(c)
        }
    }

    pub fn row_shares(&self) -> Vec<f64> {
        let (_, r) = self.shape();
        if self.rows.len() == r {
            self.rows.clone()
        } else {
            equal(r)
        }
    }

    /// After the number of panes changed: a new grid starts with equal sizes.
    fn changed_from(&mut self, before: (usize, usize)) {
        if self.shape() != before {
            self.cols.clear();
            self.rows.clear();
        }
        if self.focused >= self.panes.len() {
            self.focused = self.panes.len().saturating_sub(1);
        }
    }

    /// Show `id` in the focused pane (or focus its pane if it's already showing). With no
    /// pane yet, it becomes the only one. Returns whether anything changed.
    pub fn show(&mut self, id: &str) -> bool {
        if let Some(i) = self.position(id) {
            let changed = self.focused != i;
            self.focused = i;
            return changed;
        }
        if self.panes.is_empty() {
            self.panes.push(id.to_string());
            self.focused = 0;
        } else {
            let f = self.focused.min(self.panes.len() - 1);
            self.panes[f] = id.to_string();
            self.focused = f;
        }
        true
    }

    /// "Open beside": a new pane for `id` right after the focused one, focused. Already
    /// showing: just focus it. Refused when every pane is in use.
    pub fn open_beside(&mut self, id: &str) -> Result<(), String> {
        if self.show_if_open(id) {
            return Ok(());
        }
        if self.is_full() {
            return Err(format!(
                "{MAX_PANES} sessions are already side by side: close one first (⌘W)."
            ));
        }
        let before = self.shape();
        let at = if self.panes.is_empty() {
            0
        } else {
            self.focused + 1
        };
        self.panes.insert(at, id.to_string());
        self.focused = at;
        self.changed_from(before);
        Ok(())
    }

    fn show_if_open(&mut self, id: &str) -> bool {
        match self.position(id) {
            Some(i) => {
                self.focused = i;
                true
            }
            None => false,
        }
    }

    /// "Open side by side" on a selection: exactly those (the first [`MAX_PANES`]), the
    /// first one focused.
    pub fn open_together(&mut self, ids: &[String]) {
        let mut panes: Vec<String> = Vec::new();
        for id in ids {
            if !panes.contains(id) && panes.len() < MAX_PANES {
                panes.push(id.clone());
            }
        }
        if panes.is_empty() {
            return;
        }
        let before = self.shape();
        self.panes = panes;
        self.focused = 0;
        self.changed_from(before);
        if self.shape() == before {
            // Same grid, but other sessions: equal sizes again.
            self.cols.clear();
            self.rows.clear();
        }
    }

    /// A session dragged from the list and dropped on pane `target`: a new pane after it
    /// (focused), or, with every pane in use, it replaces that pane. Already showing: focus
    /// it.
    pub fn drop_on(&mut self, id: &str, target: usize) {
        if self.show_if_open(id) {
            return;
        }
        if self.panes.is_empty() {
            self.show(id);
            return;
        }
        let target = target.min(self.panes.len() - 1);
        if self.is_full() {
            self.panes[target] = id.to_string();
            self.focused = target;
            return;
        }
        let before = self.shape();
        self.panes.insert(target + 1, id.to_string());
        self.focused = target + 1;
        self.changed_from(before);
    }

    /// Close the pane showing `id` (the session keeps running). The last pane can't be
    /// closed. The focus stays where it was, or goes to the pane that takes the closed
    /// one's place.
    pub fn close(&mut self, id: &str) -> bool {
        let Some(i) = self.position(id) else {
            return false;
        };
        if self.panes.len() <= 1 {
            return false;
        }
        let before = self.shape();
        self.panes.remove(i);
        if self.focused > i {
            self.focused -= 1;
        }
        self.changed_from(before);
        true
    }

    /// Forget panes whose session is gone (killed, removed elsewhere); the others take
    /// their space.
    pub fn retain(&mut self, exists: impl Fn(&str) -> bool) -> bool {
        let before_panes = self.panes.clone();
        let focused_id = self.focused_id().map(String::from);
        let before = self.shape();
        let mut kept_before_focus = 0;
        let mut kept = Vec::new();
        for (i, id) in before_panes.iter().enumerate() {
            if exists(id) {
                if i < self.focused {
                    kept_before_focus += 1;
                }
                kept.push(id.clone());
            }
        }
        if kept.len() == before_panes.len() {
            return false;
        }
        self.panes = kept;
        self.focused = match focused_id.as_deref().and_then(|f| self.position(f)) {
            Some(i) => i,
            // The focused one went: the pane that takes its place (or the one before).
            None => kept_before_focus,
        };
        self.changed_from(before);
        true
    }

    /// Keep the layout and the list's selection in step: drop panes whose session is gone,
    /// then show the selected session (focusing its pane, or putting it in the focused
    /// one). If the selected session is gone, the focused pane's session becomes the
    /// selection.
    pub fn sync(&mut self, exists: impl Fn(&str) -> bool, selected: &mut Option<String>) {
        self.retain(&exists);
        if !selected.as_deref().is_some_and(&exists) {
            *selected = self.focused_id().map(String::from);
        }
        if let Some(sel) = selected.as_deref() {
            self.show(sel);
        }
    }

    /// The pane next to the focused one in direction `dir`, if there is one.
    pub fn neighbour(&self, dir: Dir) -> Option<usize> {
        let n = self.panes.len();
        if n < 2 {
            return None;
        }
        let (cols, _) = self.shape();
        let (c, r) = (self.focused % cols, self.focused / cols);
        let to = match dir {
            Dir::Left => (c > 0).then(|| self.focused - 1)?,
            Dir::Right => (c + 1 < cols).then_some(self.focused + 1)?,
            Dir::Up => (r > 0).then(|| self.focused - cols)?,
            Dir::Down => self.focused + cols,
        };
        (to < n).then_some(to)
    }

    /// Drag the line after column (or row) `boundary` to `at` (a share of the whole width
    /// or height, from the left / top). Each side keeps at least [`MIN_SHARE`].
    pub fn set_split(&mut self, axis: Axis, boundary: usize, at: f64) {
        let mut shares = match axis {
            Axis::Cols => self.col_shares(),
            Axis::Rows => self.row_shares(),
        };
        if boundary + 1 >= shares.len() || !at.is_finite() {
            return;
        }
        let start: f64 = shares[..boundary].iter().sum();
        let pair = shares[boundary] + shares[boundary + 1];
        let first = (at - start).clamp(
            MIN_SHARE.min(pair / 2.0),
            (pair - MIN_SHARE).max(pair / 2.0),
        );
        shares[boundary] = first;
        shares[boundary + 1] = pair - first;
        match axis {
            Axis::Cols => self.cols = shares,
            Axis::Rows => self.rows = shares,
        }
    }

    /// Double-click on a line: equal sizes again.
    pub fn equal_split(&mut self, axis: Axis) {
        match axis {
            Axis::Cols => self.cols.clear(),
            Axis::Rows => self.rows.clear(),
        }
    }
}

/// One pane, as the page draws it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaneView {
    /// Its header: the session's name, tool, status…
    pub current: Current,
    pub mcp_bar: Option<McpBar>,
    pub focused: bool,
}

/// The panes, as the page draws them.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PanesView {
    pub items: Vec<PaneView>,
    pub focused: usize,
    pub ncols: usize,
    pub nrows: usize,
    /// Column widths and row heights (shares adding up to 1).
    pub cols: Vec<f64>,
    pub rows: Vec<f64>,
    /// Every pane is in use ("Open beside" can't add one).
    pub full: bool,
}

pub fn view(
    layout: &Layout,
    list: &ListState,
    sessions: &[SessionInfo],
    mcp: Option<&McpReport>,
) -> PanesView {
    let items: Vec<PaneView> = layout
        .panes
        .iter()
        .enumerate()
        .filter_map(|(i, id)| {
            let s = sessions.iter().find(|s| &s.id == id)?;
            Some(PaneView {
                current: list.current(s),
                mcp_bar: mcp_bar(mcp, Some(s)),
                focused: i == layout.focused,
            })
        })
        .collect();
    let (ncols, nrows) = shape(items.len());
    PanesView {
        focused: items.iter().position(|p| p.focused).unwrap_or(0),
        ncols,
        nrows,
        cols: if items.len() == layout.len() {
            layout.col_shares()
        } else {
            equal(ncols)
        },
        rows: if items.len() == layout.len() {
            layout.row_shares()
        } else {
            equal(nrows)
        },
        full: layout.is_full(),
        items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(panes: &[&str], focused: usize) -> Layout {
        Layout {
            panes: panes.iter().map(|s| s.to_string()).collect(),
            focused,
            ..Layout::default()
        }
    }

    fn ids(l: &Layout) -> Vec<&str> {
        l.panes.iter().map(String::as_str).collect()
    }

    #[test]
    fn grid_shapes() {
        assert_eq!(shape(1), (1, 1));
        assert_eq!(shape(2), (2, 1));
        assert_eq!(shape(3), (3, 1));
        assert_eq!(shape(4), (2, 2));
    }

    #[test]
    fn picking_a_session_shows_it_in_the_focused_pane_or_focuses_its_pane() {
        let mut l = Layout::default();
        assert!(l.show("a"));
        assert_eq!((ids(&l), l.focused), (vec!["a"], 0));
        // One pane: works as before (the pane follows the selection).
        l.show("b");
        assert_eq!(ids(&l), ["b"]);
        let mut l = layout(&["a", "b", "c"], 0);
        assert!(l.show("c"));
        assert_eq!((ids(&l), l.focused), (vec!["a", "b", "c"], 2));
        assert!(!l.show("c"));
        l.show("x");
        assert_eq!((ids(&l), l.focused), (vec!["a", "b", "x"], 2));
    }

    #[test]
    fn open_beside_adds_a_pane_after_the_focused_one_up_to_four() {
        let mut l = layout(&["a"], 0);
        l.open_beside("b").unwrap();
        assert_eq!((ids(&l), l.focused), (vec!["a", "b"], 1));
        l.focused = 0;
        l.open_beside("c").unwrap();
        assert_eq!((ids(&l), l.focused), (vec!["a", "c", "b"], 1));
        l.open_beside("a").unwrap(); // already showing: focused
        assert_eq!((ids(&l).len(), l.focused), (3, 0));
        l.open_beside("d").unwrap();
        assert_eq!(l.shape(), (2, 2));
        let err = l.open_beside("e").unwrap_err();
        assert!(err.contains("close one first"), "{err}");
        assert_eq!(l.len(), 4);
    }

    #[test]
    fn a_selection_opens_side_by_side() {
        let mut l = layout(&["x"], 0);
        let sel: Vec<String> = ["a", "b", "a", "c", "d", "e"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        l.open_together(&sel);
        assert_eq!((ids(&l), l.focused), (vec!["a", "b", "c", "d"], 0));
    }

    #[test]
    fn dropping_a_session_on_a_pane() {
        let mut l = layout(&["a", "b"], 1);
        l.drop_on("c", 0);
        assert_eq!((ids(&l), l.focused), (vec!["a", "c", "b"], 1));
        l.drop_on("d", 2);
        assert_eq!((ids(&l), l.focused), (vec!["a", "c", "b", "d"], 3));
        // Full: it replaces the pane it was dropped on.
        l.drop_on("e", 1);
        assert_eq!((ids(&l), l.focused), (vec!["a", "e", "b", "d"], 1));
        // Already showing: focused.
        l.drop_on("a", 3);
        assert_eq!((ids(&l).len(), l.focused), (4, 0));
    }

    #[test]
    fn closing_a_pane_keeps_the_others_and_the_focus() {
        let mut l = layout(&["a", "b", "c"], 2);
        assert!(l.close("a"));
        assert_eq!((ids(&l), l.focused), (vec!["b", "c"], 1));
        // The focused one: the pane that takes its place.
        let mut l = layout(&["a", "b", "c"], 1);
        l.close("b");
        assert_eq!((ids(&l), l.focused_id()), (vec!["a", "c"], Some("c")));
        let mut l = layout(&["a", "b"], 1);
        l.close("b");
        assert_eq!(l.focused_id(), Some("a"));
        // Never the last one.
        assert!(!l.close("a"));
        assert!(!l.close("nope"));
    }

    #[test]
    fn gone_sessions_leave_their_pane() {
        let mut l = layout(&["a", "b", "c", "d"], 3);
        l.cols = vec![0.3, 0.7];
        assert!(l.retain(|id| id != "b"));
        assert_eq!((ids(&l), l.focused_id()), (vec!["a", "c", "d"], Some("d")));
        assert!(l.cols.is_empty(), "a new grid starts equal");
        let mut l = layout(&["a", "b", "c"], 1);
        l.retain(|id| id != "b");
        assert_eq!(l.focused_id(), Some("c"));
        let mut l = layout(&["a", "b"], 1);
        l.retain(|id| id != "b");
        assert_eq!(l.focused_id(), Some("a"));
        assert!(!l.retain(|_| true));
        l.retain(|_| false);
        assert!(l.is_empty());
    }

    #[test]
    fn sync_follows_the_selection_and_the_daemon() {
        let mut l = layout(&["a", "b"], 0);
        let exists = |id: &str| id != "gone";
        let mut sel = Some("b".to_string());
        l.sync(exists, &mut sel);
        assert_eq!(l.focused, 1);
        // The focused session is killed: the selection moves to the pane that's left.
        let mut l = layout(&["a", "gone"], 1);
        let mut sel = Some("gone".to_string());
        l.sync(exists, &mut sel);
        assert_eq!((ids(&l), sel.as_deref()), (vec!["a"], Some("a")));
        // Restored after a restart: nothing selected yet, the focused pane's session is.
        let mut l = layout(&["a", "b", "gone"], 1);
        let mut sel = None;
        l.sync(exists, &mut sel);
        assert_eq!((ids(&l), sel.as_deref()), (vec!["a", "b"], Some("b")));
        // Nothing open yet: the selection becomes the one pane.
        let mut l = Layout::default();
        let mut sel = Some("a".to_string());
        l.sync(exists, &mut sel);
        assert_eq!(ids(&l), ["a"]);
    }

    #[test]
    fn moving_between_panes() {
        let l = layout(&["a", "b", "c", "d"], 0);
        assert_eq!(l.neighbour(Dir::Right), Some(1));
        assert_eq!(l.neighbour(Dir::Down), Some(2));
        assert_eq!(l.neighbour(Dir::Left), None);
        assert_eq!(l.neighbour(Dir::Up), None);
        let l = layout(&["a", "b", "c", "d"], 3);
        assert_eq!(l.neighbour(Dir::Left), Some(2));
        assert_eq!(l.neighbour(Dir::Up), Some(1));
        assert_eq!(l.neighbour(Dir::Right), None);
        let l = layout(&["a", "b", "c"], 1);
        assert_eq!(l.neighbour(Dir::Right), Some(2));
        assert_eq!(l.neighbour(Dir::Down), None);
        assert_eq!(layout(&["a"], 0).neighbour(Dir::Right), None);
    }

    #[test]
    fn dragging_the_lines_between_panes() {
        let mut l = layout(&["a", "b", "c"], 0);
        assert_eq!(l.col_shares().len(), 3);
        l.set_split(Axis::Cols, 0, 0.5);
        let s = l.col_shares();
        assert!((s[0] - 0.5).abs() < 1e-9 && (s[1] - (2.0 / 3.0 - 0.5)).abs() < 1e-9);
        assert!((s.iter().sum::<f64>() - 1.0).abs() < 1e-9);
        // Never smaller than MIN_SHARE.
        l.set_split(Axis::Cols, 1, 0.99);
        assert!((l.col_shares()[2] - MIN_SHARE).abs() < 1e-9);
        l.set_split(Axis::Cols, 0, -3.0);
        assert!((l.col_shares()[0] - MIN_SHARE).abs() < 1e-9);
        l.set_split(Axis::Cols, 5, 0.5); // no such line
        l.set_split(Axis::Rows, 0, 0.5); // one row: no line
        assert!(l.rows.is_empty());
        l.equal_split(Axis::Cols);
        assert_eq!(l.col_shares(), equal(3));
        let mut l = layout(&["a", "b", "c", "d"], 0);
        l.set_split(Axis::Rows, 0, 0.7);
        assert!((l.row_shares()[0] - 0.7).abs() < 1e-9);
        // The grid changes: equal again.
        l.close("d");
        assert_eq!(l.row_shares(), [1.0]);
    }

    #[test]
    fn remembered_as_json() {
        let l = Layout {
            panes: vec!["a".into(), "b".into()],
            focused: 1,
            cols: vec![0.4, 0.6],
            rows: Vec::new(),
        };
        let back: Layout = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        assert_eq!(back, l);
        let old: Layout = serde_json::from_str("{}").unwrap();
        assert!(old.is_empty());
    }
}
