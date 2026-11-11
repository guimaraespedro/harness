//! Each adapter finds its CLI's MCP config (user + project scopes) and never writes to it.

use harness_adapters::{claude::Claude, codex::Codex, gemini::Gemini, opencode::OpenCode};
use harness_core::{Adapter, McpConfigSource, McpContext, McpScope, McpTransport};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    cwd: PathBuf,
}

impl Fixture {
    /// `home/` and a git repo `repo/` with a subfolder `repo/app` (the session's folder).
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        let cwd = repo.join("app");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        Self {
            _tmp: tmp,
            home,
            repo,
            cwd,
        }
    }

    fn write(&self, path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn ctx(&self, env: &[(&str, &str)]) -> McpContext {
        McpContext {
            home: self.home.clone(),
            cwd: self.cwd.clone(),
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    /// Run discovery and check no file under the fixture changed.
    fn sources(&self, adapter: &dyn Adapter, env: &[(&str, &str)]) -> Vec<McpConfigSource> {
        let before = snapshot(self._tmp.path());
        let out = adapter.mcp_sources(&self.ctx(env));
        assert_eq!(before, snapshot(self._tmp.path()), "discovery wrote a file");
        out
    }
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.insert(p.clone(), std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// (scope, server name, enabled, transport) for every server, in order.
fn flat(sources: &[McpConfigSource]) -> Vec<(McpScope, String, bool, McpTransport)> {
    sources
        .iter()
        .flat_map(|s| {
            s.servers
                .iter()
                .map(move |x| (s.scope, x.name.clone(), x.enabled, x.transport.clone()))
        })
        .collect()
}

fn stdio(cmd: &str, args: &[&str]) -> McpTransport {
    McpTransport::Stdio {
        command: cmd.into(),
        args: args.iter().map(|s| s.to_string()).collect(),
        env: BTreeMap::new(),
        cwd: None,
    }
}

fn http(url: &str, headers: &[(&str, &str)]) -> McpTransport {
    McpTransport::Http {
        url: url.into(),
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

#[test]
fn nothing_configured_means_no_sources() {
    let f = Fixture::new();
    for a in [
        &Claude as &dyn Adapter,
        &Codex as &dyn Adapter,
        &Gemini as &dyn Adapter,
        &OpenCode as &dyn Adapter,
    ] {
        assert!(f.sources(a, &[]).is_empty(), "{}", a.id());
    }
}

#[test]
fn claude_user_project_and_local_scopes() {
    let f = Fixture::new();
    let repo = f.repo.to_string_lossy();
    f.write(
        &f.home.join(".claude.json"),
        &serde_json::json!({
            "numStartups": 3,
            "mcpServers": {
                "github": {"type": "http", "url": "https://api.example.com/mcp",
                           "headers": {"Authorization": "Bearer ${GH_TOKEN}"}},
                "fs": {"command": "npx", "args": ["-y", "fs-server", "${HOME_DIR:-/tmp}"]},
                "muted": {"command": "x"},
            },
            "projects": {
                repo.as_ref(): {
                    "mcpServers": {"db": {"type": "stdio", "command": "db-mcp",
                                          "env": {"DB": "${DB_URL}"}}},
                    "disabledMcpServers": ["muted"],
                    "disabledMcpjsonServers": ["rejected"],
                },
                "/somewhere/else": {"mcpServers": {"other": {"command": "nope"}}},
            }
        })
        .to_string(),
    );
    f.write(
        &f.repo.join(".mcp.json"),
        r#"{"mcpServers": {"events": {"type": "sse", "url": "https://sse.example.com/sse"},
                           "rejected": {"command": "evil"},
                           "weird": {"type": "ws", "url": "wss://x"}}}"#,
    );
    f.write(
        &f.cwd.join(".mcp.json"),
        r#"{"mcpServers": {"local-tool": {"command": "./tool"}}}"#,
    );

    let src = f.sources(&Claude, &[("GH_TOKEN", "t0k"), ("DB_URL", "pg://x")]);
    let files: Vec<_> = src.iter().map(|s| (s.scope, s.file.clone())).collect();
    assert_eq!(
        files,
        [
            (McpScope::User, f.home.join(".claude.json")),
            (McpScope::Project, f.repo.join(".mcp.json")),
            (McpScope::Project, f.cwd.join(".mcp.json")),
            (McpScope::Local, f.home.join(".claude.json")),
        ]
    );
    let servers = flat(&src);
    let get = |n: &str| servers.iter().find(|s| s.1 == n).unwrap().clone();
    assert_eq!(
        get("github").3,
        http(
            "https://api.example.com/mcp",
            &[("Authorization", "Bearer t0k")]
        )
    );
    assert_eq!(get("fs").3, stdio("npx", &["-y", "fs-server", "/tmp"]));
    assert!(!get("muted").2, "disabledMcpServers turns it off");
    assert!(servers.iter().all(|s| s.1 != "rejected" && s.1 != "other"));
    assert_eq!(get("events").3.kind(), "sse");
    assert!(matches!(get("weird").3, McpTransport::Invalid { .. }));
    assert_eq!(get("local-tool").0, McpScope::Project);
    let McpTransport::Stdio { env, .. } = get("db").3 else {
        panic!()
    };
    assert_eq!(env["DB"], "pg://x");
    assert_eq!(get("db").0, McpScope::Local);
}

#[test]
fn claude_config_dir_and_broken_file() {
    let f = Fixture::new();
    let alt = f.home.join("alt");
    f.write(&alt.join(".claude.json"), "{ not json");
    let src = f.sources(&Claude, &[("CLAUDE_CONFIG_DIR", alt.to_str().unwrap())]);
    assert_eq!(src.len(), 1);
    assert_eq!(src[0].file, alt.join(".claude.json"));
    assert!(src[0].error.as_deref().unwrap().contains("not valid JSON"));
}

#[test]
fn codex_user_config_and_trusted_project() {
    let f = Fixture::new();
    let user = f.home.join(".codex").join("config.toml");
    let base = r#"
model = "gpt-5.5"
[mcp_servers.docs]
command = "docs-mcp"
args = ["--stdio"]
env = { LEVEL = "debug" }

[mcp_servers.remote]
url = "https://remote.example.com/mcp"
bearer_token_env_var = "REMOTE_TOKEN"
http_headers = { "X-Team" = "core" }
env_http_headers = { "X-Key" = "KEY_VAR" }

[mcp_servers.off]
command = "off-mcp"
enabled = false
"#;
    f.write(&user, base);
    f.write(
        &f.repo.join(".codex").join("config.toml"),
        "[mcp_servers.proj]\ncommand = \"proj-mcp\"\n",
    );

    // Untrusted project: only the user's file.
    let src = f.sources(&Codex, &[("REMOTE_TOKEN", "abc"), ("KEY_VAR", "k")]);
    assert_eq!(src.len(), 1);
    let servers = flat(&src);
    let get = |n: &str| servers.iter().find(|s| s.1 == n).unwrap().clone();
    let McpTransport::Stdio { env, args, .. } = get("docs").3 else {
        panic!()
    };
    assert_eq!(
        (args, env["LEVEL"].as_str()),
        (vec!["--stdio".into()], "debug")
    );
    assert_eq!(
        get("remote").3,
        http(
            "https://remote.example.com/mcp",
            &[
                ("Authorization", "Bearer abc"),
                ("X-Key", "k"),
                ("X-Team", "core")
            ]
        )
    );
    assert!(!get("off").2);

    // Trusted: the project's .codex/config.toml too.
    f.write(
        &user,
        &format!(
            "{base}\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
            f.repo.display()
        ),
    );
    let src = f.sources(&Codex, &[]);
    assert_eq!(src.len(), 2);
    assert_eq!(src[1].scope, McpScope::Project);
    assert_eq!(src[1].servers[0].name, "proj");

    // CODEX_HOME moves the user config.
    let alt = f.home.join("codexhome");
    f.write(
        &alt.join("config.toml"),
        "[mcp_servers.alt]\nurl = \"http://x\"\n",
    );
    let src = f.sources(&Codex, &[("CODEX_HOME", alt.to_str().unwrap())]);
    assert_eq!(src[0].servers[0].name, "alt");
}

#[test]
fn gemini_user_and_project_with_comments() {
    let f = Fixture::new();
    f.write(
        &f.home.join(".gemini").join("settings.json"),
        r#"{
          // Gemini allows comments
          "mcpServers": {
            "search": {"httpUrl": "https://search.example.com/mcp",
                       "headers": {"Authorization": "Bearer $SEARCH_KEY"}},
            "legacy": {"url": "https://old.example.com/sse"},
            "excluded-one": {"command": "x"},
          },
          "mcp": {"excluded": ["excluded-one"]}
        }"#,
    );
    f.write(
        &f.cwd.join(".gemini").join("settings.json"),
        r#"{"mcpServers": {"py": {"command": "python", "args": ["-m", "srv"], "cwd": "./tools"}}}"#,
    );
    let src = f.sources(&Gemini, &[("SEARCH_KEY", "s3")]);
    assert_eq!(
        src.iter().map(|s| s.scope).collect::<Vec<_>>(),
        [McpScope::User, McpScope::Project]
    );
    let servers = flat(&src);
    let get = |n: &str| servers.iter().find(|s| s.1 == n).unwrap().clone();
    assert_eq!(
        get("search").3,
        http(
            "https://search.example.com/mcp",
            &[("Authorization", "Bearer s3")]
        )
    );
    assert_eq!(get("legacy").3.kind(), "sse");
    assert!(!get("excluded-one").2);
    let McpTransport::Stdio { cwd, .. } = get("py").3 else {
        panic!()
    };
    assert_eq!(cwd.as_deref(), Some(Path::new("./tools")));
}

#[test]
fn opencode_global_and_project_files() {
    let f = Fixture::new();
    f.write(
        &f.home.join(".config/opencode/opencode.json"),
        r#"{"mcp": {
            "jira": {"type": "remote", "url": "https://jira.example.com/mcp",
                     "headers": {"Authorization": "Bearer {env:JIRA}"}},
            "local-db": {"type": "local", "command": ["bun", "x", "db-mcp"],
                         "environment": {"A": "1"}},
            "later-off": {"type": "local", "command": ["y"]}
        }}"#,
    );
    f.write(
        &f.repo.join("opencode.jsonc"),
        r#"{
          // project config
          "mcp": {"later-off": {"enabled": false}, "proj": {"type": "local", "command": ["p"], "enabled": true},},
        }"#,
    );
    let src = f.sources(&OpenCode, &[("JIRA", "j")]);
    assert_eq!(
        src.iter()
            .map(|s| (s.scope, s.file.clone()))
            .collect::<Vec<_>>(),
        [
            (
                McpScope::User,
                f.home.join(".config/opencode/opencode.json")
            ),
            (McpScope::Project, f.repo.join("opencode.jsonc")),
        ]
    );
    let servers = flat(&src);
    let get = |n: &str| servers.iter().find(|s| s.1 == n).unwrap().clone();
    assert_eq!(
        get("jira").3,
        http(
            "https://jira.example.com/mcp",
            &[("Authorization", "Bearer j")]
        )
    );
    let McpTransport::Stdio {
        command, args, env, ..
    } = get("local-db").3
    else {
        panic!()
    };
    assert_eq!(
        (command.as_str(), args.len(), env["A"].as_str()),
        ("bun", 2, "1")
    );
    assert!(
        !get("later-off").2,
        "a later file's {{enabled:false}} turns it off"
    );
    assert!(get("proj").2);
}

