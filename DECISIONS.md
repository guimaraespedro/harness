# Decisions

Places where SPEC.md / CLAUDE.md left room, and what was picked.

## M0

- **Protocol shape.** Each socket connection sends one JSON request line and gets one JSON
  response line. `attach` then switches that connection to raw bytes both ways. Window
  resizes during attach go on a separate short connection (`resize` request), so the raw
  stream never needs framing.
- **Detach key.** `Ctrl-]` (byte `0x1d`). Agents (Claude Code included) switch on the kitty
  keyboard protocol and xterm modifyOtherKeys, and then terminals send `Ctrl-]` as an escape
  sequence instead. Every variant of those encodings is parsed (alternate-key fields, press/repeat
  events, caps/num lock bits, non-US layouts via the base-layout key); key releases are ignored.
- **Keyboard modes across detach/reattach.** On detach the client pops the kitty keyboard
  stack and turns modifyOtherKeys and focus reporting off, so the shell gets a normal
  terminal back. The daemon tracks those modes from the agent's output (vt100 doesn't) and
  re-sends them on reattach.
- **What reattach shows.** The daemon keeps a vt100 screen per session (10,000 lines of
  scrollback). On attach it resizes the session to the client's window, prints the scrollback
  as plain lines (so it lands in your terminal's own scrollback; scroll up as usual), then the
  current screen, cursor and input modes. Full-screen apps (alternate screen) get just their
  screen redrawn.
- **Window size with several clients.** The most recent attach/resize wins.
- **Agent environment.** `harness new` sends the client's environment to the daemon and the
  agent runs with it (plus `TERM=xterm-256color` if unset and `HARNESS_SESSION_ID`). That way
  PATH, nvm, direnv etc. match the terminal you started it from, not the one that happened to
  start the daemon.
- **Session ids.** 6 hex characters. `harness attach` accepts the full id, a unique prefix,
  or the session name. Default name = folder name.
- **Exited sessions** stay in `harness ls` (as `exited (code)` / `killed`) until the daemon
  stops; attaching shows their final screen. Persistence across daemon restarts comes with
  the database in M1/M4.
- **Custom tools in `~/.harness/config.json` already exist in a minimal form**
  (`command`, `args`, `resume_args`) because tests need to register the fake agent as a
  custom adapter. M2 will flesh this out.
- **Raw scrollback on disk.** Last 1 MiB of raw output per session, flushed to
  `~/.harness/scrollback/<id>.log` every 5 s and when the agent exits.
- **`harness` with no arguments** prints a short usage note until the dashboard lands in M1.
- **`harness daemon --stop`** stops the daemon and ends every session it owns (no resume
  until M4). Mainly for tests and troubleshooting.
- **Long harness folder paths.** Unix socket paths max out at ~104 bytes on macOS; harness
  refuses up front with a clear message if `HARNESS_HOME` is too long.
- **Fake agent hooks** (emitting the same hook calls as a real CLI) are deferred to M1, where
  status hooks are introduced.
- `crates/harness-mcp` exists as an empty placeholder for M3.

## M1

### Status

- **Hooks used (Claude Code).** `SessionStart` → idle (and captures Claude's `session_id` for
  resume), `UserPromptSubmit` → running, `Stop` → done, `Notification` → waiting. One extra
  beyond CLAUDE.md's list: `PostToolUse` → running, applied only when the session is
  waiting. Without it, a session would show "waiting" until Claude's turn ended even after
  you approved the permission prompt.
- **Claude's idle reminder is not "waiting".** Claude also sends a `Notification` ("Claude
  is waiting for your input", `notification_type: idle_prompt`) after sitting at the prompt
  for a minute. That one is ignored; only permission prompts / questions count.
- **Interrupts.** Pressing Esc in Claude fires no hook, so a session would stay "running"
  forever. A hook-driven session that is "running" but has printed nothing for 30 s is
  shown as idle (Claude's spinner redraws constantly while it works).
- **Tools without hooks** (custom tools today): running if they printed something in the
  last 3 s, otherwise idle. They never show done/waiting.
- **Done vs. idle.** "Done, unread" becomes "idle (seen)" when you attach. A turn that
  finishes while you're attached goes straight to idle. Looking at the preview doesn't
  count as seen.
- **Sort order.** Waiting first, then done, then the rest; within each, most recent status
  change first. Ended/stopped sessions last.

### Hooks and the user's files

- **Where.** `<session folder>/.claude/settings.local.json` (Claude's per-user, local
  settings file). Every other key is kept, in its original order. Before the first edit,
  the user's version is copied to `~/.harness/backups/`. When the last harness session in
  that folder ends, our entries are removed; if nothing else changed meanwhile the original
  file is restored byte for byte, otherwise just our entries are taken out (so permissions
  Claude added during the session are kept). If we created the file (and `.claude/`), both
  are deleted. A settings file that isn't valid JSON is left alone and that session falls
  back to activity-based status.
- **One hook entry per folder, not per session.** Several sessions can run in one folder and
  share that file, so the hook command doesn't contain a session id
  (`'<path to harness>' hook-event`); `harness hook-event` reads `HARNESS_SESSION_ID` and
  `HARNESS_HOOK_TOKEN` from the environment harness gives each agent. (`--session` still
  works as an override.) A plain `claude` started outside harness in that folder runs the
  hook too, which then does nothing. Installs are reference-counted per (tool, folder).
- **Crash safety.** Folders with installed hooks are recorded in SQLite; a daemon that
  starts up removes hooks a crashed predecessor left behind.
- **git.** If we create `settings.local.json` and git doesn't already ignore it (Claude
  normally adds it to your global gitignore), `**/.claude/settings.local.json` is added to
  the repo's `.git/info/exclude` (local, never committed). It's left there afterwards.
- **Hook security.** Each daemon start generates a random token, passed to agents in their
  environment; hook events without it are rejected. `harness hook-event` always exits 0 and
  prints nothing (Claude adds `UserPromptSubmit` hook output to the conversation).
- **`HARNESS_CLAUDE_BIN`** overrides the `claude` program (generalized to every built-in in M2). Tests use it to run the fake agent
  through the real Claude adapter; it also helps if `claude` isn't on the daemon's PATH.
- Agents also get `HARNESS_HOME`, so their hooks reach the right daemon.

### Storage

- **SQLite** at `~/.harness/harness.db` (sessions + hook installs), schema version in
  `PRAGMA user_version`.
- **After a daemon restart** (stop, crash, reboot), sessions that were still running come
  back as **stopped**: listed in `harness ls` and the dashboard, with their last screen
  (rebuilt from the saved raw output) viewable by attaching. Resuming them is M4. Sessions
  that had already exited before the restart are kept in the database but not shown.
  Until M4 adds kill/resume there is no way to clear stopped sessions from the list.
- `harness ls` now starts the daemon if needed, so saved sessions show up.

### Dashboard

- **Project tabs** (`←`/`→`/Tab): a project is the git repository containing the session's
  folder, or the folder itself. Tabs are ordered by their oldest session; the tab for the
  folder you started `harness` in is selected first. A tab shows `!` when a session in it
  is waiting, so you notice it even on another tab. (Tabs were only listed for M4, but the
  M1 layout has them and they're needed to see sessions across folders.)
- **Only keys that work are shown** (⏎ attach, ↑↓/jk select, ←→ project, q quit). The
  `n/w/m/r/x//` keys come with M3/M4. The MCP bar says server status arrives in M3.
- **Preview** shows the bottom of the session's screen (up to the cursor or last text),
  clipped on the right, in colour. The session isn't resized for the preview. It refreshes
  10×/s; each refresh is two short socket requests.
- **Attaching from the dashboard** works exactly like `harness attach`: the agent is drawn on
  the terminal's main screen (so your terminal's scrollback works), the dashboard lives on
  the alternate screen. `Ctrl-]` returns to the dashboard instead of the shell.
- **Enter on an ended/stopped session** shows a short note (its last screen is already in
  the preview) instead of attaching to something that would end immediately.
- `harness` with no arguments opens the dashboard (replaces M0's usage note). The fake agent
  now fires Claude-style hooks from `.claude/settings.local.json` (M0 deferred this).

## M2

Versions checked (Nov 2026): Codex CLI 0.154.0 (installed here; docs, `--help` and source),
Gemini CLI 0.68.0 (docs + source), OpenCode 1.19.5 (docs + source). Gemini and OpenCode
aren't installed on this machine, so they're verified only through the fake agent.

### The adapter interface

- **Three status sources**, picked per CLI: hooks installed per folder (Claude), hooks
  wired up at launch through flags / environment / generated files (Codex, Gemini,
  OpenCode), or output activity (custom tools). Launch-time hooks touch none of the user's
  files; generated files live in `~/.harness/run/<session id>/` (private), deleted when the
  session ends and on daemon start.
- **Hooks must prove they work.** A hook-driven session uses output activity until its first
  hook event arrives. So a CLI that silently skips our hooks (Gemini in a folder it doesn't
  trust, Codex if the user declines to trust them) still gets a sensible status instead of
  sitting at "idle" forever.
- **`HARNESS_<TOOL>_BIN`** (`HARNESS_CLAUDE_BIN`, `HARNESS_CODEX_BIN`, `HARNESS_GEMINI_BIN`,
  `HARNESS_OPENCODE_BIN`) overrides each built-in's program. Tests point them all at the
  fake agent, which fires each CLI's hooks through that CLI's own channel.
- **`harness new <tool> --model M --prompt P`.** Each adapter translates these to its CLI's
  flags. Added now because the flags were part of this milestone's research and the M4
  new-session dialog needs them; it's a thin pass-through.
- **`harness hook-event --session S --token T`** also takes the ids as arguments, for CLIs
  that may scrub `*TOKEN*` variables from a hook's environment (Gemini). The token is
  per-boot and the socket is user-only, so it showing in `ps` while a hook runs is fine.
- **Resume** commands are implemented per adapter but not used until M4.

### Codex

- **Hooks, not `notify`.** Codex 0.154 has Claude-style hooks (stable, on by default). Hooks
  give running / waiting / done; `notify` only reports "turn complete", and a `-c notify=`
  override would replace the user's own `notify` command. Hooks from `-c` are added to the
  user's own hooks rather than replacing them.
- **Passed with `-c hooks={…}` at launch**, never written to `~/.codex/config.toml` or
  `.codex/`. Events: `SessionStart` → idle (+ session UUID for `codex resume <uuid>`),
  `UserPromptSubmit` → running, `PermissionRequest` → waiting, `PostToolUse` → running
  (only after waiting), `Stop` → done, `Interrupt` → idle.
- **Hook trust.** Codex only runs hooks the user trusted, and otherwise shows a blocking
  "Hooks need review" dialog at startup. harness passes the trust hash of exactly its own
  hooks in the same `-c` override (`hooks.state."/<session-flags>/config.toml:<event>:0:0"
  .trusted_hash`). The hash format was read from Codex's source and **confirmed on the
  real codex 0.154.0**: with the hashes it starts with no dialog, without them the dialog
  appears; `SessionStart` and `UserPromptSubmit` were seen arriving (using a throwaway
  `CODEX_HOME` with a dummy key, so no model calls were made and the real `~/.codex` wasn't touched).
  `--dangerously-bypass-hook-trust` was rejected: it would also run a trusted repo's
  hooks without review.
- **Uncertain:** the hash is Codex-internal and could change in a future version. Then the
  dialog appears once per change; picking "Continue without trusting" falls back to
  activity-based status. `Stop` / `PermissionRequest` / `Interrupt` payloads come from the
  docs and source, not a live run (that needs a paid model turn). Codex fires `SessionStart`
  on the first prompt, not at startup, so a fresh Codex session's id appears after the
  first message.
- `codex resume` filters by folder, so resume runs in the session's original folder.

### Gemini CLI

- **Hooks via `GEMINI_CLI_SYSTEM_DEFAULTS_PATH`.** Gemini has no local/gitignored settings
  file, and `.gemini/settings.json` is often committed, so harness doesn't edit it. Instead
  it points the system-defaults layer (lowest precedence, normally absent) at a generated
  file: a copy of the user's own system defaults if any (also when they set that variable
  themselves), plus our hooks. `GEMINI_CLI_SYSTEM_SETTINGS_PATH` (admin-enforced settings)
  is never touched. If the existing defaults file isn't plain JSON (comments), harness
  doesn't touch it and that session uses activity-based status.
- Events: `SessionStart` → idle (+ session id for `gemini --resume <id>`), `BeforeAgent` →
  running, `Notification` with `ToolPermission` → waiting, `AfterTool` → running (only
  after waiting), `AfterAgent` → done. Timeouts are in milliseconds (10 s).
- **Uncertain:** hooks from different settings layers are concatenated since about v0.68
  ("merged hook definitions across configurations"); on older versions our layer might
  replace a user's hooks for the same events (only for that session). In folders Gemini
  doesn't trust it skips all hooks; harness doesn't pass `--skip-trust`, because that would
  also load the project's settings, `.env` and MCP servers. That the hook `session_id` is
  the id `--resume` takes is a strong inference from the docs, not stated outright.

### OpenCode

- **A generated plugin, added through `OPENCODE_CONFIG_CONTENT`.** OpenCode has no command
  hooks, only JS plugins. harness writes a small plugin to the session's run folder and adds
  it via `OPENCODE_CONFIG_CONTENT` (merged on top of the user's config; plugin lists from all
  layers add up). If the user already sets that variable, our plugin is added to their
  value. `OPENCODE_CONFIG_DIR` was rejected: OpenCode writes a `.gitignore` and runs
  `bun install` in that folder.
- The plugin forwards `session.status` (busy/retry → running, idle → done),
  `permission.asked` / `question.asked` → waiting, `permission.replied` /
  `question.replied` / `question.rejected` → running (only after waiting). It runs
  `harness hook-event` one event at a time (so they arrive in order) without blocking
  OpenCode. Sub-agent sessions (with a `parentID`) are ignored so a sub-agent finishing
  doesn't mark the session done.
- Resume: `opencode --session <ses_…>`. Model: `--model provider/model`. First prompt:
  `--prompt` (auto-submitted).
- **Uncertain:** the live docs at opencode.ai describe a newer CLI than the 1.19.5 release
  (e.g. different plugin path rules); this follows 1.19.5's source. The sub-agent detection
  relies on `session.created/updated` carrying `info.parentID`. Tests run the real
  generated plugin in `node` (OpenCode itself uses Bun); they skip that part if `node`
  isn't installed.

### Custom tools

- `~/.harness/config.json` → `tools.<name>`: `command` (required), `args`, `resume_args`
  (`{id}`), and new `model_args` (`{model}`) / `prompt_args` (`{prompt}`). Unknown keys are
  rejected so typos don't silently do nothing. Asking a custom tool for a model / prompt
  without the matching `*_args` is an error. A custom tool with a built-in's name replaces
  the built-in.
- Custom tools have no hooks: running while output arrived in the last 3 s, else idle.

## M3

### Where MCP config is read (read-only)

Each adapter's `mcp_sources` lists every file its CLI reads for a session in a folder, in
increasing precedence. Nothing outside the adapters knows these paths.

- **Claude Code** (checked with `claude mcp list`, 2.1.322, using a throwaway
  `CLAUDE_CONFIG_DIR`): user scope `~/.claude.json` → `mcpServers`; project scope `.mcp.json`
  in the session's folder **and every folder above it** (confirmed: Claude reads them all);
  local scope `~/.claude.json` → `projects["<git root>"].mcpServers` (confirmed: keyed by the
  git root, not the subfolder). `$CLAUDE_CONFIG_DIR` moves `.claude.json`. `${VAR}` and
  `${VAR:-default}` are expanded. Servers in that project's `disabledMcpjsonServers` are left
  out (Claude hides them); `disabledMcpServers` shows them as off.
  **Plugins:** servers that come with Claude Code plugins are listed as
  `plugin:<plugin>:<server>` (Claude's own naming) with scope `plugin`. A plugin counts if
  `enabledPlugins` says so (user `~/.claude/settings.json`, then the folder's
  `.claude/settings.json` and `.claude/settings.local.json`; later wins) and
  `~/.claude/plugins/installed_plugins.json` has an install for it (one for this project if
  present, else the user-wide one). Servers come from the plugin's `.mcp.json` (either
  `{"mcpServers": {…}}` or the servers directly; both formats ship in the official
  marketplace) and from `mcpServers` in its `.claude-plugin/plugin.json` (inline, a path or
  a list of paths). `${CLAUDE_PLUGIN_ROOT}` is replaced by the install folder. Confirmed
  with `claude mcp list` on a throwaway `CLAUDE_CONFIG_DIR`: the Figma plugin shows up as
  `plugin:figma:figma`, and `enabledPlugins: false` in a project's settings hides it. (Claude
  ignores plugins its marketplace doesn't list; harness doesn't check that.)
- **Codex** (checked with `codex mcp list`, 0.167.1, throwaway `CODEX_HOME`):
  `$CODEX_HOME/config.toml` (default `~/.codex`), plus `.codex/config.toml` in every folder
  from the git root down to the session's folder, **only if the project is trusted**
  (`projects."<path>".trust_level = "trusted"`), as Codex does. `bearer_token_env_var`,
  `http_headers` and `env_http_headers` become request headers; `enabled = false` = off.
- **Gemini CLI** (from its docs; not installed here): `~/.gemini/settings.json` and
  `<folder>/.gemini/settings.json`, comments allowed. `httpUrl` = Streamable HTTP, `url` =
  SSE (unless `type: "http"`). `$VAR`/`${VAR}` expanded. `mcp.excluded` / `mcp.allowed` turn
  servers off.
- **OpenCode** (from 1.19.5's config loader; not installed here):
  `~/.config/opencode/{config.json,opencode.json,opencode.jsonc}` (or `$XDG_CONFIG_HOME`),
  `$OPENCODE_CONFIG`, then `opencode.json(c)` and `.opencode/opencode.json(c)` from the git
  root down to the folder. `{env:VAR}` expanded. An entry that is only `{"enabled": false}`
  switches off a server defined in an earlier file.
- **Custom tools** have no MCP config.
- **Not read (on purpose, for now):** Claude's enterprise `managed-mcp.json`, the
  connectors attached to your claude.ai account (Claude fetches those from the account, they
  aren't in any file), Claude Desktop, Gemini extensions and system settings,
  `OPENCODE_CONFIG_CONTENT`, OpenCode `{file:…}` substitution, Codex `http_headers_helper`.
  Claude project servers waiting for approval are listed like approved ones (approval lives
  in several settings files; only explicit rejections are honoured).
- **Which folders:** user config, plus project config for every session's folder and the
  folder the dashboard / `harness mcp` was started in.

### The list

- **Merging.** Servers defined *identically* (same name, command/URL, args, env, headers) in
  several places are one row, with every origin listed ("claude user +1"). Same name but a
  different definition = separate rows. Rows are sorted by name.
- **"Used by"** = sessions whose tool, in their folder, ends up with that exact definition
  (after precedence; switched-off servers don't count). Shown in the detail view (the table
  keeps the spec's columns) and drives the MCP bar.
- **MCP bar:** the selected session's servers (off ones hidden), cut to fit with `+N more`.
  No session selected → all servers.
- **Keys on the MCP screen:** `↑↓`/`jk` select, `Enter` details (`↑↓` scroll there), `R`
  re-check all, `Esc`/`q`/`m` back. `q` goes back rather than quitting, since the screen
  is a sub-view.
- **`harness mcp [--refresh] [--json] [--tools]`** prints the same as text (CLAUDE.md lists an
  `mcp` subcommand). It waits up to 2 minutes for checks that are still running.

### Health checks

- **What a check is:** rmcp 3.9 client → `initialize` → `tools/list` (all pages) → hang up.
  Servers that don't advertise tools count as ok with 0 tools. Timeout 30 s for local servers
  (first `npx`/`uvx` run downloads the package), 15 s for remote ones. At most 6 at once.
- **When:** daemon start, every 10 minutes, `R` / `--refresh`, and right away for a server
  seen for the first time. Results live in the daemon's memory (not the database).
- **Local servers** run with harness's own environment (the one the daemon was started
  with) plus the config's `env`, in the project folder for project/local-scope servers and
  the home folder for user-scope ones. Each runs in its own process group, which is ended
  (SIGTERM, then SIGKILL after 2 s) when the check finishes, times out, or the daemon stops,
  so `npx`'s `node` child doesn't linger. Up to 16 KB of stderr is kept for the error
  message. **Uncertain:** Codex starts local servers with a reduced environment; harness
  doesn't imitate that, so a server relying on a variable Codex wouldn't pass could show ✓
  here and fail in Codex.
- **Needs auth** = a remote server answers 401/403 (with or without a `WWW-Authenticate`
  challenge). harness never logs in and doesn't read tokens the tools saved (Claude and
  Codex keep OAuth logins in the keychain), so OAuth servers show ⚠ even if they work inside
  the tool. **Known gap:** a *local* server that needs a login (e.g. `npx mcp-remote <url>`,
  a local proxy for an OAuth server) can't be told apart from a broken one, and
  `mcp-remote` may open a browser window asking you to log in when harness starts it for a
  check.
- **SSE:** rmcp 3.9 dropped its legacy SSE client, so harness has a small one (GET the
  stream, wait for `endpoint`, POST requests there). OpenCode's `remote` servers are checked
  as Streamable HTTP only (OpenCode itself falls back to SSE).
- **TLS** uses the system's (macOS keychain) trust store via native-tls, so corporate CAs
  work and no extra crypto library is built.
- Tests run every check against `fakemcp` (stdio, Streamable HTTP, SSE, 401s, crashes,
  hangs, paging), never a real server.
