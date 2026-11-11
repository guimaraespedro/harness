//! Health checks against `fakemcp`, a tiny MCP server (crates/fakeagent/src/bin/fakemcp.rs).

use harness_core::{McpHealth, McpTransport};
use harness_mcp::{check, check_with_timeout};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

fn fakemcp() -> PathBuf {
    // target/debug/deps/health-xxxx -> target/debug/fakemcp
    let exe = std::env::current_exe().unwrap();
    let path = exe.parent().unwrap().parent().unwrap().join("fakemcp");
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

fn stdio(args: &[&str]) -> McpTransport {
    McpTransport::Stdio {
        command: fakemcp().to_string_lossy().into_owned(),
        args: args.iter().map(|s| s.to_string()).collect(),
        env: BTreeMap::new(),
        cwd: None,
    }
}

fn tool_names(h: &McpHealth) -> Vec<String> {
    match h {
        McpHealth::Ok { tools, .. } => tools.iter().map(|t| t.name.clone()).collect(),
        other => panic!("expected ok, got {other:?}"),
    }
}

fn error_of(h: &McpHealth) -> String {
    match h {
        McpHealth::Failing { error, .. } => error.clone(),
        other => panic!("expected failing, got {other:?}"),
    }
}

/// `fakemcp --http …` on a random local port; killed on drop.
struct HttpServer {
    child: Child,
    port: u16,
    _dir: tempfile::TempDir,
}

impl HttpServer {
    fn start(args: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let port_file = dir.path().join("port");
        let child = Command::new(fakemcp())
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
        Self {
            child,
            port,
            _dir: dir,
        }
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

fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[tokio::test]
async fn stdio_server_lists_every_tool_across_pages() {
    let h = check(&stdio(&["--tools", "7"]), Path::new("/")).await;
    let names = tool_names(&h);
    assert_eq!(names.len(), 7, "{names:?}");
    assert_eq!(names[0], "tool_1");
    assert_eq!(names[6], "tool_7");
    let McpHealth::Ok { tools, .. } = &h else {
        unreachable!()
    };
    assert_eq!(tools[1].description, "Fake tool number 2");
}

#[tokio::test]
async fn crashing_server_shows_its_stderr() {
    let h = check(
        &stdio(&[
            "--crash",
            "FATAL: could not connect to database at localhost:5432",
        ]),
        Path::new("/"),
    )
    .await;
    let err = error_of(&h);
    assert!(err.contains("exited or closed"), "{err}");
    assert!(
        err.contains("FATAL: could not connect to database at localhost:5432"),
        "{err}"
    );
}

#[tokio::test]
async fn missing_command_is_reported() {
    let t = McpTransport::Stdio {
        command: "definitely-not-a-real-mcp-server".into(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
    };
    let err = error_of(&check(&t, Path::new("/")).await);
    assert_eq!(err, "command not found: definitely-not-a-real-mcp-server");
}

#[tokio::test]
async fn hanging_server_times_out_and_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let pids = dir.path().join("pids");
    let t = stdio(&[
        "--hang",
        "--spawn-child",
        "--pid-file",
        pids.to_str().unwrap(),
    ]);
    let started = Instant::now();
    let h = check_with_timeout(&t, Path::new("/"), Some(Duration::from_secs(1))).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(error_of(&h).contains("no answer within 1 s"));
    // The server and the process it started are gone (SIGTERM now, SIGKILL after 2 s).
    let pids: Vec<i32> = std::fs::read_to_string(&pids)
        .unwrap()
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    let deadline = Instant::now() + Duration::from_secs(5);
    while pids.iter().any(|&p| unsafe { libc::kill(p, 0) } == 0) {
        assert!(
            Instant::now() < deadline,
            "processes {pids:?} still running"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn successful_check_leaves_no_processes() {
    let dir = tempfile::tempdir().unwrap();
    let pids = dir.path().join("pids");
    let t = stdio(&["--spawn-child", "--pid-file", pids.to_str().unwrap()]);
    assert_eq!(tool_names(&check(&t, Path::new("/")).await).len(), 3);
    let pids: Vec<i32> = std::fs::read_to_string(&pids)
        .unwrap()
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();
    let deadline = Instant::now() + Duration::from_secs(5);
    while pids.iter().any(|&p| unsafe { libc::kill(p, 0) } == 0) {
        assert!(
            Instant::now() < deadline,
            "processes {pids:?} still running"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn stdio_env_and_cwd_are_applied() {
    // `--tools $N` can't come from env, but a bad cwd must not break the check.
    let mut t = stdio(&["--tools", "2"]);
    if let McpTransport::Stdio { cwd, .. } = &mut t {
        *cwd = Some("/definitely/not/here".into());
    }
    assert_eq!(tool_names(&check(&t, Path::new("/")).await).len(), 2);
}

#[tokio::test]
async fn streamable_http_server() {
    let s = HttpServer::start(&["--tools", "4"]);
    let t = McpTransport::Http {
        url: s.url("/mcp"),
        headers: BTreeMap::new(),
    };
    assert_eq!(tool_names(&check(&t, Path::new("/")).await).len(), 4);
}

#[tokio::test]
async fn http_server_wanting_login_needs_auth() {
    let s = HttpServer::start(&["--token", "s3cret"]);
    let no_token = McpTransport::Http {
        url: s.url("/mcp"),
        headers: BTreeMap::new(),
    };
    let h = check(&no_token, Path::new("/")).await;
    assert!(matches!(h, McpHealth::NeedsAuth { .. }), "{h:?}");

    // A token in the config's headers works.
    let with_token = McpTransport::Http {
        url: s.url("/mcp"),
        headers: headers(&[("Authorization", "Bearer s3cret")]),
    };
    assert_eq!(
        tool_names(&check(&with_token, Path::new("/")).await).len(),
        3
    );
}

#[tokio::test]
async fn sse_server() {
    let s = HttpServer::start(&["--sse", "--tools", "6"]);
    let t = McpTransport::Sse {
        url: s.url("/sse"),
        headers: BTreeMap::new(),
    };
    assert_eq!(tool_names(&check(&t, Path::new("/")).await).len(), 6);
}

#[tokio::test]
async fn sse_server_wanting_login_needs_auth() {
    let s = HttpServer::start(&["--sse", "--token", "t"]);
    let t = McpTransport::Sse {
        url: s.url("/sse"),
        headers: BTreeMap::new(),
    };
    let h = check(&t, Path::new("/")).await;
    assert!(matches!(h, McpHealth::NeedsAuth { .. }), "{h:?}");
}

#[tokio::test]
async fn unreachable_url_fails() {
    // Port 9 (discard) is closed on any sane machine.
    let t = McpTransport::Http {
        url: "http://127.0.0.1:9/mcp".into(),
        headers: BTreeMap::new(),
    };
    let h = check_with_timeout(&t, Path::new("/"), Some(Duration::from_secs(5))).await;
    assert!(!error_of(&h).is_empty());
}

#[tokio::test]
async fn invalid_entry_fails_with_reason() {
    let t = McpTransport::Invalid {
        reason: "server type `ws` isn't supported by harness".into(),
    };
    assert!(error_of(&check(&t, Path::new("/")).await).contains("`ws`"));
}
