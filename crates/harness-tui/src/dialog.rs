//! Pop-up dialogs on the dashboard: new session (`n`), new worktree session (`w`),
//! rename (`r`), kill (`x`) and help (`?`), plus the one-line text field they (and the
//! filter) use.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use harness_core::TERMINAL_TOOL;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Widget};
use std::path::PathBuf;

/// A one-line text input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextField {
    pub text: String,
    /// Cursor position, in characters.
    cursor: usize,
}

impl TextField {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_string(),
            cursor: text.chars().count(),
        }
    }

    fn byte_at(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }

    /// Handle an editing key. Returns false if the key isn't an editing key.
    pub fn on_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let len = self.text.chars().count();
        match key.code {
            KeyCode::Char('u') if ctrl => {
                let at = self.byte_at(self.cursor);
                self.text.replace_range(..at, "");
                self.cursor = 0;
            }
            KeyCode::Char('w') if ctrl => {
                let at = self.byte_at(self.cursor);
                let before = &self.text[..at];
                let start = before.trim_end().rfind(' ').map(|i| i + 1).unwrap_or(0);
                let removed = self.text[start..at].chars().count();
                self.text.replace_range(start..at, "");
                self.cursor -= removed;
            }
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = len,
            KeyCode::Char(c) if !ctrl => {
                let at = self.byte_at(self.cursor);
                self.text.insert(at, c);
                self.cursor += 1;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                let at = self.byte_at(self.cursor - 1);
                self.text.remove(at);
                self.cursor -= 1;
            }
            KeyCode::Backspace => {}
            KeyCode::Delete if self.cursor < len => {
                let at = self.byte_at(self.cursor);
                self.text.remove(at);
            }
            KeyCode::Delete => {}
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(len),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = len,
            _ => return false,
        }
        true
    }

    /// Draw the text (scrolled so the cursor is visible); with `focused`, the cursor is a
    /// reversed cell. Empty and unfocused shows `placeholder`, dimmed.
    pub fn render(&self, buf: &mut Buffer, area: Rect, focused: bool, placeholder: &str) {
        if area.width == 0 {
            return;
        }
        if self.text.is_empty() && !focused {
            Line::styled(placeholder.to_string(), Style::new().fg(Color::DarkGray))
                .render(area, buf);
            return;
        }
        let w = area.width as usize;
        let chars: Vec<char> = self.text.chars().collect();
        let first = (self.cursor + 1).saturating_sub(w);
        let shown: String = chars.iter().skip(first).take(w).collect();
        Line::raw(shown).render(area, buf);
        if focused {
            let x = area.x + (self.cursor - first) as u16;
            if x < area.x + area.width {
                let cell = &mut buf[(x, area.y)];
                if cell.symbol().is_empty() {
                    cell.set_symbol(" ");
                }
                cell.set_style(Style::new().add_modifier(Modifier::REVERSED));
            }
        }
    }
}

/// What the new-session dialog asks the daemon for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionSpec {
    pub tool: String,
    pub model: Option<String>,
    pub prompt: Option<String>,
    pub cwd: PathBuf,
    /// In a fresh git worktree of the repository `cwd` is in.
    pub worktree: bool,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Tool,
    Model,
    Prompt,
    Folder,
    Branch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDialog {
    pub worktree: bool,
    pub tools: Vec<String>,
    pub tool: usize,
    pub model: TextField,
    pub prompt: TextField,
    /// Shown with `~` for the home folder.
    pub folder: TextField,
    pub branch: TextField,
    pub focus: Field,
    /// Why the last attempt failed (shown in the dialog).
    pub error: Option<String>,
    /// Waiting for the daemon (starting the session / creating the worktree).
    pub busy: bool,
    home: String,
}

/// How a tool is named in the dialog: the plain shell is "terminal".
pub fn tool_label(tool: &str) -> &str {
    if tool == TERMINAL_TOOL {
        "terminal"
    } else {
        tool
    }
}

