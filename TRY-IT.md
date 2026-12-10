# harness: how to try it

Step-by-step checks for each milestone, newest first. For an overview of what harness does,
see [README.md](README.md).

## How to try it — M13: real chat

**Before you start (once):** update the command line and the app (this stops the
background process; running sessions stay listed and can be resumed).

```sh
harness daemon --stop
cargo install --path crates/harness
scripts/build-app.sh --install
```

This uses your real Claude Code, so each message costs what it normally would.

1. **The list.** Open the app. Your `hevy` project now opens like a dropdown: the main
   folder first, then each worktree, with its branch, `+added −removed` lines, `↑` for
   commits not pushed yet and a dot when it has uncommitted changes. Sessions sit under the
   checkout they run in.
2. **A chat in a new worktree.** Click **+ New worktree…** under `hevy`, type a branch name
   (say `try-chat`), press Enter. A new chat opens in that worktree with the cursor in the
   box at the bottom.
3. **Ask something.** Type `what does this repo do? keep it short` and press Enter. The
   answer appears word by word, formatted (headings, lists, code blocks with a Copy
   button). The header shows the model, `context 12k / 200k (6%)` and the cost so far.
4. **Edits and commands.** Ask `add a line "hello" at the end of README.md, then run git
   status`. A card asks **Claude wants to edit README.md** with the change shown in
   red/green: click **Allow once**. Then a card for the command: click **Always allow**.
   Each file read, edit and command shows as one line; click the edit line to see its diff,
   click the command line to see its output. In the list, the worktree now shows `+1 −0`.
5. **A question.** Ask `ask me with your question tool which colour I like: red or blue`.
   A card with buttons appears; click one. Claude carries on with your answer.
6. **Queue and Stop.** Ask for something long (`explain every file in src/, one by one`).
   While it works, type `then summarize in one line` and press Enter: it shows above the
   box as *queued*. Click **Stop**: Claude stops, and your queued text comes back into the
   box, unsent.
7. **The box.** Type `@` and a few letters: pick a file. Type `/` at the start: Claude's
   commands are listed. Paste a screenshot (⌘V): it shows as a chip, sent with your
   message. Below the box, change the model or the mode (*Ask before edits*, *Auto*,
   *Accept edits*, *Plan*). Pick **Auto**: Claude runs what's safe by itself and only asks
   about risky steps; the next chat you start is in Auto too.
8. **Open as terminal.** With Claude idle, click **Open as terminal** in the header: the
   same conversation in Claude's own screen. Click **Open as chat** to come back; a line in
   the chat says where you switched.
9. **Past chats.** Right-click the chat → Kill…. It's still listed under its worktree, in
   grey with its date, as a past chat. Click it: the whole conversation is there. Type a
   message: it continues the same conversation and is live again.
10. **Side by side.** Drag another session next to the chat: both work in their panes.
11. **The terminal dashboard.** In a terminal run `harness`, select the chat and press
    Enter: it shows as text with a message line at the bottom. Type a message and press
    Enter. When Claude asks permission, press `1` (allow once), `2` (always) or `3` (deny).
    `Ctrl-]` back to the list.
12. **The sidebar.** Everything is in the side pane: Search, Pages (PR reviews, Board,
    Catch up, MCP servers, New terminal), *Needs you*, then Projects. The icon at the top
    left folds it away. The main folder reads `local · main`; worktrees show a folder icon
    and their branch.
13. **Delete a worktree.** Hover a worktree row and click the trash icon (or right-click →
    Delete worktree…). The dialog says what happens; with uncommitted changes the button
    reads *Delete and lose changes*. Afterwards the folder is gone, its chats are past
    chats, and `git branch` still shows its branch.
14. **Close many at once.** ⌘-click a few sessions: a bar at the bottom says *3 selected ·
    Close…*. Or right-click a project → *Close idle and finished here…*. One dialog lists
    them; untick any you want to keep.
15. **Terminals.** Click **New terminal**: it opens in your home folder and is listed under
    *Terminals*, below the projects, not inside any of them.
16. **Turn chats off (optional).** Click the gear at the bottom left and untick *New Claude
    sessions open as a chat* (or set `"chat": false` in `~/.harness/config.json`): new
    Claude sessions then start in the terminal view. The ⌘N dialog also has an **As a
    chat** checkbox.

## How to try it — M12: PR reviews

**Before you start (once):** update the command line and the app (this stops the
background process; running sessions stay listed and can be resumed).

