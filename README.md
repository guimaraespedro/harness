# harness

**Mission control for your AI coding agents: a terminal dashboard and a Mac app.**

harness runs Claude Code, Codex, Gemini CLI, OpenCode (or any agent CLI) in the background
and shows them all in one place: which are working, which are done, which are waiting for
you. Closing the window never stops an agent.

## Install

Needs Rust (stable) and, for the app, Xcode's command-line tools. From this folder:

```sh
cargo install --path crates/harness   # the `harness` command
scripts/build-app.sh --install        # the Mac app (optional)
```

## Use it

```sh
harness        # the dashboard, in any project folder
harness app    # the Mac app
```

Both show the same sessions, live. Start one, give it a prompt, walk away; harness tells
you when it needs you.

- **Chat:** Claude Code sessions in the app are a real chat: answers as formatted text,
  each file read, edit and command as one line you can open (edits show the diff), and
  permission questions as buttons. **Open as terminal** when you need Claude's own screen.
- **Status:** `!` waiting for you · `●` running · `◐` done, not seen yet · `○` idle.
  Sessions waiting for you are listed first, and you get a notification.
- **Projects:** sessions are grouped by repository; in the app each repository opens into
  its checkouts (main folder and worktrees) with their changes, live sessions and past
  chats you can reopen and continue.
- **Restarts:** after a reboot, sessions stay listed; open one to resume it where it left
  off.
- **Worktrees:** start a session "in a new worktree" so several agents can edit the same
  repo at once.
- **Summarize:** a few lines per session (what it was asked, what it did, whether it needs
  you), written by your own Claude Code (`claude -p`) when you ask.
- **PR reviews:** one button and your Claude Code reviews every open PR waiting for your
  review and every PR you opened, in its own checkout; read the findings, discuss them in a
  session, and post them to GitHub as a comment if you want.
- **Board:** Trello-like cards; start an agent on a card and it moves itself to *in
  progress*, then *to review*.
- **MCP:** every MCP server your tools use, with a health check.

### The Mac app

| Do this | To |
|---|---|
| click a session | show it and type into it (⌘ keys stay with the app) |
| ⌘N / ⌘T | new session / new terminal |
| right-click → **Open Beside**, or drag a session onto a pane | see up to 4 sessions side by side |
| ⌘-click several → right-click → **Open Side by Side** | open exactly those side by side |
| click a pane, or ⌥⌘ + arrow | choose which pane gets your keys (blue edge) |
| ✕ on a pane / ⌘W | close the pane (the session keeps running) |
| **Summarize** (⇧⌘S) / in a header (⌥⌘S) | catch up on the project / one session |
| **Board** (⌘B), **PR reviews** (⌘P), **MCP servers** (⌘M) in the sidebar | the board, PR reviews, the MCP servers |
| hover a worktree → trash icon | delete the worktree (its branch is kept) |
| ⌘/⇧-click several → **Close…**, or right-click a project | close or delete many sessions at once |
| ⌘1–⌘9, ⌘↑/⌘↓, ⌘F | jump to a session, filter the list |
| double-click a name / right-click → Kill… | rename / kill |
| **Clean up** (project header) | remove what has ended or sits idle |

Scroll with the trackpad, select and copy as usual. Drag the edges between the list and
the panes to resize; everything is remembered when you quit.

### The dashboard

| Key | Action |
|---|---|
| `↑↓` / `←→` | select a session / switch project |
| `Enter` | type into it (`Ctrl-]` back to the list) |
| `f` | full screen (`Ctrl-]` back) |
| `n` / `w` | new session / new session in a worktree |
| `S` / `s` | summarize the project / the selected session |
| `T` / `P` / `m` | the board / PR reviews / the MCP screen |
| `r` / `x` / `Space` | rename / kill / mark several |
| `C` | clean up |
| `/` / `?` / `q` | filter / help / quit (agents keep running) |

### Commands

| Command | What it does |
|---|---|
| `harness new <tool>` | start a session here (`-p "prompt"`, `-m model`, `--name`, `-w` worktree, `-d` don't attach) |
| `harness attach <name>` | open a session full screen |
| `harness ls` | list sessions |
| `harness kill <name>…` | stop sessions |
| `harness mcp` | MCP servers and their health |
| `harness todo add "<title>"` | add a card to the board (`ls`, `done <n>`, `move <n> <column>`) |
| `harness daemon --stop` | stop the background process **and every session** |

Tools: `claude`, `codex`, `gemini`, `opencode`, `shell`, or your own (below).

## Settings

`~/.harness/config.json` (optional):

```json
{
  "notifications": { "bell": true, "os": true },
  "summarize": { "model": "haiku" },
  "tools": {
    "aider": { "command": "aider", "model_args": ["--model", "{model}"] }
  }
}
```

harness never edits your tools' config: Claude's status hooks go in
`.claude/settings.local.json` (backed up and restored), the others get theirs at launch.
Nothing listens on the network.

## Coming next

Review a worktree (see its diff, merge, open a PR or discard it), then a "boss" agent that
runs the others. See [SPEC.md](SPEC.md).

## More

[TRY-IT.md](TRY-IT.md) (step-by-step checks per milestone) ·
[DECISIONS.md](DECISIONS.md) · [VALIDATION.md](VALIDATION.md) · [CLAUDE.md](CLAUDE.md)

Developers: `cargo build --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`.
Tests use a fake agent (`crates/fakeagent`), never a real AI CLI.