#[test]
fn claude_plugins_that_are_turned_on() {
    let f = Fixture::new();
    let cache = f.home.join(".claude/plugins/cache/mkt");
    let plugin = |name: &str| cache.join(name).join("1.0");
    // Wrapped in "mcpServers" (Figma's format) …
    f.write(
        &plugin("figma").join(".mcp.json"),
        r#"{"mcpServers": {"figma": {"type": "http", "url": "https://mcp.figma.com/mcp",
             "headers": {"X-Bundle": "b"}, "_meta": {"ideToolTitles": {"a": "A"}}}}}"#,
    );
    // … or the servers directly (GitHub's format), with ${CLAUDE_PLUGIN_ROOT}.
    f.write(
        &plugin("tools").join(".mcp.json"),
        r#"{"runner": {"command": "${CLAUDE_PLUGIN_ROOT}/bin/run", "args": ["--x"]}}"#,
    );
    // … or inline in plugin.json.
    f.write(
        &plugin("inline").join(".claude-plugin/plugin.json"),
        r#"{"name": "inline", "mcpServers": {"srv": {"type": "sse", "url": "https://i/sse"}}}"#,
    );
    f.write(
        &plugin("off").join(".mcp.json"),
        r#"{"mcpServers": {"nope": {"command": "x"}}}"#,
    );
    f.write(
        &plugin("projoff").join(".mcp.json"),
        r#"{"mcpServers": {"nope2": {"command": "x"}}}"#,
    );
    let installs: serde_json::Map<String, serde_json::Value> =
        ["figma", "tools", "inline", "off", "projoff"]
            .iter()
            .map(|n| {
                (
                    format!("{n}@mkt"),
                    serde_json::json!([{"scope": "user", "installPath": plugin(n)}]),
                )
            })
            .collect();
    f.write(
        &f.home.join(".claude/plugins/installed_plugins.json"),
        &serde_json::json!({"version": 2, "plugins": installs}).to_string(),
    );
    f.write(
        &f.home.join(".claude/settings.json"),
        r#"{"enabledPlugins": {"figma@mkt": true, "tools@mkt": true, "inline@mkt": true,
             "off@mkt": false, "projoff@mkt": true, "missing@mkt": true}}"#,
    );
    // The project's settings turn one off again.
    f.write(
        &f.cwd.join(".claude/settings.json"),
        r#"{"enabledPlugins": {"projoff@mkt": false}}"#,
    );

    let src = f.sources(&Claude, &[]);
    assert!(src.iter().all(|s| s.scope == McpScope::Plugin));
    let servers = flat(&src);
    let names: Vec<&str> = servers.iter().map(|s| s.1.as_str()).collect();
    assert_eq!(
        names,
        [
            "plugin:figma:figma",
            "plugin:inline:srv",
            "plugin:tools:runner"
        ]
    );
    assert_eq!(
        servers[0].3,
        http("https://mcp.figma.com/mcp", &[("X-Bundle", "b")])
    );
    assert_eq!(
        servers[2].3,
        stdio(&format!("{}/bin/run", plugin("tools").display()), &["--x"])
    );
    assert_eq!(
        src[1].file,
        plugin("inline").join(".claude-plugin/plugin.json")
    );
}