impl NewDialog {
    pub fn new(
        worktree: bool,
        mut tools: Vec<String>,
        folder: &std::path::Path,
        home: &str,
    ) -> Self {
        // Agents first; "terminal" last.
        tools.sort_by_key(|t| t == TERMINAL_TOOL);
        Self {
            worktree,
            tools,
            tool: 0,
            model: TextField::default(),
            prompt: TextField::default(),
            folder: TextField::new(&tilde(folder, home)),
            branch: TextField::default(),
            focus: Field::Tool,
            error: None,
            busy: false,
            home: home.to_string(),
        }
    }

    /// The selected tool is a plain terminal (no model, no prompt).
    pub fn terminal(&self) -> bool {
        self.tools.get(self.tool).map(String::as_str) == Some(TERMINAL_TOOL)
    }

    /// Fields the cursor moves through (a terminal has no model or prompt).
    fn fields(&self) -> Vec<Field> {
        let mut f = self.rows();
        if self.terminal() {
            f.retain(|f| !matches!(f, Field::Model | Field::Prompt));
        }
        f
    }

    /// Rows shown (the same for every tool, so the dialog doesn't jump around).
    fn rows(&self) -> Vec<Field> {
        let mut f = vec![Field::Tool, Field::Model, Field::Prompt, Field::Folder];
        if self.worktree {
            f.push(Field::Branch);
        }
        f
    }

    fn move_focus(&mut self, delta: isize) {
        let fields = self.fields();
        let i = fields.iter().position(|f| *f == self.focus).unwrap_or(0) as isize;
        let n = fields.len() as isize;
        self.focus = fields[((i + delta) % n + n) as usize % n as usize];
    }

    fn field_mut(&mut self, f: Field) -> Option<&mut TextField> {
        match f {
            Field::Tool => None,
            Field::Model => Some(&mut self.model),
            Field::Prompt => Some(&mut self.prompt),
            Field::Folder => Some(&mut self.folder),
            Field::Branch => Some(&mut self.branch),
        }
    }

    pub fn spec(&self) -> Option<NewSessionSpec> {
        let tool = self.tools.get(self.tool)?.clone();
        let opt = |t: &TextField| Some(t.text.trim().to_string()).filter(|s| !s.is_empty());
        let agent = !self.terminal();
        Some(NewSessionSpec {
            tool,
            model: opt(&self.model).filter(|_| agent),
            prompt: opt(&self.prompt).filter(|_| agent),
            cwd: untilde(self.folder.text.trim(), &self.home),
            worktree: self.worktree,
            branch: if self.worktree {
                opt(&self.branch)
            } else {
                None
            },
        })
    }

    /// `Some(spec)` = start it.
    fn on_key(&mut self, key: KeyEvent) -> DialogResult {
        if self.busy {
            return DialogResult::Stay;
        }
        match key.code {
            KeyCode::Esc => return DialogResult::Close,
            KeyCode::Enter => {
                return match self.spec() {
                    Some(spec) => {
                        self.busy = true;
                        self.error = None;
                        DialogResult::Create(spec)
                    }
                    None => {
                        self.error = Some("no tools are available".into());
                        DialogResult::Stay
                    }
                }
            }
            KeyCode::Tab | KeyCode::Down => self.move_focus(1),
            KeyCode::BackTab | KeyCode::Up => self.move_focus(-1),
            _ if self.focus == Field::Tool => {
                let n = self.tools.len().max(1);
                match key.code {
                    KeyCode::Left => self.tool = (self.tool + n - 1) % n,
                    KeyCode::Right | KeyCode::Char(' ') => self.tool = (self.tool + 1) % n,
                    KeyCode::Char(c) => {
                        // Jump to the next tool starting with that letter.
                        let c = c.to_ascii_lowercase();
                        if let Some(i) = (1..=n).map(|d| (self.tool + d) % n).find(|&i| {
                            self.tools
                                .get(i)
                                .is_some_and(|t| tool_label(t).starts_with(c))
                        }) {
                            self.tool = i;
                        }
                    }
                    _ => {}
                }
            }
            _ => {
                let focus = self.focus;
                if let Some(f) = self.field_mut(focus) {
                    f.on_key(key);
                }
            }
        }
        DialogResult::Stay
    }

