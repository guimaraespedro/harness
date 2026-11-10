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
