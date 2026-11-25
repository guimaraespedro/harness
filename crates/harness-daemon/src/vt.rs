//! Terminal emulation for session output. The rest of the daemon only talks to the
//! [`VirtualTerminal`] trait so the emulator (vt100 today) can be swapped.

use harness_core::ScreenSnapshot;
use std::num::NonZeroU16;

/// Number of scrollback lines kept per session.
pub const SCROLLBACK_LINES: usize = 10_000;

pub trait VirtualTerminal: Send {
    /// Feed raw output from the agent.
    fn process(&mut self, bytes: &[u8]);
    fn resize(&mut self, rows: u16, cols: u16);
    /// Escape sequences that, written to a fresh terminal of the same size, reproduce the
    /// scrollback (if `with_scrollback` and the main screen is active), the visible
    /// screen, cursor and input modes.
    fn replay(&self, with_scrollback: bool) -> Vec<u8>;
    /// Plain text of the visible screen (for tests, previews, `ls`).
    fn text(&self) -> String;
    /// The visible screen with colours, for the dashboard preview; or, with `scroll` > 0,
    /// the screen that many lines up in the scrollback.
    fn snapshot(&mut self, scroll: usize) -> ScreenSnapshot;
    /// Current (rows, cols).
    fn size(&self) -> (u16, u16);
}

pub struct Vt100Terminal {
    parser: vt100::Parser,
    modes: harness_core::modes::ModeTracker,
}

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v).unwrap_or(NonZeroU16::MIN)
}

impl Vt100Terminal {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: vt100::Parser::new(nz(rows), nz(cols), SCROLLBACK_LINES),
            modes: Default::default(),
        }
    }
}

impl VirtualTerminal for Vt100Terminal {
    fn process(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        self.modes.process(bytes);
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        self.parser.set_size(nz(rows), nz(cols));
    }

    fn replay(&self, with_scrollback: bool) -> Vec<u8> {
        let screen = self.parser.screen();
        let mut out = String::new();
        // Start from a known state: default attributes, cursor visible.
        out.push_str("\x1b[0m");
        if screen.alternate_screen() {
            out.push_str("\x1b[?1049h");
            out.push_str(&screen.contents_formatted());
        } else if with_scrollback {
            // Print scrollback + visible rows as plain lines. The final `rows` lines land
            // on the visible screen; everything above flows into the client terminal's own
            // scrollback, so the user can scroll up with their terminal as usual.
            let mut text = String::new();
            let mut state = vt100::capture::BasicFormattedCaptureState::new();
            // Writing into a String can't fail.
            let _ = screen.write_contents_formatted_basic(
                &mut text,
                vt100::capture::BasicFormattedCaptureRange::Full(&mut state),
            );
            out.push_str(&text.replace('\n', "\r\n"));
            out.push_str("\x1b[0m");
            out.push_str(&screen.cursor_state_formatted());
        } else {
            out.push_str(&screen.contents_formatted());
        }
        out.push_str(&screen.attributes_formatted());
        out.push_str(&screen.input_mode_formatted());
        out.push_str(&self.modes.replay());
        out.into_bytes()
    }

    fn text(&self) -> String {
        self.parser.screen().contents()
    }

    fn snapshot(&mut self, scroll: usize) -> ScreenSnapshot {
        self.parser.screen_mut().set_scrollback(scroll);
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let snap = ScreenSnapshot {
            rows: rows.get(),
            cols: cols.get(),
            formatted: screen.contents_formatted(),
            cursor: screen.cursor_position(),
            scrolled: screen.scrollback(),
        };
        self.parser.screen_mut().set_scrollback(0);
        snap
    }

    fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (rows.get(), cols.get())
    }
}

/// Line written between a terminal's old output and the fresh shell that replaced it.
pub const NEW_SHELL_MARKER: &str = "── new shell ──";