```sh
harness daemon --stop
cargo install --path crates/harness
scripts/build-app.sh --install
```

You need `gh` logged in (`gh auth status`; if not: `brew install gh`, then `gh auth login`),
and a session open in your `hevy` folder at least once so harness knows where that repo is
cloned (or pick it with **Choose folder…**).

**In the app** (`harness app`):

1. **Open the tab.** Click **Reviews** (or ⌘P). Within a few seconds you see your open PRs
   in two groups: **For me to review** (your review is requested, or you're an assignee)
   and **Mine**. The badge on the tab counts them.

2. **Review all.** Click **Review all (N)**. Rows show ◐ while being reviewed (3 at a
   time; the rest say "waiting"). After a few minutes each has a verdict and a count
   ("1 issue · 1 question", "looks good"), and a notification says "N PRs reviewed — M
   have issues". Nothing appears on GitHub.

3. **Read one.** Click a PR: verdict, what it does, and each finding with its file and line.
   **Open on GitHub** opens the PR in your browser.

4. **Only what changed.** Click **Review all** again: nothing runs (the button says 0). Push
   a commit to one of your PRs, click **Refresh**: that one shows ↻ "new commits since the
   review", and **Review all (1)** reviews only it.

5. **Discuss.** On a reviewed PR, click **Discuss**: a session named "Review hevy#123"
   opens, continuing the reviewer's own conversation, in a separate checkout of the PR.
   Ask "why is that a bug?". Your own `hevy` folder and branches are untouched (`git
   status` there is unchanged).

6. **Post.** Click **Post…**, untick a finding (the text updates) or edit the text, click
   **Post to GitHub**, confirm. It appears on the PR as a comment from you (never an
   approval or "request changes"), and the review says "posted … ago".

7. **No folder.** A PR in a repo harness doesn't know shows **Choose folder…**; pick your
   clone of it (a folder that isn't a clone of that repo is refused with the reason). It's
   asked once per repo.

**In the dashboard** (`harness`): press `P`. Same list; `a` review all, `⏎` read one, `d`
discuss, `p` post (Space unticks findings), `o` open on GitHub, `f` choose folder, `R`
refresh, `Esc` back.

**Settings (optional)**, in `~/.harness/config.json`:
`"review": {"model": "opus"}` to pick the reviewer's model, or `"instructions": "…"` to
replace what it's told (keep the answer format).

## How to try it — M11: side by side

**Before you start (once):** update the command line and the app (this stops the
background process; running sessions stay listed and can be resumed).

```sh
harness daemon --stop
cargo install --path crates/harness
scripts/build-app.sh --install
```

**In the app** (`harness app`), with a Claude session, a Codex session, a second Claude
session and a terminal open (⌘N / ⌘T):

1. **Open four at once.** ⌘-click the four sessions in the list, right-click one →
   **Open 4 Side by Side**. They show in a 2×2 grid, each live, with its own header (name,
   status, Summarize, MCP, ✕).

2. **Type into each.** Click a pane: it gets a blue edge and your keys. Give each agent a
   prompt; run something long in the terminal (e.g. `ping -c 30 localhost`). All four keep
   updating while you type in one. ⌥⌘ + an arrow key moves to the pane next to it.

3. **Answer a question in one pane.** When an agent asks for permission, click its pane
   and answer; the others carry on. No notification pops up for a session you can see.

4. **Resize.** Make the window smaller and bigger: each session reflows to its own pane
   (in the terminal, `stty size` shows its pane's size). Drag the lines between the panes;
   double-click a line to make them equal again.

5. **Close a pane.** Click ✕ on one (or ⌘W for the one with the blue edge): the other
   three fill the space, and the closed session is still running in the list.

6. **Quit and reopen** (⌘Q, then `harness app`): the same three panes are back, same
   sizes.

7. **Other ways in.** Right-click a session that isn't showing → **Open Beside**. Or drag a
   session from the list onto a pane: it opens beside it ("Open beside"), or, with four
   open, takes that pane's place ("Show it here"). Clicking a session in the list shows it
   in the pane with the blue edge.

8. **Back to one.** Close panes until one is left: the app looks as it did before.

## How to try it — M10: catch up

**Before you start (once):** update the command line and the app (this stops the
background process; running sessions stay listed and can be resumed).

```sh
harness daemon --stop
cargo install --path crates/harness
scripts/build-app.sh --install
```

Summaries are written by Claude Code (`claude -p`), so they use your Claude account like any
prompt does. They're only written when you press the button. To use a cheaper model for
them, add this to `~/.harness/config.json`:

```json
{ "summarize": { "model": "haiku" } }
```

**In the app** (`harness app`):

1. Have three agents in one project: one that has finished, one asking you a question
   (e.g. a permission prompt), one still working.

2. **Summarize the project.** Click **Summarize** next to the filter box (or ⇧⌘S). A panel
   covers the terminal: one card per session, newest activity first, each saying
   "summarizing…" until its summary comes in: **Asked**, **Did**, **Now**, **Needs you**.
   The one asking you something is red, with what it needs; the header says "1 needs you".
   You can tell what each one did without opening it.

3. **Press it again right away** (**Summarize again**): the ones that haven't printed
   anything since are there instantly. The one still working says "updating…" (its last
   summary stays up, dimmed) and is redone. A card saying "it has printed more since" is
   older than what the session did after it.

4. **Open one.** Click a session's name in the panel: the panel closes and you're in that
   session. **Esc** or **Close** closes the panel.

5. **Just one session.** **Summarize** in a session's header (or ⌥⌘S): its summary in a
   box over the top of the terminal.

6. **If something's wrong** (Claude Code not installed, not logged in, too slow), that
   session's card says why in red; the others still work.

7. **The list's width.** Drag the line between the session list and the terminal: wider
   (up to half the window) or narrower (down to what the Sessions/Board tabs need). Quit
   the app (⌘Q) and open it again: same width. Double-click the line: back to normal.

**In the dashboard** (`harness`):

8. **S** shows the catch-up screen for the current project tab: the same summaries, one
   block per session. `↑↓` select, `Enter` opens the selected session to type into, `S`
   again redoes only what changed, `Esc` back. **s** on the list does just the selected
   session.

9. **Acceptance:** with three agents in a project (one finished, one asking a question, one
   still working), press Summarize: without opening any of them you can tell what each did
   and that one is waiting for your answer. Press it again right away: instant (only the
   working one is redone). Drag the list wider, quit and reopen the app: still that wide.

## How to try it — M9: the board

**Before you start (once):** update the command line and the app (this stops the
background process; running sessions stay listed and can be resumed). To-dos you already
added are kept: they become cards.

```sh
harness daemon --stop
cargo install --path crates/harness
scripts/build-app.sh --install
```

**In the app** (`harness app`):

1. **The tab.** At the top of the sidebar: **Sessions | Board**. Click **Board** (or ⌘B).
   Four columns: **To do**, **In progress**, **To review**, **Done**. The number on the tab
   is how many cards aren't done; it turns yellow when one is waiting for review.

2. **Add cards.** **+ Add a card** at the bottom of a column, type, Return. The box stays
   open for the next one; Esc closes it. Click a card to edit it: title, **notes** (several
   lines) and **project** (pick one, choose any folder, or "No project" for your own
   stuff). Delete is in there too.

3. **Filter.** The buttons at the top: **All**, one per project (with its colour), **No
   project**. A card added while a project is selected gets that project.

4. **Move cards.** Drag a card up or down, or into another column. Keys: arrows select,
   Return opens, Space marks done (or not done), ⌫ deletes.

5. **Start an agent.** Hover a card and click **▶ Start** (or **▶ Start agent** in its
   window). The usual new-session window opens, filled in: the title and notes are the
   first prompt, the session is named after the card, the folder is the card's project.
   Tick **In a new git worktree** if you like, then **Start**. You stay on the board: the
   card moves to **In progress** with the agent's name under it (● green = working), then
   to **To review** by itself when the agent finishes. Click the agent's name to jump to
   it. Drag the card to **Done** when you're happy.

6. **Kill its agent before it's done** (Sessions tab, right-click → Kill): the card goes
   back to **To do** and can be started again. A card in Done stays there.

**In the dashboard** (`harness` in iTerm2):

7. The session list's header says **T board (5)**. **T** opens the board, full screen.
   `←→↑↓` select, `a` add, `e` edit (title, notes, project: Tab between them, ←→ picks
   the project), `H`/`L` move to the column on the left/right, `K`/`J` up/down, `space`
   done, `x` delete, `Enter` start an agent (on a started card: go to it), `w` start in a
   worktree, `p` show one project's cards (again for the next), `C` clear done, `Esc` back.

**From the command line** (in any folder of a project):

```sh
harness todo add "update the changelog"           # tagged with this project
harness todo add --personal "call the accountant" # no project
harness todo ls                                   # the board, with each card's number
harness todo done 12                              # card #12 to Done
harness todo move 12 review                       # or: todo, doing, review, done
```

8. **Acceptance:** add a few cards in the app, some with a project and some without. Start
   one in a worktree and watch it go to *In progress*, then *To review* when the agent
   finishes; drag it to *Done*. Run `harness todo add "…"` in a project folder: it appears
   in the app and the dashboard within a second. Kill a started card's agent: the card is
   back in *To do*.

## How to try it — M8: tidy up

**Before you start (once):** update the command line and the app (this stops the
background process; running sessions stay listed and can be resumed).

```sh
harness daemon --stop
cargo install --path crates/harness
scripts/build-app.sh --install
```

**In the app** (`harness app`):

1. **Name and project in ⌘N.** The new-session window has a **Name** box (leave it empty
   for the usual automatic name) and a **Project** list with every project that has
   sessions. Pick one and the folder fills in; type or **Choose…** another folder and it
   says **Other folder**. Give a session a name and a first prompt: it keeps your name.

2. **Select several.** ⌘-click sessions to add or remove them (the selected one joins in),
   Shift-click to select a range. Selected rows get a blue edge and a **"3 selected"** bar
   appears under the list. After a ⌘-click the list has the keys: **⌘A** selects every
   session in that project, **⌫** kills the selection, **Esc** clears it. A plain click
   goes back to one session.

3. **Kill them in one go:** **Kill 3…** in the bar, ⌫, or right-click → **Kill 3
   Sessions…**. One window lists them, each with a tick: untick any you want to keep, then
   **Kill**. If any has a worktree, **Also delete their worktree folders** is ticked; a
   worktree with uncommitted changes is kept anyway and the window says which one and why.
   Branches are always kept.

4. **Clean up:** each project's header has a **Clean up** button (when there's something
   to clean). It proposes every session that has ended, every closed terminal, and every
   agent that is idle and already read. Never one that's working, waiting for you, or has
   an unread result. Untick what you want to keep, then **Kill**.

**In the dashboard** (`harness` in iTerm2):

5. **n** has two new rows: **Name** (type one, or leave it) and **Project** (←/→ picks a
   project and fills in the folder; "other folder" when you've typed another).

6. **Space** marks the selected session (a `✓` in front of it); mark a few, then **x** kills
   them all with one confirm (space unticks one there, **w** toggles deleting worktrees).
   **Esc** clears the marks; switching project clears them too, so `x` never kills
   something you can't see.

7. **C** opens Clean up for the current project, same rules as the app.

**From the command line:** `harness kill <id> <id> …` kills several at once
(`--delete-worktree` too); it says which ones it couldn't do.

8. **Acceptance:** with 6 sessions in a project (2 running, 2 ended, 1 idle, 1 closed
   terminal), Clean up proposes exactly the 4 that aren't running; untick one and confirm:
   the other 3 are gone in both the app and the dashboard. Select 2 sessions with ⌘-click
   and kill them with one confirm. A worktree with uncommitted changes survives a bulk
   kill and you're told why.

## How to try it — M7: the Mac app

**Before you start (once):** stop the old background process, install the new command
line, then build and install the app. Stopping the background process ends any sessions
that are still running (they stay listed and can be resumed).

```sh
harness daemon --stop
cargo install --path crates/harness
scripts/build-app.sh --install
```

The last command takes a minute or two the first time. It puts **harness.app** in
/Applications (or ~/Applications) with the harness icon. Run it again whenever you update
harness; it quits the running app first, which never stops a session.

1. **Open it:** `harness app` (or harness from Spotlight / the Dock). The first time, macOS
   asks whether harness may send notifications: click **Allow**. If the background process
   wasn't running, the app starts it.

2. **The list.** On the left, every session grouped by project (click a project's name to
   fold it), "needs me" first, with the same dots as the dashboard (`!` waiting, `●`
   running, `◐` done, `○` idle, `·` stopped) and terminals under their own **TERMINALS**
   heading with `❯`. A project with a session waiting for you says **"1 waiting"** in red.

3. **Click a session** and type: it's the agent's real screen on the right (colours,
   cursor, its own input box). Ctrl-C, Esc, Shift-Tab, the arrows and Shift-Enter (new
   line in Claude) all reach the agent. Only ⌘ shortcuts belong to the app. No focus mode,
   no Ctrl-].

4. **Scroll and copy.** Run something long, then scroll up with the trackpad: the whole
   history is there (up to the last 10,000 lines), also for sessions you just switched to.
   Drag to select text and ⌘C; ⌘V pastes into the agent. When an agent uses the mouse
   itself (Codex, or Claude Code's full-screen views), the trackpad goes to the agent; hold
   **Option** while dragging to select text there. ⌘-click opens a link.

5. **Resize the window:** the agent redraws to fit (Claude's input box gets wider/narrower).

6. **New session: ⌘N** (or **+ New session**). Pick the tool, optionally a model and a
   first prompt (Enter starts it, Shift-Enter is a new line), a folder (**Choose…** opens
   the Mac folder picker) and **In a new git worktree** if you want. It starts and shows
   up selected. **⌘T** (or **+ Terminal**) opens a terminal in the current project.

7. **Rename:** double-click a session's name, type, Enter (Esc cancels). Or right-click →
   Rename…. **Kill:** right-click → Kill… asks first (with "Kill and delete worktree" for
   worktree sessions). An ended terminal is removed without asking.

8. **Find and jump:** ⌘F filters the list (Esc clears it). ⌘1–⌘9 jump to the session
   with that number (shown at the right of each row), ⌘↑ / ⌘↓ go to the previous / next.

9. **MCP: ⌘M** (or the **MCP** button). The same table as the dashboard's MCP screen.
   Click a server for its tools, where it's configured and the full error; **Re-check**
   runs the checks again. **Done**, Esc or ⌘0 goes back. Under each agent, the MCP bar shows
   that session's servers.

10. **Notifications:** switch to another app and let an agent ask a permission question
    or finish: a Mac notification appears. Click it: the app comes forward on that
    session. No notification for the session you're looking at while the app is in front.
    The **Dock icon** shows a red number: how many sessions are waiting for you.

11. **App and dashboard together:** in iTerm2 run `harness`. Same sessions, same status.
    Type into a session in one and watch it in the other. The session takes the size of
    whichever opened or resized it last; clicking back into the app sizes it to the app
    again.

12. **Quitting never stops an agent:** ⌘Q, then `harness ls`: everything is still running.
    Reopen with `harness app`: same sessions, same history. Closing the window with the red
    button keeps the app in the Dock (notifications keep coming); click the Dock icon to
    bring it back.

13. **A stopped session** (after `harness daemon --stop` or a reboot) shows its last screen
    with a **Resume** button (terminals: **Restart**); the agent picks up its conversation
    where it left off.

14. **Acceptance:** use only the app for a workday. With 3 sessions open (Claude + Codex +
    a terminal), give each a prompt, answer a permission question, scroll back through a
    long Claude answer with the trackpad and copy part of it, rename one and kill one. Quit
    the app and reopen it: everything is still running, and `harness` in iTerm2 shows the
    same sessions with the same status. A notification for a waiting session takes you to
    it.

**If something's off:** the app's log is `~/.harness/logs/app.log.<date>`. If the app says
the background process isn't running, its **Start it** button starts it.

## How to try it — M6: plain terminals

**Before you start (once):** stop the old background process and install the new build.
This ends any sessions that are still running. (They stay listed; Enter resumes them.)

```sh
harness daemon --stop
cargo install --path crates/harness
```

1. **Open a terminal.** In a project folder run `harness` and press **`t`**. The right pane
   becomes your usual shell (your zsh prompt, in the project's folder) and you're typing
   into it straight away (thick cyan border, `✎ TYPING`). On the left, below the agents,
   there's a **`─ terminals ─`** heading with `❯ <folder name>   zsh`.

2. **Use it.** Run `git status`, then `sleep 30; echo done`.

3. **Switch to an agent and back.** `Ctrl-]`, `↑` to an agent, Enter, type something to
   it. Then `Ctrl-]`, `↓` to the terminal, Enter: your `git status` is still there, and
   `done` appears once the 30 seconds are up. You get no notification or bell when a
   terminal's command finishes, and terminals never move up the list.

4. **Full-screen programs and colours.** In the terminal run `vim README.md`: it fills the
   pane, the cursor moves with the arrow keys, `:q` brings your prompt back. `ls -G` shows
   folders in colour, and `git log` shows coloured commits (`q` leaves it). Press
   `Ctrl-]` then `f` for full screen, `Ctrl-]` to come back.

5. **It survives closing the dashboard.** Press `Ctrl-]`, then `q`. Run `harness` again:
   the terminal is still listed; Enter and its history is all there.

6. **From the command line.** `harness new shell` opens a terminal in the current folder
   and attaches to it. `Ctrl-]` detaches; `harness ls` lists it with the status `alive`;
   `harness attach <id>` (the id from `harness ls`) goes back in.

7. **Rename, filter, kill.** `r` renames it (the default name is the folder's name).
   `/zsh` or `/terminal` filters the list down to terminals. The MCP bar under a terminal
   says *"a terminal has no MCP servers"*.

8. **When the shell ends.** Type `exit` in a terminal. The dashboard says
   *"<name>: the shell exited (x removes it)"* and its `❯` turns grey. Now `x` removes it
   at once, without asking (Enter would start a new shell in it instead).

9. **After a restart.** Open a terminal and run `echo hello`. Quit the dashboard
   (`Ctrl-]`, `q`), run `harness daemon --stop` (as after an update), then `harness`. The terminal is back by itself: a new shell in
   the same folder, with the old output above a grey `── new shell ──` line. Anything
   that was running in it (a dev server) was stopped and has to be started again.

10. **Acceptance:** from the dashboard press `t`, run `git status` and
    `sleep 30; echo done`, switch to an agent and type into it, switch back: the terminal
    still has your history. Close the dashboard, reopen it: the terminal is still there.
    `vim`, `ls -G` and `git log` look as they do in a normal iTerm2 tab.

## How to try it — M5: one screen

**Before you start (once):** stop the old background process and install the new build.
This ends any sessions that are still running. (They stay listed; Enter resumes them.)

```sh
harness daemon --stop
cargo install --path crates/harness
```

1. **Type into an agent without leaving the dashboard.** In a project folder run
   `harness`, select a session and press **Enter** (or `i`). The right pane becomes the
   agent itself: its real screen, colours and cursor. You can tell keys now go to the
   agent because
   - the pane's border turns into a thick **cyan** line,
   - its header says **`✎ TYPING`**,
   - the bottom bar says *"✎ typing into <name> · Ctrl-] back to list · Ctrl-] f full
     screen"*.

   Type a prompt, use arrow keys, Esc, Ctrl-C, paste: everything goes to the agent, exactly
   as in a full-screen attach. The session list stays visible on the left, and its dots
   keep updating while you type.

2. **Back to the list: `Ctrl-]`.** The border goes back to normal and the dashboard keys
   work again (`r` rename, `x` kill, `n` new, `/` filter, ↑/↓, tabs…). The agent keeps
   running.

3. **Switch to another agent:** `Ctrl-]`, then `↓`/`↑` to pick another session (the
   arrows only move the selection, however fast you press them), then Enter to type into
   it.

4. **Full screen when you want it:** `f` on the list (or `Ctrl-]` then `f` while typing)
   gives the whole terminal to the agent; `Ctrl-]` comes back. If you zoomed in from
   typing, you come back typing; from the list, back to the list.

5. **The agent fits the pane.** Resize the iTerm2 window while typing into Claude Code or
   Codex: it redraws to the new pane size (Claude's input box gets wider/narrower). In
   full screen it uses the whole window, and it's back to pane size when you return.
   Sessions you start from the dashboard start at pane size.

6. **Scroll back:** the mouse wheel over the pane scrolls the session's history (the
   header shows *"↑ N lines up"*); typing jumps back to the bottom. Agents that use the
   mouse themselves (Codex) get the wheel and clicks instead, so Codex scrolls its own
   transcript. Because the dashboard now uses the mouse, selecting text with the mouse
   needs **Option** held down in iTerm2.

7. **No double notifications:** the session you're typing into counts as attached: no
   notification or bell for it, and when it finishes while you watch it shows `○` (seen),
   not `◐`. Other sessions still notify.

8. **Prefer the old behaviour?** Put `"enter": "full-screen"` in `~/.harness/config.json`:
   Enter attaches full screen again, and `i` still types into the pane. (`"enter":
   "pane"` is the default.)

9. **Acceptance:** with 3 sessions open (e.g. 2 Claude + 1 Codex: `n`, pick the tool,
   Enter), give each a prompt, answer a permission question, rename one and kill one, all
   without leaving the dashboard screen. Claude Code and Codex should look and behave as
   they do on their own: input box, colours, cursor, resizing the window.

## How to try it — M4: daily driver

**Before you start (once):** stop the old background process and install the new build.
This ends any sessions that are still running. (They'll be listed as stopped afterwards,
and you can resume them with Enter. That's step 6.)

```sh
harness daemon --stop
cargo install --path crates/harness
```

1. **Start sessions from the dashboard.** In a project folder run `harness`, then press `n`.
   A dialog asks for the **tool** (`←`/`→`), a **model** (optional), a **first prompt**
   (optional) and the **folder** (your current project; change it to start somewhere else).
   `↑`/`↓` or Tab moves between fields, Enter starts it, Esc cancels.
   - With a prompt, e.g. *"list the TODOs in this repo"*, you stay on the dashboard. The
     session is **named after the prompt** and shows `●` while it works.
   - Without a prompt you're attached straight away. The **first thing you ask** becomes its
     name (check it after `Ctrl-]`).

2. **Parallel agents without collisions:** press `w`. This is the same dialog plus a branch
   name (leave it empty for `harness/<id>`). harness creates a git worktree on a new branch
   under `~/.harness/worktrees/` and starts the agent there. The session sits in the **same
   project tab** as your repo, and its preview header shows `⎇ <branch>`. Check with:

   ```sh
   git worktree list
   ```

   From the shell: `harness new claude --worktree` (or `--worktree my-branch`).

3. **Rename, filter, kill.**
   - `r` renames the selected session.
   - `/` filters the list as you type (name, tool or branch). Enter keeps the filter, Esc
     clears it.
   - `x` asks, then stops the session and removes it from the list. On a worktree session
     it offers `y` (keep the worktree) or `d` (delete the worktree). harness won't delete a
     worktree with uncommitted changes, and it never deletes the branch.
   - `?` lists every key.
   - From the shell: `harness rename <id|name> "new name"`, `harness kill <id|name>`.

4. **Project tabs:** sessions are grouped by repository, and `←`/`→` (or Tab) switches.
   Start a session with the folder set to another project and a tab appears for it. A tab
   shows `!` when one of its sessions is waiting for you.

5. **Notifications.** Start a session with a short prompt (`n`, prompt *"what is 2+2?"*,
   Enter) and stay on the dashboard, or attach to a *different* session. When it finishes
   you get a **macOS notification** ("harness · <project>: … is done") and a **terminal
   bell**. You get the same when a session starts waiting for your permission. Nothing
   fires for the session you're attached to.
   - If no banner appears, allow notifications for your terminal app (iTerm2) in System
     Settings → Notifications.
   - To switch either one off, put this in `~/.harness/config.json`:
     `{"notifications": {"bell": false, "os": false}}`.

6. **Resume after a restart** (or reboot). Simulate one:

   ```sh
   harness daemon --stop
   harness
   ```

   Your sessions are still listed, dimmed with `·`, with their last screen in the preview,
   and the key bar says `⏎ resume`. Press Enter: harness runs the tool's own resume command
   (e.g. `claude --resume <id>`) in the same folder and attaches. You're back in the same
   conversation, under the same name. `harness attach <name>` does the same from the shell.
   The same works for a session whose agent exited (e.g. you typed `/exit`).

7. **Acceptance:** use `harness` instead of plain terminal tabs for a full workday.

## How to try it — M3: MCP servers

**Before you start (once):** stop the old background process and install the new build.
This ends any sessions that are still running.

```sh
harness daemon --stop
cargo install --path crates/harness
```

1. **See every MCP server you've configured**, across Claude Code, Codex, Gemini CLI and
   OpenCode, from one of your project folders:

   ```sh
   cd ~/some/project
   harness mcp
   ```

   It waits for the checks (a few seconds; up to 30 s for a server started through
   `npx`/`uvx` that's being downloaded) and prints a table: name, status, tool count, type
   (stdio / http / sse), command or URL, which tool + scope it comes from, and how long the
   check took. Under it, the exact config file for each server. Status is
   - `✓ ok` — it started (or answered) and listed its tools,
   - `⚠ needs auth` — it wants a login (e.g. Sentry, Linear). harness never logs in for you
     and doesn't use the login your tool saved, so these stay ⚠ even if they work in Claude,
   - `✗ failing` — with the error underneath,
   - `– off` — switched off in that tool's config (not checked).

   Servers that come with Claude Code plugins show up as `plugin:<plugin>:<server>` (e.g.
   `plugin:figma:figma`), as in Claude. Compare with `claude mcp list` / `codex mcp list`:
   the same servers, except the connectors attached to your claude.ai account (`claude.ai
   Gmail` etc.), which aren't stored in any file harness can read.
   `harness mcp --tools` also lists each server's tools.

2. **A deliberately broken server shows ✗ with its error.** In a throwaway folder (this
   doesn't touch your real config):

   ```sh
   mkdir -p /tmp/mcp-test && cd /tmp/mcp-test
   echo '{"mcpServers": {"broken-db": {"command": "sh", "args": ["-c", "echo cannot reach the database >&2; exit 1"]}}}' > .mcp.json
   harness mcp
   ```

   `broken-db` shows `✗ failing`, and under it *"the server exited … before answering"* and
   *"cannot reach the database"*. (Delete the folder afterwards: `rm -rf /tmp/mcp-test`.)

3. **In the dashboard:** start a session and open the dashboard.

   ```sh
   cd ~/some/project
   harness new claude --detach
   harness
   ```

   The **MCP bar** (above the keys) shows the servers *that session* loads, e.g.
   `✓ github (42)  ⚠ sentry (needs auth)  ✗ local-db`. Select a Codex session and it shows
   Codex's servers instead.

4. **The MCP screen:** press `m`. Every server from every tool, in a table, with a summary
   line (`12 servers · 9 ok · 1 needs auth · 2 failing`). `↑`/`↓` to select, `Enter` shows a
   server's details: where it's configured, which sessions use it, its tools (name +
   description), or the full error if it's failing. `R` re-runs every check. `Esc` goes
   back (twice to get back to the sessions).

5. **Your MCP config is never edited.** harness only reads `~/.claude.json`, `.mcp.json`,
   `~/.codex/config.toml`, `~/.gemini/settings.json`, OpenCode's `opencode.json` etc. Checks
   run when the background process starts, every 10 minutes, and when you press `R` (or run
   `harness mcp --refresh`).

## How to try it — M2: any AI tool

**Before you start (once):** stop the old background process and install the new build.
This ends any sessions that are still running.

```sh
harness daemon --stop
cargo install --path crates/harness
```

1. **Start one Claude and one Codex session** in the same project folder:

   ```sh
   cd ~/some/project
   harness new claude --detach --name claude
   harness new codex  --detach --name codex -- -a untrusted
   harness
   ```

   (`-- -a untrusted` is passed to Codex and makes it ask before running commands, so you
   can see "waiting".) Both show up in the dashboard, side by side. (If Codex has never been used in this
   folder, its preview shows Codex asking whether to trust the folder: attach with `Enter`,
   answer it, `Ctrl-]`.)

2. **Give both work, then leave them.** Attach to `codex` (`Enter`), ask something that
   needs approval, e.g. *"run the shell command `touch harness-test.txt`"*. Press `Ctrl-]`
   right after sending it. Attach to `claude`, ask *"what is 2+2? answer in one
   word"*, `Ctrl-]` straight away.

3. **Check the acceptance:** without attaching, the dashboard shows
   - `! codex` with `⚠` — waiting for your approval (sorted to the top),
   - `◐ claude` — done, unread,
   - `●` while either one is still thinking.

   Approve Codex's request (`Enter`, approve, `Ctrl-]`): `codex` goes back to `●` while it
   works and then `◐`/`○`. `harness ls` shows the same as text.

4. **Your config files are untouched.** Codex's status hooks are passed on its command line
   when harness starts it. Nothing is written to `~/.codex/` or to your project. You won't
   see Codex's "Hooks need review" prompt either: harness tells Codex to trust exactly its own
   hooks and nothing else.

5. **Gemini CLI and OpenCode** (if you have them) work the same way:

   ```sh
   harness new gemini --detach
   harness new opencode --detach
   ```

   Their status hooks go into a private file under `~/.harness/run/` that's deleted when the
   session ends; your `.gemini/` and OpenCode config aren't touched. (Gemini skips hooks in
   folders it doesn't trust; the dot then shows activity instead — `●` while output is
   changing.)

6. **Model and first prompt** work for every tool, in its own syntax:

   ```sh
   harness new codex --model gpt-5.5 --prompt "explain this repo in 3 bullets"
   harness new claude -m opus -p "list the TODOs in this folder"
   ```

7. **Your own tools:** add them to `~/.harness/config.json`, e.g.

   ```json
   {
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

   Then `harness new aider`. Only `command` is required. Custom tools show `●` while they
   print output and `○` when quiet (they can't report waiting/done).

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
   shows their last screen. (Since M4, Enter resumes them.)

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

- `harness new claude -- --verbose` passes everything after `--` to the tool.
- `harness new claude --detach` starts it in the background and just prints the id.
- `harness new claude --name fix-login` gives the session a name you can attach by.
- `harness daemon --stop` stops the background process **and ends all sessions**.
- Files live in `~/.harness/` (socket, logs in `~/.harness/logs/`, saved output in
  `~/.harness/scrollback/`).

