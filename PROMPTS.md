# Prompts to paste, one per session

Setup once: create an empty repo, put `SPEC.md` and `CLAUDE.md` in it, open Claude Code
there. Start a **fresh session for each milestone**. After each one, run the "How to try it"
steps in the README yourself before moving on. If something's off, describe what you saw
(not how to fix it) in the same session.

---

## M0

> Read SPEC.md and CLAUDE.md. Build milestone M0 only. Start by setting up the Cargo workspace,
> the crate layout, and the fake agent in crates/fakeagent. Then build the daemon, the
> `new`, `attach` and `ls` subcommands, and detach with Ctrl-]. Write an integration test
> proving a session survives detach + client exit + reattach with its screen intact. When
> everything passes, update README.md with "How to try it" for M0 and commit.

## M1

> Read SPEC.md and CLAUDE.md. M0 is done. Build milestone M1: the dashboard (session list,
> live preview, attach/detach from the dashboard), SQLite storage, and Claude Code status
> via hooks as described in CLAUDE.md. Match the layout in SPEC.md. Add TestBackend + insta snapshot
> tests for the dashboard. Update README "How to try it" for M1 and commit.

## M2

> Read SPEC.md and CLAUDE.md. M0–M1 are done. Build milestone M2: refactor so all
> Claude-specific code lives behind the Adapter interface, then add adapters for Codex,
> Gemini CLI and OpenCode, plus custom tools from ~/.harness/config.json. Look up each
> CLI's current flags, resume command and hook/notify mechanism from its docs rather than
> guessing; note anything uncertain in DECISIONS.md. Update README and commit.

## M3

> Read SPEC.md and CLAUDE.md. M0–M2 are done. Build milestone M3: the MCP screen and MCP
> bar. Each adapter reports where its CLI keeps MCP config (user + project scopes); merge
> them, then health-check each server with rmcp (the official Rust MCP SDK) (initialize + list tools, with a
> timeout). Never edit MCP config. Show "needs auth" for servers that require login. Add
> tests using a tiny fake MCP server. Update README and commit.

## M4

> Read SPEC.md and CLAUDE.md. M0–M3 are done. Build milestone M4: new-session dialog,
> worktree sessions, rename, kill, filter, project tabs, auto-titles, resume after daemon
> restart, and notifications. Update README and commit.

## M5

> Read SPEC.md and CLAUDE.md. M0–M4 are done. Build milestone M5: one screen. Make the
> dashboard's right pane an interactive terminal for the selected session, so I can type
> into agents while the session list stays visible, with Ctrl-] to return focus to the list
> and `f` for full-screen attach. Render the agent's real screen in the pane (colours,
> cursor, wide characters), size the agent's PTY to the pane and resize on every change,
> and forward keys exactly like attach does — including the extended keyboard modes Claude
> Code and Codex switch on (see the Ctrl-] fix in git history). Make it obvious when the pane
> has focus. Add TestBackend + insta snapshots for focused/unfocused states and integration
> tests with the fake agent for typing, focus switching, resize and Ctrl-] in every keyboard
> mode. Update README "How to try it" for M5 and commit.

## M6

