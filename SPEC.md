# harness — product spec

A terminal app that is mission control for my AI coding agents. One screen shows every
agent session I have open, across projects and AI tools, and every MCP server those tools
are connected to. Sessions keep running when I close the app.

(“harness” is a working name; rename freely.)

## Goals

1. **Never lose a session.** Agents keep running when the UI is closed, the terminal is
   closed, or the laptop sleeps. If the background process restarts, sessions come back via
   each tool's own resume feature.
2. **AI-agnostic.** Works with Claude Code, Codex, Gemini CLI and OpenCode, and adding
   another CLI tool is one small file.
3. **See my MCPs.** One screen lists every MCP server configured in any of those tools, with
   whether it is working, how many tools it exposes, and which sessions have it.
4. **Know at a glance who needs me.** Each session shows running / done (unread) / idle /
   waiting for me.

## Non-goals (for now)

- Building my own agent or calling model APIs directly. We wrap the existing CLIs.
- A web or desktop UI. Terminal only.
- Multi-user, cloud, accounts.

## How it works (user's view)

- `harness` opens the dashboard. If the background daemon isn't running, it starts it.
- The daemon owns all agent processes. Closing the dashboard does not stop agents.
- `Enter` on a session **attaches**: the whole terminal becomes that agent, exactly as if I
  ran it directly. `Ctrl-]` **detaches** back to the dashboard; the agent keeps running.

### Dashboard layout

```
┌ harness ─ [hevy] [side-proj] [+] ─────────────────────────────────────┐
│ SESSIONS                     │ PREVIEW: fix-login (claude · opus)     │
│ ● fix-login     claude  2m   │ > Reading src/auth/login.ts…           │
│ ◐ refactor-api  codex   12m  │ > Editing 3 files                      │
│ ○ docs-pass     gemini  1h   │ …                                      │
│ ! migrate-db    claude  ⚠    │                                        │
├──────────────────────────────┴────────────────────────────────────────┤
│ MCP  ✓ github (42)  ✓ trello (18)  ⚠ exa (needs auth)  ✗ local-db     │
├───────────────────────────────────────────────────────────────────────┤
│ ⏎ attach  n new  w worktree  m mcp  r rename  x kill  / filter  q quit│
└───────────────────────────────────────────────────────────────────────┘
● running  ◐ done, unread  ○ idle (seen)  ! waiting for me
```

- Tabs across the top = projects (a project is a folder / git repo).
- Left: sessions in the current project, sorted by "needs me" first, then most recent.
- Right: live preview of the selected session's screen (read-only, updates ~10×/sec).
- MCP bar: summary of MCP servers relevant to the selected session.

### Keybindings

| Key | Action |
|---|---|
| ↑/↓ or j/k | select session |
| ←/→ or Tab | switch project tab |
| Enter | attach to session (full screen); `Ctrl-]` detaches |
| n | new session: pick tool (claude/codex/…), model (optional), first prompt (optional) |
| w | new session in a fresh git worktree (so parallel agents don't collide) |
| m | MCP screen |
| r | rename session |
| x | kill session (confirm) |
| / | filter sessions |
| ? | help |
| q | quit dashboard (agents keep running) |

### MCP screen (`m`)

A table of every MCP server found in any tool's config:

| Column | Meaning |
|---|---|
| Name | server name |
| Status | ✓ ok / ⚠ needs auth / ✗ failing / … checking |
| Tools | number of tools it exposes |
| Type | stdio / http / sse |
| Target | command or URL |
| From | which tool + which config file + scope (user / project) |
| Latency | time to respond to a health check |

- Enter on a server shows its tool list (name + description) and the full error if failing.
- `R` re-runs health checks. Checks also run on startup and every 10 minutes.
- Servers that need OAuth/login show **needs auth** — harness never tries to log in for me.
- Read-only in v1: harness never edits MCP config.

### Notifications

When a session moves to “waiting for me” or “done”, ring the terminal bell and send an OS
notification (macOS / Linux), unless I'm attached to that session.

## Where things are stored

`~/.harness/` — database, socket, logs, saved scrollback, `config.json` (user settings,
custom tools).

## Milestones

Each milestone ends with something I can actually use. Don't start the next until the
acceptance checks pass.

### M0 — sessions that survive
- Daemon runs in the background and owns agent processes.
- `harness new claude` starts Claude Code in the current folder and attaches.
- `Ctrl-]` detaches. `harness attach <id>` reattaches and shows the previous screen + scrollback.
- `harness ls` lists sessions.
- **Accept:** start a session, detach, close the terminal window, open a new one, reattach —
  the session is intact and still running.

### M1 — the dashboard
- `harness` opens the dashboard: session list, live preview, attach/detach from it.
- Status dots driven by Claude Code hooks (running / done / waiting for me).
- Sessions saved in a database; dashboard survives restarts.
- **Accept:** run 3 Claude sessions; from the dashboard I can tell which is waiting on me
  without attaching.

### M2 — AI-agnostic
- Tool adapters for Codex, Gemini CLI and OpenCode in addition to Claude.
- Custom tools definable in `~/.harness/config.json` (command, args, resume args).
- **Accept:** one Claude and one Codex session side by side with correct status.

### M3 — MCP view
- MCP screen + MCP bar as described above.
- **Accept:** the MCP screen lists every server I've configured across tools, with correct
  status and tool counts; a deliberately broken server shows ✗ with its error.

### M4 — daily driver
- `n` new-session dialog, `w` worktree sessions, rename, kill, filter, project tabs.
- Auto-title sessions from their first prompt.
- If the daemon restarts (e.g. reboot), sessions reappear and can be resumed with each
  tool's own resume command.
- Notifications.
- **Accept:** I use it for a full workday instead of plain terminal tabs.

### M5 — later / maybe
- One place to define MCP servers that get synced into every tool.
- MCP gateway: agents connect through harness so I can see each tool call live.
- An "orchestrator" session that can list, read and message other sessions.
- Remote: `harness ssh <host>` to see sessions on another machine.