    fn render(&self, buf: &mut Buffer, screen: Rect, project: &str) {
        let title = if self.worktree {
            format!(" New session in a worktree of {project} ")
        } else {
            format!(" New session in {project} ")
        };
        let rows = self.rows().len() as u16;
        let area = centered(screen, 70, rows + 6);
        let inner = frame(buf, area, &title);
        let label_w = 8u16;
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let dim = Style::new().fg(Color::DarkGray);
        let mut y = inner.y;
        let terminal = self.terminal();
        for field in self.rows() {
            let focused = field == self.focus;
            let label = match field {
                Field::Tool => "Tool",
                Field::Model => "Model",
                Field::Prompt => "Prompt",
                Field::Folder if self.worktree => "Repo",
                Field::Folder => "Folder",
                Field::Branch => "Branch",
            };
            let marker = if focused { "▸" } else { " " };
            Line::from(vec![
                Span::styled(marker, bold),
                Span::styled(format!("{label:<w$}", w = label_w as usize - 1), bold),
            ])
            .render(Rect::new(inner.x, y, label_w, 1), buf);
            let value = Rect::new(inner.x + label_w, y, inner.width.saturating_sub(label_w), 1);
            // Text lines up with the tool names (which have a space of padding).
            let text = Rect::new(value.x + 1, y, value.width.saturating_sub(1), 1);
            match field {
                Field::Tool => {
                    let mut spans = Vec::new();
                    for (i, t) in self.tools.iter().enumerate() {
                        let style = if i == self.tool {
                            if focused {
                                Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
                            } else {
                                bold
                            }
                        } else {
                            dim
                        };
                        spans.push(Span::styled(format!(" {} ", tool_label(t)), style));
                    }
                    if self.tools.is_empty() {
                        spans.push(Span::styled("(no tools)", dim));
                    }
                    Line::from(spans).render(value, buf);
                }
                Field::Model | Field::Prompt if terminal => {
                    Line::styled("—", dim).render(text, buf)
                }
                Field::Model => self.model.render(buf, text, focused, "tool's default"),
                Field::Prompt => {
                    self.prompt
                        .render(buf, text, focused, "none — type it in the session")
                }
                Field::Folder => self.folder.render(buf, text, focused, ""),
                Field::Branch => self
                    .branch
                    .render(buf, text, focused, "harness/<session id>"),
            }
            y += 1;
        }
        y += 1;
        let note = if let Some(e) = &self.error {
            Line::styled(e.clone(), Style::new().fg(Color::Red))
        } else if self.busy {
            Line::styled(
                if self.worktree {
                    "creating the worktree and starting…"
                } else {
                    "starting…"
                },
                Style::new().fg(Color::Yellow),
            )
        } else if self.worktree {
            Line::styled(
                "A new branch, checked out in its own folder under ~/.harness/worktrees.",
                dim,
            )
        } else if terminal {
            Line::styled(
                "Your login shell in this folder; you're typing into it right away.",
                dim,
            )
        } else {
            Line::styled(
                "With a prompt it starts working right away; without, you're attached to it.",
                dim,
            )
        };
        render_wrapped(buf, Rect::new(inner.x, y, inner.width, 2), note);
        let keys = if self.focus == Field::Tool {
            "←→ tool  ↑↓/tab field  ⏎ start  esc cancel"
        } else {
            "↑↓/tab field  ⏎ start  esc cancel"
        };
        Line::styled(keys, dim).render(
            Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1),
            buf,
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dialog {
    New(NewDialog),
    Rename {
        id: String,
        field: TextField,
    },
    Kill {
        id: String,
        name: String,
        /// Still running (else it's only taken off the list).
        running: bool,
        /// Branch, if harness made a worktree for it.
        worktree: Option<String>,
    },
    /// The list of keys.
    Help {
        /// `Enter` attaches full screen (`"enter": "full-screen"` in config.json).
        enter_full_screen: bool,
    },
}

/// What a key did to a dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogResult {
    Stay,
    Close,
    Create(NewSessionSpec),
    Rename(String, String),
    Kill { id: String, delete_worktree: bool },
}

impl Dialog {
    pub fn on_key(&mut self, key: KeyEvent) -> DialogResult {
        match self {
            Dialog::New(d) => d.on_key(key),
            Dialog::Rename { id, field } => match key.code {
                KeyCode::Esc => DialogResult::Close,
                KeyCode::Enter if field.text.trim().is_empty() => DialogResult::Stay,
                KeyCode::Enter => DialogResult::Rename(id.clone(), field.text.trim().to_string()),
                _ => {
                    field.on_key(key);
                    DialogResult::Stay
                }
            },
            Dialog::Kill { id, worktree, .. } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => DialogResult::Kill {
                    id: id.clone(),
                    delete_worktree: false,
                },
                KeyCode::Char('d') | KeyCode::Char('D') if worktree.is_some() => {
                    DialogResult::Kill {
                        id: id.clone(),
                        delete_worktree: true,
                    }
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Char('q') => {
                    DialogResult::Close
                }
                _ => DialogResult::Stay,
            },
            Dialog::Help { .. } => DialogResult::Close,
        }
    }

