//! Google Gemini CLI (`gemini`). Checked against the docs for v0.68.
//!
//! Status comes from Gemini CLI hooks. Gemini has no per-user local settings file (like
//! Claude's `settings.local.json`), so instead of editing `.gemini/settings.json` we point
//! `GEMINI_CLI_SYSTEM_DEFAULTS_PATH` at a file generated for this session: the
//! lowest-precedence settings layer, which normally doesn't exist. If the user does have
//! one (or already set that variable), its contents are copied in first. Gemini
//! concatenates `hooks` arrays across layers, so the user's own hooks still run.
//!
//! Hooks used: `SessionStart` (idle; captures the session id for `gemini --resume`),
//! `BeforeAgent` (running), `Notification` with `ToolPermission` (waiting), `AfterTool`
//! (running again after an approval), `AfterAgent` (done).
//!
//! Gemini can strip variables that look like secrets (`*TOKEN*`) from a hook's
//! environment, so the session id and token are passed as arguments in the generated file
//! (which lives in harness's private folder). In folders Gemini doesn't trust, it skips all
//! hooks; harness then falls back to output activity.
//!
//! MCP servers (read-only): `mcpServers` in `~/.gemini/settings.json` (user) and
//! `<folder>/.gemini/settings.json` (project; wins over user). `mcp.excluded` /
//! `mcp.allowed` turn servers off. `$VAR` / `${VAR}` in values are expanded, as Gemini does.

use crate::mcp_util::{expand_vars, json_source, map_strings, read_json};
use crate::mcp_util::{str_field, string_list, string_map};
use harness_core::{
    program_override, Adapter, LaunchOpts, McpConfigSource, McpContext, McpScope, McpServerConfig,
    McpTransport, SessionHook, SpawnSpec, Status, StatusEvent,
};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// The variable that relocates Gemini's system-defaults settings file.
pub const DEFAULTS_ENV: &str = "GEMINI_CLI_SYSTEM_DEFAULTS_PATH";
/// Where Gemini looks for system defaults when the variable isn't set. (Gemini puts it
/// next to the system settings file, which `GEMINI_CLI_SYSTEM_SETTINGS_PATH` can move.)
const SETTINGS_ENV: &str = "GEMINI_CLI_SYSTEM_SETTINGS_PATH";

const EVENTS: &[(&str, Option<&str>)] = &[
    ("SessionStart", None),
    ("BeforeAgent", None),
    ("Notification", None),
    ("AfterTool", Some("*")),
    ("AfterAgent", None),
];

/// Milliseconds.
const TIMEOUT_MS: u64 = 10_000;

pub struct Gemini;

/// `$HARNESS_GEMINI_BIN` overrides the `gemini` program.
fn program() -> String {
    program_override("gemini", "gemini")
}

impl Adapter for Gemini {
    fn id(&self) -> &str {
        "gemini"
    }

    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec> {
        let mut args = Vec::new();
        if let Some(m) = &opts.model {
            args.extend(["--model".into(), m.clone()]);
        }
        args.extend(opts.args.iter().cloned());
        if let Some(p) = &opts.prompt {
            // `-i` runs the prompt and stays interactive (`-p` would exit afterwards).
            args.extend(["--prompt-interactive".into(), p.clone()]);
        }
        Ok(with_hooks(args, opts))
    }

    fn resume(&self, native_id: &str, opts: &LaunchOpts) -> Option<SpawnSpec> {
        // Sessions are stored per project folder, so this must run in the same folder.
        let mut args = vec!["--resume".into(), native_id.into()];
        if let Some(m) = &opts.model {
            args.extend(["--model".into(), m.clone()]);
        }
        args.extend(opts.args.iter().cloned());
        Some(with_hooks(args, opts))
    }

    fn parse_hook(&self, payload: &[u8]) -> anyhow::Result<StatusEvent> {
        let v: Value = serde_json::from_slice(payload)?;
        let field = |k: &str| v.get(k).and_then(Value::as_str);
        let ev = match field("hook_event_name").unwrap_or_default() {
            "SessionStart" => StatusEvent::status(Status::Idle),
            "BeforeAgent" => StatusEvent::status(Status::Running),
            "Notification" if field("notification_type") == Some("ToolPermission") => {
                StatusEvent::status(Status::Waiting)
            }
            "AfterTool" => StatusEvent::resumed_after_waiting(),
            "AfterAgent" => StatusEvent::status(Status::Done),
            _ => StatusEvent::default(),
        };
        let prompt = (field("hook_event_name") == Some("BeforeAgent"))
            .then(|| field("prompt"))
            .flatten();
        Ok(ev.with_native_id(field("session_id")).with_prompt(prompt))
    }

    fn prompts_in_hooks(&self) -> bool {
        true // `BeforeAgent` carries `prompt`
    }

