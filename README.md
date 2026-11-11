# harness

**Mission control for your AI coding agents, in the terminal.**

harness runs Claude Code, Codex, Gemini CLI, OpenCode, or any other agent CLI in the
background and puts them all on one screen. You can see which agents are working, which
are done and which are waiting for you, across all your projects. Closing the window
doesn't stop them.

```
┌ harness ─ [proj-1] [side-proj] ┲━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
│ SESSIONS                     ┃ fix-login (claude · opus)   ✎ TYPING   ┃
│ ! migrate-db    claude  ⚠    ┃ ╭───────────────────────────────────╮  ┃
│ ● fix-login     claude  2m   ┃ │ > add a test for the expired-token│  ┃
│ ◐ refactor-api  codex   12m  ┃ │   case_                           │  ┃
│ ○ docs-pass     gemini  1h   ┃ ╰───────────────────────────────────╯  ┃
├──────────────────────────────┺━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┩
│ MCP  ✓ github (42)  ✓ trello (18)  ⚠ exa (needs auth)  ✗ local-db     │
├───────────────────────────────────────────────────────────────────────┤
│ ✎ typing into fix-login · Ctrl-] back to list · Ctrl-] f full screen  │
└───────────────────────────────────────────────────────────────────────┘
  ! waiting for you   ● running   ◐ done, unread   ○ idle
```

## What it can do

### Sessions that never get lost

- **Agents run in the background.** A small background process owns every agent. You can
  close the dashboard, close the terminal window or open a new one, and the agents keep
  working.
- **Type into agents right in the dashboard.** `Enter` on a session turns the right pane
  into that agent: its real screen, colours and cursor, sized to the pane. Every key goes to
  it while the session list stays in view, so you can watch the others. `Ctrl-]` gives the
  keys back to the list; `Ctrl-]` `↑`/`↓` jumps straight into the previous / next session.
- **Full screen when you want it.** `f` (or `harness attach <name>`) turns the whole
  terminal into that agent, exactly as if you'd run it yourself. `Ctrl-]` takes you back.
  When you reattach, your screen and scrollback are where you left them.
- **Resume after a restart.** If the background process stops (or the machine reboots),
  your sessions stay in the list with their last screen. Press `Enter` and harness runs
  the tool's own resume command (e.g. `claude --resume <id>`) in the same folder, under
  the same name. This also works for a session whose agent exited.

### Know at a glance who needs you

- **A status for every session:** `!` waiting for you (e.g. a permission prompt), `●`
  running, `◐` finished while you weren't looking, `○` idle. Sessions waiting for you are
  sorted to the top.
- **Real status, not guesswork.** For Claude Code, Codex, Gemini CLI and OpenCode, the
  status comes from each tool's own hooks. For other tools it comes from output activity.
- **A live preview** of the selected session's screen, without attaching. The mouse wheel
  scrolls back through its history.
- **Notifications.** When a session finishes or starts waiting for you, you get a macOS
  (or Linux) notification and a terminal bell. Nothing fires for the session you're
  typing into or attached to.

### Works with any agent CLI

- **Built in:** Claude Code, Codex, Gemini CLI and OpenCode.
- **Model and first prompt** for any of them, in that tool's own syntax:
  `harness new codex -m gpt-5.5 -p "explain this repo"`.
- **Your own tools** (aider, a script, anything) are a few lines in
  `~/.harness/config.json`: command, args, and optionally how to pass a model, a prompt and
  a resume flag.

### Parallel agents without collisions

- **Worktree sessions.** `w` (or `harness new claude --worktree`) starts the agent in a
  fresh git worktree on its own branch, so several agents can edit the same repo at once.
  The session stays in its project's tab and shows `⎇ <branch>`.
- **Safe cleanup.** When you kill a worktree session you choose whether to delete the
  worktree. harness won't delete one with uncommitted changes and never deletes the branch.

### See every MCP server

- **One list for all your tools.** `m` in the dashboard (or `harness mcp` in the shell)
  shows every MCP server configured in Claude Code (including plugins), Codex, Gemini CLI
  and OpenCode. For each one you see its status, tool count, type (stdio / http / sse),
  command or URL, and the config file it comes from.
- **Health checks.** Each server is started (or called) and asked for its tools:
  `✓ ok`, `⚠ needs auth`, `✗ failing` with the error, or `– off`. Checks run at startup,
  every 10 minutes, and when you press `R`.