    pub fn render(&self, buf: &mut Buffer, screen: Rect, project: &str) {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let dim = Style::new().fg(Color::DarkGray);
        match self {
            Dialog::New(d) => d.render(buf, screen, project),
            Dialog::Rename { field, .. } => {
                let area = centered(screen, 50, 5);
                let inner = frame(buf, area, " Rename session ");
                field.render(buf, Rect::new(inner.x, inner.y, inner.width, 1), true, "");
                Line::styled("⏎ save  esc cancel", dim)
                    .render(Rect::new(inner.x, inner.y + 2, inner.width, 1), buf);
            }
            Dialog::Kill {
                name,
                running,
                worktree,
                ..
            } => {
                let mut lines = vec![if *running {
                    Line::from(vec![
                        Span::raw("Stop "),
                        Span::styled(name.clone(), bold),
                        Span::raw(" and remove it from the list?"),
                    ])
                } else {
                    Line::from(vec![
                        Span::raw("Remove "),
                        Span::styled(name.clone(), bold),
                        Span::raw(" from the list?"),
                    ])
                }];
                if let Some(b) = worktree {
                    lines.push(Line::styled(format!("It has its own worktree ({b})."), dim));
                }
                lines.push(Line::raw(""));
                let key = |k: &'static str, what: &'static str| {
                    Line::from(vec![Span::styled(k, bold), Span::raw(what)])
                };
                if worktree.is_some() {
                    lines.push(key("y", "  yes, and keep the worktree and its branch"));
                    lines.push(key(
                        "d",
                        "  yes, and delete the worktree (keeps the branch)",
                    ));
                    lines.push(key("n", "  no"));
                } else {
                    lines.push(Line::from(vec![
                        Span::styled("y", bold),
                        Span::raw(" yes   "),
                        Span::styled("n", bold),
                        Span::raw(" no"),
                    ]));
                }
                let title = if *running {
                    " Kill session "
                } else {
                    " Remove session "
                };
                let area = centered(screen, 60, lines.len() as u16 + 2);
                let inner = frame(buf, area, title);
                for (i, l) in lines.into_iter().enumerate() {
                    l.render(Rect::new(inner.x, inner.y + i as u16, inner.width, 1), buf);
                }
            }
            Dialog::Help { enter_full_screen } => {
                let (enter, other) = if *enter_full_screen {
                    (
                        ("⏎  f", "full screen (resumes it if stopped)"),
                        ("i", "type into it here, in the right pane"),
                    )
                } else {
                    (
                        ("⏎  i", "type into it here (resumes it if stopped)"),
                        ("f", "full screen; Ctrl-] comes back"),
                    )
                };
                let keys: &[(&str, &str)] = &[
                    ("↑↓  j k", "select session"),
                    ("←→  tab", "switch project"),
                    enter,
                    other,
                    ("Ctrl-]", "while typing: back to the list"),
                    ("Ctrl-] f", "while typing: full screen"),
                    ("n", "new session"),
                    ("t", "new terminal (your shell, in this project)"),
                    ("w", "new session in its own git worktree"),
                    ("r", "rename session"),
                    ("x", "kill / remove session; ended terminals: no confirm"),
                    ("/", "filter sessions (esc clears)"),
                    ("m", "MCP servers"),
                    ("q", "quit (agents keep running)"),
                ];
                let area = centered(screen, 66, keys.len() as u16 + 4);
                let inner = frame(buf, area, " Keys ");
                for (i, (k, what)) in keys.iter().enumerate() {
                    Line::from(vec![
                        Span::styled(format!(" {k:<9}"), bold),
                        Span::raw(*what),
                    ])
                    .render(Rect::new(inner.x, inner.y + i as u16, inner.width, 1), buf);
                }
                Line::styled(" any key closes", dim).render(
                    Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1),
                    buf,
                );
            }
        }
    }
}

