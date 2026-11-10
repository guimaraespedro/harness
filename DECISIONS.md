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
- **`HARNESS_CLAUDE_BIN`** overrides the `claude` program. Tests use it to run the fake agent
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
