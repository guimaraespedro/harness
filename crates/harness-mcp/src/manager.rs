//! Merges what every adapter found into one list of servers, works out which sessions use
//! each one, and keeps health-check results (checked in the background).

use crate::check;
use harness_core::mcp::{McpConfigError, McpOrigin};
use harness_core::{
    Adapter, McpContext, McpHealth, McpReport, McpScope, McpServerInfo, McpTransport,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// Re-read config files at most this often (unless the folders change).
const DISCOVERY_TTL: Duration = Duration::from_secs(5);
/// Health checks running at once (each local one is a process).
const PARALLEL_CHECKS: usize = 6;

/// A session, as far as MCP is concerned.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SessionRef {
    pub id: String,
    pub tool: String,
    pub cwd: PathBuf,
}

/// One merged server.
#[derive(Debug, Clone)]
pub struct Row {
    pub key: String,
    pub name: String,
    pub transport: McpTransport,
    pub origins: BTreeSet<McpOrigin>,
    /// Some config that defines it has it switched on.
    pub enabled: bool,
    pub sessions: BTreeSet<String>,
    /// Where a local server is started for the check.
    pub run_dir: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub rows: Vec<Row>,
    pub errors: Vec<McpConfigError>,
}

fn key_for(name: &str, t: &McpTransport) -> String {
    let json = serde_json::to_string(t).unwrap_or_default();
    let hash = Sha256::digest(json.as_bytes());
    let hex: String = hash.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("{name}#{hex}")
}

/// Ask every adapter about every folder and merge the answers. Servers defined the same
/// way (same name, same command/URL, same env/headers) in several places become one row.
pub fn discover(
    adapters: &[Arc<dyn Adapter>],
    folders: &[PathBuf],
    sessions: &[SessionRef],
    home: &Path,
    env: &BTreeMap<String, String>,
) -> Discovery {
    let mut rows: BTreeMap<String, Row> = BTreeMap::new();
    let mut errors: BTreeMap<(String, PathBuf), String> = BTreeMap::new();
    for folder in folders {
        let ctx = McpContext {
            home: home.to_path_buf(),
            cwd: folder.clone(),
            env: env.clone(),
        };
        for adapter in adapters {
            let tool = adapter.id().to_string();
            // What a session of this tool in this folder ends up with: by name, the last
            // definition wins.
            let mut effective: BTreeMap<String, (String, bool)> = BTreeMap::new();
            for src in adapter.mcp_sources(&ctx) {
                if let Some(e) = &src.error {
                    errors.insert((tool.clone(), src.file.clone()), e.clone());
                }
                for server in &src.servers {
                    let key = key_for(&server.name, &server.transport);
                    let row = rows.entry(key.clone()).or_insert_with(|| Row {
                        key: key.clone(),
                        name: server.name.clone(),
                        transport: server.transport.clone(),
                        origins: BTreeSet::new(),
                        enabled: false,
                        sessions: BTreeSet::new(),
                        run_dir: home.to_path_buf(),
                    });
                    row.origins.insert(McpOrigin {
                        tool: tool.clone(),
                        file: src.file.clone(),
                        scope: src.scope,
                    });
                    row.enabled |= server.enabled;
                    if src.scope != McpScope::User {
                        row.run_dir = folder.clone();
                    }
                    effective.insert(server.name.clone(), (key, server.enabled));
                }
            }
            for s in sessions
                .iter()
                .filter(|s| s.tool == tool && &s.cwd == folder)
            {
                for (key, enabled) in effective.values() {
                    if let (true, Some(row)) = (*enabled, rows.get_mut(key)) {
                        row.sessions.insert(s.id.clone());
                    }
                }
            }
        }
    }
    let mut rows: Vec<Row> = rows.into_values().collect();
    rows.sort_by(|a, b| (&a.name, &a.origins, &a.key).cmp(&(&b.name, &b.origins, &b.key)));
    Discovery {
        rows,
        errors: errors
            .into_iter()
            .map(|((tool, file), error)| McpConfigError { tool, file, error })
            .collect(),
    }
}

#[derive(Default)]
struct Entry {
    health: Option<McpHealth>,
    checked_at: Option<u64>,
    running: bool,
}

