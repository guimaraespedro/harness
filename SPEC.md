# harness — product spec

Mission control for my AI coding agents, as a terminal app and (from M7) a Mac app. One
screen shows every agent session I have open, across projects and AI tools, and every MCP
server those tools are connected to. Sessions keep running when I close the app.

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
- A web or phone UI. The terminal dashboard and the Mac app (M7) are the only UIs, and
  nothing listens on the network.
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

### M7 — Mac app
The same mission control in a real Mac window, so scrolling, selecting and copying text,
clicking and notifications all work the way they do in any Mac app. The terminal dashboard
stays; both show the same live sessions at the same time.

```
┌─ harness ──────────────────────────────────────────────────────────────────┐
│ hevy                    ▾ │ fix-login · claude · opus              ● running │
│  ! migrate-db     claude  │ ┌──────────────────────────────────────────────┐ │
│  ● fix-login      claude  │ │ ⏺ I added a test for the expired-token case… │ │
│  ◐ refactor-api   codex   │ │   (the agent's real screen — scroll with the │ │
│  ○ docs-pass      gemini  │ │    trackpad, select and copy as usual)       │ │
│  TERMINALS                │ │                                              │ │
│  ❯ dev-server     zsh     │ │ > _                                          │ │
│ side-proj               ▸ │ └──────────────────────────────────────────────┘ │
│                           │ MCP  ✓ github (42)  ✓ trello (18)  ⚠ exa         │
│ [+ New session] [+ Term]  │                                                  │
└───────────────────────────┴──────────────────────────────────────────────────┘
```

- **One window, two halves.** Left: every session, grouped by project (collapsible), "needs
  me" first, terminals under their own heading, same status dots as the dashboard. Right:
  the selected session's real screen in a live terminal view (colours, cursor, the agent's
  own UI), with the MCP bar under it.
- **Click a session to switch to it.** Typing goes straight to the session on the right; no
  focus modes and no `Ctrl-]` needed. Agent key combos (Ctrl-C, Esc, Shift-Tab…) reach the
  agent; ⌘ shortcuts belong to the app.
- **Scrolling just works:** the trackpad scrolls the session's history (the same last
  10,000 lines harness keeps today). If the agent uses the mouse itself (e.g. Codex, Claude Code's full-screen
  views), the agent gets it, like in any terminal. Select text to copy; ⌘V pastes.
- **Sizing:** the session is sized to the terminal view and follows the window as I resize
  it. If the same session is also open in the terminal dashboard, the most recent one to
  open it or resize wins (as today).
- **Managing sessions** with buttons and right-click, plus shortcuts: ⌘N new session (tool,
  model, first prompt, folder picker, "in a new worktree" checkbox), ⌘T new terminal in the
  current project, rename (double-click the name), kill (with a confirm, as in the
  dashboard; an ended terminal goes without a confirm), filter box at the top of the list
  (⌘F), ⌘1–⌘9 jump to the nth session, ⌘↑/⌘↓ previous / next session.
- **MCP page** (button or ⌘M): the same table as the dashboard's MCP screen; click a server
  for its tools and full error; a "Re-check" button.
