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
}