/// A session's output as plain text lines (its scrollback and main screen, as the user
/// would see them scrolling up), for summaries. Blank lines at the end are dropped.
pub fn plain_history(raw: &[u8], rows: u16, cols: u16) -> String {
    let mut parser = vt100::Parser::new(nz(rows), nz(cols), SCROLLBACK_LINES);
    parser.process(raw);
    parser.process(b"\x1b[?1049l\x1b[0m");
    let mut text = String::new();
    let mut state = vt100::capture::BasicFormattedCaptureState::new();
    let _ = parser.screen().write_contents_formatted_basic(
        &mut text,
        vt100::capture::BasicFormattedCaptureRange::Full(&mut state),
    );
    let lines: Vec<String> = text
        .split('\n')
        .map(|l| {
            vt100::capture::basic_formatted_to_plain(l)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();
    harness_core::summary::trim_lines(&lines.join("\n"))
}

/// Turn a terminal's raw output (as written to a `rows` x `cols` screen) into what a fresh
/// shell shows above its first prompt: the scrollback and main screen as plain lines with
/// their colours, then a dim marker line. A full-screen app that was open (vim) is left as
/// if it had quit, and no input modes, cursor style or half-finished escape sequence
/// carries over. Empty if there was no output.
pub fn history_for_restart(raw: &[u8], rows: u16, cols: u16) -> Vec<u8> {
    let mut parser = vt100::Parser::new(nz(rows), nz(cols), SCROLLBACK_LINES);
    parser.process(raw);
    // Back to the main screen (as when vim quits) and plain attributes.
    parser.process(b"\x1b[?1049l\x1b[0m");
    let mut text = String::new();
    let mut state = vt100::capture::BasicFormattedCaptureState::new();
    // Writing into a String can't fail.
    let _ = parser.screen().write_contents_formatted_basic(
        &mut text,
        vt100::capture::BasicFormattedCaptureRange::Full(&mut state),
    );
    let mut lines: Vec<&str> = text.split('\n').collect();
    // Drop the blank rows below the last output.
    while lines.last().is_some_and(|l| {
        vt100::capture::basic_formatted_to_plain(l)
            .collect::<String>()
            .trim()
            .is_empty()
    }) {
        lines.pop();
    }
    if lines.is_empty() {
        return Vec::new();
    }
    let mut out = lines.join("\x1b[0m\r\n");
    out.push_str("\x1b[0m\r\n\x1b[2m");
    out.push_str(NEW_SHELL_MARKER);
    out.push_str("\x1b[0m\r\n");
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(rows: u16, cols: u16, data: &[u8]) -> vt100::Parser {
        let mut p = vt100::Parser::new(nz(rows), nz(cols), 1000);
        p.process(data);
        p
    }

    #[test]
    fn replay_reproduces_screen_and_scrollback() {
        let mut vt = Vt100Terminal::new(5, 20);
        let mut data = String::new();
        for i in 1..=12 {
            data.push_str(&format!("line {i:02}\r\n"));
        }
        data.push_str("\x1b[31m> \x1b[0mtyping");
        vt.process(data.as_bytes());

        let client = feed(5, 20, &vt.replay(true));
        assert_eq!(client.screen().contents(), vt.text());
        assert_eq!(
            client.screen().cursor_position(),
            vt.parser.screen().cursor_position()
        );
        assert_eq!(client.screen().scrollback_len(), 8);
        let mut full = String::new();
        let _ = client.screen().write_contents_formatted_basic(
            &mut full,
            vt100::capture::BasicFormattedCaptureRange::Full(&mut Default::default()),
        );
        assert!(full.contains("line 01"));
    }

    #[test]
    fn replay_restores_keyboard_modes() {
        let mut vt = Vt100Terminal::new(5, 20);
        vt.process(b"\x1b[>5u\x1b[>4;2mready");
        let replay = String::from_utf8(vt.replay(true)).unwrap();
        assert!(replay.ends_with("\x1b[>5u\x1b[>4;2m"), "{replay:?}");
    }

    #[test]
    fn snapshot_redraws_screen_with_colours() {
        let mut vt = Vt100Terminal::new(4, 20);
        vt.process(b"plain\r\n\x1b[32mgreen\x1b[0m");
        let snap = vt.snapshot(0);
        assert_eq!((snap.rows, snap.cols, snap.cursor), (4, 20, (1, 5)));
        let client = feed(4, 20, snap.formatted.as_bytes());
        assert_eq!(client.screen().contents(), vt.text());
        assert_eq!(
            client.screen().cell(1, 0).unwrap().fgcolor(),
            vt100::Color::Idx(2)
        );
    }

    #[test]
    fn snapshot_scrolled_up() {
        let mut vt = Vt100Terminal::new(3, 20);
        for i in 1..=10 {
            vt.process(format!("line {i}\r\n").as_bytes());
        }
        let snap = vt.snapshot(4);
        assert_eq!(snap.scrolled, 4);
        let client = feed(3, 20, snap.formatted.as_bytes());
        assert_eq!(client.screen().contents(), "line 5\nline 6\nline 7");
        // Clamped to what there is; the live screen is untouched.
        assert_eq!(vt.snapshot(500).scrolled, 8);
        assert_eq!(vt.snapshot(0).scrolled, 0);
        assert!(vt.text().starts_with("line 9"));
    }

    #[test]
    fn replay_alternate_screen() {
        let mut vt = Vt100Terminal::new(5, 20);
        vt.process(b"before\r\n\x1b[?1049h\x1b[2;3Hfull screen app");
        let client = feed(5, 20, &vt.replay(true));
        assert!(client.screen().alternate_screen());
        assert_eq!(client.screen().contents(), vt.text());
        assert_eq!(client.screen().cursor_position(), (1, 17));
    }

    #[test]
    fn plain_history_has_scrollback_as_text() {
        let mut raw = Vec::new();
        for i in 0..30 {
            raw.extend(format!("\x1b[31mline {i}\x1b[0m\r\n").as_bytes());
        }
        raw.extend(b"\x1b[?1049hfull screen app");
        let text = plain_history(&raw, 5, 40);
        assert!(text.starts_with("line 0\nline 1\n"), "{text}");
        assert!(text.ends_with("line 29"), "{text}");
        assert!(!text.contains('\x1b'));
    }

    #[test]
    fn history_for_restart_keeps_lines_and_colours_but_not_modes() {
        let mut raw = String::new();
        for i in 1..=30 {
            raw.push_str(&format!("$ echo {i}\r\n{i}\r\n"));
        }
        raw.push_str("\x1b[31mred\x1b[0m\r\n$ ");
        // Left in vim with the mouse and kitty keys on.
        raw.push_str("\x1b[?1049h\x1b[?1000h\x1b[>5u\x1b[Hvim screen");
        let h = history_for_restart(raw.as_bytes(), 10, 40);
        let text = String::from_utf8(h.clone()).unwrap();
        assert!(!text.contains("vim screen"), "{text:?}");
        assert!(!text.contains("\x1b[?1000h") && !text.contains("\x1b[>5u"));

        let mut vt = Vt100Terminal::new(10, 40);
        vt.process(&h);
        vt.process(b"$ ");
        let screen = vt.text();
        assert!(screen.contains(NEW_SHELL_MARKER), "{screen}");
        assert!(screen.trim_end().ends_with("$"), "{screen}");
        assert!(!vt.parser.screen().alternate_screen());
        assert_eq!(vt.parser.screen().cell(6, 0).unwrap().contents(), "r");
        assert_eq!(
            vt.parser.screen().cell(6, 0).unwrap().fgcolor(),
            vt100::Color::Idx(1)
        );
        // Everything from the first line is in the scrollback.
        let snap = vt.snapshot(1000);
        let top = feed(10, 40, snap.formatted.as_bytes());
        assert!(
            top.screen().contents().starts_with("$ echo 1\n1\n"),
            "{}",
            top.screen().contents()
        );

        assert!(history_for_restart(b"", 10, 40).is_empty());
        assert!(history_for_restart(b"\r\n\r\n", 10, 40).is_empty());
    }
}
