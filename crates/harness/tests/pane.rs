//! M5 end-to-end tests: typing into agents in the dashboard's right pane. The real
//! `harness` binary runs in a pseudo-terminal (playing the user's terminal), with the fake
//! agent standing in for Claude Code / Codex.

mod common;

use common::*;
use harness_tui::dashboard::{pane_bounds, pane_size};
use serde_json::Value;
use std::time::Duration;

const ROWS: u16 = 30;
const COLS: u16 = 110;

fn new_detached(env: &TestEnv, tool: &str, name: &str) -> String {
    let out = env.cmd(&["new", tool, "--detach", "--name", name]);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn session(env: &TestEnv, id: &str) -> Value {
    env.sessions()
        .into_iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no session {id}"))
}

fn attached(env: &TestEnv, id: &str) -> u64 {
    session(env, id)["attached"].as_u64().unwrap()
}

/// The text in the pane's terminal area of a `cols` x `rows` dashboard.
fn pane_text(t: &Terminal, cols: u16, rows: u16) -> String {
    let (x, y, w, h) = pane_bounds(cols, rows).unwrap();
    t.with_screen(|s| {
        s.rows(x, w)
            .skip(y as usize)
            .take(h as usize)
            .collect::<Vec<_>>()
            .join("\n")
    })
}

/// The last line in the pane that contains `needle`.
fn last_line_with(t: &Terminal, cols: u16, rows: u16, needle: &str) -> Option<String> {
    pane_text(t, cols, rows)
        .lines()
        .rfind(|l| l.contains(needle))
        .map(|l| l.trim_end().to_string())
}

fn wait_pane(t: &Terminal, cols: u16, rows: u16, needle: &str) {
    wait_until(&format!("{needle:?} in the pane"), || {
        pane_text(t, cols, rows).contains(needle)
    });
}

/// Select session `name` in the list.
fn select(t: &mut Terminal, name: &str) {
    t.type_text("kkkkkkkk");
    let want = format!("PREVIEW: {name} (");
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(250));
        if t.visible().contains(&want) {
            return;
        }
        t.type_text("j");
    }
    t.wait_for(&want);
}

/// Select session `name` and start typing into it.
fn focus(t: &mut Terminal, name: &str) {
    select(t, name);
    t.type_text("\r");
    t.wait_for("✎ TYPING");
    t.wait_for(&format!(" {name} ("));
}

fn leave(t: &mut Terminal) {
    t.type_text("\x1d");
    t.wait_gone("✎ TYPING");
}

#[test]
fn type_into_agents_with_the_list_in_view() {
    let env = TestEnv::new();
    let alpha = new_detached(&env, "fakeagent", "alpha");
    let beta = new_detached(&env, "fakeagent", "beta");
    let mut t = env.terminal_sized(&[], ROWS, COLS);
    t.wait_for("SESSIONS");
    t.wait_for("⏎ type");

    focus(&mut t, "alpha");
    t.wait_for("typing into alpha");
    t.type_text("hello pane\r");
    wait_pane(&t, COLS, ROWS, "echo: hello pane");
    // The list stays in view the whole time.
    let screen = t.visible();
    assert!(
        screen.contains("SESSIONS") && screen.contains("alpha") && screen.contains("beta"),
        "{screen}"
    );
    // Typing into a session counts as attached to it.
    wait_until("alpha attached", || attached(&env, &alpha) == 1);
    assert_eq!(attached(&env, &beta), 0);

    // Ctrl-] gives the keys back to the list; the agent keeps running.
    leave(&mut t);
    t.wait_for("PREVIEW: alpha");
    wait_until("alpha detached", || attached(&env, &alpha) == 0);
    assert_eq!(session(&env, &alpha)["state"]["state"], "running");
    // Dashboard keys work as before: rename from the list.
    t.type_text("r");
    t.wait_for("Rename session");
    t.type_text("\x15first\r");
    t.wait_for("PREVIEW: first");

    // `i` types into it too, and what was typed before is still there.
    t.type_text("i");
    t.wait_for("✎ TYPING");
    wait_pane(&t, COLS, ROWS, "echo: hello pane");
    // Keys typed right behind the one that focuses the pane reach the agent.
    leave(&mut t);
    select(&mut t, "beta");
    t.type_text("\rquick\r");
    t.wait_for("typing into beta");
    wait_pane(&t, COLS, ROWS, "echo: quick");
    leave(&mut t);

    // q quits the dashboard; agents keep running.
    t.type_text("q");
    assert!(t.wait_exit().success());
    for id in [&alpha, &beta] {
        assert_eq!(session(&env, id)["state"]["state"], "running");
    }
}

