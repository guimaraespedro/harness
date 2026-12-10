//! Claude Code (`claude`).
//!
//! Status comes from Claude Code hooks, written to `.claude/settings.local.json` in the
//! session's folder (Claude's own per-user, git-ignored settings file). Every other key in
//! that file is left untouched, and our entries are removed again when the session ends.
//!
//! MCP servers (read-only): user scope in `~/.claude.json` (`mcpServers`), project scope
//! in `.mcp.json` in the session's folder and every folder above it, and local scope in
//! `~/.claude.json` under `projects["<git root>"].mcpServers`. Precedence: local > project >
//! user. Plus servers that come with enabled plugins (`enabledPlugins` in the user / project
//! / local settings files; install folders from `~/.claude/plugins/installed_plugins.json`),
//! named `plugin:<plugin>:<server>` like Claude does. Checked against Claude Code 2.1.322.
//!
//! Summaries (M10): `claude -p` answers headless (flags: see `headless` below),
//! and Claude saves each conversation as JSON lines in
//! `~/.claude/projects/<folder>/<session id>.jsonl` (`$CLAUDE_CONFIG_DIR` instead of
//! `~/.claude`), where `<folder>` is the session's folder with every character that isn't a
//! letter or digit turned into `-`. Checked against Claude Code 2.1.332.

use crate::mcp_util::{dirs_down_to, expand_vars, json_source, map_strings, read_json};
use crate::mcp_util::{str_field, string_list, string_map};
use harness_core::summary::{clip, MAX_ENTRY_CHARS};
use harness_core::{
    program_override, Adapter, HeadlessOpts, HookGuard, HookTarget, LaunchOpts, McpConfigSource,
    McpContext, McpScope, McpServerConfig, McpTransport, SpawnSpec, Status, StatusEvent,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Hook events we listen to, and the matcher each needs (tool events need one).
const EVENTS: &[(&str, Option<&str>)] = &[
    ("SessionStart", None),
    ("UserPromptSubmit", None),
    ("Notification", None),
    ("Stop", None),
    // After the user approves a permission prompt, the tool runs: back to "running".
    ("PostToolUse", Some("*")),
];

pub struct Claude;

/// `$HARNESS_CLAUDE_BIN` overrides the `claude` program (tests point it at the fake agent).
pub(crate) fn program() -> String {
    program_override("claude", "claude")
}

impl Adapter for Claude {
    fn id(&self) -> &str {
        "claude"
    }

    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec> {
        let mut args = Vec::new();
        if let Some(m) = &opts.model {
            args.extend(["--model".into(), m.clone()]);
        }
        args.extend(opts.args.iter().cloned());
        // A positional prompt starts an interactive session with that first message.
        args.extend(opts.prompt.iter().cloned());
        Ok(SpawnSpec {
            program: program(),
            args,
            cwd: opts.cwd.clone(),
            ..Default::default()
        })
    }

    fn resume(&self, native_id: &str, opts: &LaunchOpts) -> Option<SpawnSpec> {
        let mut args = vec!["--resume".into(), native_id.into()];
        if let Some(m) = &opts.model {
            args.extend(["--model".into(), m.clone()]);
        }
        args.extend(opts.args.iter().cloned());
        Some(SpawnSpec {
            program: program(),
            args,
            cwd: opts.cwd.clone(),
            ..Default::default()
        })
    }

    fn install_hooks(&self, cwd: &Path, hook: &HookTarget) -> anyhow::Result<Option<HookGuard>> {
        install(cwd, hook)?;
        let (cwd, hook) = (cwd.to_path_buf(), hook.clone());
        Ok(Some(HookGuard::new(move || {
            if let Err(e) = remove(&cwd, &hook) {
                tracing::warn!(cwd = %cwd.display(), "removing Claude hooks failed: {e:#}");
            }
        })))
    }

    fn remove_hooks(&self, cwd: &Path, hook: &HookTarget) -> anyhow::Result<()> {
        remove(cwd, hook)
    }

    fn parse_hook(&self, payload: &[u8]) -> anyhow::Result<StatusEvent> {
        parse(payload)
    }

    fn prompts_in_hooks(&self) -> bool {
        true // `UserPromptSubmit` carries `prompt`
    }

    fn mcp_sources(&self, ctx: &McpContext) -> Vec<McpConfigSource> {
        mcp_sources(ctx)
    }

    fn chat(&self) -> Option<&dyn harness_core::ChatProtocol> {
        Some(&crate::claude_chat::ClaudeChat)
    }

    /// `claude -p <prompt>` with the text on stdin: no tools (it only reads what it's
    /// given), no MCP servers, no slash commands, nothing saved (so it doesn't show up in
    /// `claude --resume`). `--tools` takes several values, so it comes last.
    fn headless(&self, opts: &HeadlessOpts) -> Option<SpawnSpec> {
        let mut args: Vec<String> = vec![
            "-p".into(),
            opts.prompt.clone(),
            "--output-format".into(),
            "text".into(),
        ];
        match &opts.session_id {
            // Saved under a known id, so the review can be continued with `--resume`.
            Some(id) => args.extend(["--session-id".into(), id.clone()]),
            None => args.push("--no-session-persistence".into()),
        }
        args.extend([
            "--strict-mcp-config".into(),
            "--disable-slash-commands".into(),
        ]);
        if let Some(m) = &opts.model {
            args.extend(["--model".into(), m.clone()]);
        }
        if opts.read_only_tools {
            // Reading files and read-only git commands; anything else is refused without
            // asking (there's nobody to ask).
            args.extend([
                "--permission-mode".into(),
                "dontAsk".into(),
                "--tools".into(),
                "Read,Grep,Glob,Bash".into(),
            ]);
            // Takes several values: last.
            args.push("--allowedTools".into());
            args.extend(READ_ONLY_TOOLS.iter().map(|t| t.to_string()));
        } else {
            // `--tools` takes several values, so it goes last.
            args.extend(["--tools".into(), String::new()]);
        }
        Some(SpawnSpec {
            program: program(),
            args,
            cwd: opts.cwd.clone(),
            ..Default::default()
        })
    }

    fn saved_conversation(&self, native_id: &str, ctx: &McpContext) -> Option<Vec<String>> {
        let file = transcript_file(&claude_dir(ctx), &ctx.cwd, native_id)?;
        let text = std::fs::read_to_string(file).ok()?;
        Some(conversation(&text))
    }
}

/// What a headless run with `read_only_tools` (a PR review) may use without asking.
const READ_ONLY_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Bash(git diff:*)",
    "Bash(git log:*)",
    "Bash(git show:*)",
    "Bash(git blame:*)",
    "Bash(git grep:*)",
    "Bash(git status:*)",
    "Bash(git ls-files:*)",
];

