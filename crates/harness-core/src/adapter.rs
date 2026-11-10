//! The adapter interface: everything CLI-specific lives behind this trait (implemented in
//! `harness-adapters`). Hook, status and MCP methods arrive in later milestones.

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

pub trait Adapter: Send + Sync {
    /// Short identifier used on the command line, e.g. `claude`.
    fn id(&self) -> &str;
    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec>;
    /// Command to resume a previous conversation; `None` if the CLI can't resume.
    fn resume(&self, native_id: &str, cwd: &Path) -> Option<SpawnSpec>;
}
