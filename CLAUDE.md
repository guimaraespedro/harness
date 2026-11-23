# CLAUDE.md — instructions for coding agents working on harness

Read `SPEC.md` first. It is the source of truth for what to build. The owner does not read
code; they judge the result by using it. So: working software, verified by you, every time.

## Stack (decided — don't change without asking)

- **Rust** (latest stable, edition 2021+), Cargo workspace, single binary `harness`.
- **ratatui + crossterm** for the TUI.
- **tokio** for async (daemon, socket server, health checks).
- **portable-pty** for running agents in pseudo-terminals.
- A **VT emulator** to turn agent output into a screen buffer for previews and reattach:
  the `vt100` crate preferred (`alacritty_terminal` as fallback if vt100 can't keep up with
  a real agent's output). Wrap it behind a trait so it can be swapped.
- **rusqlite** with the `bundled` feature (no system SQLite needed) for storage.
- **rmcp** (official Rust MCP SDK) for MCP health checks.
- **serde / serde_json / toml** for config + protocol, **clap** (derive) for subcommands,
  **notify-rust** for OS notifications, **anyhow / thiserror** for errors, **tracing** for
  logs (to `~/.harness/logs/`, never to the terminal while the TUI is up).
- Daemon ⇄ clients: Unix socket at `~/.harness/harness.sock`, newline-delimited JSON
  messages, plus a raw byte stream mode for attach.
- **Mac app (M7): Tauri 2.** The Rust side talks to the daemon over the same socket (no
  network listeners; no Tauri plugins that open ports). The UI is plain HTML/CSS/JS, no
  frontend framework and no npm build step; **xterm.js** (+ its fit addon) vendored as files
  for the terminal view. Keep logic in Rust and the JS thin so it can be tested.

## Workspace layout

```
crates/
  harness-core/     shared types: Session, Status, protocol messages, Adapter trait
  harness-daemon/   session manager, PTY ownership, socket server, status machine,
                    scrollback, SQLite store
  harness-adapters/ one module per agent CLI: claude, codex, gemini, opencode, custom
  harness-mcp/      MCP config discovery per CLI, health checks (rmcp)
  harness-tui/      ratatui app: dashboard, MCP screen, dialogs; attach passthrough
  harness/          the binary: clap subcommands (dashboard, daemon, new, attach, ls,
                    hook-event, mcp, app) wiring the crates together
  harness-client/   (M7) socket client shared by the binary and the app (moved out of
                    harness/src/client.rs)
  harness-app/      (M7) the Tauri Mac app: Rust commands + ui/ (HTML/CSS/JS, xterm.js)
  fakeagent/        fake agent CLI used only by tests (see below)
```

## Key design rules

- **The daemon owns everything.** Clients (dashboard, attach) are disposable. Killing a
  client must never affect an agent.
- **Adapters isolate every CLI-specific detail.** Nothing outside `harness-adapters` knows a
  CLI's flags, config paths or hook formats. Trait roughly:
  ```rust
  pub trait Adapter: Send + Sync {
      fn id(&self) -> &str;
      fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec>; // cmd, args, env, cwd
      fn resume(&self, native_id: &str, cwd: &Path) -> Option<SpawnSpec>; // None = can't resume
      fn install_hooks(&self, cwd: &Path, hook: &HookTarget) -> anyhow::Result<HookGuard>; // removable
      fn parse_hook(&self, payload: &[u8]) -> anyhow::Result<StatusEvent>;
      fn mcp_sources(&self, cwd: &Path) -> Vec<ConfigSource>; // where this CLI stores MCP config
  }
  ```
- **Status from hooks, not screen scraping**, where the CLI supports it:
  - Claude Code: hooks (`SessionStart`, `UserPromptSubmit`, `Notification`, `Stop`) written
    to `.claude/settings.local.json` in the session's folder, running
    `harness hook-event --session <id>` (reads the hook JSON on stdin, forwards it to the
    daemon). Capture Claude's own `session_id` for resume.
  - Codex: `notify` setting, passed as a launch-time `-c` override rather than editing the
    user's config.
  - Others: fall back to process state + output activity (running if output in last N sec).
- **Never damage the user's config files.** Only write to local/gitignored files; back up
  before writing; remove what you added when a session ends (`HookGuard` on drop + on
  daemon startup cleanup). MCP config is read-only.
- **Security:** socket file mode 0600. Anything that accepts hook events checks a per-boot
  token. Nothing listens on a network interface.
- **Scrollback:** capped ring buffer per session in memory, flushed to `~/.harness/scrollback/`.
- Attach must forward window resizes (SIGWINCH) and restore the terminal (leave raw mode,
  leave alternate screen, show cursor) on every exit path, including panics — install a
  panic hook that restores the terminal.
- No `unwrap()`/`expect()` in non-test code except where truly impossible to fail; the
  daemon must not crash because one session misbehaves.

## How to verify your work (mandatory)

Full guide: **[VALIDATION.md](VALIDATION.md)**. In short:

- `cargo build --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
  must pass before you say you're done. Run `cargo fmt --all`.
- **Use the fake agent for tests**, never a real AI CLI (costs money, non-deterministic).
  `crates/fakeagent` behaves like an agent CLI: prints a prompt, echoes input, "works" for
  N seconds, emits the same hook calls the real CLIs would, takes a first prompt and
  `--resume <id>`. `TestEnv::with_fake_tools()` runs it behind the real adapters.
- Put rules the app and the dashboard share in `harness-core` and unit-test them there.
- Integration tests drive the real daemon over the socket and the real dashboard in a
  pseudo-terminal: e.g. start session → detach → kill client → reattach → assert screen
  contents survived.
- For TUI screens, render with ratatui's `TestBackend` and snapshot the buffer with
  `insta`.
- For the Mac app: test the Rust side (list model, attach bridge, notifications) against
  the real daemon with the fake agent. Then **use the built app yourself**:
  `scripts/appcheck.sh` opens it in a sandbox, runs JS in the page and takes screenshots;
  look at them for every acceptance step.
- At the end of each milestone, write a short "How to try it" section in `TRY-IT.md` with
  the exact commands the owner should run to check the acceptance criteria.

## Working style

- One milestone at a time, in order. Small commits with clear messages.
- If something in SPEC.md is ambiguous, pick the simplest reasonable behavior, note it in
  `DECISIONS.md`, and keep going.
- Don't add features not in the current milestone.
- Reference for ideas (not to copy): github.com/agentSystemLabs/nebula is a similar Rust
  tool (daemon + ratatui + vendored vt100). Read it when stuck on PTY/attach/VT details.