// ---------------------------------------------------------------------------------------
// Saved conversations

/// `/Users/me/my.proj` → `-Users-me-my-proj` (Claude's folder name for a project).
fn project_folder(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Where Claude saved conversation `id`: under the session folder's own project folder,
/// else under any project folder (in case the naming rule changes).
fn transcript_file(claude_dir: &Path, cwd: &Path, id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains('/') || id.contains("..") {
        return None;
    }
    let name = format!("{id}.jsonl");
    let projects = claude_dir.join("projects");
    let direct = projects.join(project_folder(cwd)).join(&name);
    if direct.is_file() {
        return Some(direct);
    }
    std::fs::read_dir(&projects)
        .ok()?
        .flatten()
        .map(|e| e.path().join(&name))
        .find(|p| p.is_file())
}

/// A conversation file's prompts, replies, tool calls and their results as plain-text
/// entries, oldest first. Claude's own bookkeeping lines (and meta / side-chain messages,
/// slash-command echoes, reminders, thinking) are left out.
fn conversation(jsonl: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        if flag("isMeta") || flag("isSidechain") {
            continue;
        }
        let kind = v.get("type").and_then(Value::as_str).unwrap_or_default();
        let content = &v["message"]["content"];
        match kind {
            "user" => {
                if let Some(t) = content.as_str() {
                    push_text(&mut out, "User", t);
                }
                for block in content.as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            push_text(&mut out, "User", block["text"].as_str().unwrap_or(""))
                        }
                        Some("tool_result") => {
                            let text = result_text(&block["content"]);
                            let what = if block["is_error"].as_bool() == Some(true) {
                                "error"
                            } else {
                                "result"
                            };
                            if !text.trim().is_empty() {
                                out.push(format!("  ↳ {what}: {}", clip(&text, 400)));
                            }
                        }
                        _ => {}
                    }
                }
            }
            "assistant" => {
                for block in content.as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            push_text(&mut out, "Agent", block["text"].as_str().unwrap_or(""))
                        }
                        Some("tool_use") => {
                            let name = block["name"].as_str().unwrap_or("tool");
                            out.push(format!("  [{name}] {}", tool_input(&block["input"])));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// A prompt or reply, unless it's Claude's own markup (slash commands, reminders).
fn push_text(out: &mut Vec<String>, who: &str, text: &str) {
    let text = text.trim();
    let markup = ["<command-", "<local-command", "<system-reminder", "<bash-"];
    if text.is_empty() || markup.iter().any(|m| text.starts_with(m)) {
        return;
    }
    out.push(format!("{who}: {}", clip(text, MAX_ENTRY_CHARS)));
}

/// A tool result's text (a string, or a list of text blocks).
fn result_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|i| i["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The interesting part of a tool call: the command, the file, the pattern…
fn tool_input(input: &Value) -> String {
    for k in [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
    ] {
        if let Some(s) = input.get(k).and_then(Value::as_str) {
            return clip(&s.replace('\n', " "), 200);
        }
    }
    clip(&input.to_string(), 200)
}

// ---------------------------------------------------------------------------------------
// MCP config

/// `~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json`.
fn user_config_file(ctx: &McpContext) -> PathBuf {
    match ctx.var("CLAUDE_CONFIG_DIR") {
        Some(dir) => Path::new(dir).join(".claude.json"),
        None => ctx.home.join(".claude.json"),
    }
}

fn mcp_sources(ctx: &McpContext) -> Vec<McpConfigSource> {
    let user_file = user_config_file(ctx);
    let mut user = None;
    let mut local = None;
    // Servers turned off with `/mcp` (any scope) / project servers the user rejected.
    let mut disabled: BTreeSet<String> = BTreeSet::new();
    let mut rejected: BTreeSet<String> = BTreeSet::new();
    match read_json(&user_file) {
        None => {}
        Some(Err(e)) => {
            let mut src = McpConfigSource::new("claude", &user_file, McpScope::User);
            src.error = Some(e);
            user = Some(src);
        }
        Some(Ok(cfg)) => {
            user = Some(json_source(
                "claude",
                &user_file,
                McpScope::User,
                cfg.get("mcpServers"),
                |n, e| Some(mcp_server(n, e, ctx)),
            ));
            // Claude keys per-project state by the git root.
            let root = ctx.project_root().to_string_lossy().into_owned();
            if let Some(proj) = cfg.get("projects").and_then(|p| p.get(&root)) {
                disabled.extend(string_list(proj.get("disabledMcpServers")));
                rejected.extend(string_list(proj.get("disabledMcpjsonServers")));
                let src = json_source(
                    "claude",
                    &user_file,
                    McpScope::Local,
                    proj.get("mcpServers"),
                    |n, e| Some(mcp_server(n, e, ctx)),
                );
                if !src.servers.is_empty() || src.error.is_some() {
                    local = Some(src);
                }
            }
        }
    }

    let mut out: Vec<McpConfigSource> = user.into_iter().collect();
    for dir in dirs_down_to(&ctx.cwd, None) {
        let file = dir.join(".mcp.json");
        match read_json(&file) {
            None => {}
            Some(Err(e)) => {
                let mut src = McpConfigSource::new("claude", &file, McpScope::Project);
                src.error = Some(e);
                out.push(src);
            }
            Some(Ok(v)) => {
                let mut src = json_source(
                    "claude",
                    &file,
                    McpScope::Project,
                    v.get("mcpServers"),
                    |n, e| Some(mcp_server(n, e, ctx)),
                );
                // Rejected project servers aren't loaded at all.
                src.servers.retain(|s| !rejected.contains(&s.name));
                out.push(src);
            }
        }
    }
    out.extend(plugin_sources(ctx));
    out.extend(local);
    for src in &mut out {
        for s in &mut src.servers {
            if disabled.contains(&s.name) {
                s.enabled = false;
            }
        }
    }
    out
}

/// `~/.claude`, or `$CLAUDE_CONFIG_DIR`.
fn claude_dir(ctx: &McpContext) -> PathBuf {
    match ctx.var("CLAUDE_CONFIG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => ctx.home.join(".claude"),
    }
}

/// Plugin id (`figma@claude-plugins-official`) -> on/off, from the user, project and local
/// settings files (later ones win).
fn enabled_plugins(ctx: &McpContext) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    let files = [
        claude_dir(ctx).join("settings.json"),
        ctx.cwd.join(".claude").join("settings.json"),
        ctx.cwd.join(".claude").join("settings.local.json"),
    ];
    for file in files {
        if let Some(Ok(v)) = read_json(&file) {
            if let Some(m) = v.get("enabledPlugins").and_then(Value::as_object) {
                for (id, on) in m {
                    out.insert(id.clone(), on.as_bool().unwrap_or(false));
                }
            }
        }
    }
    out
}

fn project_path<'a>(install: &&'a Value) -> Option<&'a str> {
    install.get("projectPath").and_then(Value::as_str)
}

