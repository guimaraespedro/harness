# harness

Mission control for your AI coding agents, in the terminal. See [SPEC.md](SPEC.md) for what
it will become; this README covers what works today.

## Build

Requires Rust (stable). From this folder:

```sh
cargo build --release
```

The binary is `target/release/harness`. To use it as plain `harness` from anywhere:

```sh
cargo install --path crates/harness
```

## How to try it — M1: the dashboard

**Before you start (once):** if you tried M0, stop the old background process and install
the new build. Stopping it ends any M0 sessions that are still running.

```sh
harness daemon --stop
cargo install --path crates/harness
```

1. **Start three Claude sessions** in a project folder (or three different ones). Each
   starts in the background and prints its id:

   ```sh
   cd ~/some/project
   harness new claude --detach --name one
   harness new claude --detach --name two
   harness new claude --detach --name three
   ```

2. **Open the dashboard:**

   ```sh
   harness
   ```

   You see the three sessions on the left, each with `○` (idle), and on the right a live
   preview of the selected one: Claude's welcome screen. `↑`/`↓` (or `j`/`k`) changes which
   one is previewed.

3. **Give two of them work.** Select `one`, press `Enter` — the whole terminal becomes that
   Claude. Ask it something that needs your permission, e.g.
   *"create a file named harness-test.txt containing hello"*. (If Claude is in auto-accept /
   auto mode it won't ask; press `Shift-Tab` until that's off first.) As soon as you've
   pressed Enter on the prompt, press `Ctrl-]`: you're back on the dashboard.

   Select `two`, `Enter`, ask *"what is 2+2? answer in one word"*, `Ctrl-]` straight away.

4. **Check the acceptance:** without attaching, the dashboard shows
   - `! one` with `⚠` — **waiting for you** (Claude is asking for permission). It's sorted
     to the top, and the preview shows Claude's question.
   - `◐ two` — **done, unread** (it answered while you weren't looking).
   - `○ three` — idle.
   - While a session is thinking it shows `●` (running).

5. **Answer it:** select `one`, `Enter`, approve the prompt, then `Ctrl-]`. `one` is now
   `○` (you saw it finish). Attaching to `two` and coming back turns it from `◐` to `○` too.

6. **Close and reopen:** press `q`. The agents keep running — run `harness` again (or close
   the terminal window and open a new one first) and everything is as you left it.
   `harness ls` shows the same statuses as text.

7. **Your Claude settings are untouched.** While a session runs, harness adds its status
   hooks to `.claude/settings.local.json` in that folder. When the last session there ends
   (type `/exit` in each), that file is back exactly as before (or gone, if it didn't exist).
   A copy of your original is kept in `~/.harness/backups/`.

8. **Restart survival:** `harness daemon --stop` stops the background process (and ends the
   agents). Run `harness` again: the sessions are still listed as `stopped`, and the preview
   shows their last screen. (Resuming them arrives in M4.)

## How to try it — M0: sessions that survive

1. **Start Claude Code under harness** (in any project folder):

   ```sh
   cd ~/some/project
   harness new claude
   ```

   Your terminal becomes Claude Code, exactly as if you'd run `claude`. Type something to it.

2. **Detach:** press `Ctrl-]`. You're back at your shell and see a line like
   `[harness: detached from project (a1b2c3). Reattach with: harness attach a1b2c3]`.

3. **List sessions:**

   ```sh
   harness ls
   ```

   It shows your session as `running`.

4. **Close the terminal window entirely** (Cmd-W / quit the terminal app). Open a new one.

5. **Reattach:**

   ```sh
   harness ls                 # find the id
   harness attach a1b2c3      # the id, a unique prefix of it, or the session name
   ```

   You see the same Claude screen you left, and you can scroll up in your terminal to see
   earlier output. Claude is still running and responds when you type. `Ctrl-]` detaches
   again.

Extras:

- `harness new claude -- --model opus` passes everything after `--` to the tool.
- `harness new claude --detach` starts it in the background and just prints the id.
- `harness new claude --name fix-login` gives the session a name you can attach by.
- `harness daemon --stop` stops the background process **and ends all sessions**.
- Files live in `~/.harness/` (socket, logs in `~/.harness/logs/`, saved output in
  `~/.harness/scrollback/`).

## For developers

```sh
cargo build --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

Tests never call a real AI CLI; they use `crates/fakeagent`. Design notes: `CLAUDE.md`,
choices made along the way: `DECISIONS.md`.