    fn mcp_sources(&self, ctx: &McpContext) -> Vec<McpConfigSource> {
        mcp_sources(ctx)
    }
}

// ---------------------------------------------------------------------------------------
// MCP config

fn mcp_sources(ctx: &McpContext) -> Vec<McpConfigSource> {
    let user_file = ctx.home.join(".gemini").join("settings.json");
    let project_file = ctx.cwd.join(".gemini").join("settings.json");
    let mut files = vec![(user_file.clone(), McpScope::User)];
    if project_file != user_file {
        files.push((project_file, McpScope::Project));
    }
    let mut out = Vec::new();
    let mut excluded = Vec::new();
    let mut allowed: Option<Vec<String>> = None;
    for (file, scope) in files {
        match read_json(&file) {
            None => {}
            Some(Err(e)) => {
                let mut src = McpConfigSource::new("gemini", &file, scope);
                src.error = Some(e);
                out.push(src);
            }
            Some(Ok(v)) => {
                let mcp = v.get("mcp");
                excluded.extend(string_list(mcp.and_then(|m| m.get("excluded"))));
                if let Some(a) = mcp.and_then(|m| m.get("allowed")).filter(|a| a.is_array()) {
                    allowed = Some(string_list(Some(a)));
                }
                out.push(json_source(
                    "gemini",
                    &file,
                    scope,
                    v.get("mcpServers"),
                    |n, e| Some(mcp_server(n, e, ctx)),
                ));
            }
        }
    }
    for s in out.iter_mut().flat_map(|src| src.servers.iter_mut()) {
        let not_allowed = allowed.as_ref().is_some_and(|a| !a.contains(&s.name));
        if excluded.contains(&s.name) || not_allowed {
            s.enabled = false;
        }
    }
    out
}

fn mcp_server(name: &str, e: &Map<String, Value>, ctx: &McpContext) -> McpServerConfig {
    let headers = || string_map(e.get("headers"));
    let transport = if let Some(url) = str_field(e, "httpUrl") {
        McpTransport::Http {
            url: url.into(),
            headers: headers(),
        }
    } else if let Some(url) = str_field(e, "url") {
        // `url` is SSE unless `type` says otherwise.
        match str_field(e, "type") {
            Some("http") => McpTransport::Http {
                url: url.into(),
                headers: headers(),
            },
            _ => McpTransport::Sse {
                url: url.into(),
                headers: headers(),
            },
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
            reason: "neither `command`, `url` nor `httpUrl`".into(),
        }
    };
    McpServerConfig {
        name: name.into(),
        transport: map_strings(transport, |s| expand_vars(s, ctx, true)),
        enabled: true,
    }
}

fn with_hooks(args: Vec<String>, opts: &LaunchOpts) -> SpawnSpec {
    let mut spec = SpawnSpec {
        program: program(),
        args,
        cwd: opts.cwd.clone(),
        ..Default::default()
    };
    let Some(hook) = &opts.hook else {
        return spec;
    };
    match write_defaults(hook, &opts.env) {
        Ok(path) => {
            spec.env
                .insert(DEFAULTS_ENV.into(), path.to_string_lossy().into_owned());
            spec.launch_hooks = true;
        }
        Err(e) => tracing::warn!("Gemini status hooks not set up: {e:#}"),
    }
    spec
}

/// The system-defaults file Gemini would read without our override.
fn current_defaults_path(env: &std::collections::BTreeMap<String, String>) -> PathBuf {
    if let Some(p) = env.get(DEFAULTS_ENV).filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = env.get(SETTINGS_ENV).filter(|p| !p.is_empty()) {
        if let Some(dir) = Path::new(p).parent() {
            return dir.join("system-defaults.json");
        }
    }
    if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/GeminiCli/system-defaults.json")
    } else {
        PathBuf::from("/etc/gemini-cli/system-defaults.json")
    }
}

/// Write `<run_dir>/gemini-system-defaults.json`: the existing defaults plus our hooks.
fn write_defaults(
    hook: &SessionHook,
    env: &std::collections::BTreeMap<String, String>,
) -> anyhow::Result<PathBuf> {
    let existing = current_defaults_path(env);
    let mut settings = match std::fs::read_to_string(&existing) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(m)) => m,
            // Gemini allows comments in settings; we can't merge into what we can't parse,
            // and replacing it would change the user's settings.
            _ => anyhow::bail!(
                "{} is not plain JSON; leaving Gemini's settings alone",
                existing.display()
            ),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => anyhow::bail!("reading {}: {e}", existing.display()),
    };
    add_hooks(&mut settings, &hook.command_with_ids())?;
    std::fs::create_dir_all(&hook.run_dir)?;
    let path = hook.run_dir.join("gemini-system-defaults.json");
    std::fs::write(&path, serde_json::to_string_pretty(&settings)?)?;
    Ok(path)
}