/// MCP servers of every enabled, installed plugin.
fn plugin_sources(ctx: &McpContext) -> Vec<McpConfigSource> {
    let enabled = enabled_plugins(ctx);
    if !enabled.values().any(|on| *on) {
        return Vec::new();
    }
    let registry = claude_dir(ctx)
        .join("plugins")
        .join("installed_plugins.json");
    let Some(Ok(installed)) = read_json(&registry) else {
        return Vec::new();
    };
    let root = ctx.project_root();
    let mut out = Vec::new();
    for (id, _) in enabled.iter().filter(|(_, on)| **on) {
        // An install for this project if there is one, else the user-wide one.
        let installs = installed
            .get("plugins")
            .and_then(|p| p.get(id))
            .and_then(Value::as_array);
        let pick = installs.and_then(|list| {
            list.iter()
                .find(|e| {
                    project_path(e).is_some_and(|p| Path::new(p) == root || Path::new(p) == ctx.cwd)
                })
                .or_else(|| list.iter().find(|e| project_path(e).is_none()))
        });
        let Some(dir) = pick
            .and_then(|e| e.get("installPath"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let dir = PathBuf::from(dir);
        let plugin = id.split('@').next().unwrap_or(id);
        // Each file with its servers: `.mcp.json`, plus what `plugin.json` points to or
        // contains.
        let read = |file: PathBuf| read_json(&file).map(|r| (file, r));
        let mut found: Vec<(PathBuf, Result<Value, String>)> =
            read(dir.join(".mcp.json")).into_iter().collect();
        let manifest = dir.join(".claude-plugin").join("plugin.json");
        if let Some(Ok(m)) = read_json(&manifest) {
            match m.get("mcpServers") {
                Some(Value::String(rel)) => found.extend(read(dir.join(rel))),
                Some(Value::Array(rels)) => found.extend(
                    rels.iter()
                        .filter_map(Value::as_str)
                        .filter_map(|r| read(dir.join(r))),
                ),
                Some(obj @ Value::Object(_)) => {
                    found.push((manifest.clone(), Ok(json!({ "mcpServers": obj }))))
                }
                _ => {}
            }
        }
        for (file, parsed) in found {
            let v = match parsed {
                Ok(v) => v,
                Err(e) => {
                    let mut src = McpConfigSource::new("claude", &file, McpScope::Plugin);
                    src.error = Some(e);
                    out.push(src);
                    continue;
                }
            };
            // Either `{"mcpServers": {...}}` or the servers directly.
            let servers = v.get("mcpServers").unwrap_or(&v);
            out.push(json_source(
                "claude",
                &file,
                McpScope::Plugin,
                Some(servers),
                |n, e| {
                    let mut server = mcp_server(n, e, ctx);
                    server.name = format!("plugin:{plugin}:{n}");
                    server.transport = map_strings(server.transport, |s| {
                        s.replace("${CLAUDE_PLUGIN_ROOT}", &dir.to_string_lossy())
                    });
                    Some(server)
                },
            ));
        }
    }
    out
}

fn mcp_server(name: &str, e: &Map<String, Value>, ctx: &McpContext) -> McpServerConfig {
    let kind = str_field(e, "type").unwrap_or(if e.contains_key("url") {
        "http"
    } else {
        "stdio"
    });
    let url = || str_field(e, "url").map(String::from);
    let headers = || string_map(e.get("headers"));
    let transport = match (kind, url()) {
        ("stdio", _) => match str_field(e, "command") {
            Some(cmd) => McpTransport::Stdio {
                command: cmd.into(),
                args: string_list(e.get("args")),
                env: string_map(e.get("env")),
                cwd: None,
            },
            None => McpTransport::Invalid {
                reason: "no command".into(),
            },
        },
        ("http", Some(url)) => McpTransport::Http {
            url,
            headers: headers(),
        },
        ("sse", Some(url)) => McpTransport::Sse {
            url,
            headers: headers(),
        },
        ("http" | "sse", None) => McpTransport::Invalid {
            reason: "no url".into(),
        },
        (other, _) => McpTransport::Invalid {
            reason: format!("server type `{other}` isn't supported by harness"),
        },
    };
    McpServerConfig {
        name: name.into(),
        transport: map_strings(transport, |s| expand_vars(s, ctx, false)),
        enabled: true,
    }
}

fn settings_path(cwd: &Path) -> PathBuf {
    cwd.join(".claude").join("settings.local.json")
}

/// Is this hook command one of ours (from any harness install, even an older binary path)?
fn is_ours(command: &str) -> bool {
    let c = command.trim_end();
    c.ends_with(" hook-event") && c.contains("harness")
}

fn read_settings(path: &Path) -> anyhow::Result<Option<Map<String, Value>>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => anyhow::bail!("reading {}: {e}", path.display()),
    };
    if text.trim().is_empty() {
        return Ok(Some(Map::new()));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => Ok(Some(m)),
        _ => anyhow::bail!(
            "{} is not a JSON object; leaving it alone (no status hooks for this session)",
            path.display()
        ),
    }
}

