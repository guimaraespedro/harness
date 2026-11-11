//! A tiny MCP server, used only by tests. Speaks just enough of the protocol for a health
//! check: `initialize`, `tools/list` (paged, 5 tools per page) and `ping`.
//!
//! stdio (default):
//!   fakemcp [--tools N] [--stderr MSG] [--crash MSG] [--hang] [--pid-file P] [--spawn-child]
//!   - `--crash MSG`   print MSG to stderr and exit 3 before answering anything
//!   - `--hang`        read requests but never answer
//!   - `--pid-file P`  write its pid (and the child's, with `--spawn-child`) to P
//!   - `--spawn-child` start a `sleep` child process, like `npx` starting `node`
//!
//! HTTP on 127.0.0.1 (port written to `--port-file`):
//!   fakemcp --http [--sse] [--token T] [--tools N] --port-file P
//!   - Streamable HTTP at `/mcp`; with `--sse`, the older SSE transport at `/sse`
//!   - `--token T`: requests without `Authorization: Bearer T` get 401 + WWW-Authenticate

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PAGE: usize = 5;

#[derive(Default, Clone)]
struct Opts {
    tools: usize,
    crash: Option<String>,
    stderr: Option<String>,
    hang: bool,
    pid_file: Option<String>,
    spawn_child: bool,
    http: bool,
    sse: bool,
    token: Option<String>,
    port_file: Option<String>,
}

