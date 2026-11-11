//! MCP servers: where agent CLIs configure them (found by each adapter), and the health
//! report the daemon sends to clients.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Which layer of a CLI's config a server comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpScope {
    /// The user's own config, used in every folder.
    User,
    /// A file in the project (often committed and shared).
    Project,
    /// Private to the user, but only for one project (Claude Code's "local" scope).
    Local,
    /// Comes with a plugin the user turned on (Claude Code plugins).
    Plugin,
}

impl McpScope {
    pub fn label(self) -> &'static str {
        match self {
            McpScope::User => "user",
            McpScope::Project => "project",
            McpScope::Local => "local",
            McpScope::Plugin => "plugin",
        }
    }
}

/// How to reach a server, fully resolved (environment variables already substituted).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        /// Added to harness's own environment.
        #[serde(default)]
        env: BTreeMap<String, String>,
        /// `None` = the project folder (or the home folder for user-scope servers).
        #[serde(default)]
        cwd: Option<PathBuf>,
    },
    /// Streamable HTTP.
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// The older HTTP + Server-Sent Events transport.
    Sse {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// The config entry can't be used (unknown type, missing command…).
    Invalid { reason: String },
}

impl McpTransport {
    /// `stdio` / `http` / `sse` / `?`.
    pub fn kind(&self) -> &'static str {
        match self {
            McpTransport::Stdio { .. } => "stdio",
            McpTransport::Http { .. } => "http",
            McpTransport::Sse { .. } => "sse",
            McpTransport::Invalid { .. } => "?",
        }
    }

    /// The command line or URL, for display. Never includes headers or environment.
    pub fn target(&self) -> String {
        match self {
            McpTransport::Stdio { command, args, .. } => {
                let mut parts = vec![display_arg(command)];
                parts.extend(args.iter().map(|a| display_arg(a)));
                parts.join(" ")
            }
            McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } => url.clone(),
            McpTransport::Invalid { reason } => reason.clone(),
        }
    }
}

fn display_arg(a: &str) -> String {
    if !a.is_empty()
        && a.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@=+,%~".contains(c))
    {
        a.to_string()
    } else {
        crate::shell_quote(a)
    }
}

/// One server entry in one config file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub transport: McpTransport,
    /// Turned off in the CLI's config (the CLI won't start it).
    pub enabled: bool,
}

/// One config file (or one section of a file) of one CLI, as an adapter found it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfigSource {
    /// Adapter id, e.g. `claude`.
    pub tool: String,
    pub file: PathBuf,
    pub scope: McpScope,
    pub servers: Vec<McpServerConfig>,
    /// The file exists but couldn't be read or understood.
    pub error: Option<String>,
}

impl McpConfigSource {
    pub fn new(tool: &str, file: impl Into<PathBuf>, scope: McpScope) -> Self {
        Self {
            tool: tool.into(),
            file: file.into(),
            scope,
            servers: Vec::new(),
            error: None,
        }
    }
}

/// What an adapter needs to find a CLI's MCP config for sessions in one folder.
#[derive(Debug, Clone)]
pub struct McpContext {
    /// The user's home folder.
    pub home: PathBuf,
    /// The session's folder.
    pub cwd: PathBuf,
    /// Environment variables (for config locations like `CODEX_HOME`, and `${VAR}` in
    /// config values).
    pub env: BTreeMap<String, String>,
}

impl McpContext {
    pub fn var(&self, name: &str) -> Option<&str> {
        self.env
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// The git repository containing `cwd`, or `cwd` itself.
    pub fn project_root(&self) -> &Path {
        self.cwd
            .ancestors()
            .find(|d| d.join(".git").exists())
            .unwrap_or(&self.cwd)
    }
}

// ---------------------------------------------------------------------------------------
// The report sent to clients

/// Health of one server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum McpHealth {
    /// Never checked yet (a check is on its way).
    Checking,
    Ok {
        tools: Vec<McpTool>,
        latency_ms: u64,
    },
    /// The server wants a login (HTTP 401/403). harness never logs in.
    NeedsAuth { detail: String },
    Failing {
        error: String,
        latency_ms: Option<u64>,
    },
    /// Turned off in the CLI's config; not checked.
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// Where one server is configured.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct McpOrigin {
    pub tool: String,
    pub file: PathBuf,
    pub scope: McpScope,
}

/// One row of the MCP screen: a server, merged across every config that defines it the
/// same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerInfo {
    /// Stable identifier: name + a hash of how it's launched.
    pub key: String,
    pub name: String,
    /// `stdio` / `http` / `sse` / `?`.
    pub kind: String,
    /// Command line or URL.
    pub target: String,
    pub origins: Vec<McpOrigin>,
    pub health: McpHealth,
    /// A check is running right now (`health` is the previous result).
    pub checking: bool,
    /// When `health` was determined (Unix seconds).
    pub checked_at: Option<u64>,
    /// Ids of the sessions whose tool loads this server in their folder.
    pub sessions: Vec<String>,
}

/// A config file that exists but couldn't be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfigError {
    pub tool: String,
    pub file: PathBuf,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpReport {
    pub servers: Vec<McpServerInfo>,
    pub config_errors: Vec<McpConfigError>,
}

impl McpReport {
    /// Some server is still being checked.
    pub fn busy(&self) -> bool {
        self.servers
            .iter()
            .any(|s| s.checking || s.health == McpHealth::Checking)
    }
}
