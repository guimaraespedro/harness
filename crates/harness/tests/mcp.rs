//! M3 end-to-end: the daemon finds MCP servers in every tool's config (user + project),
//! health-checks them against `fakemcp` (a tiny MCP server), and shows them in
//! `harness mcp`, the dashboard's MCP bar and the MCP screen. Config files stay untouched.

mod common;

use common::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

fn fakemcp_bin() -> PathBuf {
    let path = harness_bin().with_file_name("fakemcp");
    if !path.exists() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let ok = Command::new(cargo)
            .args(["build", "-q", "-p", "fakeagent", "--bin", "fakemcp"])
            .status()
            .unwrap()
            .success();
        assert!(ok, "building fakemcp failed");
    }
    path
}

/// `fakemcp --http …` on a random port; killed on drop.
struct HttpServer {
    child: Child,
    port: u16,
}

impl HttpServer {
    fn start(dir: &Path, name: &str, args: &[&str]) -> Self {
        let port_file = dir.join(format!("{name}.port"));
        let child = Command::new(fakemcp_bin())
            .arg("--http")
            .args(args)
            .arg("--port-file")
            .arg(&port_file)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let port = loop {
            if let Ok(p) = std::fs::read_to_string(&port_file) {
                break p.trim().parse().unwrap();
            }
            assert!(Instant::now() < deadline, "fakemcp didn't start");
            std::thread::sleep(Duration::from_millis(20));
        };
        Self { child, port }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A test environment whose `HOME` is a fresh folder, holding MCP config for all four
/// tools.
struct McpEnv {
    env: TestEnv,
    home: tempfile::TempDir,
    _servers: Vec<HttpServer>,
    config_files: Vec<PathBuf>,
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

impl McpEnv {
    fn new() -> Self {
        let mut env = TestEnv::with_fake_tools();
        let home = tempfile::Builder::new().prefix("home").tempdir().unwrap();
        let h = home.path();
        env.env
            .push(("HOME".into(), h.to_string_lossy().into_owned()));
        // Nothing from the developer's own setup leaks in.
        for var in [
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "XDG_CONFIG_HOME",
            "OPENCODE_CONFIG",
        ] {
            env.env.push((var.into(), String::new()));
        }
        env.env.push(("FAKE_TOKEN".into(), "s3cret".into()));

        let fake = fakemcp_bin().to_string_lossy().into_owned();
        let authed = HttpServer::start(h, "authed", &["--token", "s3cret", "--tools", "4"]);
        let open = HttpServer::start(h, "open", &["--tools", "6"]);
        let sse = HttpServer::start(h, "sse", &["--sse", "--tools", "2"]);

        let claude = h.join(".claude.json");
        write(
            &claude,
            &json!({
                "mcpServers": {
                    "good": {"command": fake, "args": ["--tools", "3"]},
                    "broken": {"command": fake,
                               "args": ["--crash", "boom: database unreachable"]},
                    "login": {"type": "http", "url": authed.url("/mcp")},
                },
            })
            .to_string(),
        );
        // The same `good` server in Codex (merged into one row), plus Codex-only ones.
        let codex = h.join(".codex/config.toml");
        write(
            &codex,
            &format!(
                "[mcp_servers.good]\ncommand = {fake:?}\nargs = [\"--tools\", \"3\"]\n\n\
                 [mcp_servers.token]\nurl = {:?}\nbearer_token_env_var = \"FAKE_TOKEN\"\n\n\
                 [mcp_servers.off]\ncommand = \"never-started\"\nenabled = false\n",
                authed.url("/mcp")
            ),
        );
        let gemini = h.join(".gemini/settings.json");
        write(
            &gemini,
            &format!(
                "{{ // comments are fine\n \"mcpServers\": {{\"events\": {{\"url\": {:?}}}}} }}",
                sse.url("/sse")
            ),
        );
        let opencode = h.join(".config/opencode/opencode.json");
        write(
            &opencode,
            &json!({"mcp": {"remote": {"type": "remote", "url": open.url("/mcp")}}}).to_string(),
        );
        // Project scope: .mcp.json in the session's folder.
        let project = env.workdir.path().join(".mcp.json");
        write(
            &project,
            &json!({"mcpServers": {"proj": {"command": fake, "args": ["--tools", "2"]}}})
                .to_string(),
        );
        Self {
            env,
            home,
            _servers: vec![authed, open, sse],
            config_files: vec![claude, codex, gemini, opencode, project],
        }
    }

    fn config_contents(&self) -> Vec<Vec<u8>> {
        self.config_files
            .iter()
            .map(|f| std::fs::read(f).unwrap())
            .collect()
    }

    fn report(&self, args: &[&str]) -> Value {
        let mut a = vec!["mcp", "--json"];
        a.extend(args);
        let out = self.env.cmd(&a);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn by_name(report: &Value) -> BTreeMap<String, Value> {
    report["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["name"].as_str().unwrap().to_string(), s.clone()))
        .collect()
}

fn tools(s: &Value) -> usize {
    s["health"]["tools"].as_array().map_or(0, |t| t.len())
}

fn origins(s: &Value) -> Vec<String> {
    s["origins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            format!(
                "{} {}",
                o["tool"].as_str().unwrap(),
                o["scope"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn mcp_servers_from_every_tool_are_found_and_checked() {
    let m = McpEnv::new();
    let before = m.config_contents();
    let out = m
        .env
        .cmd(&["new", "claude", "--detach", "--name", "worker"]);
    assert!(out.status.success(), "{out:?}");
    let sid = String::from_utf8_lossy(&out.stdout).trim().to_string();

    let report = m.report(&[]);
    let s = by_name(&report);
    assert_eq!(
        s.keys().collect::<Vec<_>>(),
        ["broken", "events", "good", "login", "off", "proj", "remote", "token"],
        "{report:#}"
    );
    let state = |n: &str| s[n]["health"]["state"].as_str().unwrap().to_string();

    // Working servers, with their tool counts, over stdio, HTTP and SSE.
    assert_eq!((state("good"), tools(&s["good"])), ("ok".into(), 3));
    assert_eq!((state("proj"), tools(&s["proj"])), ("ok".into(), 2));
    assert_eq!((state("remote"), tools(&s["remote"])), ("ok".into(), 6));
    assert_eq!((state("events"), tools(&s["events"])), ("ok".into(), 2));
    assert_eq!(s["events"]["kind"], "sse");
    // Codex sends the token from bearer_token_env_var; Claude's entry has none.
    assert_eq!((state("token"), tools(&s["token"])), ("ok".into(), 4));
    assert_eq!(state("login"), "needs_auth");
    // A broken server shows ✗ with its error.
    assert_eq!(state("broken"), "failing");
    let err = s["broken"]["health"]["error"].as_str().unwrap();
    assert!(err.contains("boom: database unreachable"), "{err}");
    assert_eq!(state("off"), "disabled");

    // Where each one comes from; `good` is merged across Claude and Codex.
    assert_eq!(origins(&s["good"]), ["claude user", "codex user"]);
    assert_eq!(origins(&s["proj"]), ["claude project"]);
    assert_eq!(origins(&s["events"]), ["gemini user"]);
    assert_eq!(origins(&s["remote"]), ["opencode user"]);

    // Which sessions have it: the Claude session gets Claude's servers only.
    let used = |n: &str| s[n]["sessions"].clone();
    assert_eq!(used("good"), json!([sid]));
    assert_eq!(used("proj"), json!([sid]));
    assert_eq!(used("events"), json!([]));
    assert_eq!(used("token"), json!([]));

    // Never edits MCP config.
    assert_eq!(before, m.config_contents(), "an MCP config file changed");

    // Re-check on request: results come back the same.
    let again = by_name(&m.report(&["--refresh"]));
    assert_eq!(again["good"]["health"]["state"], "ok");
    assert!(again["good"]["checked_at"].as_u64() >= s["good"]["checked_at"].as_u64());
    drop(m.home);
}

#[test]
fn mcp_bar_and_screen_in_the_dashboard() {
    let m = McpEnv::new();
    let out = m
        .env
        .cmd(&["new", "claude", "--detach", "--name", "worker"]);
    assert!(out.status.success(), "{out:?}");
    // Let the checks finish first, so the screen is stable.
    m.report(&[]);

    let mut t = m.env.terminal_sized(&[], 30, 130);
    // The bar shows the selected (Claude) session's servers.
    t.wait_for("✓ good (3)");
    t.wait_for("⚠ login (needs auth)");
    t.wait_for("✗ broken");
    assert!(
        !t.visible().contains("events"),
        "Gemini's server isn't Claude's"
    );

    // m: every server, from every tool.
    t.type_text("m");
    t.wait_for("MCP servers");
    t.wait_for("events");
    t.wait_for("8 servers · 5 ok · 1 needs auth · 1 failing · 1 off");
    let screen = t.visible();
    for needle in [
        "NAME", "STATUS", "TOOLS", "TYPE", "TARGET", "FROM", "LATENCY",
    ] {
        assert!(screen.contains(needle), "{needle} missing:\n{screen}");
    }
    assert!(screen.contains("claude user +1"), "{screen}");

    // Enter on the broken server shows the full error.
    t.type_text("j"); // broken is first; events second
    t.type_text("k");
    t.type_text("\r");
    t.wait_for("ERROR");
    t.wait_for("boom: database unreachable");
    // Esc back to the list, R re-checks, Esc back to the sessions.
    t.type_text("\x1b");
    t.wait_for("⏎ details");
    t.type_text("R");
    t.wait_for("re-checking MCP servers");
    t.type_text("\x1b");
    t.wait_for("⏎ attach");
    t.type_text("q");
    assert!(t.wait_exit().success());
}
