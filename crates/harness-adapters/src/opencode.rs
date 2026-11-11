//! OpenCode (`opencode`). Checked against opencode v1.19.5.
//!
//! OpenCode has no command hooks; it has JavaScript plugins that receive its event bus.
//! harness writes a tiny plugin for each session into its private folder and adds it with
//! `OPENCODE_CONFIG_CONTENT` (an extra config layer that OpenCode merges in; plugin lists
//! from all layers add up). The user's config files aren't touched. If the user already
//! sets `OPENCODE_CONFIG_CONTENT`, our plugin is added to theirs.
//!
//! The plugin forwards these events to `harness hook-event` (JSON on stdin), in order:
//! `session.status` busy/retry (running) and idle (done), `permission.asked` and
//! `question.asked` (waiting), `permission.replied` / `question.replied` /
//! `question.rejected` (running again). Events from sub-agent sessions (sessions with a
//! parent) are ignored, so a sub-agent finishing doesn't mark the session done.
//!
//! MCP servers (read-only): the `mcp` key of the global config
//! (`~/.config/opencode/{config.json,opencode.json,opencode.jsonc}`, plus `$OPENCODE_CONFIG`)
//! and of `opencode.json(c)` / `.opencode/opencode.json(c)` in each folder from the git root
//! down to the session's folder. Later files win. `{env:VAR}` in values is expanded.

use crate::mcp_util::dirs_down_to;
use crate::mcp_util::{json_source, map_strings, read_json, str_field, string_list, string_map};
use harness_core::{
    program_override, Adapter, LaunchOpts, SessionHook, SpawnSpec, Status, StatusEvent,
};
use harness_core::{McpConfigSource, McpContext, McpScope, McpServerConfig, McpTransport};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const CONFIG_CONTENT_ENV: &str = "OPENCODE_CONFIG_CONTENT";

pub struct OpenCode;

/// `$HARNESS_OPENCODE_BIN` overrides the `opencode` program.
fn program() -> String {
    program_override("opencode", "opencode")
}

impl Adapter for OpenCode {
    fn id(&self) -> &str {
        "opencode"
    }

    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec> {
        let mut args = Vec::new();
        if let Some(m) = &opts.model {
            // `provider/model`, e.g. `anthropic/claude-sonnet-4-5`.
            args.extend(["--model".into(), m.clone()]);
        }
        args.extend(opts.args.iter().cloned());
        if let Some(p) = &opts.prompt {
            args.extend(["--prompt".into(), p.clone()]);
        }
        Ok(with_plugin(args, opts))
    }

    fn resume(&self, native_id: &str, opts: &LaunchOpts) -> Option<SpawnSpec> {
        let mut args = vec!["--session".into(), native_id.into()];
        if let Some(m) = &opts.model {
            args.extend(["--model".into(), m.clone()]);
        }
        args.extend(opts.args.iter().cloned());
        Some(with_plugin(args, opts))
    }

    fn parse_hook(&self, payload: &[u8]) -> anyhow::Result<StatusEvent> {
        let v: Value = serde_json::from_slice(payload)?;
        let field = |k: &str| v.get(k).and_then(Value::as_str);
        let ev = match field("type").unwrap_or_default() {
            "session.status" => match field("status") {
                Some("busy" | "retry") => StatusEvent::status(Status::Running),
                Some("idle") => StatusEvent::status(Status::Done),
                _ => StatusEvent::default(),
            },
            "permission.asked" | "question.asked" => StatusEvent::status(Status::Waiting),
            "permission.replied" | "question.replied" | "question.rejected" => {
                StatusEvent::resumed_after_waiting()
            }
            _ => StatusEvent::default(),
        };
        Ok(ev.with_native_id(field("sessionID")))
    }

    fn mcp_sources(&self, ctx: &McpContext) -> Vec<McpConfigSource> {
        mcp_sources(ctx)
    }
}

// ---------------------------------------------------------------------------------------
// MCP config