fn write_settings(path: &Path, settings: &Map<String, Value>) -> anyhow::Result<()> {
    let mut text = serde_json::to_string_pretty(settings)?;
    text.push('\n');
    let tmp = path.with_extension("json.harness-tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Remove our entries from `settings["hooks"]`. Returns whether anything was removed.
/// Event lists (and the `hooks` object) that only become empty because of us are dropped.
fn strip_ours(settings: &mut Map<String, Value>) -> bool {
    let Some(Value::Object(hooks)) = settings.get_mut("hooks") else {
        return false;
    };
    let mut removed = false;
    let mut emptied = Vec::new();
    for (event, groups) in hooks.iter_mut() {
        let Value::Array(groups) = groups else {
            continue;
        };
        let before = groups.len();
        groups.retain_mut(|group| {
            let Some(Value::Array(list)) = group.get_mut("hooks") else {
                return true;
            };
            let n = list.len();
            list.retain(|h| {
                !h.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(is_ours)
            });
            if list.len() == n {
                return true;
            }
            removed = true;
            !list.is_empty()
        });
        if before > 0 && groups.is_empty() {
            emptied.push(event.clone());
        }
    }
    for e in emptied {
        hooks.remove(&e);
    }
    if removed && hooks.is_empty() {
        settings.remove("hooks");
    }
    removed
}

fn install(cwd: &Path, hook: &HookTarget) -> anyhow::Result<()> {
    let path = settings_path(cwd);
    let existing = read_settings(&path)?;
    let existed = existing.is_some();
    let mut settings = existing.unwrap_or_default();
    // Back up the user's own version (not one that already has our hooks in it).
    if existed && !strip_ours(&mut settings) {
        std::fs::create_dir_all(&hook.backup_dir)?;
        std::fs::copy(&path, backup_path(&path, &hook.backup_dir))?;
    }

    let hooks = settings
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(hooks) = hooks else {
        anyhow::bail!("`hooks` in {} is not an object", path.display());
    };
    for (event, matcher) in EVENTS {
        let groups = hooks
            .entry(*event)
            .or_insert_with(|| Value::Array(Vec::new()));
        let Value::Array(groups) = groups else {
            anyhow::bail!("`hooks.{event}` in {} is not a list", path.display());
        };
        let mut group = Map::new();
        if let Some(m) = matcher {
            group.insert("matcher".into(), Value::String((*m).into()));
        }
        group.insert(
            "hooks".into(),
            serde_json::json!([{ "type": "command", "command": hook.command, "timeout": 10 }]),
        );
        groups.push(Value::Object(group));
    }

    std::fs::create_dir_all(path.parent().unwrap_or(cwd))?;
    write_settings(&path, &settings)?;
    if !existed {
        git_ignore_locally(cwd);
    }
    Ok(())
}

fn remove(cwd: &Path, hook: &HookTarget) -> anyhow::Result<()> {
    let path = settings_path(cwd);
    let Some(mut settings) = read_settings(&path)? else {
        return Ok(());
    };
    if !strip_ours(&mut settings) {
        return Ok(());
    }
    if settings.is_empty() {
        // Only our hooks were in there: leave no trace.
        std::fs::remove_file(&path)?;
        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir(dir); // only succeeds if empty
        }
    } else {
        // Unchanged apart from our hooks? Put the original text back byte for byte.
        let backup = std::fs::read_to_string(backup_path(&path, &hook.backup_dir)).ok();
        let original = backup.filter(|text| {
            serde_json::from_str::<Value>(text).ok() == Some(Value::Object(settings.clone()))
        });
        match original {
            Some(text) => {
                let tmp = path.with_extension("json.harness-tmp");
                std::fs::write(&tmp, text)?;
                std::fs::rename(&tmp, &path)?;
            }
            None => write_settings(&path, &settings)?,
        }
    }
    Ok(())
}

/// Where the user's own copy of a settings file is kept before we first edit it.
fn backup_path(path: &Path, backup_dir: &Path) -> PathBuf {
    let name: String = path
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    backup_dir.join(name.trim_start_matches('_'))
}

/// Claude Code normally git-ignores `settings.local.json` itself when it creates it. When we
/// create it, make sure it can't show up in `git status` by adding it to the repo's local
/// (never committed) exclude file.
fn git_ignore_locally(cwd: &Path) {
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    };
    // Exit code 1 = inside a repo and not ignored.
    match git(&["check-ignore", "-q", ".claude/settings.local.json"]) {
        Some(out) if out.status.code() == Some(1) => {}
        _ => return,
    }
    let Some(out) = git(&["rev-parse", "--git-path", "info/exclude"]) else {
        return;
    };
    let rel = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if rel.is_empty() {
        return;
    }
    let exclude = cwd.join(rel);
    let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("**/.claude/settings.local.json\n");
    if let Some(dir) = exclude.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&exclude, text);
}