fn parse_args() -> Opts {
    let mut o = Opts {
        tools: 3,
        ..Default::default()
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--tools" => o.tools = args.next().and_then(|v| v.parse().ok()).unwrap_or(3),
            "--crash" => o.crash = args.next(),
            "--stderr" => o.stderr = args.next(),
            "--hang" => o.hang = true,
            "--pid-file" => o.pid_file = args.next(),
            "--spawn-child" => o.spawn_child = true,
            "--http" => o.http = true,
            "--sse" => o.sse = true,
            "--token" => o.token = args.next(),
            "--port-file" => o.port_file = args.next(),
            other => {
                eprintln!("fakemcp: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    o
}

fn main() {
    let o = parse_args();
    if let Some(msg) = &o.stderr {
        eprintln!("{msg}");
    }
    if let Some(msg) = &o.crash {
        eprintln!("{msg}");
        std::process::exit(3);
    }
    let mut pids = vec![std::process::id().to_string()];
    let _child = o.spawn_child.then(|| {
        let c = std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .expect("spawn sleep");
        pids.push(c.id().to_string());
        c
    });
    if let Some(p) = &o.pid_file {
        write_atomically(p, &pids.join(" "));
    }
    if o.http {
        serve_http(&o);
    } else {
        serve_stdio(&o);
    }
}

fn write_atomically(path: &str, text: &str) {
    let tmp = format!("{path}.tmp");
    std::fs::write(&tmp, text).expect("write file");
    std::fs::rename(&tmp, path).expect("rename file");
}

/// The answer to one JSON-RPC message (`None` for notifications).
fn handle(msg: &Value, tools: usize) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match msg.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => json!({
            "protocolVersion": params.get("protocolVersion").cloned()
                .unwrap_or_else(|| json!("2025-06-18")),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fakemcp", "version": "1.0.0"},
        }),
        "tools/list" => {
            let start: usize = params
                .get("cursor")
                .and_then(Value::as_str)
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
            let end = (start + PAGE).min(tools);
            let page: Vec<Value> = (start..end)
                .map(|i| {
                    json!({
                        "name": format!("tool_{}", i + 1),
                        "description": format!("Fake tool number {}", i + 1),
                        "inputSchema": {"type": "object", "properties": {}},
                    })
                })
                .collect();
            let mut r = json!({ "tools": page });
            if end < tools {
                r["nextCursor"] = json!(end.to_string());
            }
            r
        }
        "ping" => json!({}),
        other => {
            return Some(json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": format!("method not found: {other}")},
            }))
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn serve_stdio(o: &Opts) {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if o.hang || line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(resp) = handle(&msg, o.tools) {
            let _ = writeln!(out, "{resp}");
            let _ = out.flush();
        }
    }
}

// ---------------------------------------------------------------------------------------
// HTTP

struct Req {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &TcpStream) -> Option<Req> {
    let mut r = BufReader::new(stream.try_clone().ok()?);
    let mut first = String::new();
    r.read_line(&mut first).ok()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    loop {
        let mut l = String::new();
        r.read_line(&mut l).ok()?;
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    Some(Req {
        method,
        path,
        headers,
        body,
    })
}

fn respond(mut s: &TcpStream, status: &str, headers: &[(&str, String)], body: &str) {
    let mut h = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    let _ = s.write_all(h.as_bytes());
    let _ = s.write_all(body.as_bytes());
    let _ = s.flush();
}

type SseClients = Arc<Mutex<Vec<TcpStream>>>;

fn serve_http(o: &Opts) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    if let Some(p) = &o.port_file {
        write_atomically(p, &port.to_string());
    }
    println!("listening on {port}");
    let sse_clients: SseClients = Arc::default();
    for stream in listener.incoming().flatten() {
        let o = o.clone();
        let sse_clients = Arc::clone(&sse_clients);
        std::thread::spawn(move || connection(stream, &o, port, &sse_clients));
    }
}

fn connection(stream: TcpStream, o: &Opts, port: u16, sse_clients: &SseClients) {
    let Some(req) = read_request(&stream) else {
        return;
    };
    if let Some(token) = &o.token {
        let expected = format!("Bearer {token}");
        if req.headers.get("authorization") != Some(&expected) {
            let challenge = format!(
                "Bearer resource_metadata=\"http://127.0.0.1:{port}/.well-known/oauth-protected-resource\""
            );
            respond(
                &stream,
                "401 Unauthorized",
                &[("WWW-Authenticate", challenge)],
                "{\"error\":\"unauthorized\"}",
            );
            return;
        }
    }
    let path = req.path.split('?').next().unwrap_or("");
    match (o.sse, req.method.as_str(), path) {
        (false, "POST", "/mcp") => {
            let Ok(msg) = serde_json::from_slice::<Value>(&req.body) else {
                respond(&stream, "400 Bad Request", &[], "bad json");
                return;
            };
            match handle(&msg, o.tools) {
                Some(resp) => respond(
                    &stream,
                    "200 OK",
                    &[
                        ("Content-Type", "application/json".into()),
                        ("Mcp-Session-Id", "fake-session".into()),
                    ],
                    &resp.to_string(),
                ),
                None => respond(&stream, "202 Accepted", &[], ""),
            }
        }
        (false, "GET", "/mcp") => respond(&stream, "405 Method Not Allowed", &[], ""),
        (false, "DELETE", "/mcp") => respond(&stream, "200 OK", &[], ""),
        (true, "GET", "/sse") => {
            let mut s = &stream;
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                        Cache-Control: no-cache\r\n\r\n\
                        event: endpoint\ndata: /messages?session=1\n\n";
            if s.write_all(head.as_bytes()).is_err() {
                return;
            }
            let _ = s.flush();
            if let Ok(c) = stream.try_clone() {
                sse_clients.lock().unwrap().push(c);
            }
            // Keep the stream open until the client goes away.
            let mut buf = [0u8; 64];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(600)));
            let _ = (&stream).read(&mut buf);
        }
        (true, "POST", "/messages") => {
            let msg: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            respond(&stream, "202 Accepted", &[], "");
            if let Some(resp) = handle(&msg, o.tools) {
                let event = format!("event: message\ndata: {resp}\n\n");
                for mut c in sse_clients.lock().unwrap().iter() {
                    let _ = c.write_all(event.as_bytes());
                    let _ = c.flush();
                }
            }
        }
        _ => respond(&stream, "404 Not Found", &[], "not found"),
    }
}
