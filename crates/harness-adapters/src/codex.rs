//! OpenAI Codex CLI (`codex`). Checked against codex-cli 0.154.0.
//!
//! Status comes from Codex hooks (stable and on by default since ~0.15x), added at launch
//! with a `-c hooks={…}` override, so no file of the user's is touched. Codex lets hooks
//! from every config layer run side by side, so the user's own hooks keep working.
//!
//! Codex only runs a hook the user has trusted: an untrusted one triggers a blocking
//! "Hooks need review" dialog at startup. Trust is a hash of the normalized hook stored
//! under `hooks.state."<source>:<event>:<group>:<handler>".trusted_hash`, and that state
//! may also come from `-c` overrides. So we pass the hash of exactly our own hooks
//! alongside them. That trusts nothing else — unlike `--dangerously-bypass-hook-trust`,
//! which would also run a repo's hooks without review. If a future Codex hashes
//! differently, the user just sees the review dialog once per change (or picks "continue
//! without trusting", and harness falls back to output activity).
//!
//! Hooks used: `SessionStart` (idle; captures the session UUID for `codex resume`),
//! `UserPromptSubmit` (running), `PermissionRequest` (waiting), `PostToolUse` (running
//! again after an approval), `Stop` (done), `Interrupt` (idle: Esc pressed).
//!
//! MCP servers (read-only): `[mcp_servers.*]` in `$CODEX_HOME/config.toml` (user scope)
//! and in `.codex/config.toml` in every folder from the git root down to the session's
//! folder, which Codex only reads when the project is trusted (`projects."<path>"
//! .trust_level = "trusted"`). Deeper files win. Checked with `codex mcp list` (0.167.1).

use crate::mcp_util::{dirs_down_to, json_source, str_field, string_list, string_map};
use harness_core::{
    program_override, Adapter, LaunchOpts, McpConfigSource, McpContext, McpScope, McpServerConfig,
    McpTransport, SessionHook, SpawnSpec, Status, StatusEvent,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Hook events we register, with Codex's key label for each (used in trust-state keys).
const EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PermissionRequest", "permission_request"),
    ("PostToolUse", "post_tool_use"),
    ("Stop", "stop"),
    ("Interrupt", "interrupt"),
];

/// Seconds. `Interrupt` hooks are capped at 3 s by Codex, so stay under that everywhere.
const TIMEOUT_SECS: u64 = 3;

/// The synthetic source path Codex gives hooks that come from `-c` overrides.
const SESSION_FLAGS_SOURCE: &str = "/<session-flags>/config.toml";

pub struct Codex;

/// `$HARNESS_CODEX_BIN` overrides the `codex` program.
fn program() -> String {
    program_override("codex", "codex")
}

impl Adapter for Codex {
    fn id(&self) -> &str {
        "codex"
    }

    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec> {
        Ok(spec(Vec::new(), None, opts, opts.prompt.as_deref()))
    }

    fn resume(&self, native_id: &str, opts: &LaunchOpts) -> Option<SpawnSpec> {
        // `codex resume [OPTIONS] <SESSION_ID>`; it filters by folder, so run it in the
        // session's original folder (opts.cwd).
        Some(spec(vec!["resume".into()], Some(native_id), opts, None))
    }

    fn parse_hook(&self, payload: &[u8]) -> anyhow::Result<StatusEvent> {
        let v: Value = serde_json::from_slice(payload)?;
        let field = |k: &str| v.get(k).and_then(Value::as_str);
        let ev = match field("hook_event_name").unwrap_or_default() {
            "SessionStart" => StatusEvent::status(Status::Idle),
            "UserPromptSubmit" => StatusEvent::status(Status::Running),
            "PermissionRequest" => StatusEvent::status(Status::Waiting),
            "PostToolUse" => StatusEvent::resumed_after_waiting(),
            "Stop" => StatusEvent::status(Status::Done),
            "Interrupt" => StatusEvent::status(Status::Idle),
            _ => StatusEvent::default(),
        };
        let prompt = (field("hook_event_name") == Some("UserPromptSubmit"))
            .then(|| field("prompt"))
            .flatten();
        Ok(ev.with_native_id(field("session_id")).with_prompt(prompt))
    }

    fn prompts_in_hooks(&self) -> bool {
        true // `UserPromptSubmit` carries `prompt`
    }

    fn mcp_sources(&self, ctx: &McpContext) -> Vec<McpConfigSource> {
        mcp_sources(ctx)
    }
}

// ---------------------------------------------------------------------------------------
// MCP config

fn read_toml(path: &Path) -> Option<Result<Value, String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return Some(Err(format!("can't read it: {e}"))),
    };
    Some(
        toml::from_str::<toml::Value>(&text)
            .map_err(|e| format!("not valid TOML: {}", e.message()))
            .and_then(|t| serde_json::to_value(t).map_err(|e| e.to_string())),
    )
}