/// A `w` x `h` box centred in `screen` (shrunk to fit).
fn centered(screen: Rect, w: u16, h: u16) -> Rect {
    let w = w
        .min(screen.width.saturating_sub(2))
        .max(10.min(screen.width));
    let h = h.min(screen.height);
    Rect::new(
        screen.x + (screen.width - w) / 2,
        screen.y + (screen.height - h) / 2,
        w,
        h,
    )
}

/// Clear `area`, draw a titled border, return the inside (with one column of padding).
fn frame(buf: &mut Buffer, area: Rect, title: &str) -> Rect {
    Clear.render(area, buf);
    let block = Block::bordered().title(Span::styled(
        title.to_string(),
        Style::new().add_modifier(Modifier::BOLD),
    ));
    let inner = block.inner(area);
    block.render(area, buf);
    Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    )
}

fn render_wrapped(buf: &mut Buffer, area: Rect, line: Line) {
    let style = line.style;
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let width = area.width.max(1) as usize;
    let mut rows: Vec<String> = vec![String::new()];
    for word in text.split_whitespace() {
        let cur = rows.last_mut().map(|r| r.chars().count()).unwrap_or(0);
        if cur > 0 && cur + 1 + word.chars().count() > width {
            rows.push(String::new());
        }
        if let Some(r) = rows.last_mut() {
            if !r.is_empty() {
                r.push(' ');
            }
            r.push_str(word);
        }
    }
    for (i, r) in rows.into_iter().take(area.height as usize).enumerate() {
        Line::styled(r, style).render(Rect::new(area.x, area.y + i as u16, area.width, 1), buf);
    }
}

/// `/Users/me/x` -> `~/x`.
pub fn tilde(p: &std::path::Path, home: &str) -> String {
    let s = p.display().to_string();
    if !home.is_empty() && (s == home || s.starts_with(&format!("{home}/"))) {
        format!("~{}", &s[home.len()..])
    } else {
        s
    }
}

