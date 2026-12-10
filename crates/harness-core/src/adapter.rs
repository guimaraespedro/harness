//! The adapter interface: everything CLI-specific lives behind this trait (implemented in
//! `harness-adapters`).

use crate::mcp::{McpConfigSource, McpContext};
use crate::session::{SessionKind, Status};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What the user asked for when starting (or resuming) a session.
#[derive(Debug, Clone, Default)]
pub struct LaunchOpts {
    pub cwd: PathBuf,
    /// Extra arguments passed straight to the CLI.
    pub args: Vec<String>,
    /// Model to use (the CLI's own name for it), if not the CLI's default.
    pub model: Option<String>,
    /// First prompt to send, if any.
    pub prompt: Option<String>,
    /// The environment the agent will run with. Read-only: lets an adapter extend a
    /// variable the user already set instead of replacing it.
    pub env: BTreeMap<String, String>,
    /// How this session's hooks reach harness. `None` = don't wire up launch-time hooks.
    pub hook: Option<SessionHook>,
}

/// Per-session details for CLIs whose hooks are set up at launch (command-line flags,
/// environment variables, generated files) rather than in the user's folder.
#[derive(Debug, Clone)]
pub struct SessionHook {
    /// The harness binary.
    pub program: PathBuf,
    pub session_id: String,
    /// Per-boot secret; hook events without it are rejected.
    pub token: String,
    /// Private folder for files generated for this session. The daemon creates it before
    /// `launch` and deletes it when the session ends.
    pub run_dir: PathBuf,
}

impl SessionHook {
    /// `'<harness>' hook-event`: the session id and token come from the agent's
    /// environment (`HARNESS_SESSION_ID`, `HARNESS_HOOK_TOKEN`). The command is the same
    /// for every session, which matters for CLIs that ask the user to trust a hook.
    pub fn command(&self) -> String {
        format!(
            "{} hook-event",
            shell_quote(&self.program.to_string_lossy())
        )
    }

    /// Like [`command`](Self::command) but with the session id and token as arguments,
    /// for CLIs that may scrub variables like `*_TOKEN` from a hook's environment.
    pub fn command_with_ids(&self) -> String {
        format!(
            "{} --session {} --token {}",
            self.command(),
            shell_quote(&self.session_id),
            shell_quote(&self.token)
        )
    }

    /// The same as [`command_with_ids`](Self::command_with_ids), as an argument list.
    pub fn argv_with_ids(&self) -> Vec<String> {
        vec![
            self.program.to_string_lossy().into_owned(),
            "hook-event".into(),
            "--session".into(),
            self.session_id.clone(),
            "--token".into(),
            self.token.clone(),
        ]
    }
}

/// Quote a string for `sh -c`.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A fully resolved command to run in a PTY.
#[derive(Debug, Clone, Default)]
pub struct SpawnSpec {
    pub program: String,
    pub args: Vec<String>,
    /// Extra environment variables on top of the client's environment.
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    /// Status will arrive through hooks wired up by this command line / environment.
    pub launch_hooks: bool,
}

/// A one-off question for a CLI run headless (no terminal), e.g. to write a session's
/// summary (M10). Its answer is what the command prints; the text to work on goes to its
/// stdin.
#[derive(Debug, Clone, Default)]
pub struct HeadlessOpts {
    /// What to do with the text on stdin.
    pub prompt: String,
    /// Model to use (the CLI's own name for it), if not the CLI's default.
    pub model: Option<String>,
    /// Folder to run it in (a scratch folder, so no project's settings or hooks apply; for
    /// a PR review, the checkout being reviewed).
    pub cwd: PathBuf,
    /// Let it read files in `cwd` and run read-only git commands (a PR review), instead of
    /// no tools at all. It may never change anything.
    pub read_only_tools: bool,
    /// Save the conversation under this id (a UUID), so it can be continued later as a
    /// normal session (`resume`). `None`: don't save it.
    pub session_id: Option<String>,
}

/// Where a CLI's per-folder hooks (installed in the user's project) should send events.
#[derive(Debug, Clone)]
pub struct HookTarget {
    /// Shell command the CLI runs for each hook (hook JSON arrives on its stdin). The
    /// session id and auth token reach it through the agent's environment
    /// (`HARNESS_SESSION_ID`, `HARNESS_HOOK_TOKEN`).
    pub command: String,
    /// Folder for backups of any file the adapter edits.
    pub backup_dir: PathBuf,
}

/// Removes installed hooks when dropped.
pub struct HookGuard {
    cleanup: Option<Box<dyn FnOnce() + Send>>,
}

impl HookGuard {
    pub fn new(cleanup: impl FnOnce() + Send + 'static) -> Self {
        Self {
            cleanup: Some(Box::new(cleanup)),
        }
    }

    /// Drop without removing the hooks.
    pub fn disarm(mut self) {
        self.cleanup = None;
    }
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        if let Some(f) = self.cleanup.take() {
            f();
        }
    }
}

/// What a hook event tells us.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusEvent {
    /// New status, if the event changes it.
    pub status: Option<Status>,
    /// The CLI's own conversation id, if the event carries it.
    pub native_id: Option<String>,
    /// Only apply `status` if the session is currently in this state.
    pub only_from: Option<Status>,
    /// The prompt the user just submitted, if the event carries it (used to title the
    /// session after its first prompt).
    pub prompt: Option<String>,
}

