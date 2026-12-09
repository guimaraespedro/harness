//! Session summaries (M10): where each one is, what a summary is written from, and running
//! the summarizing CLI headless. The daemon (`server.rs`) decides when.
//!
//! A summary is current while its session hasn't printed anything since (a byte count, so
//! checking is free); after that, pressing Summarize builds the input again and only asks
//! the CLI when the input really changed (its fingerprint is saved with the summary, so
//! this holds across daemon restarts too).

use crate::session::Session;
use harness_core::summary::{
    condense, input, tail, HistorySource, SessionSummary, SummaryState, MAX_HISTORY_CHARS,
};
use harness_core::{
    McpContext, SessionInfo, SessionKind, SpawnSpec, HOOK_TOKEN_ENV, SESSION_ID_ENV,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// Summaries written at the same time, at most (the rest wait their turn).
pub const MAX_PARALLEL: usize = 4;
/// A summarizing CLI that hasn't answered by then is stopped.
pub const TIMEOUT: Duration = Duration::from_secs(180);
/// Longest summary kept (a CLI that ignores the format shouldn't flood the panel).
pub const MAX_SUMMARY_CHARS: usize = 2_000;

#[derive(Debug, Clone, Default)]
struct Entry {
    state: SummaryState,
    /// The latest summary (kept while a newer one is being written).
    text: Option<String>,
    error: Option<String>,
    at: u64,
    /// The session's output count when `text` was written from it.
    seq: u64,
}

/// Every session's summary state, in memory.
#[derive(Default)]
pub struct Summaries {
    entries: Mutex<HashMap<String, Entry>>,
}

/// What a finished job found.
pub enum Outcome {
    Written { text: String, at: u64 },
    Failed(String),
}

impl Summaries {
    fn entries(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Where session `s`'s summary is.
    pub fn report(&self, s: &Session) -> SessionSummary {
        let entries = self.entries();
        let Some(e) = entries.get(&s.id) else {
            return SessionSummary::none(&s.id);
        };
        SessionSummary {
            session: s.id.clone(),
            state: e.state,
            text: e.text.clone(),
            error: e.error.clone(),
            at: e.at,
            outdated: e.text.is_some() && e.seq != s.output_seq(),
        }
    }

    /// Pressing Summarize on `s`: true if a summary has to be (re)written (it's then marked
    /// as being written); false if the one there is current or is being written already.
    pub fn begin(&self, s: &Session) -> bool {
        let mut entries = self.entries();
        let e = entries.entry(s.id.clone()).or_default();
        match e.state {
            SummaryState::Working => false,
            SummaryState::Ready if e.seq == s.output_seq() => false,
            _ => {
                e.state = SummaryState::Working;
                e.error = None;
                true
            }
        }
    }

    /// A job for session `id`, started when its output count was `seq`, is done.
    pub fn finish(&self, id: &str, seq: u64, outcome: Outcome) {
        let mut entries = self.entries();
        let Some(e) = entries.get_mut(id) else {
            return; // the session was removed meanwhile
        };
        match outcome {
            Outcome::Written { text, at } => {
                e.state = SummaryState::Ready;
                e.text = Some(text);
                e.at = at;
                e.seq = seq;
                e.error = None;
            }
            Outcome::Failed(why) => {
                e.state = SummaryState::Failed;
                e.error = Some(why);
            }
        }
    }

    pub fn forget(&self, id: &str) {
        self.entries().remove(id);
    }
}

/// What the summarizing CLI gets on stdin for session `s`: its saved conversation if its
/// adapter can read it, else the end of its scrollback; plus its screen now. Also returns
/// the summary's cache key: the history and screen only, so a status change without new
/// output (e.g. "stopped" after a daemon restart) doesn't cost a new summary.
pub fn build_input(s: &Session, info: &SessionInfo, ctx: &McpContext) -> (String, String) {
    let conversation = match (info.kind, &info.native_id, &s.adapter) {
        (SessionKind::Agent, Some(id), Some(adapter)) => adapter
            .saved_conversation(id, ctx)
            .filter(|c| !c.is_empty()),
        _ => None,
    };
    let (source, history) = match conversation {
        Some(entries) => (
            HistorySource::Conversation,
            condense(&entries, MAX_HISTORY_CHARS),
        ),
        None => (
            HistorySource::Scrollback,
            tail(&s.plain_history(), MAX_HISTORY_CHARS),
        ),
    };
    let screen = s.screen_text();
    let key = harness_core::summary::key(&format!(
        "{}\n{source:?}\n{history}\n{}",
        harness_core::summary::instructions(info.kind),
        harness_core::summary::trim_lines(&screen)
    ));
    (input(info, source, &history, &screen), key)
}

/// Run a headless CLI command with `stdin` as its input and return what it printed, or
/// why it couldn't. `env` (the client's environment) replaces the daemon's if not empty.
pub async fn run_headless(
    spec: SpawnSpec,
    env: &BTreeMap<String, String>,
    stdin: String,
    timeout: Duration,
    max_chars: usize,
) -> Result<String, String> {
    let name = std::path::Path::new(&spec.program)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| spec.program.clone());
    let mut cmd = tokio::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(&spec.cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if !env.is_empty() {
        cmd.env_clear();
        cmd.envs(env);
    }
    cmd.envs(&spec.env);
    // Not a session: its hooks (if the user has any) must not report as one.
    cmd.env_remove(SESSION_ID_ENV).env_remove(HOOK_TOKEN_ENV);
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            format!("`{name}` isn't installed, or isn't on the PATH harness uses ({e})")
        }
        _ => format!("couldn't start `{name}`: {e}"),
    })?;
    if let Some(mut w) = child.stdin.take() {
        tokio::spawn(async move {
            let _ = w.write_all(stdin.as_bytes()).await;
            // Dropping it closes stdin: the CLI sees the end of its input.
        });
    }
    let out = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Err(format!("`{name}` failed: {e}")),
        Err(_) => {
            return Err(format!(
                "`{name}` didn't answer within {} seconds",
                timeout.as_secs()
            ))
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let why = last_lines(if stderr.trim().is_empty() {
            &stdout
        } else {
            &stderr
        });
        let code = out
            .status
            .code()
            .map(|c| format!("exit code {c}"))
            .unwrap_or_else(|| "killed".into());
        return Err(if why.is_empty() {
            format!("`{name}` failed ({code})")
        } else {
            format!("`{name}` failed ({code}): {why}")
        });
    }
    if stdout.is_empty() {
        return Err(format!("`{name}` answered with nothing"));
    }
    Ok(harness_core::summary::clip(&stdout, max_chars))
}