/// `~/x` -> `/Users/me/x`.
pub fn untilde(s: &str, home: &str) -> PathBuf {
    if s == "~" {
        return PathBuf::from(home);
    }
    match s.strip_prefix("~/") {
        Some(rest) if !home.is_empty() => PathBuf::from(home).join(rest),
        _ => PathBuf::from(s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn typed(f: &mut TextField, s: &str) {
        for c in s.chars() {
            f.on_key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn text_field_editing() {
        let mut f = TextField::default();
        typed(&mut f, "fix bug");
        f.on_key(key(KeyCode::Left));
        f.on_key(key(KeyCode::Left));
        f.on_key(key(KeyCode::Left));
        typed(&mut f, "the ");
        assert_eq!(f.text, "fix the bug");
        f.on_key(key(KeyCode::End));
        f.on_key(key(KeyCode::Backspace));
        assert_eq!(f.text, "fix the bu");
        f.on_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(f.text, "fix the ");
        f.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(f.text, "");
        typed(&mut f, "café");
        f.on_key(key(KeyCode::Home));
        f.on_key(key(KeyCode::Delete));
        assert_eq!(f.text, "afé");
    }

    #[test]
    fn new_dialog_terminal_has_no_model_or_prompt() {
        let tools = vec!["shell".into(), "claude".into(), "codex".into()];
        let mut d = NewDialog::new(
            false,
            tools,
            std::path::Path::new("/home/u/proj"),
            "/home/u",
        );
        // "terminal" is listed last.
        assert_eq!(d.tools, ["claude", "codex", "shell"]);
        assert!(!d.terminal());
        d.on_key(key(KeyCode::Tab));
        typed_dialog(&mut d, "opus");
        d.on_key(key(KeyCode::BackTab));
        // `t` jumps to "terminal" (its label, not its id).
        d.on_key(key(KeyCode::Char('t')));
        assert!(d.terminal());
        // The cursor skips the model and prompt rows.
        d.on_key(key(KeyCode::Tab));
        assert_eq!(d.focus, Field::Folder);
        d.on_key(key(KeyCode::Tab));
        assert_eq!(d.focus, Field::Tool);
        let spec = d.spec().unwrap();
        assert_eq!(spec.tool, "shell");
        assert_eq!(spec.model, None);
        assert_eq!(spec.cwd, std::path::Path::new("/home/u/proj"));
    }

    #[test]
    fn new_dialog_keys() {
        let tools = vec!["claude".into(), "codex".into(), "gemini".into()];
        let mut d = NewDialog::new(
            false,
            tools,
            std::path::Path::new("/home/u/proj"),
            "/home/u",
        );
        assert_eq!(d.folder.text, "~/proj");
        d.on_key(key(KeyCode::Right));
        assert_eq!(d.tool, 1);
        d.on_key(key(KeyCode::Char('g')));
        assert_eq!(d.tool, 2);
        d.on_key(key(KeyCode::Char('c')));
        assert_eq!(d.tool, 0);
        d.on_key(key(KeyCode::Tab));
        typed_dialog(&mut d, "opus");
        d.on_key(key(KeyCode::Tab));
        typed_dialog(&mut d, "fix the login bug");
        let r = d.on_key(key(KeyCode::Enter));
        assert_eq!(
            r,
            DialogResult::Create(NewSessionSpec {
                tool: "claude".into(),
                model: Some("opus".into()),
                prompt: Some("fix the login bug".into()),
                cwd: "/home/u/proj".into(),
                worktree: false,
                branch: None,
            })
        );
        assert!(d.busy);
        // While busy, keys do nothing.
        assert_eq!(d.on_key(key(KeyCode::Esc)), DialogResult::Stay);
    }

    fn typed_dialog(d: &mut NewDialog, s: &str) {
        for c in s.chars() {
            d.on_key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn kill_dialog_keys() {
        let mut d = Dialog::Kill {
            id: "a".into(),
            name: "x".into(),
            running: true,
            worktree: None,
        };
        assert_eq!(d.on_key(key(KeyCode::Char('d'))), DialogResult::Stay);
        assert_eq!(d.on_key(key(KeyCode::Char('n'))), DialogResult::Close);
        assert_eq!(
            d.on_key(key(KeyCode::Char('y'))),
            DialogResult::Kill {
                id: "a".into(),
                delete_worktree: false
            }
        );
        let mut d = Dialog::Kill {
            id: "a".into(),
            name: "x".into(),
            running: true,
            worktree: Some("harness/a".into()),
        };
        assert_eq!(
            d.on_key(key(KeyCode::Char('d'))),
            DialogResult::Kill {
                id: "a".into(),
                delete_worktree: true
            }
        );
    }

    #[test]
    fn tilde_roundtrip() {
        assert_eq!(tilde(std::path::Path::new("/home/u/a"), "/home/u"), "~/a");
        assert_eq!(
            tilde(std::path::Path::new("/home/user2"), "/home/u"),
            "/home/user2"
        );
        assert_eq!(untilde("~/a", "/home/u"), PathBuf::from("/home/u/a"));
        assert_eq!(untilde("/x", "/home/u"), PathBuf::from("/x"));
    }
}
