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

## M4

### Starting sessions (`n`, `w`)

- **The dialog** has Tool (`←`/`→`, or a tool's first letter), Model, Prompt and Folder;
  `↑`/`↓`/Tab move between fields, Enter starts from any field, Esc cancels. Folder defaults
  to the selected project tab (or where the dashboard was opened) and can be edited — that's
  how you start a session in a new project, instead of the `[+]` tab in the SPEC mock-up.
- **With a first prompt** the dashboard stays put with the new session selected (it's busy;
  it turns `◐` when done). **Without one** you're attached right away, like `harness new`.
- **`w`** is the same dialog plus Branch (empty = `harness/<session id>`); Folder becomes the
  repository. `harness new <tool> --worktree [BRANCH]` does the same from the shell.

### Worktrees

- **Where:** `~/.harness/worktrees/<repo>-<4 hex>/<branch>` (the hex tells same-named repos
  apart). Keeps your project folders clean and puts every harness worktree in one place.
- **Branch:** a new branch from the repository's current `HEAD`. If the branch already
  exists it's checked out instead (git refuses if it's checked out elsewhere). A session
  started in a subfolder starts in the same subfolder of the worktree. Creating a worktree
  from inside another worktree branches off the main repository.
- **Tabs:** a worktree's sessions are listed under its main repository's tab (harness reads
  the worktree's `.git` file), so parallel agents on one repo stay together.
- **Removing:** `x` on a worktree session asks `y` (keep the worktree and branch) or `d`
  (delete the worktree). Deleting uses `git worktree remove` without `--force`: if the
  worktree has uncommitted or untracked files it's kept and you're told where it is. The
  **branch is never deleted** (it may hold the agent's commits); delete it yourself with
  `git branch -D`. Nothing else ever deletes a worktree.
- Tools that trust folders one by one (Claude, Codex, Gemini) ask about each new worktree.

### Rename, kill, filter, help

- **`r` / `harness rename`**: empty names are refused. A renamed session is never
  auto-titled afterwards.
- **`x` / `harness kill`** stops the agent and **removes the session from the list** (and
  its saved output). On a stopped or ended session it just removes it. There's no "kill but
  keep listed" state: to pause an agent, exit it in the tool and resume it later (Enter).
  Removed sessions stay in the database marked `removed`, so a late save from the dying
  process can't bring them back.
- **`/` filter** works within the current project tab: case-insensitive match on name, tool
  or worktree branch, or an id prefix. It filters as you type; Enter keeps the filter and
  returns to the list (keys work on the filtered list); Esc clears it.
- **`?`** shows every key. It's advertised at the right of the legend line because the key
  bar is full at 80 columns.

### Auto-titles

- **Where the title comes from:** the dialog's / `--prompt` first prompt (immediately);
  otherwise the first prompt the tool reports through its hooks (Claude and Codex
  `UserPromptSubmit`, Gemini `BeforeAgent`); for tools whose hooks don't carry the prompt
  (OpenCode, custom tools, or a hook-capable tool whose hooks didn't install), the first
  line typed into the session while attached. Typed-line capture is best effort: typing,
  backspace, Ctrl-U/Ctrl-W and pastes work; arrow keys and other escape sequences are
  dropped. (OpenCode's plugin API may expose prompt text, but that wasn't verifiable against
  1.19.5, so it isn't used.)
- **What makes a title:** the first non-empty line, whitespace collapsed, cut at a word to
  at most 40 characters (`…`). Slash commands (`/model`) and lines with fewer than two
  letters/digits (answers like `y` or `1`) are skipped, so the next real prompt titles it.
- **Only placeholders are replaced** (sessions started without `--name`), and only once.
  The placeholder is the folder name (the branch, for worktrees).

### Resume after a daemon restart

- **Enter on a session that isn't running** (dashboard), or `harness attach` on it, resumes
  it: the tool's own resume command (`claude --resume <id>`, `codex resume <id>`, `gemini
  --resume <id>`, `opencode --session <id>`, a custom tool's `resume_args`) with the stored
  conversation id, model and extra arguments, in the same folder, with the environment of
  the terminal you're resuming from. It keeps its id, name and place in the list. This
  covers sessions **stopped** by a daemon restart and sessions that **exited** (e.g. `/exit`).
- If there's no conversation id (Codex before its first prompt, custom tools, which have no
  hooks) or the tool can't resume, the same tool is started fresh in the same folder.
- **Not automatic.** The spec says sessions "reappear and can be resumed"; restarting every
  agent at boot could spend money and pop up trust prompts nobody's looking at.
- After resuming, the screen is whatever the tool draws (the old screen isn't carried over).
- The database moved to schema 2 (model, args, title flag, worktree); older databases are
  migrated on start.

### Notifications

- **The daemon decides** (it sees the hook events): when a session becomes *waiting* or
  *done* and **no client is attached to it**, it shows an OS notification ("harness ·
  <project>" / "<name> (<tool>) is waiting for you" or "is done") via notify-rust.
- **Bell:** the dashboard rings when it sees a session go waiting/done; a client attached to
  a *different* session gets a `BEL` slipped into its stream, only between escape sequences
  (a `BEL` inside an OSC title sequence would end it early). After you come back from an
  attach, the dashboard doesn't ring again for what happened meanwhile.
- Only hook-driven sessions notify: activity-based ones (custom tools) never report
  waiting/done.
- **macOS:** the notification is shown as coming from the terminal the daemon was started
  from (iTerm2, Terminal, WezTerm, Ghostty or VS Code, from `TERM_PROGRAM`), so it gets
  that app's icon and notification settings; otherwise notify-rust's default. **Uncertain:**
  notify-rust uses macOS's older `NSUserNotificationCenter` API; it builds and runs here,
  but whether a banner appears depends on the app's notification permission — not
  something tests can see.
- **Settings** in `~/.harness/config.json`: `"notifications": {"bell": true, "os": true}`.
- **Tests** set `HARNESS_NOTIFY_LOG=<file>`: notifications are appended there instead of
  shown, so test runs never touch the notification center.

### Also fixed

- An MCP server that crashes immediately sometimes showed a raw "Broken pipe" error instead
  of "the server exited or closed its output before answering" (it depended on whether it
  died before or after harness sent `initialize`). Both now get the friendly message; this
  was the intermittently failing `crashing_server_shows_its_stderr` test.

## M5

### The pane

- **One live stream per typing session.** Focusing the pane is an attach (same request as
  full screen, sized to the pane), so everything about attach holds: it counts as attached
  (no notifications for it, `done` becomes seen), a stopped session is resumed, and
  `Ctrl-]` is detected in every keyboard encoding (same code as full-screen detach). When
  the list has the keys there's no stream; the preview polls the daemon as before.
- **The dashboard reads the terminal's bytes itself** instead of using crossterm's event
  reader, so that while the pane has focus keys reach the agent untouched (kitty / xterm
  encodings, pastes, Alt keys), and keys typed right behind the one that focuses or
  unfocuses the pane (e.g. `Ctrl-]` `↓` arriving together) are handled by the right side.
  For the list it parses legacy, kitty and modifyOtherKeys encodings, so keys still work if
  they arrive in the agent's encoding just after `Ctrl-]`.
- **Rendering:** a vt100 emulator in the dashboard, fed by the stream (10,000 lines of
  scrollback), drawn cell by cell into the pane (colours, bold/dim/italic/underline/
  inverse, wide characters). The real cursor is placed where the agent's is (hidden if the
  agent hides it, or while scrolled up). Redraws are capped at ~80/s while the agent prints.
- **Terminal questions.** Agents ask the terminal things at startup (Claude Code: device
  attributes, version, kitty keyboard support; Codex: also cursor position and colours).
  The pane answers what's about the pane itself (cursor position, size) and passes the rest
  (device attributes, XTVERSION, kitty flags, mode reports, colour queries) to the real
  terminal; its answer reaches the agent as typed input. Clipboard writes (OSC 52) and the
  agent's own bell are passed on too; window titles and iTerm2 status sequences are not
  (the dashboard owns the window). A session started while nobody is attached still gets
  no answers, as before (agents cope: they time out and use defaults).
- **Input modes are mirrored** onto the real terminal while you type: kitty keyboard flags,
  modifyOtherKeys, bracketed paste, application cursor / keypad keys, focus events, mouse
  mode and cursor shape, updated whenever the agent changes them, and reset to the
  dashboard's own when you leave the pane (and on every exit path).
- **Focus events:** if the agent asked for them, it's told it has focus when you start
  typing into it and that it lost focus when you leave the pane (as if you'd switched
  windows). The real window's focus changes are forwarded while you type.
- **Highlight:** heavy cyan border around the pane, `✎ TYPING` in its header, and the
  footer hint. All three, so it's obvious even without colours.

### Sizes

- **Pane size** = the pane minus a one-column margin and the header row. While typing,
  every change (window resize) resizes the session at once.
- **The selected session is sized to the pane** when you select it (or the window
  changes), so the preview shows it properly — once per change, so two dashboards in
  different-sized windows don't fight over it. Not if a client is attached to it elsewhere
  (it would shrink under them), and not when `"enter": "full-screen"` is set.
- **New sessions from the dashboard** start at pane size (full window size with
  `"enter": "full-screen"`). `harness new` from the shell still uses the window size.
- Full-screen attach resizes to the full window as before; afterwards it's sized back to the
  pane.

### Keys

- **Arrows never start typing.** The first version had `Ctrl-]` then `↑`/`↓` (within
  1.5 s) jump straight into typing in the next session. In use, arrows pressed to browse
  right after leaving the pane focused sessions by surprise, so it was removed (owner's
  call): on the list, arrows only move the selection, and Enter / `i` start typing.
- **`Ctrl-]` `f`** (`f` as the first key after `Ctrl-]`, no time limit) zooms the session
  you were typing into and `Ctrl-]` from full screen comes back to typing; `f` at any other
  time comes back to the list.
- **`f`** = full screen from the list; `Ctrl-]` `f` from typing. Coming back with `Ctrl-]`
  returns to where you were (typing, or the list).
- **`i`** always types into the pane; **Enter** follows `"enter"` in `config.json`
  (`"pane"`, the default, or `"full-screen"`).
- Key bar: `⏎ type` (`⏎ attach` with `"enter": "full-screen"`, `⏎ resume` for a stopped
  session) and the new `f full`; at 80 columns `q quit` drops off when the label is longer
  (it's in `?`).

### Mouse

- **The dashboard turns mouse reporting on** (clicks + wheel, SGR), needed for the wheel.
  Side effect: selecting text with the mouse needs Option (iTerm2) / Shift (most others).
- **Wheel over the pane:** while typing, if the agent turned the mouse on (Codex does), the
  event goes to the agent in its own encoding, translated to pane coordinates; otherwise it
  scrolls the pane's scrollback (3 lines a notch) and typing jumps back to the bottom. On
  the list, the wheel over the pane scrolls the preview (the daemon renders the scrolled
  view). Clicks outside the pane do nothing while typing; clicks do nothing on the list.

### Bells

- The pane's stream is opened "quiet": the daemon doesn't slip in bells for other sessions
  (the dashboard rings its own for those), so you don't get two. The dashboard never rings
  for the session you're typing into.

### Tests

- The fake agent learned `keys` (prints the raw bytes it receives), `size`, `kitty N`,
  `mok N`, `plain`, `mouse`, `colors` and `cpr`, so tests check exact byte forwarding,
  sizes, keyboard modes, rendering and the cursor-position answer end to end.

## M6

### Which shell

- **`$SHELL` of the terminal that asked for it** (the environment `harness` / the dashboard
  was started from), else the daemon's own `$SHELL`, else `/bin/zsh`. An empty `$SHELL`
  counts as unset. `HARNESS_SHELL_BIN` overrides it (tests use it to run a clean `/bin/sh`).
- **Run as a login shell (`-l`)**, like a new tab in iTerm2 or Terminal.app, so your
  `.zprofile` / `.zshrc`, `PATH` and prompt are what you're used to. It starts in the
  project's folder (the selected tab, or the folder `harness new shell` was run in).
- The tool's id is `shell` (`harness new shell`); in the `n` dialog it's called
  "terminal" and listed after the agents, with no model or first-prompt rows (they're
  shown as `—` so the dialog doesn't change size). Asking for a model or prompt on the
  command line is an error.

### What a terminal is (and isn't)

- **A session like any other** (same daemon, PTY, scrollback, attach, pane, `f`, rename,
  kill, filter), marked as kind `terminal` (stored in the database; older sessions are all
  agents). `harness ls` and `ls --json` show it, with `alive` as its status.
- **No status hooks, no "needs me", no bells, no notifications.** Nothing is installed in
  the folder, hook events for a terminal are ignored, and the only state is alive or
  ended. Terminals get no `HARNESS_SESSION_ID` / hook token in their environment, so an
  agent you start by hand inside one can't report its status as the terminal's.
- **No MCP servers:** left out of the MCP report; the MCP bar says "a terminal has no MCP
  servers".
- **Name:** the folder's name, and it stays that way (no auto-title from the first line
  typed). Two terminals in the same folder get the same name; `r` renames.

### The list

- **Under their own "─ terminals ─" heading** below the agents of the same project, with a
  `❯` marker instead of a status dot (bold while the shell runs, grey once it has ended),
  **oldest first** so they don't jump around. The tool column shows the shell's name
  (`zsh`), the age column how long it's been open. Arrows step over the heading.
- The filter also matches the shell's name or the word "terminal".
- The preview header shows the shell and folder (`zsh · ~/hevy · …`).

### Keys

- **`t`** opens a terminal in the selected project and focuses it in the pane straight
  away (whatever `"enter"` says), at the pane's size. If it can't start, the reason shows
  on the key bar.
- **`x` on an ended terminal removes it without asking** (nothing to lose); on a live one it
  asks first, as for agents.
- **Enter on an ended terminal** (key bar: `⏎ new shell`) starts a new shell in it.

### When the shell ends or the daemon restarts

- **`exit`** (or the shell dying) marks the session ended (`exited (N)`); the dashboard
  says "<name>: the shell exited (x removes it)". Ended terminals, like ended agents, are
  not listed again after a daemon restart.
- **A shell can't be resumed**, so a terminal that was open when the daemon stopped comes
  back **on its own** when the daemon starts again (agents wait for you, since resuming one
  costs money): a fresh shell in the same folder, with the daemon's environment.
- **Old output stays above the new shell.** The new shell's screen starts with the old
  scrollback and screen as plain coloured lines, then a dim `── new shell ──` line. Anything
  full-screen that was open (vim) is shown as if it had quit, and no input modes, cursor
  style or half-written escape sequence carry over into the new shell. The same happens when
  an ended terminal is started again (Enter / `harness attach`).

### Tests

- End-to-end tests run `/bin/sh` (via `HARNESS_SHELL_BIN`) with `ENV` pointing at a file
  that sets a `$ ` prompt, so they don't depend on anyone's shell setup. They type commands
  whose output differs from what's typed (`echo hi-$((6*7))` → `hi-42`). zsh and vim were
  checked by hand (not in the test suite: that would depend on the machine's `.zshrc`).

## M7

### Shape
- **The app is just another client.** `crates/harness-app` (Tauri 2) talks to the daemon over
  the same socket as the dashboard, through the new `crates/harness-client` (moved out of the
  binary). It never owns a session: quitting or crashing only closes its connections.
- **Shared list rules.** Project grouping, "needs me" order, terminals last and the filter
  moved from the dashboard into `harness_core::listing`, so both UIs agree.
- **Logic in Rust, page thin.** Rust builds the whole list model (groups, rows, glyphs, the
  header, the MCP bar, selection, ⌘1–9 / ⌘↑↓ order) and pushes it as one `model` event when
  it changes; `ui/app.js` only draws it and forwards clicks and keys. No framework, no npm.
- **Security.** No network listener and no plugin that opens one (only the dialog plugin,
  for the folder picker, used from Rust). The page's capabilities are `core:default` plus
  window dragging; a strict CSP; links open only if http(s) and ⌘-clicked.

### The terminal view
- **xterm.js 6.1.0-beta.338**, vendored with the fit, unicode11, web-links and webgl
  addons (license in `ui/vendor`). 6.0 (the latest stable) has no kitty keyboard protocol;
  6.1 does (`vtExtensions.kittyKeyboard`), and Claude Code and Codex switch it on when the
  terminal answers its query. Checked: Claude Code sets flags 5 in the app, and keys arrive
  as `ESC[13;2u` (Shift-Enter), `ESC[99;5u` (Ctrl-C), `ESC[27u` (Esc), `ESC[9;2u`
  (Shift-Tab). xterm.js has no modifyOtherKeys; agents fall back to kitty or legacy keys.
- **One attach at a time:** the selected session. Switching detaches and attaches the next
  one; the daemon's replay (scrollback as plain lines, then the screen and modes) fills
  xterm's own scrollback, so the trackpad scrolls through history right away. Output goes
  to the page as raw bytes on a Tauri channel; keys come back as raw bytes in order (queued
  in the page, one `input` call at a time, tagged with the session so keys in flight while
  switching are dropped, not misdelivered). The attach is "quiet": no bells slipped in.
- **Size:** the session gets the view's size when attached and on every resize (debounced),
  and again when the window gets focus — "the most recent one to open it or resize wins",
  and coming back to the app counts.
- **A session that isn't running** shows its saved screen and a Resume / Restart button,
  rather than being restarted just by clicking it.
- **⌘ belongs to the app** (menus, copy, paste); everything else goes to xterm. Option is
  not Meta (so Option-key characters type normally on non-US layouts); Option-drag selects
  text when the agent uses the mouse.
- **⌘M is the MCP page** (as in the spec), so Minimize moves to the Window menu without a
  shortcut. ⌘0 returns to the sessions.
- WebKit doesn't draw a window that's covered or on a sleeping screen; xterm catches up
  when it's visible again (same as any web terminal). Scroll position isn't lost: the app
  only lets go of the session when the window is closed (hidden), not when it's covered.

### Environment and the daemon
- **Login-shell environment.** An app from the Dock gets launchd's bare environment, and
  `open` passes on the caller's (e.g. another agent's session markers). So at startup the
  app asks the user's login shell (`$SHELL -l -i`, started from a clean environment with
  just HOME/USER/SHELL/TMPDIR/SSH_AUTH_SOCK, 8 s limit) for its environment, like a new
  terminal tab, and starts agents with that. Terminal-specific variables are dropped; TERM
  is `xterm-256color`, COLORTERM `truecolor`, and LANG defaults to the Mac's region in UTF-8.
  `HARNESS_*` settings from the app's own environment are kept.
- **Which `harness` runs the daemon:** the copy inside the app bundle
  (`harness.app/Contents/MacOS/harness`, always the app's version), else `harness` on the
  login shell's PATH, else `~/.cargo/bin/harness` (`HARNESS_BIN` overrides). When the app
  starts the daemon, it gives it the login-shell environment (so stdio MCP servers like
  `npx` are found). Hooks point at whichever binary runs the daemon, as before.
- **Building the app:** `scripts/build-app.sh` builds release binaries and assembles the
  bundle itself (Info.plist, icon, ad-hoc signature) instead of using the Tauri CLI, so
  nothing else needs installing; `--install` copies it to /Applications (or
  ~/Applications). Bundle id `dev.harness.app`. The icon is drawn by
  `scripts/make-icon.py`.
- **`harness app`** opens the installed app with `open` (looking in /Applications,
  ~/Applications and the build folder; `HARNESS_APP` overrides) and passes `HARNESS_*`
  variables (e.g. `HARNESS_HOME`) to it.

### Notifications and the Dock
- **The app shows them, not the daemon.** New protocol request `Watch { notifications }`:
  the connection stays open and receives `NeedsYou { session, status }` events whenever a
  session starts waiting or finishes (even while someone is attached). While an app watch
  with `notifications: true` is open, the daemon shows no OS notifications of its own (no
  doubles); when the app quits, the daemon takes over again. Bells are unchanged.
- **When:** not for terminals, not for the session shown in the app while the app's window
  is focused, not for a session someone else is attached to (e.g. typing into it in the
  dashboard), and not if `notifications.os` is off. A session that finishes while shown in
  a background app window notifies, even though it's then marked seen.
- Shown through UserNotifications (`UNUserNotificationCenter`) with the session id in the
  notification's identifier; clicking one brings the window forward on that session. Only
  in the app bundle (a bare binary would crash asking for Notification Center).
- **Dock badge** = agents waiting for you, set on the Dock tile (none at 0).
- **Closing the window** hides it; the app stays in the Dock (notifications keep coming)
  and lets go of the session so it counts as unwatched. The Dock icon brings it back. ⌘Q
  quits.

### Other choices
- The list is polled every 300 ms (sessions changed elsewhere appear within a second) and
  the MCP report every 2 s; the MCP page covers the folders of all sessions (the app has no
  "current folder" like the dashboard's start folder).
- When the selected session disappears, the first one in the list is selected.
- Default folder for ⌘N / ⌘T: the selected session's project (else the home folder).

### Testing
- `crates/harness-app/tests/daemon.rs` drives the real daemon with the fake agent: starting
  it, replayed scrollback after a switch, keys and kitty modes, sizes, the list model,
  notifications through the app vs. the daemon, app + dashboard on one session, and ended
  sessions.
- The built app was checked with screenshots taken through a test-only driver (cargo
  feature `automation`: runs JS files in the page and saves snapshots of it), because this
  environment has no screen-recording or accessibility permission. Not in normal builds.
- Also fixed a flaky M5 test (`keys_reach_the_agent_byte_for_byte`): it typed the next key
  before the fake agent had read a lone Esc, because `key: \x1b` also matched earlier lines.

## M8

### Killing several at once
- **No new daemon request.** Clients kill one session after another (`Client::kill_many`)
  and collect what failed; every other session still goes. `harness kill` takes several
  ids and exits non-zero if any failed, printing which.
- **Who is proposed by Clean up** (`listing::cleanup_candidate`, shared by the app and the
  dashboard): sessions that aren't running (ended, stopped by a daemon restart, exited
  terminals) and agents that are idle with nothing unread. A stopped session can still be
  resumed, but it isn't in use; unticking keeps it. Live terminals are never proposed.
- **Confirm rule** (`listing::kill_needs_confirm`): as before, only exited terminals go
  without asking; a selection made only of those is removed at once.
- **Worktrees in a bulk kill**: one "also delete their worktree folders" choice, ticked,
  for the whole selection. A worktree with uncommitted changes is kept; the daemon now says
  so plainly ("it has uncommitted changes") instead of passing on git's message, which
  suggested `--force`.

### The app
- **Multi-selection lives in Rust** (`ListState.marked`): ⌘-click toggles (the selected
  session joins the first time, as in Finder), Shift-click selects the range from the
  selected session in list order, ⌘A selects the shown sessions of the selected session's
  project. A plain click (or any other way of selecting one session) clears it. Sessions
  that disappear drop out of it.
- **⌘A is the app's own menu item** instead of the stock "Select All", so the page decides
  what it means: text in a text box, the terminal's text when the terminal has focus, or
  every session when the list has focus (after a ⌘-/Shift-click).
- Killing a session that's part of a multi-selection (⌫, right-click, File → Kill, the
  bar's button) kills the whole selection; one that isn't, just itself (old dialog).
- When some of a bulk kill fails, the confirm stays open listing what went wrong, with a
  Close button.

### The dashboard
- `Space` marks, `x` kills the marked ones, `Esc` clears marks (before clearing a filter).
  **Switching project tab clears the marks**, so `x` only ever kills sessions on screen.
  With marks, the key bar shows "N marked · x kill them · space · esc".
- `C` (capital, so it can't be hit by accident) opens Clean up for the current project.
- The kill-several dialog lists every session with a tick box (`space` unticks, `w`
  toggles worktrees, Enter/`y` kills, Esc/`n` cancels); it scrolls when the list is longer
  than the screen.

### Name and project in the new-session dialog
- **Name**: optional; sent as the session name (the daemon already keeps a given name and
  turns off auto-titling for it). Shown for terminals too.
- **Project**: every project with sessions open, whatever the filter, plus "Other folder".
  It follows the Folder field: a folder equal to a project's root selects it, anything else
  shows "Other folder". In the dashboard ←/→ (or a letter) picks a project; there's no
  "other folder" to pick, it's what you get by typing a folder.
- The dashboard dialog's title no longer names the project ("New session", "New session in
  a git worktree"), since the Project row says it.


## M9

(The list below was replaced by the board: see "M9 rework" after it.)

### Storage and protocol
- To-dos live in a `todos` table in `~/.harness/harness.db` (schema version 4), keyed by
  the **project root** (`listing::project_root`: the git repository, a worktree counting
  as its main repository). Nothing is written into the repo.
- Two requests: `Todos` (every project's to-dos) and `Todo { op }` with `add`, `edit`,
  `done`, `move`, `delete`, `clear_done`. "Live like sessions" means the same way sessions
  reach clients: the app polls both every 300 ms, the dashboard every 100 ms. No push
  channel was added.
- `New` takes an optional `todo` id: the daemon checks the to-do still exists and isn't
  done, names the session after it if no name was given, and links them once the session
  has started. **Killing a session** unlinks the to-dos it was on, unless they're ticked.

### States (`harness_core::todo::todo_state`, shared by everything)
- *done* = ticked, whatever its session does. *open* = no linked session (never started,
  or its session was killed / is gone).
- *in progress* = its session is running and working or waiting for the user, **or has
  just started** and not finished anything yet.
- *to review* = its session finished a turn (unread, or already seen: a session the app is
  showing goes straight from running to idle), or isn't running any more (exited, or
  stopped by a daemon restart).
- To tell "idle because it finished" from "idle because it hasn't begun", sessions now
  report `finished_turn`: a hook said the turn ended; for tools without hooks, it printed
  something and went quiet; a resumed conversation counts as finished. A hooked session
  "running" but silent for 30 s (interrupted) counts as finished too.
- **Start is offered only for open to-dos.** On a started one, the dashboard's Enter jumps
  to its session instead.

### Order and numbers
- Open to-dos keep the order you give them (new ones at the end); done ones are listed
  after, most recently ticked first, and can't be moved. Unticking puts one back in its
  old place.
- `harness todo ls` numbers the open to-dos 1, 2, 3… in that order; `harness todo done`
  takes those numbers (several at once are all looked up before any is ticked, so they
  don't shift under you). `--json` gives states as `open`, `in_progress`, `to_review`,
  `done`.

### The app
- Every project in the sidebar has a **TO DO** heading (even with no to-dos, so there's
  always a way to add the first one) listing the open to-dos with their state and linked
  session; the arrow folds them. A project with to-dos but no sessions is listed too, after
  the others (same in the dashboard's tabs).
- The list opens on the right like the MCP page. After **▶ Start** you stay on the list,
  to watch the to-do go in progress → to review; the new session is selected meanwhile.
- **Done** is folded by default; **Clear** has no confirm (like delete: they're done).
- The sidebar filter also filters to-dos by text.

### The dashboard
- `T` opens a full-screen to-do view (like `m`), rather than squeezing it into the
  session column. Keys as in the spec (`a`, `e`, `K`/`J`, `x`, `Space`, `Enter`), plus `w`
  to start in a worktree (like `w` for sessions), `C` to clear the done ones (like Clean
  up), `←/→` for other projects, `Esc`/`q`/`T` back.
- Ticking moves the selection to the next open to-do, so you can tick several in a row.
- The session list's header shows `T to do (N)` when the project has open to-dos; the key
  bar lists `T to do` after `m mcp` (it's dropped first when the window is narrow).

### Testing
- The fake agent now takes Claude Code's positional first prompt (`-p "work 3"` reaches
  it as its first message), so a to-do started from the dashboard really runs.
- `scripts/appcheck.sh` wraps the app's automation hook (sandboxed daemon in
  `target/appcheck`, fake agents, JS in the page, PNG screenshots). It writes each file
  under a temporary name and renames it: the app used to pick up half-written scripts.
  See VALIDATION.md.


## M9 rework: the board

The owner tried the per-project list and asked for "something like a Trello list in another
tab", with cards that can start an agent but can also just be notes to self, tagged with a
project ("just a tag is ok").

### Shape
- **One board, four fixed columns**: To do, In progress, To review, Done. Not lists the
  user creates and names (Trello-style custom lists): the agent moves cards between
  In progress and To review, which needs columns with a known meaning. Custom columns can
  come later if wanted.
- **The project is an optional tag**: a folder path (shown by its name, with a colour picked
  from the path so it's the same everywhere). Any folder can be chosen; it doesn't have to
  have sessions. No tag = a card for yourself.
- Cards have a **title** (one line) and **notes** (several lines). Starting an agent sends
  `title`, a blank line, then the notes, as the first prompt. In the dashboard the notes
  field is one line; line breaks show as `↵` and you can type `↵` for one.
- Code and protocol keep the old names (`Todo`, `TodoOp`, `Request::Todos`,
  `harness todo`): only what people see says "card" and "board".

### How cards move
- A card started on an agent goes to In progress. The daemon checks linked cards every
  250 ms and moves one **only when what its agent does changes** (working ↔ finished),
  remembering the last step on the card (`agent`). So a card you drag elsewhere stays there
  until the agent's next step, and Done cards never move by themselves.
- "Working" and "finished" use the M9 rules (`session_step`, formerly `todo_state`):
  working = running or waiting for you, or just started; finished = finished its turn,
  exited, or stopped by a daemon restart.
- Killing the agent of a card that isn't done sends it back to the **end of To do**, unlinked.
- Moving a card into Done records when (`done_at`); Space / `harness todo done` puts it at
  the **top** of Done, a drag puts it where it's dropped. Not done again → end of To do.
- **Clear** (Done column) deletes the done cards currently shown (so with a project filter,
  only that project's). No confirm, like before.

### Storage
- Schema version 5 rebuilds the `todos` table: `project` may be empty, new `notes`, `col`
  (`todo`/`doing`/`review`/`done`) and `agent`; `done` is gone (it's `col = 'done'`).
  Old to-dos are kept: ticked ones go to Done, started ones to In progress, the rest to
  To do. Positions are per column, across the whole board.
- Moves carry `before` (a card id, or none for the end) rather than an index, so moving
  works the same when only one project's cards are shown.

### The app
- **Sessions | Board** tabs at the top of the sidebar (and of the board). The board covers
  the whole window, sidebar included, to give the columns room; ⌘B toggles it (View menu).
- The per-project TO DO section in the sidebar is gone; projects that only have cards aren't
  listed in the sidebar, but are offered in the new-session dialog and the card's Project
  list.
- Clicking a card opens it (title, notes, project, Delete, ▶ Start agent); ▶ Start also
  shows on a card when the pointer is over it. The tab's number is the cards not done, in
  yellow when some are in To review.
- The board filter (All / a project / No project) lives in the Rust side's state, like the
  sidebar filter.

### The dashboard
- `T` shows the four columns side by side, each card as its title plus a line with its
  project and agent (the agent's status is the card's mark: ● working, ! needs you, ◐ / ○
  finished). Keys: arrows / `hjkl` select, `H`/`L` (or Shift-←/→) move to another column,
  `K`/`J` (or Shift-↑/↓) reorder, `p`/`P` cycle the project filter, the rest as before.
- `a` adds in the selected column, tagged with the filtered project.
- The project tabs no longer include projects that only have cards.

### Command line
- `harness todo add` tags the card with the current folder's project unless `--personal`;
  `--notes`, `--column` too. Cards are referred to by their **number** (`#12`, the card's
  id, stable), not by position: `done <n>…`, `move <n> <column>`. `ls` shows the whole
  board by column (`--here`: this project's cards only; at most 5 done cards are listed).

## M10 replanned: catch up instead of the inbox
- The owner dropped the inbox (one-line summary under each session, quick-reply buttons):
  not worth it for now. M10 is now an on-demand **Summarize** of the open sessions, plus the
  resizable left pane.
- Summaries are written by the owner's own agent CLI run headless (Claude Code `claude -p`
  by default), which fits "we wrap the existing CLIs"; harness still never calls a model API.
  Only on a button press, because it costs tokens; cached until the session prints more.

## M10: catch up

### What writes the summaries
- The summarizing CLI is a setting: `"summarize": {"tool": "claude", "model": null}` in
  `~/.harness/config.json` (Claude Code, its default model). A tool's adapter says how to
  run it headless (`Adapter::headless`); only Claude Code has one for now. Picking a tool
  without one gives "`<tool>` can't write summaries" on each session, not a crash.
- Claude Code, checked against 2.1.332: `claude -p "<instructions>" --output-format text
  --no-session-persistence --strict-mcp-config --disable-slash-commands [--model M]
  --tools ""`, with the session's history on stdin. No tools (it only reads what it's
  given), no MCP servers, nothing saved (so summaries never show up in `claude --resume`).
  `--tools` takes several values, so it goes last. `--bare` would be cheaper but needs an
  API key (no OAuth login), so it isn't used.
- It runs in a scratch folder (`~/.harness/run/summaries`), not the project, so no
  project's `CLAUDE.md`, settings or harness hooks apply; `HARNESS_SESSION_ID` is removed
  so the user's own hooks can't report it as a session. Environment: the client's (the
  app sends the login shell's, the dashboard its own), so `claude` is found on the same
  PATH as when starting sessions.
- At most 4 summaries are written at once; one that takes longer than 3 minutes is
  stopped and shows why.

### What it's written from
- Claude Code saves each conversation as JSON lines at
  `~/.claude/projects/<folder>/<session id>.jsonl` (`$CLAUDE_CONFIG_DIR` instead of
  `~/.claude`), `<folder>` being the session's folder with every non-letter/digit turned
  into `-`. harness reads it (the session id comes from the hooks), keeps the prompts,
  replies, tool calls (command / file only) and short tool results, drops Claude's own
  bookkeeping (meta and side-chain messages, slash-command echoes, reminders, thinking),
  and looks in every project folder if the expected one doesn't have it.
- Other tools (and Claude sessions without a saved conversation yet) use the end of the
  scrollback as plain text. Either way: the first entry (what it was asked) plus as much of
  the latest as fits in 12,000 characters, then the screen as it is now, and the status in
  words ("waiting for the user to answer").
- The CLI is asked for four labelled lines (`Asked`, `Did`, `Now`, `Needs you`; for a
  terminal `Ran`, `Result`, `Now`, `Needs you`). The UIs lay those out; anything else it
  says is shown as is. "Needs you: no / nothing / none" isn't an alert.
- Only a running session can need you: a summary written while it asked stays readable
  after it stopped or exited, without the red alert.

### When a summary is reused
- "Until the session prints something new": the daemon counts each session's output
  bytes; a summary is current while the count hasn't moved, so pressing again right away
  is instant. When it has moved, the input is built again and fingerprinted (history +
  screen, not the status, so "stopped" after a daemon restart doesn't count as new); the
  CLI only runs if the fingerprint changed (a redraw after a resize costs nothing).
- Summaries are saved in the database with their fingerprint, so they survive a daemon
  restart. A summary being redone keeps showing the previous one (dimmed, "updating…").
- The UIs don't summarize anything by themselves: only on Summarize / `S` / `s` and
  "Summarize again". While a panel is open they poll the daemon for progress (no new
  writes).

### The app
- **Summarize** sits next to the filter box: every session shown in the selected session's
  project (the filter applies). **Summarize** in the session header: just that session.
  Also View → Summarize Project (⇧⌘S) / Summarize Session (⌥⌘S).
- The project panel covers the terminal area; one session's summary is a box over the top
  of the terminal, which stays visible below. Neither resizes the session. Esc (when the
  panel has the focus) or Close closes it; clicking a session's name opens that session;
  clicking a session in the list closes the panel too.
- Sessions are listed newest activity first, in the order they had when you pressed (so
  nothing jumps while you read).

### The resizable list
- The narrowest is what the Sessions/Board tabs need at their smallest (the tabs shrink
  from 210 px to fit, on both pages), the widest half the window. The width you drag to is
  saved in `~/.harness/app.json`; a window made smaller squeezes the list to half of it
  and gives it back when it grows again. Double-click the edge: back to 310 px.

### The dashboard
- `S` = every session listed in the current tab (the filter applies), `s` = the selected
  one, on their own screen like the board: `↑↓` select, `Enter` opens the session in the
  pane, `S`/`s` again redoes what changed, `Esc` back.
- The help (`?`) needed a line: the two `Ctrl-]` lines became one.

### Testing
- The fake agent answers `-p` like `claude -p`: it reads stdin and prints the four lines
  from what it finds there (and fails on `summary-fail`), so tests check what reached the
  CLI. As Claude Code with `$CLAUDE_CONFIG_DIR` set, it saves its conversation where Claude
  does, so the conversation path is tested end to end. Tests and `appcheck.sh` set
  `CLAUDE_CONFIG_DIR` to a temporary folder, never the real `~/.claude`.
- The real `claude` was only run with a model name that doesn't exist, to check it accepts
  the flags (it stops before calling the model; no tokens).

## M11 replanned: side by side
- The owner wants several sessions open at once. Chosen over browser-style tabs because the
  list already switches one session at a time; seeing 2–4 together is what's new. M11
  becomes "side by side" (app only); review a worktree moves to M12 and the boss to M13.

## M11: side by side

- **The focused pane is the list's selection.** Picking a session any way (click, ⌘1–⌘9,
  ⌘↑/⌘↓, a new session, a notification, a name in the summary panel) shows it in the
  focused pane, or just focuses its pane if it's already showing. With one pane that is
  exactly the old behaviour. The rules live in `harness-app/src/panes.rs` (unit-tested).
- **Grid:** 2 side by side, 3 in a row, 4 in a 2×2 grid, filled row by row. In the grid the
  dividers form a cross (one column line and one row line shared by both halves). When the
  number of panes changes the sizes go back to equal; dragged sizes are kept otherwise.
  No pane can be dragged below 15% of the width/height.
- **Opening:** right-click → "Open Beside" puts the new pane right after the focused one;
  with 4 open it's greyed out (and a direct call says "close one first"). A multi-selection
  of 2–4 offers "Open N Side by Side" (more than 4: only Kill is offered). Dropping a
  session from the list on a pane opens it after that pane, or replaces that pane when all
  four are in use. "Close Pane" is in the right-click menu of a session that's in a pane.
- **⌘W** closes the focused pane when several are open on the Sessions page; otherwise it
  closes the window as before (it replaced the stock Close Window item).
- **Headers:** each pane has the old header (name, tool, folder, status, Summarize). In
  narrow panes the folder, tool and status word are dropped (they're in tooltips) and
  Summarize becomes a small icon, so the name stays readable. The MCP bar stays under the
  terminal with one pane; side by side it's behind an "MCP" button in each pane's header.
- **Summaries:** "Summarize" in a pane's header shows the box over that pane; the project
  panel covers all the panes.
- **Banner:** the app's own messages (daemon down, errors) are above the panes and now have
  an OK button; a session's "ended / Resume" message is inside its pane.
- **Remembered:** the panes (session ids, focus, sizes) go in `~/.harness/app.json` with
  the list's width. Sessions that no longer exist are skipped when it's read back.
- **Notifications** are skipped for every session showing in a pane while the app is in
  front (not only the focused one).
- The terminal dashboard is unchanged, as planned.

## M12 replanned: PR reviews
- The owner wants one button that has an agent review every open PR assigned to them or
  opened by them. M12 becomes "PR reviews"; review a worktree moves to M13, the boss to M14
  (and gets a tool to read the reviews).
- "Assigned to me" = my review is requested directly, or I'm an assignee. Team review
  requests are left out (in a big org they'd flood the list).
- Reviews only on the button (tokens), redone only when the PR has new commits.
- Nothing is posted to GitHub without a confirm, and never as approve / request changes:
  it's outward-facing and in the owner's name.
- Reviews run in a temporary worktree of a local clone rather than from the diff alone, so
  the agent can read the surrounding code and run tests. A repo with no local folder asks
  for one; harness doesn't clone repos by itself.

## M12: PR reviews

### Finding the PRs
- One `gh api graphql` call (`harness_core::review::search_query`): `viewer.login` plus
  three searches, `is:pr is:open archived:false` with `user-review-requested:@me`,
  `assignee:@me` and `author:@me`, 50 each. `@me` works in GraphQL search (checked with
  gh 2.86). A PR I opened is in *Mine* even if I'm also asked to review it.
- The program is `$HARNESS_GH_BIN` or `gh` (tests use `fakegh`, a second binary in the
  fakeagent crate). It runs with the client's environment (the app sends the login
  shell's), with `GH_PROMPT_DISABLED=1`, and its failures are turned into what to do:
  not installed → `brew install gh`; not logged in → `gh auth login`.
- The list is fetched when a client asks with `refresh` (opening the tab / screen) or when
  it's older than 10 minutes and a client asks at all; the UIs poll while showing it. The
  daemon has no timer of its own: with nothing showing the tab, nobody needs the list.

### Where a review runs
- Each GitHub repo needs a local clone. On every refresh, repos without one are matched
  against the folders harness knows (each session's project, the board's project tags,
  other repos' folders) by their remotes' URLs (https, `git@github.com:`, `ssh://`);
  a match is remembered in the database. Otherwise the PR shows "Choose folder…", and the
  chosen folder must have a remote pointing at that repo (its top folder is remembered).
- The PR is fetched into that clone with `git fetch <remote> refs/pull/<n>/head` (also
  works for PRs from forks) and its base branch the same way, reading `FETCH_HEAD` after
  each; nothing else is written to the clone (no branches, no refs). Fetches into one
  clone happen one at a time.
- The review runs in a detached worktree at `~/.harness/reviews/<owner>-<repo>-<n>`, moved
  to the new head (`checkout --force`) when the PR changes. The diff given to the reviewer
  is from the merge base with the PR's base branch, cut at 120,000 characters (it's told
  so, and can run `git diff` itself).
- When a PR leaves the list, harness asks GitHub whether it's still open (one query with
  an alias per PR). Merged or closed: its review and worktree are removed, unless a
  session is running in that worktree (then on a later refresh). Still open (e.g. after
  I posted my review, GitHub stops listing it as "review requested"): kept.

### The reviewer
- Setting `"review": {"tool": "claude", "model": null, "instructions": null}` in
  `config.json`, like `summarize`. Claude Code, checked against 2.1.340 (flags accepted
  with a model that doesn't exist, so no tokens were spent): `claude -p "<instructions>"
  --output-format text --session-id <uuid> --strict-mcp-config --disable-slash-commands
  [--model M] --permission-mode dontAsk --tools Read,Grep,Glob,Bash --allowedTools Read
  Grep Glob "Bash(git diff:*)" "Bash(git log:*)" … `, the PR on stdin, in the worktree.
  `dontAsk` refuses anything not allowed instead of waiting for an answer nobody gives.
- It doesn't run the tests: they would run code from someone else's PR on this Mac.
  The spec said "e.g. the tests"; changed to read-only git commands.
- The conversation is saved under a UUID harness picks (`--session-id`), so **Discuss**
  starts a normal session with `claude --resume <uuid>` in the same worktree (Claude finds
  conversations by folder). A CLI without resume gets the review as its first prompt.
  The Discuss session has no worktree attached as far as harness is concerned, so killing
  it never offers to delete the review's checkout.
- At most 3 reviews at once, 15 minutes each. The answer format (`Verdict:`, `What it
  does:`, `Findings:` with `- [bug] file:line — …`) is parsed forgivingly
  (`harness_core::review::parse`); anything else it says is shown as is.
- "Review all" reviews every PR with a folder whose latest commit has no review (failed
  ones are retried); the PRs started together make one batch and one notification when
  the last finishes ("5 PRs reviewed — 2 have issues"), shown by the app when it's open,
  else by the daemon. Reviews are saved per PR with the commit they're of, so they
  survive restarts.

### Posting
- `gh pr review <url> --comment --body-file -`: always a comment, never approve / request
  changes. The body is the verdict, what it does, the findings I kept, and a line saying an
  AI agent wrote it. Posting is remembered ("posted 5m ago").

### The two UIs
- The dashboard's post confirm lets you untick findings but not edit the text (no
  multi-line editor in the dashboard); the app's Post… dialog does both.
- The app polls the list every 2 s while the Reviews tab is showing and every 15 s
  otherwise (for the badge); the dashboard only while its `P` screen is open.
- A notification about finished reviews opens the Reviews tab when clicked.

## M13 replanned: real chat
- The owner wants the session view to be an actual chat, inspired by OpenChamber, with a
  per-project dropdown of worktrees and the work done in each. M13 becomes "real chat";
  review a worktree moves to M14 (its Changes view sits next to the chat), the boss to M15.
- How: Claude Code's own structured mode (`claude -p` with stream-json in and out, the
  protocol its SDK and IDE plugins use) rather than reading its terminal screen or its
  transcript files. That gives every message, tool call and permission question as data,
  lets harness answer permission questions, and keeps "status from the tool, not screen
  scraping". The daemon owns the process over pipes, like it owns PTYs today.
- Claude Code only in this milestone: it's what the owner uses daily. Codex (app-server
  protocol) and OpenCode go to Later; the adapter gets an optional chat capability so each is
  one more file. Their sessions, and terminals, keep the terminal view.
- New Claude sessions in the app are chats by default; existing sessions are not converted.
  "Open as terminal" exists because some things (Claude's own full-screen menus, login,
  /config) only work in its terminal UI; switching only when it isn't working, so no step is
  cut in half.
- "Always allow" is for this session only and kept by harness; it never writes to Claude's
  settings files.
- Past chats = sessions that ended or were killed, kept as history in harness's store (today
  they disappear). They're listed under the checkout they ran in; reopening one resumes it
  with the CLI's own resume. Older than 30 days fold under "Older"; nothing is deleted.
- Worktrees are listed from `git worktree list`, so ones made outside harness show too; a
  worktree whose folder is gone isn't listed and its past chats show under the main folder.
- Markdown in the app: rendered in the app's Rust side with `pulldown-cmark` (no npm build,
  logic in Rust where it's tested), raw HTML in the agent's text shown as text and only
  http/https/mailto links kept, since that text is untrusted.
- Not copied from OpenChamber: multi-model runs, scheduled tasks, file browser, git panel,
  mobile/web access (nothing listens on the network). The terminal dashboard gets a plain
  text version of the chat; the worktree list and past chats are app-only for now.

## M13 built: how the chat works
- Claude Code runs as `claude -p --input-format stream-json --output-format stream-json
  --verbose --include-partial-messages --permission-prompt-tool stdio` (plus `--resume`
  and `--model`). Checked against Claude Code 2.1: permission, question and plan requests
  come as `can_use_tool` control requests on stdout and are answered on stdin; Stop is its
  `interrupt` request; model and mode changes are `set_model` / `set_permission_mode`.
- "Always allow" passes Claude's own rule suggestions back with their destination set to
  `session`, so nothing is written to its settings files; when Claude offers none, harness
  remembers the exact tool + input and answers it itself.
- Cost in the header: Claude reports a running total per process, so the chat adds up the
  totals of earlier runs (resumes, restarts) and shows the sum. Context use is the input +
  cache + output tokens of the last answer, out of the window the result reports.
- A message sent while Claude works waits in a queue (shown above the box) and goes in when
  the step ends. Stop interrupts the step and gives queued messages back to the box rather
  than sending them, so stopping really stops.
- The conversation is kept by harness (`~/.harness/chats/<id>.json`), shown again after a
  restart or a resume. Past terminal-view sessions show the tool's own record instead.
- Switching between chat and terminal view kills and resumes the same conversation; it is
  refused while Claude is working. A note in the chat says where the gap is.
- +/− lines are what `git diff` counts against the last commit (main folder) or against
  where the worktree branched off; new untracked files aren't counted (they still mark the
  checkout as changed). ↑ is commits not on any remote (in a worktree with no remote: since
  it branched off). Checked at most every 4 seconds, without taking git's locks.
- The terminal dashboard's own New Session dialog still starts terminal-view sessions (the
  chat-by-default setting is for the app and for Discuss in reviews); a chat started in the
  app shows in the dashboard as text with a message line, and `1`/`2`/`3` answer its
  questions.
- `harness daemon --stop` now waits until the old daemon has exited, so a command right
  after it starts a fresh one instead of racing the old one.
- In the app: only `claude` is offered as a chat; a checkout with past chats from the last
  30 days starts unfolded; a past session that ran in its terminal view offers "Continue in
  terminal" instead of a message box; the header button says "Open as terminal" or "Open as
  chat". Each chat view has its own link to the daemon, so closing one of two views of the
  same chat doesn't stop the other's updates.

## After M13: the owner's sidebar requests
- The app's look follows the owner's reference (a Codex/OpenChamber-style sidebar): black
  main area, dark-grey sidebar, no tabs or bottom bar. The sidebar holds Search, Pages
  (PR reviews, Board, Catch up, MCP servers, New terminal), "Needs you" (only when
  something does) and Projects; a gear opens the one app setting (chat by default), which
  is written to `config.json` keeping its other keys, with a backup first.
- A project's main folder reads "local · <branch>" and worktrees show their branch with a
  worktree icon, so it's clear which is which; the session header says the same.
- Deleting a worktree removes its folder and closes its sessions (kept as past chats); the
  branch and its commits are kept. Uncommitted changes are only thrown away after a
  dialog that says so in red ("Delete and lose changes"). The main folder can't be deleted.
- Bulk: ⌘/⇧-click several sessions or past chats, or right-click a project or checkout
  for "close all / close idle and finished / delete past chats here". One confirm lists
  each one with a checkbox, so some can be unticked; closing keeps them as past chats,
  deleting past chats can't be undone. Chats that never got a message aren't kept as past
  chats (nothing to reopen).
- Terminals belong to no project (the owner's call): in the app they have their own
  "Terminals" section after the projects, start in the home folder (named "Terminal"),
  show no branch or checkout, and are left out of a project's counts, Clean up, "close
  here", ⌘A and Catch up. ⌘1–9 and ⌘↑↓ reach them after the projects. The terminal
  dashboard is unchanged.
- Auto mode in the chat: the mode picker offers Claude Code's `auto` (it runs what its
  classifier and the user's `autoMode` rules allow, and asks about the rest through the
  same permission cards). Checked against Claude Code 2.1: `set_permission_mode` accepts
  `auto`, and Claude reports every mode change as a `system/status` line, which the chat
  follows. The mode last picked in the app is saved as `chat_mode` in `config.json` and new
  chats start in it, since the owner works in auto mode.

