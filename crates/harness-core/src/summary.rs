//! Catch up (M10): short summaries of what sessions did, so you don't have to read each
//! one's terminal. Shared by the daemon (which writes them), the dashboard and the Mac app
//! (which show them).
//!
//! A summary is written by the user's own agent CLI run once, headless, through its adapter
//! ([`crate::Adapter::headless`]), from the session's recent history: the conversation the
//! CLI saved, when its adapter can read it, else the end of the session's scrollback, plus
//! what its screen shows now. The CLI answers in labelled lines (`Asked:`, `Did:`, …), which
//! [`parse`] turns into something both UIs can lay out.

use crate::session::{SessionInfo, SessionKind, SessionState, Status};
use serde::{Deserialize, Serialize};

/// Most history (in characters) handed to the summarizing CLI per session.
pub const MAX_HISTORY_CHARS: usize = 12_000;
/// Most characters of one message (a prompt, a reply, a tool's output) in the history.
pub const MAX_ENTRY_CHARS: usize = 1_500;

/// Where a session's summary is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SummaryState {
    /// Never asked for.
    #[default]
    None,
    /// The CLI is writing it.
    Working,
    Ready,
    /// The CLI isn't installed, failed or timed out (`error` says which).
    Failed,
}

/// A session's summary, as the daemon reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SessionSummary {
    pub session: String,
    pub state: SummaryState,
    /// The summary (when `Ready`), as the CLI wrote it.
    #[serde(default)]
    pub text: Option<String>,
    /// Why it failed (when `Failed`).
    #[serde(default)]
    pub error: Option<String>,
    /// When it was written (Unix seconds).
    #[serde(default)]
    pub at: u64,
    /// The session has printed something since: pressing Summarize again redoes it.
    #[serde(default)]
    pub outdated: bool,
}

impl SessionSummary {
    pub fn none(session: &str) -> Self {
        Self {
            session: session.to_string(),
            ..Default::default()
        }
    }
}

/// One line of a summary: `Did: fixed the login test` → label `Did`, text `fixed…`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SummaryLine {
    /// Empty for text that isn't a labelled line.
    pub label: String,
    pub text: String,
    /// This line says the session needs you (a question, an error, a choice).
    pub alert: bool,
}

/// A summary laid out for showing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct Summary {
    pub lines: Vec<SummaryLine>,
    /// What the session needs from you, if anything.
    pub needs_you: Option<String>,
}

/// The labels the CLI is asked to answer with (agents, then terminals).
const LABELS: &[&str] = &["Asked", "Did", "Now", "Needs you", "Ran", "Result"];

/// Turn the CLI's answer into labelled lines. Lines that don't start with a known label
/// belong to the line before (or stand alone if there's none); markdown bullets and bold
/// markers the CLI may add anyway are dropped. `Needs you: no` counts as nothing needed.
pub fn parse(text: &str) -> Summary {
    let mut out = Summary::default();
    for raw in text.lines() {
        let line = raw
            .trim()
            .trim_start_matches(['-', '*', '•'])
            .trim()
            .replace("**", "");
        if line.is_empty() {
            continue;
        }
        let labelled = line.split_once(':').and_then(|(l, rest)| {
            let l = l.trim();
            LABELS
                .iter()
                .find(|k| k.eq_ignore_ascii_case(l))
                .map(|k| (k.to_string(), rest.trim().to_string()))
        });
        match labelled {
            Some((label, text)) => out.lines.push(SummaryLine {
                label,
                text,
                alert: false,
            }),
            None => match out.lines.last_mut() {
                Some(last) => {
                    if !last.text.is_empty() {
                        last.text.push(' ');
                    }
                    last.text.push_str(&line);
                }
                None => out.lines.push(SummaryLine {
                    label: String::new(),
                    text: line,
                    alert: false,
                }),
            },
        }
    }
    for l in &mut out.lines {
        if l.label == "Needs you" && !says_no(&l.text) {
            l.alert = true;
            out.needs_you = Some(l.text.clone());
        }
    }
    out
}