- **Notifications:** native Mac notifications when a session starts waiting for me or
  finishes (not for the session I'm looking at while the app is in front). Clicking one
  opens the app on that session. The Dock icon shows how many sessions are waiting for me.
- **Never lose a session:** the app is just another client. If the daemon isn't running the
  app starts it; quitting the app, or the app crashing, never stops an agent. Sessions
  ended or resumed elsewhere show up in the app within a second.
- **Getting it:** `harness app` opens the app (building/installing it is covered in
  TRY-IT.md). Mac only for now; nothing listens on the network (the app talks to the daemon
  over the same local socket as the dashboard).
- Out of scope for M7: phone/web access, session summaries, quick replies from the list,
  costs, and anything the terminal dashboard can't do yet.
- **Accept:** I use only the app for a workday. With 3 sessions open (Claude + Codex + a
  terminal) I give each a prompt, answer a permission question, scroll back through a long
  Claude answer with the trackpad and copy part of it, rename one and kill one. I quit the
  app and reopen it: everything is still running, and the terminal dashboard shows the same
  sessions with the same status. A notification for a waiting session takes me to it.

### M8 — tidy up
Get rid of many sessions at once instead of one by one, and start new ones where I want them
with the name I want.

- **Name in the new-session dialog** (app and dashboard, for agents and terminals): an
  optional "Name" field. Left empty, naming works as today (folder name, then auto-title
  from the first prompt). A name I type is kept: auto-title never replaces it.
- **Pick the project from a list.** The new-session dialog has a "Project" choice listing
  every project that has sessions open (app: a drop-down; dashboard: a row of names picked
  with ←/→, like the tool), preset to the current project. Choosing one fills in the folder.
  The folder can still be typed / chosen with "Choose…" for a new project; the list then
  shows "Other folder".

- **Select several, kill once.** In the app, ⌘-click / Shift-click selects several sessions
  (⌘A selects every session in the focused project); right-click or ⌫ → "Kill N sessions".
  In the dashboard, `Space` marks / unmarks the selected session (a `✓` in front of it), `x`
  kills every marked one, `Esc` clears the marks. With nothing marked, `x` works as today.
- **One confirm for the lot**, listing the names that will go. Ended sessions and exited
  terminals in the selection need no confirm on their own, as today.
- **Clean up** (app: a button in each project's header; dashboard: `C`): proposes every
  session in the project that has ended, every exited terminal, and every agent that is idle
  and already seen. The confirm lists them with a checkbox each (all ticked); I untick what
  I want to keep. Running sessions and ones waiting for me are never proposed.
- **Worktrees:** when a killed session has a worktree, the confirm has "also delete its
  worktree folder" (ticked). It's only done when the worktree has no uncommitted changes;
  otherwise that session's worktree is kept and the result says which ones and why. The
  branch is always kept, so no commit is ever lost.
- `harness kill` accepts several ids.
- **Accept:** with 6 sessions in a project (2 running, 2 ended, 1 idle, 1 exited terminal),
  Clean up proposes exactly the 4 that aren't running; I untick one and confirm, and the
  other 3 are gone in both the app and the dashboard. I select 2 sessions with ⌘-click and
  kill them with one confirm. A worktree with uncommitted changes survives a bulk kill and
  I'm told why.

### M9 — the board
A Trello-like board in its own tab: cards I can keep for myself or start an agent on.

```
 [Sessions | Board 6]   All · hevy · website · No project
 ┌ To do (3) ──────────┐ ┌ In progress (1) ────┐ ┌ To review (1) ──────┐ ┌ Done (2) ──┐
 │ add expired-token   │ │ fix login redirect  │ │ bump RN to 0.80     │ │ ~~renew~~  │
 │ test   [hevy]       │ │ [hevy] ● fix-login  │ │ [hevy] ◐ bump-rn    │ │            │
 │ call the accountant │ │                     │ │                     │ │            │
 │ + Add a card        │ │ + Add a card        │ │ + Add a card        │ │            │
```

- One board for everything, stored in harness's database (nothing is written into a repo).
  In the app it's a **Board** tab next to Sessions (⌘B); in the dashboard, `T`.
- A **card** has a title, optional notes (several lines) and an optional **project tag**
  (any folder: a project with sessions, or one picked with Choose…). Cards without a tag are
  just for me. The board can be filtered to one project, or to cards without a project.
- Four columns: **To do**, **In progress**, **To review**, **Done**. Add a card in any
  column ("+ Add a card" / `a`), edit it (click / `e`), drag it within or between columns
  (`K`/`J`, `H`/`L`), mark it done (Space), delete it (⌫ / `x`, no confirm). Done cards
  can be cleared.
- **Start:** ▶ on a card (dashboard: `Enter`) opens the usual new-session dialog with the
  card's title and notes as the first prompt, in its project's folder (tool, model, folder,
  "in a new worktree" as usual). The session is named after the card and linked to it; the
  card shows the agent's name and what it's doing, and clicking it jumps to the agent.
- **A card with an agent moves by itself:** to *In progress* when the agent starts working
  (or works again), to *To review* when it finishes. I can still drag it anywhere; it moves
  again only at the agent's next step. Done cards stay done. If the agent is killed before
  the card is done, the card goes back to *To do* (and can be started again).
- `harness todo add "<title>"` (tagged with the current folder's project, `--personal` for
  none), `harness todo ls` and `harness todo done <n>` / `move <n> <column>`, so scripts
  (and M15's boss) can use the board.
- The dashboard and the app show the same board live, like sessions.
- **Accept:** I add cards in the app, some tagged with a project and some not, start one in
  a worktree and watch it move to *In progress*, then *To review* when the agent finishes;
  I drag it to *Done*. I add one from the command line and it appears in the app and the
  dashboard within a second. Killing a started card's agent puts it back in *To do*.

### M10 — catch up
Find out what the open sessions did without reading each one's terminal.

- **Summarize** (app: a "Summarize" button above the session list and in a session's
  header; dashboard: `S` for the project, `s` for the selected session): a short summary per
  session — what it was asked, what it did, where it is now, and whether it needs me (a
  question, an error, a choice to make). For the whole project it's one panel with a few
  lines per session, newest activity first; clicking a session's name opens it.
- Written by the agent CLI I already use, run once in the background without a terminal
  (Claude Code: `claude -p`, through its adapter; the tool is a setting, Claude Code by
  default), from the session's recent history: the agent's own saved conversation when the
  adapter can read it, else the end of its scrollback. Never calls a model API directly and
  never types into the session being summarized.
- Only when I press the button (it costs tokens). Shows "Summarizing…" per session, and
  each summary comes in as it's ready. A summary is kept until the session prints something
  new, so pressing again only redoes the ones that changed. Terminals are summarized too
  (the commands run and how they ended). If the CLI isn't installed or fails, that session
  shows why, and the others still work.
- **Resizable left pane (app):** drag the line between the list and the terminal to make
  the list wider or narrower. It can't get narrower than the Sessions/Board tabs need, nor
  wider than half the window; the width is remembered after quitting. Double-clicking the
  line puts it back to the default.
- **Accept:** with three agents in a project (one finished, one asking a question, one
  still working), I press Summarize and, without opening any of them, can tell what each
  did and that one is waiting for my answer. Pressing again right away is instant. Tests use
  the fake agent as the summarizing CLI too. I drag the left pane wider, quit and reopen the
  app, and it's still that wide.

### M11 — side by side
See several sessions at once in the app, each in its own pane I can type into.

```
┌─ list ────────┬─ fix-login ● ────────────── × ┬─ migrate-db ! ───────────── × ┐
│ ● fix-login   │ ⏺ I added a test for the…     │ Allow edit to db/schema.sql?  │
│ ! migrate-db  │                               │  1 Yes  2 No                  │
│ ◐ refactor    ├─ refactor-api ◐ ──────────── × ┼─ dev-server ❯ ───────────── × ┤
│ ❯ dev-server  │ working…                      │ $ npm run dev                 │
│               │ > _                           │ ready on :3000                │
└───────────────┴───────────────────────────────┴───────────────────────────────┘
```

- **Opening:** right-click a session → "Open beside" adds it as a pane next to what's
  showing. With several selected (⌘-click / Shift-click, as in M8), right-click → "Open side
  by side" shows exactly those. I can also drag a session from the list onto the terminal
  area. Up to 4 panes: 2 side by side, 3 in a row, 4 in a 2×2 grid.
- **Each pane** is a full live terminal (same as today: scrolling, selecting, copying,
  mouse for agents that use it) with a small header: name, status dot, its MCP bar hidden
  behind a button, and × to close the pane. Closing a pane never stops the session.
- **Typing goes to one pane at a time:** the one I clicked last, shown with a highlighted
  border. ⌥⌘←/→/↑/↓ move between panes. Clicking a session in the list puts it in the
  focused pane (or just focuses it if it's already showing).
- **Sizing:** each session is sized to its own pane and follows it when the window or the
  list is resized. Panes share the space equally; the lines between them can be dragged,
  and double-clicking a line makes them equal again.
- ⌘W closes the focused pane; with one pane left the app looks as it does today. A session
  that's killed or removed elsewhere leaves its pane, and the others take its space.
- **Remembered:** after quitting and reopening, the same sessions are open in the same
  layout (any that no longer exist are skipped).
- **Notifications:** no notification for a session I can see in any pane while the app is
  in front. A notification for a session not showing opens it in the focused pane.
- The session header's buttons (Summarize, rename, kill) work per pane. The terminal
  dashboard is unchanged.
- **Accept:** I open Claude, Codex, a second Claude and a terminal in a 2×2 grid, give
  each agent a prompt and answer a permission question in one pane while the others keep
  updating live. Resizing the window resizes all four sessions correctly. I close one pane
  and the other three fill the space; the closed session is still running in the list. I
  quit and reopen the app: the same three panes are back.

### M12 — PR reviews
One button and an agent reviews every open pull request that's waiting for me: the ones
I'm asked to review and the ones I opened.

```
 [Sessions | Board | Reviews 5]                          [Review all]   checked 2m ago
 FOR ME TO REVIEW
 ✓ hevy#1423  Add workout streaks     @ana    2 issues · 1 question         12m
 ◐ hevy#1431  Bump RN to 0.80         @joao   reviewing…
 · api#88     Rate-limit login        @ana    not reviewed yet
 MINE
 ✓ hevy#1419  Fix login redirect              looks good                    1h
 ↻ hevy#1402  Streak widget                   new commits since the review
 ! web#301    New pricing page                no folder for hevyapp/web — Choose…
```

- **Reviews** is a tab next to Sessions and Board in the app (⌘P), and a screen in the
  dashboard (`P`). It lists my open PRs on GitHub in two groups: **For me to review**
  (my review is requested — me, not just a team I'm in — or I'm an assignee) and **Mine**
  (I opened it; drafts included). Found with `gh` as the account it's logged in to; if `gh`
  isn't installed or logged in, the tab says so and what to run. The list refreshes when I
  open the tab and every 10 minutes; nothing is reviewed until I press the button.
- **Review all** reviews every listed PR that hasn't been reviewed at its latest commit.
  Each PR also has its own "Review" / "Review again". At most 3 run at once; the rest show
  "waiting". A PR with new commits since its review shows ↻ and is redone by the next
  Review all; an unchanged one is never redone (it costs tokens). A notification when
  they're all done: "5 PRs reviewed — 2 have issues".
- **Where it runs:** in a local copy of the repo. harness matches the PR's repo to a folder
  I use (a project whose git remote is that repo); if there's none, the PR says so with
  "Choose folder…", asked once per repo and remembered. Each review gets its own temporary
  worktree at the PR's latest commit, so my working folder and branches are never touched.
  The worktree is removed when the PR is merged or closed.
- **Who reviews:** the agent CLI I already use, run in the background without a terminal,
  like Summarize (a setting, Claude Code by default). It gets the PR's title, description
  and diff against its base, and may read the surrounding code and run read-only git
  commands (it never runs the PR's code). It never edits files, pushes, or posts anything. The instructions it's
  given are built in and can be changed in settings.
- **The review:** a one-line verdict (*looks good* / *has issues* / *needs a decision*), a
  short "what this PR does", then findings — each with file and line, what's wrong, why it
  matters, and how serious (*bug*, *risk*, *nit*, *question*). Clicking a PR opens it; "Open
  on GitHub" opens the PR in my browser. Kept per PR and commit, so it survives restarts.
- **Discuss:** opens the review as a normal session in the review's worktree (continuing
  the reviewer's own conversation when the CLI can, else starting one with the review as
  its first prompt), so I can ask "why is that a bug?" or go deeper. It's listed under the
  repo's project, named after the PR.
- **Post to GitHub:** never automatic. "Post…" shows exactly what will be posted (I can
  untick findings and edit the text) and, after I confirm, posts it with `gh` as one review
  comment — never an approval or "request changes".
- If a review fails (CLI missing, PR too big, timeout), that PR says why and the others go on.
- **Accept:** I press Review all; within a few minutes every PR waiting for my review and
  every PR I opened shows a verdict and findings with file:line, and nothing has appeared
  on GitHub. I push a commit to one of my PRs, refresh, press again: only that one is
  redone. I discuss one finding in a session, and post another review and see it on the PR
  as a comment. A PR in a repo I have no folder for asks me for one, once. Tests use a fake
  `gh` and the fake agent; nothing ever touches real GitHub.

### M13 — real chat
Talk to Claude Code in the app the way you would in a chat app, instead of through its
terminal screen. Each project gets a dropdown of its worktrees and the chats I've had in
each. The idea and look come from OpenChamber (a chat app built on top of OpenCode).

```
┌─ harness ───────────────────┬──────────────────────────────────────────────────────┐
│ hevy                      ▾ │ fix-login · claude · opus · ⎇ fix-login    ● working │
│  ⎇ main                     │                                                      │
│     ○ docs-pass         1h  │   add a test for the expired-token case          You │
│  ⎇ fix-login  +42 −7  ↑2  ▾ │                                                      │
│     ● fix-login         2m  │   ▸ Read 3 files · searched "expired" (4 matches)    │
│     ✓ spike-refresh  Tue    │   ✎ src/auth/login.test.ts  +24 −0           diff ▸  │
│  ⎇ streaks   +310 −12     ▸ │   $ npm test -- login   ✓ 42 passed        output ▸  │
│  + New worktree…            │                                                      │
│ side-proj                 ▸ │   I added a test for the expired-token case. It…     │
│                             │                                                      │
│                             │ ┌ Claude wants to edit db/schema.sql ──────────────┐ │
│                             │ │ [Allow once]  [Always allow]  [Deny…]   diff ▸   │ │
│                             │ └──────────────────────────────────────────────────┘ │
│                             │ ┌──────────────────────────────────────────────────┐ │
│                             │ │ Ask, plan or build…                              │ │
│ [+ New chat] [+ Terminal]   │ │ @  /  +   opus ▾   Ask before edits ▾  ■ Stop  ⏎ │ │
│                             │ └──────────────────────────────────────────────────┘ │
└─────────────────────────────┴──────────────────────────────────────────────────────┘
```

- **What changes:** a new Claude Code session in the app is a **chat** by default (a setting
  turns this off). harness runs Claude Code without a terminal and gets each message, tool
  call and question as it happens (the same way Claude's own SDK and IDE plugins do), then
  draws them as a chat. Codex, Gemini, OpenCode and terminals stay as they are today
  (terminal view). Existing sessions keep their terminal view.
- **The conversation:** my messages on the right, Claude's answers as formatted text
  (headings, lists, tables, code blocks with a copy button), written out as they arrive.
  Normal text selection and copying.
- **What Claude did**, between the answers: one short line per action (✎ edited a file
  +24 −0, $ ran a command ✓/✗, read or searched files), with runs of reads and searches
  folded into one line ("Read 3 files · searched …"). Clicking a line opens it: an edit
  shows its coloured diff, a command shows its output, a read shows the file path. Running
  actions show a spinner; sub-agents show as one line that opens to their own steps.
- **Questions to me** appear as cards above the box, and the session is marked "waiting for
  me" (status dot, notification) as today:
  - permission: what it wants to do (command, or file with its diff) and *Allow once* /
    *Always allow* (for this session) / *Deny…* (with an optional reason sent to Claude);
  - multiple-choice questions from Claude: the choices as buttons, plus "Other…";
  - a plan in plan mode: the plan, *Approve* / *Keep planning*.
- **The box:** Enter sends, Shift+Enter a new line, ↑ brings back my last message. `@`
  picks a file from the worktree, `/` lists Claude's slash commands (built-in ones that
  only make sense in its terminal are left out), pasting or dropping an image attaches it.
  Under the box: the model, the permission mode (*Ask before edits* / *Accept edits* /
  *Plan*), and **Stop** while it's working (stops the current step, like Esc). A message
  sent while Claude is working is shown as *queued* and goes in when the step ends (I can
  remove it before then).
- **In the header:** the session's name, tool, model and branch; how full the context is and
  what the session has cost so far.
- **Escape hatch:** "Open as terminal" stops the chat and continues the same conversation
  in Claude's own terminal view (for things the chat can't do); "Back to chat" does the
  reverse. Only when Claude isn't working. The chat history is kept across the switch.
- **Projects, worktrees and past chats** (the list on the left): each project opens like a
  dropdown into its **checkouts**: the main folder and every git worktree of the repo,
  including ones harness didn't make. Each shows its branch, uncommitted / branch changes
  (+42 −7), commits not yet pushed (↑2), and the chats in it: the live ones first, then
  **past chats** (ended or killed sessions), newest first with their date. Clicking a past
  chat opens its history; typing into it continues the conversation (resumed with Claude's
  own resume). Past chats older than 30 days fold under "Older". A worktree whose folder is
  gone is not listed; its past chats move to the main folder.
- **Starting work:** "+ New chat" on a checkout starts a chat there. "+ New worktree…" asks
  for a branch name (made from the main branch, or start from an existing branch) and
  starts a chat in it. ⌘N still opens the full new-session dialog. Terminals, Codex and
  other sessions are listed under the checkout they run in, as today.
- **Everything else stays:** status dots, "needs me" first, notifications, rename, kill,
  M8's tidy-up, the board, Catch up, side by side (a pane can hold a chat), and PR
  reviews' Discuss (opens as a chat). Quitting the app never stops a chat; after a reboot
  a chat comes back with its history and continues with Claude's resume.
- **Terminal dashboard:** a chat session's preview shows the conversation as text (my
  messages, answers, one line per action). Typing into it gives a one-line message box,
  and permission questions are answered with `1` allow once / `2` always / `3` deny. The
  worktree list and past chats are app-only for now.
- **Accept:** I start a Claude chat in a new worktree from the project dropdown, ask it to
  change two files and run the tests: I see the answer appear as it's written, each edit as
  a line I can open into its diff, and the test run with its output. I answer a permission
  card and a multiple-choice question from the chat, send a second message while it's
  working (it shows as queued, then goes in), and stop it mid-step. I kill the session: it
  appears under that worktree as a past chat, I reopen it and continue the conversation.
  The project dropdown shows the worktree's branch, +/− counts and unpushed commits.
  Tests use a fake agent that speaks Claude's chat protocol; no real AI CLI.

### M14 — review a worktree
Finish what a worktree session did: look at it, then merge it, open a PR, or throw it away.

- Worktree sessions get a **Changes** view (app: a "Changes" tab next to the chat or terminal;
  dashboard: `D`): the files changed since the branch started, each with its diff, coloured;
  uncommitted changes listed separately.
- **Merge into <base branch>:** merges into the folder the worktree came from. Refused, with
  the reason, if that folder has uncommitted changes or the merge has conflicts (nothing is
  left half-merged). If the worktree has uncommitted changes, it first asks for a commit
  message (prefilled with the session's name) and commits them.
- **Open PR:** pushes the branch and opens a pull request with `gh`, then shows its link.
  Hidden if `gh` isn't installed or the repo has no GitHub remote.
- **Discard:** kills the session and deletes its worktree **and** branch, after a confirm
  that says how many files and commits will be thrown away.
- After a merge, the session is offered for Clean up (M8); a linked card (M9) moves
  to Done on merge or PR.
- **Accept:** a fake agent edits two files in a worktree; I see both diffs, merge, and the
  changes are in my main folder. Another one I discard, and its worktree and branch are gone.
  Merging while my main folder has uncommitted changes is refused and nothing changes.

### M15 — the boss
An agent that runs the others. It's a normal Claude Code session that harness gives extra
tools, so I can say "start these three cards in parallel and tell me when they're done".

- **The tools** (a small local MCP server harness starts for it, over stdio, no network):
  list sessions (with status), summarize sessions (M10), read a session's screen and recent history,
  send a session a message, start a session (tool, folder, prompt, worktree), wait until
  sessions are done or waiting, read / add / update / move the board's cards, and read the
  PR reviews (M12).
- **Starting one:** "New boss" (app) / `b` (dashboard) starts Claude Code in the project
  with those tools added at launch (never by editing my config). It's listed at the top of
  the project with a `★` instead of a status dot, and works like any session (type into it,
  rename, kill, notifications). It can see every session in every project; it starts new
  ones in its own project unless I name another folder.
- **How much it may do**, chosen when starting it and shown in its header (changeable):
  - *Watch* — only look (list, read, wait, read cards).
  - *Ask* (default) — may also send messages, start sessions and change cards, but each
    such action shows me "Boss wants to … — Allow / Deny" (in the app and the dashboard,
    plus a notification), and waits for my answer.
  - *Act* — does those without asking.
  - It never kills sessions, deletes worktrees, merges or opens PRs.
- Sessions it started are marked "by boss", and what it sends a session appears in that
  session like a typed prompt, so I can always see what it told whom.
- **Accept:** in a project with three cards I tell a boss in *Ask* mode "start the three
  cards in parallel worktrees and tell me when they're all done". I'm asked three times,
  three sessions start (linked to the cards), and when they finish the boss reports what
  each did and the cards are in *To review*. A boss in *Watch* mode asked the same explains it
  isn't allowed. Tests drive the boss tools directly with the fake agent; no real AI CLI.

### Later / maybe
- One place to define MCP servers that get synced into every tool.
- MCP gateway: agents connect through harness so I can see each tool call live.
- Remote: `harness ssh <host>` to see sessions on another machine.
- Saved prompts, search across sessions, cost per session.
- Chat view for Codex (its app-server protocol) and OpenCode.
