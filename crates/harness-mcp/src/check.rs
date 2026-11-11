//! One health check: connect to a server with rmcp, `initialize`, list its tools, hang up.

use crate::sse::SseTransport;
use harness_core::mcp::McpTool;
use harness_core::{McpHealth, McpTransport};
use rmcp::model::{ClientCapabilities, ClientConfig, Implementation};
use rmcp::service::RoleClient;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{IntoTransport, StreamableHttpClientTransport, TokioChildProcess};
use rmcp::ServiceExt;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

/// How long a server gets to start and answer. Local servers often start through `npx` /
/// `uvx`, which may download the package first.
pub const STDIO_TIMEOUT: Duration = Duration::from_secs(30);
pub const REMOTE_TIMEOUT: Duration = Duration::from_secs(15);

/// Keep this much of a local server's stderr for the error message.
const STDERR_KEEP: usize = 16 * 1024;

/// Check one server. `cwd` is where a local server runs unless its config says otherwise.
pub async fn check(transport: &McpTransport, cwd: &Path) -> McpHealth {
    check_with_timeout(transport, cwd, None).await
}

pub async fn check_with_timeout(
    transport: &McpTransport,
    cwd: &Path,
    timeout: Option<Duration>,
) -> McpHealth {
    let started = Instant::now();
    let result = match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd: own_cwd,
        } => {
            let dir = match own_cwd {
                Some(d) if d.is_absolute() => d.clone(),
                Some(d) => cwd.join(d),
                None => cwd.to_path_buf(),
            };
            check_stdio(command, args, env, &dir, timeout.unwrap_or(STDIO_TIMEOUT)).await
        }
        McpTransport::Http { url, headers } => {
            let t = timeout.unwrap_or(REMOTE_TIMEOUT);
            check_http(url, headers, t).await
        }
        McpTransport::Sse { url, headers } => {
            let t = timeout.unwrap_or(REMOTE_TIMEOUT);
            check_sse(url, headers, t).await
        }
        McpTransport::Invalid { reason } => Err(Failure::Error(format!(
            "this config entry can't be used: {reason}"
        ))),
    };
    let latency_ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(tools) => McpHealth::Ok { tools, latency_ms },
        Err(Failure::NeedsAuth(detail)) => McpHealth::NeedsAuth { detail },
        Err(Failure::Error(error)) => McpHealth::Failing {
            error,
            latency_ms: Some(latency_ms),
        },
    }
}

enum Failure {
    NeedsAuth(String),
    Error(String),
}

fn client_info() -> ClientConfig {
    ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("harness", env!("CARGO_PKG_VERSION")),
    )
}

/// `initialize`, then `tools/list` (every page), then hang up.
async fn talk<T, E, A>(transport: T) -> Result<Vec<McpTool>, String>
where
    T: IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let client = client_info()
        .serve(transport)
        .await
        .map_err(|e| error_chain(&e))?;
    let has_tools = client
        .peer_info()
        .map(|i| i.capabilities.tools.is_some())
        .unwrap_or(true);
    let tools = if has_tools {
        client.list_all_tools().await.map_err(|e| {
            format!(
                "it started, but listing its tools failed: {}",
                error_chain(&e)
            )
        })?
    } else {
        Vec::new()
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), client.cancel()).await;
    Ok(tools
        .into_iter()
        .map(|t| McpTool {
            name: t.name.into_owned(),
            description: t.description.map(|d| d.into_owned()).unwrap_or_default(),
        })
        .collect())
}

/// An error and its causes as one line.
fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(s) = cur {
        let msg = s.to_string();
        if !out.contains(&msg) {
            out.push_str(": ");
            out.push_str(&msg);
        }
        cur = s.source();
    }
    out
}

/// rmcp reports a 401/403 from a remote server as "Auth required" / "Insufficient scope"
/// (with a `WWW-Authenticate` challenge) or as "HTTP 401" / "HTTP 403" (without one).
fn is_auth_error(msg: &str) -> bool {
    [
        "Auth required",
        "Insufficient scope",
        "HTTP 401",
        "HTTP 403",
    ]
    .iter()
    .any(|p| msg.contains(p))
}

fn remote_failure(msg: String) -> Failure {
    if is_auth_error(&msg) {
        Failure::NeedsAuth(
            "the server asks for a login (HTTP 401/403). harness doesn't log in, and doesn't \
             use the login your AI tool may have saved, so it can't look further; the server \
             may well work inside the tool."
                .into(),
        )
    } else {
        Failure::Error(msg)
    }
}