/// A session's summary as shown: like [`parse`], but only a running session can need you
/// now (a summary written while it was asking stays on screen after it stopped or exited,
/// without the alarm).
pub fn for_session(text: &str, s: &SessionInfo) -> Summary {
    let mut out = parse(text);
    if !s.is_running() {
        out.needs_you = None;
        for l in &mut out.lines {
            l.alert = false;
        }
    }
    out
}

/// `no`, `No.`, `nothing`, `none`, `no — it's still working`.
fn says_no(text: &str) -> bool {
    let first: String = text
        .trim()
        .chars()
        .take_while(|c| c.is_alphabetic())
        .collect::<String>()
        .to_lowercase();
    text.trim().is_empty() || matches!(first.as_str(), "no" | "nothing" | "none" | "n")
}

/// What the summarizing CLI is asked (the session's history comes on its stdin).
pub fn instructions(kind: SessionKind) -> String {
    match kind {
        SessionKind::Agent => "The text on stdin is the recent history of an AI coding agent's \
session and what its screen shows now. Its owner runs several agents at once and wants to \
catch up on this one without reading it. Summarize it in exactly these four lines, plain \
text, no markdown, each line under 30 words:\n\
Asked: what the user asked it to do\n\
Did: what it has done so far (files changed, commands run, results)\n\
Now: where it is right now\n\
Needs you: \"no\", or what it needs from the owner (a question to answer, an error to look \
at, a choice to make)\n\
Reply with only those four lines."
            .to_string(),
        SessionKind::Terminal => "The text on stdin is the recent output of a terminal (a \
shell) and what its screen shows now. Its owner wants to catch up on it without reading it. \
Summarize it in exactly these four lines, plain text, no markdown, each line under 30 words:\n\
Ran: the main commands that were run\n\
Result: how they ended (worked, failed with what error)\n\
Now: what it's doing right now (a command still running, or the prompt)\n\
Needs you: \"no\", or what needs the owner (a command waiting for input, a failure to look \
at)\n\
Reply with only those four lines."
            .to_string(),
    }
}

/// Where a session's history came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistorySource {
    /// The conversation the CLI saved (named).
    Conversation,
    /// The end of the session's scrollback.
    Scrollback,
}

/// What the session is doing, in words, for the summarizing CLI. Only what changes when
/// the session does something (no times), so an unchanged session gets the same input and
/// its summary can be reused.
pub fn status_words(s: &SessionInfo) -> String {
    match (&s.state, s.kind) {
        (SessionState::Running, SessionKind::Terminal) => "the shell is running".into(),
        (SessionState::Exited { code }, SessionKind::Terminal) => match code {
            Some(c) => format!("the shell has exited (code {c})"),
            None => "the shell was killed".into(),
        },
        (SessionState::Running, _) => match s.status {
            Status::Running => "working".into(),
            Status::Waiting => "waiting for the user to answer".into(),
            Status::Done | Status::Idle if s.finished_turn => {
                "finished its turn, waiting for the next prompt".into()
            }
            Status::Done | Status::Idle => "idle, no prompt yet".into(),
        },
        (SessionState::Exited { code }, _) => match code {
            Some(c) => format!("the agent has exited (code {c})"),
            None => "the agent was killed".into(),
        },
        (SessionState::Stopped, _) => "stopped (harness restarted); it can be resumed".into(),
    }
}

/// The text handed to the summarizing CLI on stdin.
pub fn input(s: &SessionInfo, source: HistorySource, history: &str, screen: &str) -> String {
    let what = if s.is_terminal() {
        "Terminal"
    } else {
        "Agent session"
    };
    let mut out = format!(
        "{what}: {} ({}) in {}\nStatus: {}\n",
        s.name,
        if s.is_terminal() {
            s.program()
        } else {
            s.tool.clone()
        },
        s.cwd.display(),
        status_words(s)
    );
    let history = history.trim();
    match source {
        HistorySource::Conversation => {
            out.push_str("\n--- Its conversation, oldest first ---\n");
        }
        HistorySource::Scrollback => {
            out.push_str("\n--- The end of its terminal output, oldest first ---\n");
        }
    }
    out.push_str(if history.is_empty() {
        "(nothing yet)"
    } else {
        history
    });
    out.push_str("\n\n--- Its screen right now ---\n");
    let screen = trim_lines(screen);
    out.push_str(if screen.is_empty() {
        "(blank)"
    } else {
        &screen
    });
    out.push('\n');
    out
}