> Read SPEC.md and CLAUDE.md. M0–M5 are done. Build milestone M6: plain terminals. Add a
> "shell" adapter that runs my login shell (`$SHELL`, else `/bin/zsh`) in the project
> folder, with no hooks and no resume. Mark a session as either an agent or a terminal so
> the dashboard can list terminals under their own heading with a `❯` marker, leave them out
> of "needs me" sorting, notifications and the MCP bar, and show when the shell has exited.
> Add `t` on the list (open a terminal and focus it in the pane), "terminal" in the `n`
> dialog, and `harness new shell`. Everything else (pane, `f` full screen, Ctrl-], rename,
> kill, filter, scrollback, surviving a closed dashboard) should reuse the existing session
> code, not a copy of it. After a daemon restart, bring terminals back as a fresh shell in
> the same folder with the old scrollback above it. No keys that change meaning based on
> timing. Tests should run `/bin/sh` with a clean environment (not my shell's config files),
> never a real AI CLI. Add TestBackend + insta snapshots for the list with terminals and a
> focused terminal, and integration tests for open → type → detach → reattach, shell exit,
> and daemon restart. Also do a smoke run with real zsh and vim in the pane. Update
> TRY-IT.md "How to try it" for M6 and commit.

## M6 (finish)

> Read SPEC.md and CLAUDE.md. M6 part 1 is committed (see the last commit message for what's
> left). Finish M6: the integration tests with a clean `/bin/sh`, the zsh + vim smoke run,
> DECISIONS.md and TRY-IT.md "How to try it" for M6. Commit.

## M7

> Read SPEC.md and CLAUDE.md. M0–M6 are done. Build milestone M7: the Mac app, with Tauri 2
> as described in CLAUDE.md. First move the socket client into a `harness-client` crate so
> the binary and the app share it. The app is just another client of the daemon: it starts
> the daemon if needed, lists sessions grouped by project with live status, and shows the
> selected session in an xterm.js terminal fed by the normal attach stream (replayed
> scrollback first, so the trackpad scrolls back through history). Typing goes to the agent,
> including the keyboard modes Claude Code and Codex switch on, and the session follows the
> view's size. Add new session (tool, model, prompt, folder, worktree), new terminal, rename,
> kill, filter, the MCP page and bar, native notifications that open the session, a Dock
> badge, and `harness app` to open it. The app and the terminal dashboard must work at the
> same time on the same sessions, and quitting the app must never stop an agent. Test the
> Rust side against the real daemon with the fake agent, never a real AI CLI. Then build the
> app, launch it, and check it with screenshots: the list, typing into a session, scrolling a
> long output (fake agent `lines 500`), the MCP page. Do a smoke run with real `claude`
> (start it only, don't send a prompt). Update TRY-IT.md "How to try it" for M7, including how
> to build and install the app, and commit.

## M8

> Read SPEC.md and CLAUDE.md. M0–M7 are done. Build milestone M8: tidy up. A "Name" field
> and a "Project" choice (projects with sessions open; fills in the folder) in the
> new-session dialog of the app and the dashboard. Multi-select and
> one-confirm bulk kill in the app (⌘-click, Shift-click, ⌘A, ⌫) and the dashboard (`Space`
> marks, `x` kills marked, `Esc` clears), "Clean up" per project (app button, dashboard `C`)
> with a tick-list confirm, optional worktree deletion reusing the existing kill-with-worktree
> rule (refused when dirty, branch always kept), and `harness kill` with several ids. Put the
> "which sessions does Clean up propose" rule in shared code so the app and the dashboard
> can't disagree. Tests with the fake agent, insta snapshots for marks and the confirm, and
> app screenshots of a multi-selection. Update TRY-IT.md for M8 and commit.

## M9

> Read SPEC.md and CLAUDE.md. M0–M8 are done. Build milestone M9: the per-project to-do
> list, stored in the daemon's SQLite database and pushed to clients live like sessions.
> Add/edit/reorder/delete/tick in the app and the dashboard (`T`), "Start" opening the
> new-session dialog prefilled with the to-do and linking the session, the linked states
> (open → in progress → to review → done, back to open if the session is killed), and
> `harness todo add/ls/done`. Keep the state rules in shared, unit-tested code. Integration
> tests drive a linked fake-agent session through every state. Screenshots of the app list.
> Update TRY-IT.md for M9 and commit.

Rework (after trying it): the owner wanted a Trello-like board instead of a list per project.

> Read SPEC.md and CLAUDE.md. Rework M9 into the board SPEC.md now describes: its own tab
> (app) / `T` (dashboard), cards with notes and an optional project tag, four columns, drag
> between them, cards with an agent moving by themselves as it works and finishes. Keep
> existing to-dos (migrate them). Shared rules in harness-core, end-to-end tests with the
> fake agent, app screenshots, TRY-IT.md, commit.

## M10

> Read SPEC.md and CLAUDE.md. M0–M9 are done. Build milestone M10: Summarize (per session
> and per project) and the resizable left pane. The summary is written by the user's agent
> CLI run headless through its adapter (look up the current `claude -p` flags and where
> Claude Code saves its conversation; note what you find in DECISIONS.md); never a model API,
> never the real CLI in tests — teach the fake agent a headless summarize mode. Cache each
> summary until the session prints something new. App: the Summarize button, panel and
> session-header button, and the draggable pane edge (limits and remembering as in SPEC.md).
> Dashboard: `S` and `s`. Update TRY-IT.md for M10 and commit.

## M11

> Read SPEC.md and CLAUDE.md. M0–M10 are done. Build milestone M11: side by side in the app —
> up to 4 sessions in panes (2, 3 in a row, 2×2), opened from right-click / a multi-selection /
> dragging from the list, one focused pane that gets the keys, each session sized to its own
> pane, draggable dividers, ⌘W closes a pane without stopping the session, and the layout
> remembered after quitting. Keep the layout rules (which pane, sizes, what happens when a
> session goes away) in Rust and unit-test them; test several attach streams at once against
> the real daemon with the fake agent; check every acceptance step in app screenshots.
> Update TRY-IT.md for M11 and commit.

## M12

> Read SPEC.md and CLAUDE.md. M0–M11 are done. Build milestone M12: PR reviews — the Reviews
> tab (app ⌘P, dashboard `P`) listing my open PRs from `gh` (review requested of me or
> assigned to me, and mine), Review all / Review per PR run headless through the reviewing
> CLI's adapter (reuse M10's headless runner; look up the current `claude -p` flags for
> read-only tools and resuming, note them in DECISIONS.md), each in a temporary worktree at
> the PR's head, at most 3 at once, cached per PR + commit. Repo → folder matching with a
> remembered "Choose folder…", Discuss as a normal session, and Post… via `gh` only after a
> confirm. Keep the list/grouping/"needs review" rules in harness-core and unit-test them.
> Tests use a fake `gh` (canned PR lists, records what would be posted), the fake agent as
> reviewer and throwaway git repos; never call real GitHub. App screenshots for every
> acceptance step. Update TRY-IT.md for M12 and commit.

## M13

> Read SPEC.md and CLAUDE.md. M0–M12 are done. Build milestone M13: real chat. Claude Code
> sessions in the app can run as a chat: the daemon runs `claude -p` with stream-json input
> and output (look up the current flags for streaming input, partial messages, session id,
> resume and answering permission prompts through the SDK's control messages on stdin/stdout;
> note them in DECISIONS.md) over pipes instead of a PTY, keeps each chat's events so the
> history survives restarts, and sends clients structured chat events. Put the chat as an
> optional capability of the adapter so Codex/OpenCode can add it later. The app draws the
> chat (Markdown via a vendored renderer + sanitizer, no npm), action lines that open into
> diffs/output, permission / question / plan cards, the box with @ files, / commands, images,
> model, permission mode, Stop and queued messages, and "Open as terminal" / "Back to chat".
> The left list becomes project → checkouts (main folder + `git worktree list`) → live and
> past chats, with branch, +/− and ↑ counts; ended sessions are kept as past chats and can be
> continued. The dashboard shows chats as text with a message line and 1/2/3 answers. Keep
> the rules (folding actions into lines, checkout list, past chats, status from chat events)
> in harness-core and unit-test them. Teach the fake agent Claude's stream-json chat mode
> (answers, edits, commands, a permission request, a question, interrupt, resume). App
> screenshots for every acceptance step. Update TRY-IT.md for M13 and commit.

## M14

> Read SPEC.md and CLAUDE.md. M0–M13 are done. Build milestone M14: reviewing worktree
> sessions — the Changes view (app tab, dashboard `D`), merge into the base branch (refused
> cleanly when the main folder is dirty or on conflicts, never left half-merged), open PR via
> `gh` when available, and discard (session + worktree + branch, with a confirm counting what
> is lost). Move a linked card (M9) to Done on merge or PR. Tests use throwaway git repos in a temp
> folder; never touch a real repo or push anywhere. Update TRY-IT.md for M14 and commit.

## M15

> Read SPEC.md and CLAUDE.md. M0–M14 are done. Build milestone M15: the boss. Add a local
> stdio MCP server (rmcp) run by the harness binary that talks to the daemon over the socket
> and exposes the tools in SPEC.md, with the Watch / Ask / Act permission levels enforced by
> the daemon (not by the boss). Ask-mode approvals show in the app and the dashboard and as a
> notification. Launch the boss as Claude Code with that server added via a launch-time flag
> in the Claude adapter (look up the current flag; never edit my config). Test the tools
> and every permission level by calling the MCP server directly with the fake agent; do one
> smoke run with real `claude` that only lists sessions. Update TRY-IT.md for M15 and commit.

---

## When things break

> Here's what I did: <steps>. Here's what I expected: <…>. Here's what happened: <…>.
> Reproduce it with a test first, then fix it.