- **Details.** `Enter` on a server shows its tools (with descriptions), which sessions
  use it, and the full error if it's failing.
- **MCP bar.** The dashboard shows the servers that the selected session loads.

### Organised the way you work

- **Project tabs.** Sessions are grouped by repository. A tab shows `!` when something in
  it needs you.
- **Automatic names.** A session is named after its first prompt. Rename it with `r`.
- **Filter** with `/` (by name, tool or branch), **kill** with `x`, **help** with `?`.

### Safe with your files

- **Your config is never damaged.** Claude's status hooks go into
  `.claude/settings.local.json` in the session's folder. The original is backed up first
  and put back exactly as it was when the last session there ends. Codex, Gemini and
  OpenCode get their hooks at launch, so none of their config files are touched.
- **MCP config is read-only.** harness never edits it and never logs in to a server for
  you.
- **Local only.** Everything talks over a private Unix socket (`~/.harness/harness.sock`,
  owner-only). Nothing listens on the network.

## Getting started

Requires Rust (stable). From this folder:

```sh
cargo install --path crates/harness
```

Then, in any project folder:

```sh
harness
```

The dashboard opens and starts the background process if it isn't running. Press `n` to
start a session, `Enter` to type into it, `Ctrl-]` to come back to the list, and `q` to
close the dashboard (the agents keep running).

## Commands

| Command | What it does |
|---|---|
| `harness` | Open the dashboard |
| `harness new <tool>` | Start a session in this folder and attach. `--detach`, `--name`, `-m/--model`, `-p/--prompt`, `-w/--worktree [branch]`, and `-- <args>` for the tool |
| `harness attach <id\|name>` | Attach to a session, resuming it first if it isn't running |
| `harness ls` | List sessions and their status (`--json` too) |
| `harness rename <id\|name> <new name>` | Rename a session |
| `harness kill <id\|name>` | Stop a session and remove it (`--delete-worktree` to also delete its worktree) |
| `harness mcp` | List MCP servers and their health (`--tools`, `--refresh`, `--json`) |
| `harness daemon --stop` | Stop the background process **and every session it runs** |

## Dashboard keys

| Key | Action |
|---|---|
| `↑`/`↓` or `j`/`k` | Select a session |
| `←`/`→` or `Tab` | Switch project tab |
| `Enter` or `i` | Type into the session in the right pane (resumes a stopped one) |
| `Ctrl-]` | While typing: back to the list. Then, right away, `↑`/`↓` types into the previous / next session, `f` goes full screen |
| `f` | Full screen (attach). `Ctrl-]` comes back |
| mouse wheel | Scroll the pane through the session's history |
| `n` | New session: tool, model, first prompt, folder |
| `w` | New session in a fresh git worktree |
| `m` | MCP screen (`R` re-checks, `Enter` shows details, `Esc` goes back) |
| `r` | Rename |
| `x` | Kill (asks first) |
| `/` | Filter |
| `?` | Help |
| `q` | Quit the dashboard (agents keep running) |

## Settings

Everything lives in `~/.harness/`: the database, socket, logs, saved scrollback, and
`config.json`. A full example:

```json
{
  "notifications": { "bell": true, "os": true },
  "enter": "pane",
  "tools": {
    "aider": {
      "command": "aider",
      "args": ["--no-auto-commits"],
      "model_args": ["--model", "{model}"],
      "prompt_args": ["--message", "{prompt}"],
      "resume_args": ["--restore-chat-history"]
    }
  }
}
```

`"enter"`: what `Enter` does in the dashboard: `"pane"` (type into it in the right pane,
the default) or `"full-screen"` (attach full screen; `i` still opens the pane).

Only `command` is required for a custom tool. Custom tools show `●` while they print
output and `○` when quiet. They can't report "waiting" or "done".

## Coming next

- **Later, maybe:** define MCP servers once and sync them into every tool; see each MCP tool
  call live; an orchestrator session that can talk to the others; sessions on remote
  machines over SSH.

See [SPEC.md](SPEC.md) for the full plan.

## More

- [TRY-IT.md](TRY-IT.md): step-by-step checks for each milestone.
- [DECISIONS.md](DECISIONS.md): choices made along the way.
- [CLAUDE.md](CLAUDE.md): design notes for contributors.

### For developers

```sh
cargo build --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

Tests never call a real AI CLI or MCP server. They use `crates/fakeagent`, which contains
`fakeagent` (a fake agent CLI) and `fakemcp` (a tiny MCP server over stdio, HTTP and SSE).
