//! The adapter interface: everything CLI-specific lives behind this trait (implemented in
//! `harness-adapters`). MCP methods arrive in M3.

use crate::session::Status;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What the user asked for when starting a session.
#[derive(Debug, Clone, Default)]
pub struct LaunchOpts {
    pub cwd: PathBuf,
    /// Extra arguments passed straight to the CLI.
    pub args: Vec<String>,
}

/// A fully resolved command to run in a PTY.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub program: String,
    pub args: Vec<String>,
    /// Extra environment variables on top of the client's environment.
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
}

/// Where a CLI's hooks should send their events.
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
}

pub trait Adapter: Send + Sync {
    /// Short identifier used on the command line, e.g. `claude`.
    fn id(&self) -> &str;
    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec>;
    /// Command to resume a previous conversation; `None` if the CLI can't resume.
    fn resume(&self, native_id: &str, cwd: &Path) -> Option<SpawnSpec>;

    /// Install status hooks for a session in `cwd`. Must be idempotent. `None` = this CLI
    /// has no hooks; harness then guesses status from output activity.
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
}