async fn check_stdio(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    cwd: &Path,
    timeout: Duration,
) -> Result<Vec<McpTool>, Failure> {
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args).envs(env).kill_on_drop(true);
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    // Own process group, so whatever it starts (npx -> node) is cleaned up with it.
    cmd.process_group(0);
    let (proc, stderr) = TokioChildProcess::builder(cmd)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            Failure::Error(if e.kind() == std::io::ErrorKind::NotFound {
                format!("command not found: {command}")
            } else {
                format!("couldn't start {command}: {e}")
            })
        })?;
    // Ends the server's whole process group however this function exits (including the
    // daemon shutting down mid-check).
    let _group = proc.id().map(GroupGuard);
    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    if let Some(mut stderr) = stderr {
        let captured = Arc::clone(&captured);
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let mut c = captured.lock().unwrap_or_else(|e| e.into_inner());
                c.extend_from_slice(&buf[..n]);
                if c.len() > STDERR_KEEP {
                    let cut = c.len() - STDERR_KEEP;
                    c.drain(..cut);
                }
            }
        });
    }
    let outcome = tokio::time::timeout(timeout, talk(proc)).await;
    let err = match outcome {
        Ok(Ok(tools)) => return Ok(tools),
        Ok(Err(e)) => e,
        Err(_) => format!("no answer within {} s", timeout.as_secs()),
    };
    // Give the stderr reader a moment to collect the last words of a crashing server.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stderr = String::from_utf8_lossy(&captured.lock().unwrap_or_else(|e| e.into_inner()))
        .trim()
        .to_string();
    // A server that dies at once shows up either as a closed connection (we were reading)
    // or a broken pipe (we were still sending `initialize`), depending on timing.
    let died = ["connection closed", "ConnectionClosed", "Broken pipe"]
        .iter()
        .any(|s| err.contains(s));
    let mut msg = if died {
        format!("the server exited or closed its output before answering ({err})")
    } else {
        err
    };
    if !stderr.is_empty() {
        msg.push_str("\n\nWhat it printed (stderr):\n");
        msg.push_str(&last_lines(&stderr, 30));
    }
    Err(Failure::Error(msg))
}

fn last_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// On drop, ends a local server and everything it started: SIGTERM to its process group
/// now, SIGKILL shortly after (right away if there's no runtime left to wait in).
struct GroupGuard(u32);

impl Drop for GroupGuard {
    fn drop(&mut self) {
        let pgid = self.0 as libc::pid_t;
        if pgid <= 1 {
            return;
        }
        unsafe {
            libc::killpg(pgid, libc::SIGTERM);
        }
        let kill = move || unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => {
                rt.spawn(async move {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    kill();
                });
            }
            Err(_) => kill(),
        }
    }
}

fn http_client(timeout: Duration) -> Result<reqwest::Client, Failure> {
    reqwest::Client::builder()
        .connect_timeout(timeout)
        .build()
        .map_err(|e| Failure::Error(format!("HTTP client: {e}")))
}

async fn check_http(
    url: &str,
    headers: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<Vec<McpTool>, Failure> {
    let mut custom = std::collections::HashMap::new();
    for (k, v) in headers {
        let reserved = [
            "accept",
            "mcp-session-id",
            "mcp-protocol-version",
            "last-event-id",
        ];
        if reserved.contains(&k.to_ascii_lowercase().as_str()) {
            continue;
        }
        match (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            (Ok(name), Ok(value)) => {
                custom.insert(name, value);
            }
            _ => return Err(Failure::Error(format!("header `{k}` isn't valid"))),
        }
    }
    let config = StreamableHttpClientTransportConfig::with_uri(url).custom_headers(custom);
    let transport = StreamableHttpClientTransport::with_client(http_client(timeout)?, config);
    match tokio::time::timeout(timeout, talk(transport)).await {
        Ok(Ok(tools)) => Ok(tools),
        Ok(Err(e)) => Err(remote_failure(e)),
        Err(_) => Err(Failure::Error(format!(
            "no answer within {} s",
            timeout.as_secs()
        ))),
    }
}

async fn check_sse(
    url: &str,
    headers: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<Vec<McpTool>, Failure> {
    let client = http_client(timeout)?;
    let work = async {
        let transport = SseTransport::connect(client, url, headers)
            .await
            .map_err(|e| error_chain(&e))?;
        talk(transport).await
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(Ok(tools)) => Ok(tools),
        Ok(Err(e)) => Err(remote_failure(e)),
        Err(_) => Err(Failure::Error(format!(
            "no answer within {} s",
            timeout.as_secs()
        ))),
    }
}