/// Lines with trailing spaces removed, and no blank lines at the start or end.
pub fn trim_lines(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let start = lines
        .iter()
        .position(|l| !l.is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|l| !l.is_empty())
        .map_or(start, |i| i + 1);
    lines[start..end].join("\n")
}

/// The first `max` characters of `text` (with `…` if it was longer).
pub fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// History from a list of entries (oldest first): the first one (usually what the session
/// was asked) and then as many of the latest as fit in `max` characters, with a marker for
/// what was left out between.
pub fn condense(entries: &[String], max: usize) -> String {
    let Some((first, rest)) = entries.split_first() else {
        return String::new();
    };
    let first = clip(first, MAX_ENTRY_CHARS);
    let mut budget = max.saturating_sub(first.chars().count() + 1);
    let mut tail: Vec<String> = Vec::new();
    for e in rest.iter().rev() {
        let e = clip(e, MAX_ENTRY_CHARS);
        let n = e.chars().count() + 1;
        if n > budget {
            break;
        }
        budget -= n;
        tail.push(e);
    }
    let left_out = rest.len() - tail.len();
    let mut out = first;
    if left_out > 0 {
        out.push_str(&format!("\n[… {left_out} earlier entries left out …]"));
    }
    for e in tail.into_iter().rev() {
        out.push('\n');
        out.push_str(&e);
    }
    out
}

/// The last `max` characters of `text`, starting at a line boundary.
pub fn tail(text: &str, max: usize) -> String {
    let text = trim_lines(text);
    let n = text.chars().count();
    if n <= max {
        return text;
    }
    let cut: String = text.chars().skip(n - max).collect();
    match cut.split_once('\n') {
        Some((_, rest)) => format!("[… earlier output left out …]\n{rest}"),
        None => cut,
    }
}