/// The last discovery: its inputs, when it ran, and its result.
struct LastDiscovery {
    folders: Vec<PathBuf>,
    sessions: Vec<SessionRef>,
    at: Instant,
    result: Arc<Discovery>,
}

#[derive(Default)]
struct Inner {
    last: Option<LastDiscovery>,
    health: HashMap<String, Entry>,
}

/// Owns MCP state in the daemon.
pub struct McpManager {
    home: PathBuf,
    env: BTreeMap<String, String>,
    inner: Mutex<Inner>,
    slots: Arc<Semaphore>,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl McpManager {
    /// `env`: environment for `${VAR}`s in config and for local servers (harness's own).
    pub fn new(home: PathBuf, env: BTreeMap<String, String>) -> Arc<Self> {
        Arc::new(Self {
            home,
            env,
            inner: Mutex::default(),
            slots: Arc::new(Semaphore::new(PARALLEL_CHECKS)),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The servers for these folders and sessions, with their latest health. Servers never
    /// checked are checked in the background; `recheck` re-checks every server.
    pub async fn report(
        self: &Arc<Self>,
        adapters: Vec<Arc<dyn Adapter>>,
        mut folders: Vec<PathBuf>,
        mut sessions: Vec<SessionRef>,
        recheck: bool,
    ) -> McpReport {
        folders.extend(sessions.iter().map(|s| s.cwd.clone()));
        folders.sort();
        folders.dedup();
        sessions.sort();
        let cached = {
            let inner = self.lock();
            inner.last.as_ref().and_then(|l| {
                (l.folders == folders && l.sessions == sessions && l.at.elapsed() < DISCOVERY_TTL)
                    .then(|| Arc::clone(&l.result))
            })
        };
        let discovery = match cached {
            Some(d) => d,
            None => {
                let (home, env) = (self.home.clone(), self.env.clone());
                let (f, s) = (folders.clone(), sessions.clone());
                let d =
                    tokio::task::spawn_blocking(move || discover(&adapters, &f, &s, &home, &env))
                        .await
                        .unwrap_or_default();
                let d = Arc::new(d);
                // Results for servers not in this discovery are kept: another client may
                // ask about other folders. (Keys are per definition, so this stays small.)
                let mut inner = self.lock();
                inner.last = Some(LastDiscovery {
                    folders,
                    sessions,
                    at: Instant::now(),
                    result: Arc::clone(&d),
                });
                d
            }
        };
        self.start_checks(&discovery, recheck);
        self.build_report(&discovery)
    }

    fn start_checks(self: &Arc<Self>, d: &Discovery, all: bool) {
        let mut inner = self.lock();
        for row in d.rows.iter().filter(|r| r.enabled) {
            let entry = inner.health.entry(row.key.clone()).or_default();
            if entry.running || (entry.health.is_some() && !all) {
                continue;
            }
            entry.running = true;
            let (me, key) = (Arc::clone(self), row.key.clone());
            let (transport, dir) = (row.transport.clone(), row.run_dir.clone());
            tokio::spawn(async move {
                let health = match me.slots.acquire().await {
                    Ok(_permit) => check::check(&transport, &dir).await,
                    Err(_) => return,
                };
                tracing::info!(server = %key, ?health, "MCP health check");
                let mut inner = me.lock();
                if let Some(e) = inner.health.get_mut(&key) {
                    e.health = Some(health);
                    e.checked_at = Some(now_secs());
                    e.running = false;
                }
            });
        }
    }

    fn build_report(&self, d: &Discovery) -> McpReport {
        let inner = self.lock();
        let servers = d
            .rows
            .iter()
            .map(|r| {
                let entry = inner.health.get(&r.key);
                let health = if !r.enabled {
                    McpHealth::Disabled
                } else {
                    entry
                        .and_then(|e| e.health.clone())
                        .unwrap_or(McpHealth::Checking)
                };
                McpServerInfo {
                    key: r.key.clone(),
                    name: r.name.clone(),
                    kind: r.transport.kind().into(),
                    target: r.transport.target(),
                    origins: r.origins.iter().cloned().collect(),
                    health,
                    checking: r.enabled && entry.is_some_and(|e| e.running),
                    checked_at: entry.and_then(|e| e.checked_at),
                    sessions: r.sessions.iter().cloned().collect(),
                }
            })
            .collect();
        McpReport {
            servers,
            config_errors: d.errors.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::{LaunchOpts, McpConfigSource, McpServerConfig, SpawnSpec};

    /// An adapter whose config is given directly: user servers everywhere, project
    /// servers only in folders whose name starts with "p".
    struct Fake {
        id: &'static str,
        user: Vec<McpServerConfig>,
        project: Vec<McpServerConfig>,
    }

    impl Adapter for Fake {
        fn id(&self) -> &str {
            self.id
        }
        fn launch(&self, _: &LaunchOpts) -> anyhow::Result<SpawnSpec> {
            anyhow::bail!("not used")
        }
        fn resume(&self, _: &str, _: &LaunchOpts) -> Option<SpawnSpec> {
            None
        }
        fn mcp_sources(&self, ctx: &McpContext) -> Vec<McpConfigSource> {
            let mut user = McpConfigSource::new(self.id, "/home/u/user.json", McpScope::User);
            user.servers = self.user.clone();
            let mut out = vec![user];
            let name = ctx.cwd.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with('p') {
                let mut p =
                    McpConfigSource::new(self.id, ctx.cwd.join("proj.json"), McpScope::Project);
                p.servers = self.project.clone();
                out.push(p);
            }
            out
        }
    }

    fn server(name: &str, cmd: &str, enabled: bool) -> McpServerConfig {
        McpServerConfig {
            name: name.into(),
            transport: McpTransport::Stdio {
                command: cmd.into(),
                args: vec![],
                env: BTreeMap::new(),
                cwd: None,
            },
            enabled,
        }
    }

    fn sref(id: &str, tool: &str, cwd: &str) -> SessionRef {
        SessionRef {
            id: id.into(),
            tool: tool.into(),
            cwd: cwd.into(),
        }
    }

    #[test]
    fn merges_identical_servers_and_tracks_sessions() {
        let claude: Arc<dyn Adapter> = Arc::new(Fake {
            id: "claude",
            user: vec![server("github", "gh-mcp", true), server("off", "x", false)],
            project: vec![
                server("db", "db-mcp", true),
                server("github", "other", true),
            ],
        });
        let codex: Arc<dyn Adapter> = Arc::new(Fake {
            id: "codex",
            user: vec![server("github", "gh-mcp", true)],
            project: vec![],
        });
        let sessions = [
            sref("s1", "claude", "/w/proj"),
            sref("s2", "claude", "/w/misc"),
            sref("s3", "codex", "/w/proj"),
        ];
        let d = discover(
            &[claude, codex],
            &["/w/proj".into(), "/w/misc".into()],
            &sessions,
            Path::new("/home/u"),
            &BTreeMap::new(),
        );
        let names: Vec<_> = d
            .rows
            .iter()
            .map(|r| (r.name.as_str(), r.transport.target()))
            .collect();
        assert_eq!(
            names,
            [
                ("db", "db-mcp".to_string()),
                ("github", "gh-mcp".into()),
                ("github", "other".into()),
                ("off", "x".into()),
            ]
        );
        let row = |n: &str, t: &str| {
            d.rows
                .iter()
                .find(|r| r.name == n && r.transport.target() == t)
                .unwrap()
        };
        // Same github in Claude and Codex user config: one row, two origins.
        let gh = row("github", "gh-mcp");
        assert_eq!(
            gh.origins
                .iter()
                .map(|o| o.tool.as_str())
                .collect::<Vec<_>>(),
            ["claude", "codex"]
        );
        // In /w/proj the project's github overrides Claude's user one for s1.
        assert_eq!(
            gh.sessions.iter().collect::<Vec<_>>(),
            ["s2", "s3"],
            "s1 uses the project github instead"
        );
        assert_eq!(
            row("github", "other").sessions.iter().collect::<Vec<_>>(),
            ["s1"]
        );
        assert_eq!(row("github", "other").run_dir, Path::new("/w/proj"));
        assert_eq!(gh.run_dir, Path::new("/home/u"));
        assert!(!row("off", "x").enabled);
        assert!(row("off", "x").sessions.is_empty());
    }
}