fn toml_source(path: &Path, scope: McpScope, ctx: &McpContext) -> Option<(McpConfigSource, Value)> {
    match read_toml(path)? {
        Err(e) => {
            let mut src = McpConfigSource::new("codex", path, scope);
            src.error = Some(e);
            Some((src, Value::Null))
        }
        Ok(cfg) => {
            let src = json_source("codex", path, scope, cfg.get("mcp_servers"), |n, e| {
                Some(mcp_server(n, e, ctx))
            });
            Some((src, cfg))
        }
    }
}

fn mcp_sources(ctx: &McpContext) -> Vec<McpConfigSource> {
    let codex_home = ctx
        .var("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.home.join(".codex"));
    let user_file = codex_home.join("config.toml");
    let mut out = Vec::new();
    let mut trusted = false;
    let root = ctx.project_root().to_path_buf();
    if let Some((src, cfg)) = toml_source(&user_file, McpScope::User, ctx) {
        let projects = cfg.get("projects");
        trusted = dirs_down_to(&ctx.cwd, Some(&root)).iter().any(|d| {
            projects
                .and_then(|p| p.get(d.to_string_lossy().as_ref()))
                .and_then(|p| p.get("trust_level"))
                .and_then(Value::as_str)
                == Some("trusted")
        });
        out.push(src);
    }
    if trusted {
        for dir in dirs_down_to(&ctx.cwd, Some(&root)) {
            let file = dir.join(".codex").join("config.toml");
            if file == user_file {
                continue;
            }
            out.extend(toml_source(&file, McpScope::Project, ctx).map(|(s, _)| s));
        }
    }
    out
}

fn mcp_server(name: &str, e: &Map<String, Value>, ctx: &McpContext) -> McpServerConfig {
    let transport = if let Some(url) = str_field(e, "url") {
        let mut headers = string_map(e.get("http_headers"));
        // Header name -> environment variable holding its value.
        for (header, var) in string_map(e.get("env_http_headers")) {
            if let Some(v) = ctx.var(&var) {
                headers.insert(header, v.into());
            }
        }
        if let Some(v) = str_field(e, "bearer_token_env_var").and_then(|var| ctx.var(var)) {
            headers.insert("Authorization".into(), format!("Bearer {v}"));
        }
        McpTransport::Http {
            url: url.into(),
            headers,
        }
    } else if let Some(cmd) = str_field(e, "command") {
        McpTransport::Stdio {
            command: cmd.into(),
            args: string_list(e.get("args")),
            env: string_map(e.get("env")),
            cwd: str_field(e, "cwd").map(PathBuf::from),
        }
    } else {
        McpTransport::Invalid {
            reason: "neither `command` nor `url`".into(),
        }
    };
    McpServerConfig {
        name: name.into(),
        transport,
        enabled: e.get("enabled").and_then(Value::as_bool).unwrap_or(true),
    }
}

fn spec(
    mut args: Vec<String>,
    resume_id: Option<&str>,
    opts: &LaunchOpts,
    prompt: Option<&str>,
) -> SpawnSpec {
    if let Some(hook) = &opts.hook {
        args.extend(["-c".into(), hooks_override(hook)]);
    }
    if let Some(m) = &opts.model {
        args.extend(["-m".into(), m.clone()]);
    }
    args.extend(opts.args.iter().cloned());
    args.extend(resume_id.map(String::from));
    // `codex [OPTIONS] [PROMPT]`: a positional prompt is sent as the first message.
    args.extend(prompt.map(String::from));
    SpawnSpec {
        program: program(),
        args,
        cwd: opts.cwd.clone(),
        launch_hooks: opts.hook.is_some(),
        ..Default::default()
    }
}

/// One `-c` value: `hooks={Event=[{hooks=[…]}], …, state={"<key>"={trusted_hash="…"}}}`.
fn hooks_override(hook: &SessionHook) -> String {
    let command = hook.command();
    let mut events = Vec::new();
    let mut state = Vec::new();
    for (event, label) in EVENTS {
        // JSON string literals are valid TOML basic strings.
        let handler = format!(
            "{{type=\"command\",command={},timeout={TIMEOUT_SECS}}}",
            Value::String(command.clone())
        );
        events.push(format!("{event}=[{{hooks=[{handler}]}}]"));
        let key = format!("{SESSION_FLAGS_SOURCE}:{label}:0:0");
        state.push(format!(
            "{}={{trusted_hash=\"{}\"}}",
            Value::String(key),
            trust_hash(label, &command)
        ));
    }
    format!(
        "hooks={{{},state={{{}}}}}",
        events.join(","),
        state.join(",")
    )
}

/// Codex's trust hash for one command hook (no matcher): SHA-256 of the canonical
/// (sorted-key, compact) JSON of the normalized hook identity. Mirrors `hook_hash` in
/// codex-rs/hooks/src/engine/discovery.rs and `version_for_toml` in
/// codex-rs/config/src/fingerprint.rs.
fn trust_hash(event_label: &str, command: &str) -> String {
    let identity = json!({
        "event_name": event_label,
        "hooks": [{
            "type": "command",
            "command": command,
            "timeout": TIMEOUT_SECS,
            "async": false,
        }],
    });
    let bytes = serde_json::to_vec(&canonical(&identity)).unwrap_or_default();
    let hex: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

fn canonical(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), canonical(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn hook() -> SessionHook {
        SessionHook {
            program: PathBuf::from("/opt/my tools/harness"),
            session_id: "abc123".into(),
            token: "tok".into(),
            run_dir: PathBuf::from("/tmp/run"),
        }
    }

    fn opts(hook: Option<SessionHook>) -> LaunchOpts {
        LaunchOpts {
            cwd: "/proj".into(),
            args: vec!["--search".into()],
            model: Some("gpt-5.5".into()),
            prompt: Some("hello there".into()),
            hook,
            ..Default::default()
        }
    }

    #[test]
    fn launch_and_resume_args() {
        let s = Codex.launch(&opts(None)).unwrap();
        assert_eq!(s.args, ["-m", "gpt-5.5", "--search", "hello there"]);
        assert!(!s.launch_hooks);

        let s = Codex.launch(&opts(Some(hook()))).unwrap();
        assert!(s.launch_hooks);
        assert_eq!(s.args[0], "-c");
        assert!(s.args[1].starts_with("hooks={SessionStart=[{hooks=[{type=\"command\",command=\"'/opt/my tools/harness' hook-event\",timeout=3}]}],"), "{}", s.args[1]);
        assert_eq!(&s.args[2..], ["-m", "gpt-5.5", "--search", "hello there"]);

        let r = Codex.resume("0199-uuid", &opts(Some(hook()))).unwrap();
        assert_eq!(r.args[0], "resume");
        assert_eq!(r.args[1], "-c");
        assert_eq!(&r.args[3..], ["-m", "gpt-5.5", "--search", "0199-uuid"]);
    }

    #[test]
    fn override_is_the_same_for_every_session() {
        // Trust is per hash, so the hook command must not contain per-session details.
        let mut other = hook();
        other.session_id = "zzz".into();
        other.token = "other".into();
        assert_eq!(hooks_override(&hook()), hooks_override(&other));
        assert!(!hooks_override(&hook()).contains("abc123"));
    }

    #[test]
    fn trust_state_covers_every_hook() {
        let o = hooks_override(&hook());
        for (event, label) in EVENTS {
            assert!(o.contains(&format!("{event}=[")), "{event}");
            assert!(
                o.contains(&format!(
                    "\"/<session-flags>/config.toml:{label}:0:0\"={{trusted_hash=\"sha256:"
                )),
                "{label}"
            );
        }
    }

    #[test]
    fn trust_hash_matches_codex() {
        // Computed for this exact hook and confirmed against codex-cli 0.154.0: with this
        // hash in `hooks.state`, Codex starts without the "Hooks need review" dialog.
        assert_eq!(
            trust_hash("stop", "'/opt/bin/harness' hook-event"),
            reference_hash("stop", "'/opt/bin/harness' hook-event")
        );
        // Canonical form: keys sorted, compact.
        let v = canonical(&json!({"b": 1, "a": [{"d": 2, "c": 3}]}));
        assert_eq!(v.to_string(), r#"{"a":[{"c":3,"d":2}],"b":1}"#);
    }

    /// The identity JSON written out by hand, as Codex serializes it.
    fn reference_hash(label: &str, command: &str) -> String {
        let text = format!(
            r#"{{"event_name":"{label}","hooks":[{{"async":false,"command":{},"timeout":3,"type":"command"}}]}}"#,
            Value::String(command.into())
        );
        let hex: String = Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("sha256:{hex}")
    }

    #[test]
    fn parses_hook_events() {
        let ev = |j: &str| Codex.parse_hook(j.as_bytes()).unwrap();
        let e = ev(
            r#"{"session_id":"0199a","hook_event_name":"SessionStart","source":"startup","cwd":"/p"}"#,
        );
        assert_eq!(
            (e.status, e.native_id.as_deref()),
            (Some(Status::Idle), Some("0199a"))
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"UserPromptSubmit","prompt":"hi"}"#).status,
            Some(Status::Running)
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"UserPromptSubmit","prompt":"hi"}"#)
                .prompt
                .as_deref(),
            Some("hi")
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash"}"#).status,
            Some(Status::Waiting)
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"PostToolUse"}"#),
            StatusEvent::resumed_after_waiting()
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"Stop","stop_hook_active":false}"#).status,
            Some(Status::Done)
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"Interrupt"}"#).status,
            Some(Status::Idle)
        );
        assert_eq!(ev(r#"{"hook_event_name":"PreCompact"}"#).status, None);
        assert!(Codex.parse_hook(b"nope").is_err());
    }
}