#[test]
fn keys_reach_the_agent_byte_for_byte() {
    let env = TestEnv::new();
    new_detached(&env, "fakeagent", "keys");
    let mut t = env.terminal_sized(&[], ROWS, COLS);
    focus(&mut t, "keys");
    t.type_text("keys\r");
    wait_pane(&t, COLS, ROWS, "keys>");
    for (typed, seen) in [
        ("\x1b[A", "\\x1b[A"),               // arrow key
        ("\x1bOA", "\\x1bOA"),               // arrow key, application mode
        ("\x1b[97;5u", "\\x1b[97;5u"),       // kitty Ctrl-A
        ("\x1b[27;5;99~", "\\x1b[27;5;99~"), // modifyOtherKeys Ctrl-C
        ("\x1bx", "\\x1bx"),                 // Alt-x
        ("\x03", "\\x03"),                   // Ctrl-C (to the agent, not harness)
        ("\x1b", "\\x1b"),                   // Esc
        ("é", "\\xc3\\xa9"),                 // UTF-8
        (
            "\x1b[200~two\rlines\x1b[201~",
            "\\x1b[200~two\\x0dlines\\x1b[201~",
        ), // paste
        ("\x1b[I", "\\x1b[I"),               // focus report
        ("q", "q"),                          // harness's own keys go to the agent
    ] {
        t.type_text(typed);
        // The newest `key:` line must be exactly this key (`key: \x1b` alone would also
        // match earlier lines, and the next key would then arrive glued to the Esc).
        let want = format!("key: {seen}");
        wait_until(&format!("{want:?} in the pane:\n{}", t.visible()), || {
            last_key_line(&t).as_deref() == Some(want.as_str())
        });
    }
    t.type_text(".");
    wait_pane(&t, COLS, ROWS, "keys done");
    assert!(t.visible().contains("SESSIONS"));
    leave(&mut t);
}

/// The last `key: …` line the fake agent printed in the pane (without the pane's border).
fn last_key_line(t: &Terminal) -> Option<String> {
    t.visible()
        .lines()
        .filter_map(|l| {
            let at = l.find("key: ")?;
            Some(
                l[at..]
                    .split(['│', '┃'])
                    .next()
                    .unwrap_or("")
                    .trim_end()
                    .to_string(),
            )
        })
        .next_back()
}