/// The last few non-empty lines of an error output, on one line.
fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let from = lines.len().saturating_sub(3);
    harness_core::summary::clip(&lines[from..].join(" "), 300)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(script: &str) -> SpawnSpec {
        SpawnSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn runs_with_stdin_and_reports_failures() {
        let env = BTreeMap::new();
        let ok = run_headless(
            spec("tr a-z A-Z"),
            &env,
            "hello".into(),
            TIMEOUT,
            MAX_SUMMARY_CHARS,
        )
        .await;
        assert_eq!(ok.unwrap(), "HELLO");
        let failed = run_headless(
            spec("echo nope >&2; exit 4"),
            &env,
            String::new(),
            TIMEOUT,
            MAX_SUMMARY_CHARS,
        )
        .await;
        assert_eq!(failed.unwrap_err(), "`sh` failed (exit code 4): nope");
        let empty = run_headless(
            spec("cat >/dev/null"),
            &env,
            "x".into(),
            TIMEOUT,
            MAX_SUMMARY_CHARS,
        )
        .await;
        assert_eq!(empty.unwrap_err(), "`sh` answered with nothing");
        let slow = run_headless(
            spec("sleep 5"),
            &env,
            String::new(),
            Duration::from_millis(200),
            MAX_SUMMARY_CHARS,
        )
        .await;
        assert!(slow.unwrap_err().contains("didn't answer within"));
        let missing = SpawnSpec {
            program: "/nonexistent/claude".into(),
            cwd: std::env::temp_dir(),
            ..Default::default()
        };
        let err = run_headless(missing, &env, String::new(), TIMEOUT, MAX_SUMMARY_CHARS)
            .await
            .unwrap_err();
        assert!(err.starts_with("`claude` isn't installed"), "{err}");
    }

    #[tokio::test]
    async fn not_reported_as_a_session() {
        let env: BTreeMap<String, String> = [
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            (SESSION_ID_ENV.to_string(), "abc".to_string()),
        ]
        .into();
        let out = run_headless(
            spec("echo \"[${HARNESS_SESSION_ID:-none}] $PATH\""),
            &env,
            String::new(),
            TIMEOUT,
            MAX_SUMMARY_CHARS,
        )
        .await;
        assert_eq!(out.unwrap(), "[none] /usr/bin:/bin");
    }
}