fn mcp_sources(ctx: &McpContext) -> Vec<McpConfigSource> {
    let global = ctx
        .var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.home.join(".config"))
        .join("opencode");
    let mut files: Vec<(PathBuf, McpScope)> = ["config.json", "opencode.json", "opencode.jsonc"]
        .iter()
        .map(|f| (global.join(f), McpScope::User))
        .collect();
    if let Some(custom) = ctx.var("OPENCODE_CONFIG") {
        files.push((PathBuf::from(custom), McpScope::User));
    }
    for dir in dirs_down_to(&ctx.cwd, Some(ctx.project_root())) {
        for base in [dir.clone(), dir.join(".opencode")] {
            if base == global {
                continue;
            }
            for f in ["opencode.json", "opencode.jsonc"] {
                files.push((base.join(f), McpScope::Project));
            }
        }
    }

    let mut out: Vec<McpConfigSource> = Vec::new();
    for (file, scope) in files {
        match read_json(&file) {
            None => {}
            Some(Err(e)) => {
                let mut src = McpConfigSource::new("opencode", &file, scope);
                src.error = Some(e);
                out.push(src);
            }
            Some(Ok(v)) => {
                // `{"enabled": false}` without a type switches off a server defined in an
                // earlier file.
                let mut toggles = Vec::new();
                let src = json_source("opencode", &file, scope, v.get("mcp"), |n, e| {
                    if !e.contains_key("type") && e.contains_key("enabled") {
                        toggles.push((n.to_string(), e["enabled"].as_bool().unwrap_or(true)));
                        return None;
                    }
                    Some(mcp_server(n, e, ctx))
                });
                for (name, on) in toggles {
                    for s in out.iter_mut().flat_map(|s| s.servers.iter_mut()) {
                        if s.name == name {
                            s.enabled = on;
                        }
                    }
                }
                out.push(src);
            }
        }
    }
    out
}

fn mcp_server(name: &str, e: &Map<String, Value>, ctx: &McpContext) -> McpServerConfig {
    let transport = match str_field(e, "type") {
        Some("local") => {
            let mut cmd = string_list(e.get("command"));
            if cmd.is_empty() {
                McpTransport::Invalid {
                    reason: "no command".into(),
                }
            } else {
                McpTransport::Stdio {
                    command: cmd.remove(0),
                    args: cmd,
                    env: string_map(e.get("environment")),
                    cwd: None,
                }
            }
        }
        Some("remote") => match str_field(e, "url") {
            Some(url) => McpTransport::Http {
                url: url.into(),
                headers: string_map(e.get("headers")),
            },
            None => McpTransport::Invalid {
                reason: "no url".into(),
            },
        },
        other => McpTransport::Invalid {
            reason: format!("unknown type `{}`", other.unwrap_or("")),
        },
    };
    McpServerConfig {
        name: name.into(),
        transport: map_strings(transport, |s| expand_env_refs(s, ctx)),
        enabled: e.get("enabled").and_then(Value::as_bool).unwrap_or(true),
    }
}

/// OpenCode's `{env:VAR}` substitution (unset = empty).
fn expand_env_refs(s: &str, ctx: &McpContext) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(pos) = rest.find("{env:") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 5..];
        match after.find('}') {
            Some(end) => {
                out.push_str(ctx.var(&after[..end]).unwrap_or(""));
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[pos..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn with_plugin(args: Vec<String>, opts: &LaunchOpts) -> SpawnSpec {
    let mut spec = SpawnSpec {
        program: program(),
        args,
        cwd: opts.cwd.clone(),
        ..Default::default()
    };
    let Some(hook) = &opts.hook else {
        return spec;
    };
    let result =
        write_plugin(hook).and_then(|path| config_content(opts.env.get(CONFIG_CONTENT_ENV), &path));
    match result {
        Ok(content) => {
            spec.env.insert(CONFIG_CONTENT_ENV.into(), content);
            spec.launch_hooks = true;
        }
        Err(e) => tracing::warn!("OpenCode status plugin not set up: {e:#}"),
    }
    spec
}

/// `OPENCODE_CONFIG_CONTENT` with our plugin added to the user's value (if any).
fn config_content(existing: Option<&String>, plugin: &Path) -> anyhow::Result<String> {
    let mut cfg = match existing.filter(|s| !s.trim().is_empty()) {
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(m)) => m,
            _ => anyhow::bail!("{CONFIG_CONTENT_ENV} is set but isn't a JSON object"),
        },
        None => serde_json::Map::new(),
    };
    let list = cfg
        .entry("plugin")
        .or_insert_with(|| Value::Array(Vec::new()));
    let Value::Array(list) = list else {
        anyhow::bail!("`plugin` in {CONFIG_CONTENT_ENV} is not a list");
    };
    list.push(Value::String(file_url(plugin)));
    Ok(Value::Object(cfg).to_string())
}

fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                url.push(b as char)
            }
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    url
}

fn write_plugin(hook: &SessionHook) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(&hook.run_dir)?;
    let path = hook.run_dir.join("harness-opencode-plugin.js");
    std::fs::write(&path, plugin_source(hook))?;
    Ok(path)
}