/// Real agents switch the terminal into extended keyboard modes (Claude Code: kitty
/// flags 5 and modifyOtherKeys 2; Codex: kitty flags 5). The pane must put the real terminal
/// into the same mode, so keys are encoded as the agent expects, and still catch Ctrl-] in
/// whatever encoding the terminal then uses.
#[test]
fn ctrl_bracket_leaves_the_pane_in_every_keyboard_mode() {
    let env = TestEnv::new();
    new_detached(&env, "fakeagent", "modes");
    let mut t = env.terminal_sized(&[], ROWS, COLS);
    t.wait_for("PREVIEW: modes");
    for (round, (mode, confirm, mirrored, detach)) in [
        ("plain", "keyboard plain", "", "\x1d"),
        ("kitty 1", "kitty 1 on", "\x1b[>1u", "\x1b[93;5u"),
        ("kitty 3", "kitty 3 on", "\x1b[>3u", "\x1b[93;5:1u"),
        ("kitty 5", "kitty 5 on", "\x1b[>5u", "\x1b[93::93;5u"),
        ("kitty 31", "kitty 31 on", "\x1b[>31u", "\x1b[93;5u"),
        (
            "mok 2",
            "modifyOtherKeys 2 on",
            "\x1b[>4;2m",
            "\x1b[27;5;93~",
        ),
        (
            "keyboard",
            "keyboard modes on",
            "\x1b[>5u\x1b[>4;2m\x1b[?1004h",
            "\x1b[93::93;5u",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        // What the pane shows since this round started.
        let marker = format!("echo: round {round}");
        let this_round = |t: &Terminal| {
            let pane = pane_text(t, COLS, ROWS);
            match pane.rfind(&marker) {
                Some(i) => pane[i..].to_string(),
                None => String::new(),
            }
        };
        let wait_round = |t: &Terminal, needle: &str| {
            wait_until(&format!("{mode}: {needle:?}"), || {
                this_round(t).contains(needle)
            })
        };
        t.type_text("\r");
        t.wait_for("✎ TYPING");
        t.type_text(&format!("round {round}\r"));
        wait_round(&t, &marker);
        let mark = t.raw_len();
        t.type_text(&format!("{mode}\r"));
        wait_round(&t, confirm);
        // The agent's mode is mirrored onto the real terminal.
        wait_until(
            &format!("{mode}: {mirrored:?} sent to the terminal"),
            || t.raw_since(mark).contains(mirrored),
        );
        t.type_text("keys\r");
        wait_round(&t, "keys>");

        let mark = t.raw_len();
        t.type_text(detach);
        t.wait_gone("✎ TYPING");
        // The dashboard's own keyboard mode is back: kitty stack popped, modifyOtherKeys
        // off.
        wait_until(&format!("{mode}: keyboard reset"), || {
            let raw = t.raw_since(mark);
            raw.contains("\x1b[<99u") && raw.contains("\x1b[>4;0m")
        });
        // The list reads keys even if they still arrive in the agent's encoding.
        t.type_text("\x1b[63u"); // `?` in kitty encoding: the help screen
        t.wait_for("any key closes");
        t.type_text("x");
        t.wait_gone("any key closes");

        // The agent never saw the detach key.
        t.type_text("\r");
        t.wait_for("✎ TYPING");
        t.type_text("z");
        wait_round(&t, "key: z");
        let seen = this_round(&t);
        let keys: Vec<&str> = seen
            .lines()
            .map(str::trim_end)
            .filter(|l| l.contains("key: "))
            .collect();
        assert!(
            keys.contains(&"key: z")
                && keys
                    .iter()
                    .all(|k| !k.contains("93") && !k.contains("\\x1d")),
            "{mode}: {seen}"
        );
        t.type_text(".");
        wait_round(&t, "keys done");
        t.type_text("plain\r");
        wait_round(&t, "keyboard plain");
        t.type_text("\x1d");
        t.wait_gone("✎ TYPING");
    }
}

#[test]
fn arrows_after_ctrl_bracket_move_through_the_list_without_typing() {
    let env = TestEnv::new();
    let ids: Vec<String> = ["one", "two", "three"]
        .iter()
        .map(|n| new_detached(&env, "fakeagent", n))
        .collect();
    let mut t = env.terminal_sized(&[], ROWS, COLS);
    t.wait_for("PREVIEW:");
    // Let them go idle so the list order settles (activity-based status).
    std::thread::sleep(Duration::from_secs(4));
    let typing_into =
        |env: &TestEnv| -> Option<String> { ids.iter().find(|id| attached(env, id) == 1).cloned() };
    let previewed = |t: &Terminal| -> String {
        let v = t.visible();
        let i = v.find("PREVIEW: ").expect("a preview") + "PREVIEW: ".len();
        v[i..].split(" (").next().unwrap().to_string()
    };
    t.type_text("kkkkk\r");
    t.wait_for("✎ TYPING");
    wait_until("one session attached", || typing_into(&env).is_some());

    // Ctrl-] then ↓ right away, even in the same burst: only the selection moves.
    t.type_text("\x1d\x1b[B");
    t.wait_gone("✎ TYPING");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!t.visible().contains("✎ TYPING"), "{}", t.visible());
    let second = previewed(&t);
    // Ctrl-] then ↓ ↑ as separate keystrokes, quickly.
    t.type_text("\r");
    t.wait_for("✎ TYPING");
    t.type_text("\x1d");
    t.wait_gone("✎ TYPING");
    t.type_text("\x1b[B");
    t.type_text("\x1b[A");
    t.type_text("\x1b[B");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!t.visible().contains("✎ TYPING"), "{}", t.visible());
    assert_ne!(previewed(&t), second, "the selection moved on");
    wait_until("nothing attached", || {
        ids.iter().all(|id| attached(&env, id) == 0)
    });
    // Enter types into the selected one.
    let third = previewed(&t);
    t.type_text("\r");
    t.wait_for(&format!("typing into {third}"));
}

