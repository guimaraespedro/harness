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

### M5 — one screen
Talk to agents without leaving the dashboard. The session list stays visible while I type
into an agent, so I can keep an eye on the others and rename / kill / switch at any moment.

```
┌ harness ─ [hevy] [side-proj] [+] ─────────────────────────────────────┐
│ SESSIONS                     │ fix-login (claude · opus)   ✎ TYPING   │
│ ● fix-login     claude  2m   │ ╭───────────────────────────────────╮  │
│ ◐ refactor-api  codex   12m  │ │ > add a test for the expired-token│  │
│ ○ docs-pass     gemini  1h   │ │   case_                           │  │
│ ! migrate-db    claude  ⚠    │ ╰───────────────────────────────────╯  │
├──────────────────────────────┴────────────────────────────────────────┤
│ MCP  ✓ github (42)  ✓ trello (18)  ⚠ exa (needs auth)  ✗ local-db     │
├───────────────────────────────────────────────────────────────────────┤
│ typing into fix-login · Ctrl-] back to list · Ctrl-] f full screen    │
└───────────────────────────────────────────────────────────────────────┘
```

- The right pane becomes **interactive**: `Enter` (or `i`) on a session focuses the pane and
  every key goes to the agent, exactly as when attached. The agent's real screen is shown
  live in the pane (colours, cursor, its own UI), not a copy of the text.
- The pane is clearly marked when it has focus (highlighted border + "TYPING" label + footer
  hint), so I always know whether keys go to the agent or to harness.
- `Ctrl-]` returns focus to the session list; the agent keeps running. All dashboard keys
  (`r` rename, `x` kill, `n` new, `/` filter, ↑/↓, tabs…) work as before from the list.
- Switching sessions: `Ctrl-]`, `↑`/`↓` to pick another one, `Enter` to type into it.
  Arrows on the list only ever move the selection; they never start typing by themselves.
- The agent is sized to the pane (not the full terminal) and is resized whenever the pane or
  terminal changes size. When I go back to full-screen attach, it's resized to full size.
- Full-screen attach is still available: `f` on the list (or `Ctrl-]` `f` while typing)
  zooms the session to the whole terminal; `Ctrl-]` from there comes back to the dashboard.
- Choosing the default for `Enter` (pane vs full screen) is a setting in `config.json`;
  default is the pane.
- Status dots, notifications and the MCP bar keep updating while I type. A session I'm
  typing into counts as "attached" (no notification for it, its "done" is marked seen).
- Mouse wheel over the pane scrolls the agent's scrollback; typing jumps back to the bottom.
- **Accept:** with 3 sessions open (Claude + Codex), I give each a prompt, answer a
  permission question, rename one and kill one — all without ever leaving the dashboard
  screen. Claude Code and Codex look and behave correctly in the pane (input box, colours,
  cursor, resizing the terminal window).

### M6 — plain terminals
Open a plain shell next to my agents, for running tests, git, a dev server, without
leaving harness or opening another terminal tab.

```
┌ harness ─ [hevy] [side-proj] [+] ─────────────────────────────────────┐
│ SESSIONS                     │ shell · ~/hevy               ✎ TYPING  │
│ ● fix-login     claude  2m   │ $ npm test                             │
│ ◐ refactor-api  codex   12m  │  PASS  src/auth/login.test.ts          │
│ ─ terminals ─                │  Tests: 42 passed                      │
│ ❯ shell         zsh     5m   │ $ _                                    │
│ ❯ dev-server    zsh     1h   │                                        │
├──────────────────────────────┴────────────────────────────────────────┤
│ ⏎ type  t terminal  n new  f full screen  r rename  x kill  q quit    │
└───────────────────────────────────────────────────────────────────────┘
```

- `t` opens a new terminal in the current project's folder, running my login shell
  (`$SHELL`, falling back to `/bin/zsh`), and focuses it in the right pane straight away.
  The `n` dialog also offers "terminal" as a tool.
- `harness new shell` does the same from the command line (starts it and attaches).
- Terminals are sessions like any other: they survive closing the dashboard, show in the
  pane with full colours/cursor, `f` zooms them full screen, `Ctrl-]` comes back, and
  rename / kill / filter all work. Switching works as for agents: `Ctrl-]` back to the
  list, arrows to select, Enter to type.
- They're listed under their own "terminals" heading below the agents in the same project,
  with a `❯` marker instead of a status dot, and they don't take part in "needs me" sorting.
- Default name is the folder's name (e.g. `shell · hevy`); `r` renames it. No auto-title from
  a prompt.
- No status hooks and **no notifications** for terminals. The only state shown is whether the
  shell is still alive; when the shell exits (e.g. I type `exit`), the session is marked
  ended and can be removed with `x` without a confirm.
- No MCP bar for terminals (they have no MCP servers).
- After a daemon restart, a terminal can't be resumed (a shell has no resume); it comes back
  as a fresh shell in the same folder, with the old scrollback shown above it.
- **Accept:** from the dashboard I press `t`, run `git status` and a long `sleep 30; echo
  done`, switch to an agent and type into it, switch back, and the terminal still has
  my history. I close the dashboard, reopen it, and the terminal is still there. A
  full-screen editor (`vim`) and a colourful command (`ls --color`, `git log`) look correct
  in the pane.

### M7 — later / maybe
- One place to define MCP servers that get synced into every tool.
- MCP gateway: agents connect through harness so I can see each tool call live.
- An "orchestrator" session that can list, read and message other sessions.
- Remote: `harness ssh <host>` to see sessions on another machine.