/// The plugin. It never blocks OpenCode: events are queued and forwarded one at a time
/// (so they arrive in order), and failures are ignored.
fn plugin_source(hook: &SessionHook) -> String {
    let argv = hook.argv_with_ids();
    let program = Value::String(argv[0].clone());
    let args = Value::from(argv[1..].to_vec());
    format!(
        r#"// Generated by harness for one session; deleted when the session ends.
import {{ spawn }} from "node:child_process";

const PROGRAM = {program};
const ARGS = {args};
const FORWARD = new Set([
  "session.status",
  "permission.asked",
  "permission.replied",
  "question.asked",
  "question.replied",
  "question.rejected",
]);
const subagentSessions = new Set();
let queue = Promise.resolve();

function send(payload) {{
  queue = queue.then(
    () =>
      new Promise((resolve) => {{
        try {{
          const child = spawn(PROGRAM, ARGS, {{ stdio: ["pipe", "ignore", "ignore"] }});
          child.on("error", () => resolve());
          child.on("close", () => resolve());
          child.stdin.on("error", () => {{}});
          child.stdin.end(JSON.stringify(payload));
        }} catch {{
          resolve();
        }}
      }}),
  );
}}

export const HarnessStatus = async () => ({{
  event: async ({{ event }}) => {{
    try {{
      const props = (event && event.properties) || {{}};
      if (event.type === "session.created" || event.type === "session.updated") {{
        const info = props.info || {{}};
        if (info.parentID) subagentSessions.add(info.id);
        return;
      }}
      if (!FORWARD.has(event.type) || subagentSessions.has(props.sessionID)) return;
      send({{
        type: event.type,
        sessionID: props.sessionID,
        status: props.status && props.status.type,
      }});
    }} catch {{}}
  }},
}});
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn hook(dir: &Path) -> SessionHook {
        SessionHook {
            program: "/opt/my bin/harness".into(),
            session_id: "abc123".into(),
            token: "tok".into(),
            run_dir: dir.join("run"),
        }
    }

    #[test]
    fn launch_adds_plugin_through_config_content() {
        let dir = tempfile::tempdir().unwrap();
        let opts = LaunchOpts {
            model: Some("anthropic/claude-sonnet-4-5".into()),
            prompt: Some("hi".into()),
            env: BTreeMap::from([(
                CONFIG_CONTENT_ENV.into(),
                r#"{"theme":"nord","plugin":["opencode-wakatime"]}"#.into(),
            )]),
            hook: Some(hook(dir.path())),
            ..Default::default()
        };
        let spec = OpenCode.launch(&opts).unwrap();
        assert_eq!(
            spec.args,
            ["--model", "anthropic/claude-sonnet-4-5", "--prompt", "hi"]
        );
        assert!(spec.launch_hooks);
        let cfg: Value = serde_json::from_str(&spec.env[CONFIG_CONTENT_ENV]).unwrap();
        assert_eq!(cfg["theme"], "nord");
        assert_eq!(cfg["plugin"][0], "opencode-wakatime");
        let url = cfg["plugin"][1].as_str().unwrap();
        assert!(url.starts_with("file://") && url.ends_with("/run/harness-opencode-plugin.js"));
        let src =
            std::fs::read_to_string(dir.path().join("run/harness-opencode-plugin.js")).unwrap();
        assert!(
            src.contains(r#"const PROGRAM = "/opt/my bin/harness";"#),
            "{src}"
        );
        assert!(src.contains(r#"["hook-event","--session","abc123","--token","tok"]"#));
    }

    #[test]
    fn file_urls_are_escaped() {
        assert_eq!(file_url(Path::new("/a b/%c.js")), "file:///a%20b/%25c.js");
    }

    #[test]
    fn resume_args() {
        let spec = OpenCode
            .resume("ses_0123456789abABCDEFGHIJKLmn", &LaunchOpts::default())
            .unwrap();
        assert_eq!(spec.args, ["--session", "ses_0123456789abABCDEFGHIJKLmn"]);
    }

    #[test]
    fn parses_plugin_events() {
        let ev = |j: &str| OpenCode.parse_hook(j.as_bytes()).unwrap();
        let e = ev(r#"{"type":"session.status","sessionID":"ses_1","status":"busy"}"#);
        assert_eq!(
            (e.status, e.native_id.as_deref()),
            (Some(Status::Running), Some("ses_1"))
        );
        assert_eq!(
            ev(r#"{"type":"session.status","sessionID":"ses_1","status":"idle"}"#).status,
            Some(Status::Done)
        );
        assert_eq!(
            ev(r#"{"type":"permission.asked","sessionID":"ses_1"}"#).status,
            Some(Status::Waiting)
        );
        assert_eq!(
            ev(r#"{"type":"permission.replied","sessionID":"ses_1"}"#).status,
            Some(Status::Running)
        );
        assert_eq!(ev(r#"{"type":"session.error"}"#).status, None);
    }
}