fn add_hooks(settings: &mut Map<String, Value>, command: &str) -> anyhow::Result<()> {
    let hooks = settings
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(hooks) = hooks else {
        anyhow::bail!("`hooks` in Gemini's system defaults is not an object");
    };
    for (event, matcher) in EVENTS {
        let groups = hooks
            .entry(*event)
            .or_insert_with(|| Value::Array(Vec::new()));
        let Value::Array(groups) = groups else {
            anyhow::bail!("`hooks.{event}` in Gemini's system defaults is not a list");
        };
        let mut group = Map::new();
        if let Some(m) = matcher {
            group.insert("matcher".into(), Value::String((*m).into()));
        }
        group.insert(
            "hooks".into(),
            json!([{
                "name": "harness-status",
                "type": "command",
                "command": command,
                "timeout": TIMEOUT_MS,
            }]),
        );
        groups.push(Value::Object(group));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn hook(dir: &Path) -> SessionHook {
        SessionHook {
            program: "/opt/bin/harness".into(),
            session_id: "abc123".into(),
            token: "tok".into(),
            run_dir: dir.join("run"),
        }
    }

    #[test]
    fn launch_writes_hooks_to_a_private_defaults_file() {
        let dir = tempfile::tempdir().unwrap();
        // The user's own system defaults (via the variable), with a hook of their own.
        let mine = dir.path().join("mine.json");
        std::fs::write(
            &mine,
            r#"{"ui":{"theme":"Dracula"},"hooks":{"AfterAgent":[{"hooks":[{"type":"command","command":"say done"}]}]}}"#,
        )
        .unwrap();
        let opts = LaunchOpts {
            cwd: "/proj".into(),
            model: Some("pro".into()),
            prompt: Some("hi".into()),
            env: BTreeMap::from([(DEFAULTS_ENV.into(), mine.to_string_lossy().into())]),
            hook: Some(hook(dir.path())),
            ..Default::default()
        };
        let spec = Gemini.launch(&opts).unwrap();
        assert_eq!(spec.args, ["--model", "pro", "--prompt-interactive", "hi"]);
        assert!(spec.launch_hooks);
        let path = PathBuf::from(&spec.env[DEFAULTS_ENV]);
        assert!(path.starts_with(dir.path().join("run")));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["ui"]["theme"], "Dracula");
        let after = v["hooks"]["AfterAgent"].as_array().unwrap();
        assert_eq!(after.len(), 2);
        assert_eq!(after[0]["hooks"][0]["command"], "say done");
        assert_eq!(
            after[1]["hooks"][0]["command"],
            "'/opt/bin/harness' hook-event --session 'abc123' --token 'tok'"
        );
        assert_eq!(v["hooks"]["AfterTool"][0]["matcher"], "*");
        // The user's file is untouched.
        assert!(!std::fs::read_to_string(&mine).unwrap().contains("harness"));
    }

    #[test]
    fn unparseable_defaults_mean_no_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine.json");
        std::fs::write(&mine, "{ // comment\n}").unwrap();
        let opts = LaunchOpts {
            env: BTreeMap::from([(DEFAULTS_ENV.into(), mine.to_string_lossy().into())]),
            hook: Some(hook(dir.path())),
            ..Default::default()
        };
        let spec = Gemini.launch(&opts).unwrap();
        assert!(!spec.launch_hooks);
        assert!(!spec.env.contains_key(DEFAULTS_ENV));
    }

    #[test]
    fn resume_args() {
        let opts = LaunchOpts::default();
        assert_eq!(
            Gemini.resume("a1b2-uuid", &opts).unwrap().args,
            ["--resume", "a1b2-uuid"]
        );
    }

    #[test]
    fn parses_hook_events() {
        let ev = |j: &str| Gemini.parse_hook(j.as_bytes()).unwrap();
        let e = ev(r#"{"session_id":"a1b2","hook_event_name":"SessionStart","source":"startup"}"#);
        assert_eq!(
            (e.status, e.native_id.as_deref()),
            (Some(Status::Idle), Some("a1b2"))
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"BeforeAgent","prompt":"x"}"#).status,
            Some(Status::Running)
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"BeforeAgent","prompt":"add tests"}"#)
                .prompt
                .as_deref(),
            Some("add tests")
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"AfterAgent","prompt":"x"}"#).prompt,
            None
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"Notification","notification_type":"ToolPermission","message":"m"}"#).status,
            Some(Status::Waiting)
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"Notification","notification_type":"Other"}"#).status,
            None
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"AfterTool"}"#),
            StatusEvent::resumed_after_waiting()
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"AfterAgent"}"#).status,
            Some(Status::Done)
        );
    }
}