/// A stable fingerprint of a summary's input (FNV-1a, hex): the same input gets the same
/// key across daemon restarts and versions, so a summary saved earlier can be reused.
pub fn key(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// The order of a project's summary panel: newest activity first.
pub fn panel_order<'a>(
    sessions: impl IntoIterator<Item = &'a SessionInfo>,
) -> Vec<&'a SessionInfo> {
    let mut v: Vec<&SessionInfo> = sessions.into_iter().collect();
    v.sort_by(|a, b| {
        (std::cmp::Reverse(a.status_since), &a.id).cmp(&(std::cmp::Reverse(b.status_since), &b.id))
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn session(id: &str, since: u64) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            name: format!("s-{id}"),
            tool: "claude".into(),
            cwd: PathBuf::from("/p"),
            command: vec!["claude".into()],
            created_at: 1,
            state: SessionState::Running,
            attached: 0,
            status: Status::Running,
            status_since: since,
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

    #[test]
    fn parses_labelled_lines() {
        let s = parse(
            "Asked: fix the login test\nDid: changed auth.ts;\n  ran the tests\nNow: done\nNeeds you: no",
        );
        assert_eq!(s.lines.len(), 4);
        assert_eq!(s.lines[1].label, "Did");
        assert_eq!(s.lines[1].text, "changed auth.ts; ran the tests");
        assert_eq!(s.needs_you, None);
        assert!(s.lines.iter().all(|l| !l.alert));
    }

    #[test]
    fn needs_you_is_an_alert_unless_it_says_no() {
        let s = parse("**Asked:** x\n- **Needs you:** answer its question about the migration");
        assert_eq!(s.lines[0].text, "x");
        assert_eq!(
            s.needs_you.as_deref(),
            Some("answer its question about the migration")
        );
        assert!(s.lines[1].alert);
        for no in ["No.", "no — still working", "Nothing", "none", ""] {
            assert_eq!(parse(&format!("Needs you: {no}")).needs_you, None, "{no}");
        }
        // "Now: …" isn't "Needs you".
        assert_eq!(parse("Now: waiting").needs_you, None);
    }

    #[test]
    fn only_a_running_session_needs_you() {
        let mut s = session("a", 1);
        let text = "Asked: x\nNeeds you: answer it";
        assert!(for_session(text, &s).needs_you.is_some());
        s.state = SessionState::Stopped;
        let shown = for_session(text, &s);
        assert_eq!(shown.needs_you, None);
        assert!(shown.lines.iter().all(|l| !l.alert));
        assert_eq!(shown.lines[1].text, "answer it");
    }

    #[test]
    fn unlabelled_text_is_kept() {
        let s = parse("I couldn't tell.\nIt printed nothing.");
        assert_eq!(s.lines.len(), 1);
        assert_eq!(s.lines[0].label, "");
        assert_eq!(s.lines[0].text, "I couldn't tell. It printed nothing.");
    }

    #[test]
    fn input_has_no_times_so_unchanged_sessions_match() {
        let mut a = session("a", 100);
        let one = input(&a, HistorySource::Scrollback, "> hi\necho: hi", "> \n\n");
        a.status_since = 999; // time moves on, nothing else happens
        let two = input(&a, HistorySource::Scrollback, "> hi\necho: hi", "> ");
        assert_eq!(key(&one), key(&two));
        a.status = Status::Waiting;
        let three = input(&a, HistorySource::Scrollback, "> hi\necho: hi", "> ");
        assert_ne!(key(&one), key(&three));
        assert!(three.contains("Status: waiting for the user to answer"));
        assert!(three.contains("--- The end of its terminal output"));
    }

    #[test]
    fn status_words_for_terminals_and_ended_sessions() {
        let mut t = session("t", 1);
        t.kind = SessionKind::Terminal;
        t.command = vec!["/bin/zsh".into()];
        assert_eq!(status_words(&t), "the shell is running");
        t.state = SessionState::Exited { code: Some(2) };
        assert_eq!(status_words(&t), "the shell has exited (code 2)");
        let mut a = session("a", 1);
        a.status = Status::Idle;
        assert_eq!(status_words(&a), "idle, no prompt yet");
        a.finished_turn = true;
        assert!(status_words(&a).starts_with("finished its turn"));
        a.state = SessionState::Stopped;
        assert!(status_words(&a).starts_with("stopped"));
        assert!(input(&t, HistorySource::Scrollback, "", "").starts_with("Terminal: s-t (zsh)"));
    }

    #[test]
    fn condense_keeps_the_first_and_the_latest() {
        let entries: Vec<String> = (0..100).map(|i| format!("entry {i:03}")).collect();
        let out = condense(&entries, 120);
        assert!(out.starts_with("entry 000\n[… "));
        assert!(out.ends_with("entry 099"));
        assert!(out.chars().count() <= 160);
        assert_eq!(condense(&entries[..2], 1000), "entry 000\nentry 001");
        assert_eq!(condense(&[], 10), "");
        let long = vec!["x".repeat(5000)];
        assert_eq!(condense(&long, 100_000).chars().count(), MAX_ENTRY_CHARS);
    }

    #[test]
    fn tail_starts_at_a_line() {
        let text: String = (0..50).map(|i| format!("line {i}\n")).collect();
        let t = tail(&text, 30);
        assert!(t.starts_with("[… earlier output left out …]\nline"));
        assert!(t.ends_with("line 49"));
        assert_eq!(tail("\n\n a \n\n", 100), " a");
    }

    #[test]
    fn panel_is_newest_activity_first() {
        let (a, b, c) = (session("a", 10), session("b", 30), session("c", 20));
        let order: Vec<&str> = panel_order([&a, &b, &c])
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(order, ["b", "c", "a"]);
    }

    #[test]
    fn key_is_stable() {
        assert_eq!(key(""), "cbf29ce484222325");
        assert_ne!(key("a"), key("b"));
    }
}