fn parse(payload: &[u8]) -> anyhow::Result<StatusEvent> {
    let v: Value = serde_json::from_slice(payload)?;
    let str_field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default();
    let native_id = Some(str_field("session_id"))
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mut ev = StatusEvent {
        native_id,
        ..Default::default()
    };
    match str_field("hook_event_name") {
        "SessionStart" => ev.status = Some(Status::Idle),
        "UserPromptSubmit" => {
            ev.status = Some(Status::Running);
            ev = ev.with_prompt(Some(str_field("prompt")));
        }
        "Stop" => ev.status = Some(Status::Done),
        "PostToolUse" => {
            ev.status = Some(Status::Running);
            ev.only_from = Some(Status::Waiting);
        }
        "Notification"
            if notification_needs_user(str_field("notification_type"), str_field("message")) =>
        {
            ev.status = Some(Status::Waiting);
        }
        _ => {}
    }
    Ok(ev)
}

/// Claude also notifies when it has merely been idle at the prompt for a while; that's not
/// "waiting for me" (the session already shows as done/idle).
fn notification_needs_user(kind: &str, message: &str) -> bool {
    match kind {
        "permission_prompt" | "elicitation_dialog" => true,
        "idle_prompt" | "auth_success" => false,
        _ => !message
            .to_ascii_lowercase()
            .contains("waiting for your input"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(dir: &Path) -> HookTarget {
        HookTarget {
            command: "'/opt/bin/harness' hook-event".into(),
            backup_dir: dir.join("backups"),
        }
    }

    fn ev(json: &str) -> StatusEvent {
        Claude.parse_hook(json.as_bytes()).unwrap()
    }

    #[test]
    fn headless_command() {
        let spec = Claude
            .headless(&HeadlessOpts {
                prompt: "Summarize".into(),
                model: Some("haiku".into()),
                cwd: PathBuf::from("/tmp/x"),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(&spec.args[..2], ["-p", "Summarize"]);
        assert!(spec.args.contains(&"--no-session-persistence".to_string()));
        assert!(spec.args.windows(2).any(|w| w == ["--model", "haiku"]));
        // `--tools` takes several values: last, with nothing after its "" (no tools).
        assert_eq!(&spec.args[spec.args.len() - 2..], ["--tools", ""]);
        assert_eq!(spec.cwd, PathBuf::from("/tmp/x"));

        // A PR review: saved under a known id, read-only tools, nothing asked.
        let spec = Claude
            .headless(&HeadlessOpts {
                prompt: "Review".into(),
                cwd: PathBuf::from("/tmp/wt"),
                read_only_tools: true,
                session_id: Some("0b5c-uuid".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(spec
            .args
            .windows(2)
            .any(|w| w == ["--session-id", "0b5c-uuid"]));
        assert!(!spec.args.contains(&"--no-session-persistence".to_string()));
        assert!(spec
            .args
            .windows(2)
            .any(|w| w == ["--permission-mode", "dontAsk"]));
        assert!(spec
            .args
            .windows(2)
            .any(|w| w == ["--tools", "Read,Grep,Glob,Bash"]));
        let allowed = spec
            .args
            .iter()
            .position(|a| a == "--allowedTools")
            .unwrap();
        assert_eq!(&spec.args[allowed + 1..], READ_ONLY_TOOLS);
    }

    #[test]
    fn reads_a_saved_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = Path::new("/Users/me/.harness/worktrees/my_proj");
        assert_eq!(project_folder(cwd), "-Users-me--harness-worktrees-my-proj");
        let folder = dir.path().join("projects").join(project_folder(cwd));
        std::fs::create_dir_all(&folder).unwrap();
        let lines = [
            json!({"type":"mode","mode":"normal"}),
            json!({"type":"user","isMeta":true,"message":{"role":"user","content":"<local-command-caveat>x</local-command-caveat>"}}),
            json!({"type":"user","message":{"role":"user","content":"<command-name>/clear</command-name>"}}),
            json!({"type":"user","message":{"role":"user","content":"Fix the login test"}}),
            json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Looking at it."},{"type":"tool_use","name":"Bash","input":{"command":"cargo test login"}}]}}),
            json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"1 failed","is_error":true}]}}),
            json!({"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"sub-agent chatter"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"src/auth.ts","old_string":"a"}}]}}),
        ];
        let text: String =
            lines.iter().map(|l| format!("{l}\n")).collect::<String>() + "not json\n";
        std::fs::write(folder.join("abc-123.jsonl"), text).unwrap();
        let ctx = McpContext {
            home: dir.path().join("home"),
            cwd: cwd.to_path_buf(),
            env: [(
                "CLAUDE_CONFIG_DIR".to_string(),
                dir.path().to_string_lossy().into_owned(),
            )]
            .into(),
        };
        let conv = Claude.saved_conversation("abc-123", &ctx).unwrap();
        assert_eq!(
            conv,
            [
                "User: Fix the login test",
                "Agent: Looking at it.",
                "  [Bash] cargo test login",
                "  ↳ error: 1 failed",
                "  [Edit] src/auth.ts",
            ]
        );
        // Found under another project folder too (the session moved, or Claude renamed it).
        let other = Path::new("/elsewhere");
        let ctx2 = McpContext {
            cwd: other.to_path_buf(),
            ..ctx.clone()
        };
        assert!(Claude.saved_conversation("abc-123", &ctx2).is_some());
        assert!(Claude.saved_conversation("nope", &ctx).is_none());
        assert!(Claude.saved_conversation("../x", &ctx).is_none());
    }

    #[test]
    fn prompt_submit_carries_the_prompt() {
        let e =
            ev(r#"{"hook_event_name":"UserPromptSubmit","session_id":"s","prompt":"fix the bug"}"#);
        assert_eq!(e.prompt.as_deref(), Some("fix the bug"));
        assert_eq!(e.status, Some(Status::Running));
        assert_eq!(ev(r#"{"hook_event_name":"Stop"}"#).prompt, None);
    }

    #[test]
    fn parses_hook_events() {
        let e = ev(r#"{"session_id":"abc","hook_event_name":"SessionStart","source":"startup"}"#);
        assert_eq!(e.status, Some(Status::Idle));
        assert_eq!(e.native_id.as_deref(), Some("abc"));
        assert_eq!(
            ev(r#"{"hook_event_name":"UserPromptSubmit","prompt":"hi"}"#).status,
            Some(Status::Running)
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"Stop"}"#).status,
            Some(Status::Done)
        );
        let e = ev(r#"{"hook_event_name":"PostToolUse","tool_name":"Bash"}"#);
        assert_eq!(
            (e.status, e.only_from),
            (Some(Status::Running), Some(Status::Waiting))
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"Notification","message":"Claude needs your permission to use Bash","notification_type":"permission_prompt"}"#).status,
            Some(Status::Waiting)
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"Notification","message":"Claude needs your permission to use Bash"}"#).status,
            Some(Status::Waiting)
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"Notification","message":"Claude is waiting for your input","notification_type":"idle_prompt"}"#).status,
            None
        );
        assert_eq!(
            ev(
                r#"{"hook_event_name":"Notification","message":"Claude is waiting for your input"}"#
            )
            .status,
            None
        );
        assert!(Claude.parse_hook(b"not json").is_err());
    }

    #[test]
    fn install_preserves_user_settings_and_remove_restores_them() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("proj");
        std::fs::create_dir_all(cwd.join(".claude")).unwrap();
        let original = r#"{
  "permissions": { "allow": ["Bash(ls)"] },
  "hooks": {
    "Stop": [ { "hooks": [ { "type": "command", "command": "say done" } ] } ]
  },
  "model": "opus"
}
"#;
        let path = settings_path(&cwd);
        std::fs::write(&path, original).unwrap();
        let t = target(dir.path());

        let guard = Claude.install_hooks(&cwd, &t).unwrap().unwrap();
        // Installing twice doesn't duplicate.
        Claude.install_hooks(&cwd, &t).unwrap().unwrap().disarm();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["permissions"]["allow"][0], "Bash(ls)");
        assert_eq!(v["model"], "opus");
        let stop = v["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2, "{stop:?}");
        assert_eq!(stop[0]["hooks"][0]["command"], "say done");
        assert_eq!(stop[1]["hooks"][0]["command"], t.command);
        assert_eq!(v["hooks"]["PostToolUse"][0]["matcher"], "*");
        for (event, _) in EVENTS {
            assert_eq!(
                v["hooks"][*event].as_array().unwrap().len(),
                if *event == "Stop" { 2 } else { 1 }
            );
        }
        // Key order is kept.
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["permissions", "hooks", "model"]);
        // The original was backed up.
        let backups: Vec<_> = std::fs::read_dir(&t.backup_dir).unwrap().collect();
        assert_eq!(backups.len(), 1);

        // Claude itself edits the file while the session runs.
        let mut v = v;
        v["permissions"]["allow"]
            .as_array_mut()
            .unwrap()
            .push("Bash(git status)".into());
        std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();

        drop(guard);
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let mut expected: Value = serde_json::from_str(original).unwrap();
        expected["permissions"]["allow"]
            .as_array_mut()
            .unwrap()
            .push("Bash(git status)".into());
        assert_eq!(after, expected);
    }

    #[test]
    fn untouched_settings_come_back_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("proj");
        std::fs::create_dir_all(cwd.join(".claude")).unwrap();
        let original = r#"{"permissions":{"allow":["Bash(ls)"]}}"#;
        std::fs::write(settings_path(&cwd), original).unwrap();
        let t = target(dir.path());
        let first = Claude.install_hooks(&cwd, &t).unwrap().unwrap();
        // A second session in the same folder re-installs; the backup must stay pristine.
        Claude.install_hooks(&cwd, &t).unwrap().unwrap().disarm();
        drop(first);
        assert_eq!(
            std::fs::read_to_string(settings_path(&cwd)).unwrap(),
            original
        );
    }

    #[test]
    fn creates_and_then_deletes_settings_when_none_existed() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let t = target(dir.path());
        let guard = Claude.install_hooks(&cwd, &t).unwrap().unwrap();
        assert!(settings_path(&cwd).exists());
        drop(guard);
        assert!(!settings_path(&cwd).exists());
        assert!(!cwd.join(".claude").exists());
    }

    #[test]
    fn stale_hooks_from_another_binary_path_are_replaced_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_path_buf();
        let old = HookTarget {
            command: "'/old/place/harness' hook-event".into(),
            backup_dir: dir.path().join("b"),
        };
        Claude.install_hooks(&cwd, &old).unwrap().unwrap().disarm();
        let t = target(dir.path());
        Claude.install_hooks(&cwd, &t).unwrap().unwrap().disarm();
        let text = std::fs::read_to_string(settings_path(&cwd)).unwrap();
        assert!(!text.contains("/old/place"), "{text}");
        Claude.remove_hooks(&cwd, &t).unwrap();
        assert!(!settings_path(&cwd).exists());
    }

    #[test]
    fn leaves_invalid_settings_alone() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_path_buf();
        std::fs::create_dir_all(cwd.join(".claude")).unwrap();
        std::fs::write(settings_path(&cwd), "{ oops").unwrap();
        assert!(Claude.install_hooks(&cwd, &target(dir.path())).is_err());
        assert_eq!(
            std::fs::read_to_string(settings_path(&cwd)).unwrap(),
            "{ oops"
        );
    }
}
