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

---

## When things break

> Here's what I did: <steps>. Here's what I expected: <…>. Here's what happened: <…>.
> Reproduce it with a test first, then fix it.