#[test]
fn the_agent_is_sized_to_the_pane_and_follows_resizes() {
    let env = TestEnv::new();
    new_detached(&env, "fakeagent", "sizer");
    let mut t = env.terminal_sized(&[], ROWS, COLS);
    focus(&mut t, "sizer");
    let size = |cols, rows| {
        let (c, r) = pane_size(cols, rows).unwrap();
        format!("size: {c}x{r}")
    };
    t.type_text("size\r");
    wait_pane(&t, COLS, ROWS, &size(COLS, ROWS));

    // The window gets bigger: so does the agent.
    t.resize(40, 140);
    t.wait_for("✎ TYPING");
    std::thread::sleep(Duration::from_millis(300));
    t.type_text("size\r");
    wait_pane(&t, 140, 40, &size(140, 40));
    // And smaller.
    t.resize(24, 90);
    std::thread::sleep(Duration::from_millis(300));
    t.type_text("size\r");
    wait_pane(&t, 90, 24, &size(90, 24));

    // Ctrl-] f: full screen, at the window's size...
    t.type_text("\x1d");
    t.wait_gone("✎ TYPING");
    t.type_text("f");
    t.wait_gone("SESSIONS");
    t.type_text("size\r");
    t.wait_for("size: 90x24");
    // ... and Ctrl-] comes back to typing in the pane, at the pane's size.
    t.type_text("\x1d");
    t.wait_for("✎ TYPING");
    t.type_text("size\r");
    wait_until("pane-sized again", || {
        last_line_with(&t, 90, 24, "size: ") == Some(size(90, 24))
    });

    // `f` from the list (not as the first key after Ctrl-]): Ctrl-] comes back to the
    // list.
    leave(&mut t);
    t.type_text("jk");
    t.type_text("f");
    t.wait_gone("SESSIONS");
    t.type_text("size\r");
    t.wait_for("size: 90x24");
    t.type_text("\x1b[93;5u");
    t.wait_for("SESSIONS");
    assert!(!t.visible().contains("✎ TYPING"));
    // Back in the pane it's pane-sized again.
    t.type_text("\r");
    t.wait_for("✎ TYPING");
    t.type_text("lines 30\r");
    wait_pane(&t, 90, 24, "line 0030");
    t.type_text("size\r");
    wait_until("pane-sized again", || {
        last_line_with(&t, 90, 24, "size: ") == Some(size(90, 24))
    });
}

#[test]
fn the_pane_shows_the_agents_real_screen() {
    let env = TestEnv::new();
    new_detached(&env, "fakeagent", "screen");
    let mut t = env.terminal_sized(&[], ROWS, COLS);
    focus(&mut t, "screen");
    t.type_text("colors\r");
    wait_pane(&t, COLS, ROWS, "blue bg");
    let (x, y, w, h) = pane_bounds(COLS, ROWS).unwrap();
    t.with_screen(|s| {
        // Find the line in the pane.
        let row = (y..y + h)
            .find(|&r| {
                s.rows(x, w)
                    .nth(r as usize)
                    .is_some_and(|l| l.starts_with("red bold green"))
            })
            .expect("colour line in the pane");
        let cell = |dx: u16| s.cell(row, x + dx).unwrap();
        assert_eq!(cell(0).contents(), "r");
        assert_eq!(cell(0).fgcolor(), vt100::Color::Idx(1));
        assert_eq!(cell(4).contents(), "b");
        assert!(cell(4).bold());
        assert_eq!(cell(4).fgcolor(), vt100::Color::Idx(2));
        // Wide characters: two cells each.
        assert_eq!(cell(15).contents(), "漢");
        assert!(cell(15).is_wide());
        assert_eq!(cell(17).contents(), "字");
        assert_eq!(cell(20).contents(), "b");
        assert_eq!(cell(20).bgcolor(), vt100::Color::Idx(4));
    });
    // The real cursor is where the agent's is: after its `> ` prompt, in the pane.
    wait_until("cursor after the prompt", || {
        t.with_screen(|s| {
            let (r, c) = s.cursor_position();
            let line: String = s.rows(x, w).nth(r as usize).unwrap_or_default();
            // (`rows` trims the space after `>`.)
            !s.hide_cursor() && c == x + 2 && line == ">" && r >= y && r < y + h
        })
    });
    // Questions about the screen are answered by the pane (the cursor position in it).
    t.type_text("cpr\r");
    wait_until("cursor position answered", || {
        pane_text(&t, COLS, ROWS)
            .lines()
            .any(|l| l.starts_with("cpr: \\x1b[") && l.ends_with(";1R"))
    });
    leave(&mut t);
}