impl StatusEvent {
    pub fn status(status: Status) -> Self {
        Self {
            status: Some(status),
            ..Default::default()
        }
    }

    /// `Running`, but only when currently waiting (the user answered a prompt).
    pub fn resumed_after_waiting() -> Self {
        Self {
            status: Some(Status::Running),
            only_from: Some(Status::Waiting),
            ..Default::default()
        }
    }

    pub fn with_native_id(mut self, id: Option<&str>) -> Self {
        self.native_id = id.filter(|s| !s.is_empty()).map(String::from);
        self
    }

    pub fn with_prompt(mut self, prompt: Option<&str>) -> Self {
        self.prompt = prompt.filter(|s| !s.trim().is_empty()).map(String::from);
        self
    }
}

/// One agent CLI. Status sources, in order of preference:
/// 1. hooks installed per folder (`install_hooks`, e.g. Claude's `settings.local.json`),
/// 2. hooks wired up at launch (`SpawnSpec::launch_hooks`, e.g. Codex `-c` overrides),
/// 3. neither: harness guesses from output activity.
pub trait Adapter: Send + Sync {
    /// Short identifier used on the command line, e.g. `claude`.
    fn id(&self) -> &str;
    /// An AI agent (the default), or a plain terminal.
    fn kind(&self) -> SessionKind {
        SessionKind::Agent
    }
    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec>;
    /// Command to resume a previous conversation; `None` if the CLI can't resume.
    /// `opts.prompt` is ignored by most CLIs here.
    fn resume(&self, native_id: &str, opts: &LaunchOpts) -> Option<SpawnSpec>;

    /// Install status hooks for a session in `cwd`. Must be idempotent. `None` = this CLI
    /// has no per-folder hooks.
    fn install_hooks(&self, _cwd: &Path, _hook: &HookTarget) -> anyhow::Result<Option<HookGuard>> {
        Ok(None)
    }

    /// Remove hooks a previous run may have left behind (e.g. after a crash).
    fn remove_hooks(&self, _cwd: &Path, _hook: &HookTarget) -> anyhow::Result<()> {
        Ok(())
    }

    /// Turn a hook payload (what the CLI wrote to the hook's stdin) into a status event.
    fn parse_hook(&self, _payload: &[u8]) -> anyhow::Result<StatusEvent> {
        anyhow::bail!("{} does not send hook events", self.id())
    }

    /// Whether this CLI's hooks report the text of each prompt the user submits
    /// ([`StatusEvent::prompt`]). If not, harness titles the session from the first line
    /// typed into it instead.
    fn prompts_in_hooks(&self) -> bool {
        false
    }

    /// The MCP servers this CLI would load for a session in `ctx.cwd`: every config file
    /// it reads (user and project scopes), in increasing precedence (a later source's
    /// server replaces an earlier one with the same name). Files that don't exist are left
    /// out. Read-only: never edits anything.
    fn mcp_sources(&self, _ctx: &McpContext) -> Vec<McpConfigSource> {
        Vec::new()
    }

    /// The command that answers [`HeadlessOpts::prompt`] about the text on its stdin and
    /// prints the answer, without a terminal and without saving a conversation. `None` if
    /// this CLI can't (it then can't write summaries).
    fn headless(&self, _opts: &HeadlessOpts) -> Option<SpawnSpec> {
        None
    }

    /// The conversation this CLI saved for `native_id` (its own conversation id) started
    /// in `ctx.cwd`: one entry per prompt, reply and tool call, oldest first, as plain
    /// text. `None` if it can't be found or read (harness then uses the scrollback).
    fn saved_conversation(&self, _native_id: &str, _ctx: &McpContext) -> Option<Vec<String>> {
        None
    }

    /// How to run this CLI as a chat (M13): without a terminal, its messages, tool calls
    /// and questions as data. `None` if it can't (its sessions stay terminals).
    fn chat(&self) -> Option<&dyn ChatProtocol> {
        None
    }
}

/// A CLI that can run as a chat: started with pipes instead of a terminal, one message per
/// line each way.
pub trait ChatProtocol: Send + Sync {
    /// The command for a new chat, or (with `resume`, its own conversation id) one that
    /// continues an earlier conversation.
    fn spawn(&self, opts: &LaunchOpts, resume: Option<&str>) -> anyhow::Result<SpawnSpec>;
    /// Reads and writes the lines of one run of that command.
    fn codec(&self) -> Box<dyn ChatCodec>;
    /// What to call the agent in questions ("Claude wants to…").
    fn agent_name(&self) -> &str;
}

/// One run's conversation, line by line.
pub trait ChatCodec: Send {
    /// Lines to write as soon as it starts.
    fn hello(&mut self) -> Vec<String>;
    /// What a line it printed means (nothing, for lines that don't matter).
    fn parse(&mut self, line: &str) -> Vec<crate::chat::ChatEvent>;
    /// The lines that tell it `cmd`.
    fn encode(&mut self, cmd: &crate::chat::ChatCommand) -> Vec<String>;
}

/// The program to run for a built-in CLI: `$HARNESS_<ID>_BIN` if set (tests point it at
/// the fake agent; also handy if the CLI isn't on the daemon's PATH), else `default`.
pub fn program_override(id: &str, default: &str) -> String {
    let var = format!("HARNESS_{}_BIN", id.to_ascii_uppercase());
    std::env::var(var)
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| default.into())
}
