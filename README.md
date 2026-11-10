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