#[test]
fn mouse_wheel_scrolls_and_mouse_reaches_agents_that_want_it() {
    let env = TestEnv::new();
    new_detached(&env, "fakeagent", "mouse");
    let mut t = env.terminal_sized(&[], ROWS, COLS);
    focus(&mut t, "mouse");
    t.type_text("lines 200\r");
    wait_pane(&t, COLS, ROWS, "line 0200");
    let (x, y, _, _) = pane_bounds(COLS, ROWS).unwrap();
    // SGR mouse reports are 1-based.
    let wheel_up = format!("\x1b[<64;{};{}M", x + 6, y + 4);
    for _ in 0..4 {
        t.type_text(&wheel_up);
    }
    t.wait_for("↑ 12 lines up");
    assert!(!pane_text(&t, COLS, ROWS).contains("line 0200"));
    // Typing jumps back to the bottom.
    t.type_text("x");
    t.wait_gone("lines up");
    wait_pane(&t, COLS, ROWS, "line 0200");
    t.type_text("\r");

    // An agent that turned the mouse on gets the events, in pane coordinates.
    t.type_text("mouse\r");
    wait_pane(&t, COLS, ROWS, "mouse on");
    t.type_text("keys\r");
    wait_pane(&t, COLS, ROWS, "keys>");
    t.type_text(&format!("\x1b[<0;{};{}M", x + 4, y + 3));
    wait_pane(&t, COLS, ROWS, "key: \\x1b[<0;4;3M");
    t.type_text(&wheel_up);
    wait_pane(&t, COLS, ROWS, "key: \\x1b[<64;6;4M");
    // Not over the pane: not the agent's.
    t.type_text("\x1b[<0;2;3M");
    t.type_text("z");
    wait_pane(&t, COLS, ROWS, "key: z");
    assert!(!pane_text(&t, COLS, ROWS).contains("key: \\x1b[<0;2;3M"));
    t.type_text(".");
    leave(&mut t);
    // While the list has the keys, the wheel scrolls the preview.
    t.type_text(&wheel_up);
    t.wait_for("lines up");
}

#[test]
fn a_session_being_typed_into_counts_as_attached() {
    let env = TestEnv::with_fake_claude();
    let a = new_detached(&env, "claude", "asker");
    let b = new_detached(&env, "claude", "worker");
    wait_until("hooks reported", || {
        [&a, &b]
            .iter()
            .all(|id| session(&env, id)["native_id"].is_string())
    });
    let mut t = env.terminal_sized(&[], ROWS, COLS);
    focus(&mut t, "asker");
    t.type_text("ask\r");
    wait_pane(&t, COLS, ROWS, "Allow? (y/n)");
    wait_until("asker waiting", || session(&env, &a)["status"] == "waiting");
    // Answer the permission question right in the pane: finishing while you watch is
    // already seen.
    t.type_text("y\r");
    wait_pane(&t, COLS, ROWS, "done");
    wait_until("asker idle", || session(&env, &a)["status"] == "idle");
    // No notification for the session you're typing into.
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        env.notifications().iter().all(|n| !n.contains("asker")),
        "{:?}",
        env.notifications()
    );

    // One that finishes while you're elsewhere does notify.
    leave(&mut t);
    focus(&mut t, "worker");
    t.type_text("work 2\r");
    leave(&mut t);
    wait_until("worker done", || session(&env, &b)["status"] == "done");
    wait_until("worker notified", || {
        env.notifications().iter().any(|n| n.contains("worker"))
    });
}

#[test]
fn enter_can_attach_full_screen_instead() {
    let env = TestEnv::new();
    env.set_config(serde_json::json!({ "enter": "full-screen" }));
    new_detached(&env, "fakeagent", "classic");
    let mut t = env.terminal_sized(&[], ROWS, COLS);
    t.wait_for("⏎ attach");
    t.type_text("\r");
    t.wait_gone("SESSIONS");
    t.type_text("\x1d");
    t.wait_for("SESSIONS");
    // `i` still types into it in the pane.
    t.type_text("i");
    t.wait_for("✎ TYPING");
    leave(&mut t);
}
