# How we validate harness

The owner doesn't read the code; they judge harness by using it. So a change is done only
when **the tests pass and you have used it yourself, the way the owner will**, and looked
at the result. Tests prove the rules; using it catches what tests don't: a button that
doesn't show, a key that does the wrong thing, a list that jumps.

Every milestone gets both:

1. **Automated tests** at every layer (below), run on every change.
2. **A hands-on check**: start the real daemon, the real dashboard and the real Mac app in
   a sandbox, drive them with the fake agent, and look at screenshots / screen text of
   each acceptance step.

Never use a real AI CLI for either (costs money, not repeatable), and never touch the
owner's `~/.harness` or their tools' config: everything runs under a temporary or
`target/` harness home.

## 1. Automated tests, layer by layer

| What | Where | How |
|---|---|---|
| Rules both UIs share (ordering, Clean up, how board cards move…) | `harness-core` unit tests | Put the rule in `harness-core` (e.g. `listing.rs`, `todo.rs`) so the app and the dashboard can't disagree, and test it there with plain values |
| Storage | `harness-daemon/src/store.rs` tests | In-memory SQLite; a migration test opens an old-version database |
| Dashboard screens | `harness-tui` tests | Render `App` with ratatui's `TestBackend`, snapshot with `insta` (`crates/harness-tui/src/snapshots/`). Key handling: call `App::on_key` and assert the `Action` |
| Mac app logic | `harness-app/src/model.rs` tests | The page only draws the model; every rule (grouping, selection, the board's columns) is Rust and tested here |
| Mac app against the daemon | `crates/harness-app/tests/daemon.rs` | Real daemon + fake agent: the list model, the attach bridge, notifications, create/kill… |
| End to end | `crates/harness/tests/*.rs` | The real `harness` binary and daemon in a temp `HARNESS_HOME`; the dashboard runs in a pseudo-terminal (`TestEnv::terminal_sized`) and the test types keys and waits for text on screen (`wait_for`); git repos are made in temp folders |

Each milestone adds an end-to-end file named after it (`tidy.rs` for M8, `todos.rs` for
M9…) that walks through its acceptance criteria.

### The fake agent

`crates/fakeagent` stands in for every AI CLI. `TestEnv::with_fake_tools()` points
`harness new claude|codex|gemini|opencode` at it through the **real adapters**, and it
fires each CLI's hooks the way that CLI would, so status (running / done / waiting) is real.
Lines it understands: `work N` (busy for N seconds, then done), `ask` (permission prompt),
`lines N`, `exit [C]`, `keyboard` / `kitty N` / `mok N` (the extended keyboard modes Claude
Code switches on: test key handling with these on, the owner uses iTerm2), `mouse`,
`size`, `args`; anything else is echoed. Run with `-p` (like `claude -p`) it writes a
session summary from its stdin instead, so it's also the summarizing CLI in tests (M10). Like Claude Code, a prompt passed as the last
argument (`-p "work 3"`) is its first message. Terminals in tests run `/bin/sh` with a
clean environment (`HARNESS_SHELL_BIN=/bin/sh`).

### Before saying done

```sh
cargo fmt --all
cargo build --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

A changed `insta` snapshot leaves a `.snap.new` file: read the diff, and accept it only if
the change is intended.

## 2. Hands-on: use it like the owner

### The Mac app: `scripts/appcheck.sh`

macOS here has no screen-recording or accessibility permission, so the app is driven
through a test-only hook (cargo feature `automation`) that runs JavaScript in the page and
saves screenshots of it. The script wraps it all:

```sh
scripts/appcheck.sh start             # build, sandboxed daemon in target/appcheck, open the app
eval "$(scripts/appcheck.sh env)"     # this shell now runs `harness` in the sandbox
cd "$(mktemp -d)" && git init -q && harness new claude --detach -p "work 30"
echo "document.querySelector('.tab[data-tab=board]').click();" | scripts/appcheck.sh js
scripts/appcheck.sh shot board        # → target/appcheck/shots/board.png; open it and look
scripts/appcheck.sh size 1100x700     # resize the window (the page itself can't)
scripts/appcheck.sh stop
```

- In the sandbox, `claude`, `codex`, `gemini` and `opencode` are the fake agent; set
  things up with the command line (`harness new …`, `harness todo add …`), then act in the
  page the way a person would: `.click()` on the real buttons, set an input's value and
  dispatch a `keydown` Enter, `dblclick` events, `DragEvent`s with a `new DataTransfer()`.
- Right after `start`, wait a second or two before the first script: one sent while the
  page is still loading is lost.
- Look at every screenshot (read the PNG). Check what the acceptance criteria say *and*
  that nothing else looks off (alignment, cut-off text, a state that doesn't update).
- Confirm effects from the outside too: `harness ls`, `harness todo ls` in the sandbox.
- A script runs in the page's scope: `model` is the last model from Rust, `invoke(...)`
  calls Rust commands, `term` is the terminal. To see a value, put it on screen (e.g.
  `setBanner(String(x))`) and take a shot.
- xterm.js may skip drawing when the window isn't visible; before a shot of the terminal,
  run `term._core._renderService._renderRows(0, term.rows - 1)`.

### The terminal dashboard

The end-to-end tests already run the real dashboard in a pseudo-terminal; when checking a
change by eye, print the screen from a test (`t.visible()`) and read it, at the sizes the
owner uses (e.g. 110×30, and a narrow 80×24). Snapshot files show every screen too.

### Real AI CLIs

Only a **start-only smoke run** when a change touches how a CLI is launched or what the
terminal is switched into (keyboard modes, mouse): start real `claude` in the sandbox,
check it comes up and that `Ctrl-]` gets back to the list, then kill it. Never send it a
prompt.

## 3. Hand over

- `TRY-IT.md`: a "How to try it — Mn" section with the exact steps and commands for the
  owner to check the acceptance criteria themselves.
- `DECISIONS.md`: anything SPEC.md left open and what was chosen.
- Tell the owner in a few lines what's new and how it was checked (tests + what you looked
  at). No technical questions: if something is unclear, reproduce it and decide.
