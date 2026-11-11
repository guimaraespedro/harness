//! The interactive pane: a terminal emulator in the dashboard's right pane, fed by a live
//! attach stream, for the session you're typing into.
//!
//! The agent's output lands here instead of on the real terminal, so this stands in for
//! the terminal where it matters:
//! - questions about the screen (cursor position, size) are answered from the pane;
//! - questions about the terminal itself (what it is, its colours, keyboard protocol
//!   support) are passed on to the real terminal, whose answer reaches the agent as typed
//!   input;
//! - the input modes the agent turns on (kitty keyboard flags, modifyOtherKeys, bracketed
//!   paste, application cursor keys, mouse reporting, focus events, cursor shape) are
//!   mirrored onto the real terminal while the pane has focus, so keys are encoded the way
//!   the agent expects — the same as a full-screen attach.

use crate::keys::Mouse;
use harness_core::modes::ModeTracker;
use std::num::NonZeroU16;
use vt100::{MouseProtocolEncoding, MouseProtocolMode};

/// Scrollback lines kept in the pane (the daemon replays up to this many on attach).
pub const PANE_SCROLLBACK: usize = 10_000;

/// Puts the real terminal back into the dashboard's own input modes: no kitty keyboard
/// flags, no modifyOtherKeys, no focus events, no bracketed paste, normal cursor and keypad
/// keys, default cursor shape, and the dashboard's mouse reporting (clicks + wheel, SGR).
pub const DASHBOARD_MODES: &str = "\x1b[<99u\x1b[=0;1u\x1b[>4;0m\x1b[?1004l\x1b[?2004l\
\x1b[?1l\x1b>\x1b[?1003l\x1b[?1002l\x1b[?1000h\x1b[?1006h\x1b[0 q";

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v).unwrap_or(NonZeroU16::MIN)
}

/// Collects what the emulator can't do by itself while processing output.
#[derive(Default)]
struct Responder {
    to_agent: Vec<u8>,
    to_terminal: Vec<u8>,
    bell: bool,
}

/// Re-encode a CSI sequence from vt100's parsed form. vt100 reports a missing parameter
/// as `0`; a lone `0` is written as nothing (`CSI ? u` must stay `CSI ? u`).
fn csi_bytes(i1: Option<u8>, i2: Option<u8>, params: &[&[u16]], c: char) -> Vec<u8> {
    let mut s = String::from("\x1b[");
    if let Some(i) = i1 {
        s.push(i as char);
    }
    let params = if params == [&[0u16][..]] {
        &[][..]
    } else {
        params
    };
    let p: Vec<String> = params
        .iter()
        .map(|sub| {
            sub.iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(":")
        })
        .collect();
    s.push_str(&p.join(";"));
    if let Some(i) = i2 {
        s.push(i as char);
    }
    s.push(c);
    s.into_bytes()
}

impl vt100::Callbacks for Responder {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bell = true;
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, ty: &[u8], data: &[u8]) {
        self.to_terminal.extend_from_slice(b"\x1b]52;");
        self.to_terminal.extend_from_slice(ty);
        self.to_terminal.push(b';');
        self.to_terminal.extend_from_slice(data);
        self.to_terminal.push(0x07);
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, i2, c) {
            // Device status: "OK", and the cursor position — in the pane.
            (None, None, 'n') if first == 5 => self.to_agent.extend_from_slice(b"\x1b[0n"),
            (None, None, 'n') if first == 6 => {
                let (row, col) = screen.cursor_position();
                self.to_agent
                    .extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            // Text area size in characters.
            (None, None, 't') if first == 18 => {
                let (rows, cols) = screen.size();
                self.to_agent
                    .extend_from_slice(format!("\x1b[8;{rows};{cols}t").as_bytes());
            }
            // What the terminal is and supports: let the real one answer. Primary /
            // secondary / tertiary device attributes, XTVERSION, kitty keyboard flags,
            // DEC / ANSI mode reports.
            (None | Some(b'>') | Some(b'='), None, 'c')
            | (Some(b'>'), None, 'q')
            | (Some(b'?'), None, 'u')
            | (Some(b'?') | None, Some(b'$'), 'p') => {
                self.to_terminal
                    .extend_from_slice(&csi_bytes(i1, i2, params, c));
            }
            _ => {}
        }
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        // Colour queries (foreground, background, cursor, palette): the real terminal knows.
        let query = match params {
            [b"10" | b"11" | b"12", b"?"] => true,
            [b"4", rest @ ..] => {
                rest.len() % 2 == 0 && rest.iter().skip(1).step_by(2).all(|x| *x == b"?")
            }
            _ => false,
        };
        if query {
            self.to_terminal.extend_from_slice(b"\x1b]");
            self.to_terminal.extend_from_slice(&params.join(&b';'));
            self.to_terminal.push(0x07);
        }
    }
}

/// What processing a chunk of agent output asks for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Effects {
    /// Answers to type into the agent.
    pub to_agent: Vec<u8>,
    /// Queries / clipboard writes for the real terminal.
    pub to_terminal: Vec<u8>,
    /// The agent rang the bell.
    pub bell: bool,
}

pub struct PaneTerm {
    /// The session shown.
    pub id: String,
    parser: vt100::Parser<Responder>,
    modes: ModeTracker,
}

impl PaneTerm {
    pub fn new(id: &str, rows: u16, cols: u16) -> Self {
        Self {
            id: id.to_string(),
            parser: vt100::Parser::new_with_callbacks(
                nz(rows),
                nz(cols),
                PANE_SCROLLBACK,
                Responder::default(),
            ),
            modes: ModeTracker::default(),
        }
    }

    /// Feed output from the agent.
    pub fn process(&mut self, bytes: &[u8]) -> Effects {
        self.parser.process(bytes);
        self.modes.process(bytes);
        let r = self.parser.callbacks_mut();
        Effects {
            to_agent: std::mem::take(&mut r.to_agent),
            to_terminal: std::mem::take(&mut r.to_terminal),
            bell: std::mem::take(&mut r.bell),
        }
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    /// (rows, cols)
    pub fn size(&self) -> (u16, u16) {
        let (r, c) = self.parser.screen().size();
        (r.get(), c.get())
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.parser.set_size(nz(rows), nz(cols));
    }

    /// Lines scrolled up into the scrollback (0 = live screen).
    pub fn scroll(&self) -> usize {
        self.parser.screen().scrollback()
    }

    /// Scroll by `delta` lines (positive = up / older), within the scrollback.
    pub fn scroll_by(&mut self, delta: isize) {
        let now = self.scroll() as isize;
        self.parser
            .screen_mut()
            .set_scrollback((now + delta).max(0) as usize);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.parser.screen_mut().set_scrollback(0);
    }

    /// Where to draw the cursor (row, col), if it should be shown.
    pub fn cursor(&self) -> Option<(u16, u16)> {
        let s = self.parser.screen();
        (!s.hide_cursor() && s.scrollback() == 0).then(|| s.cursor_position())
    }

    pub fn focus_reporting(&self) -> bool {
        self.modes.focus_reporting()
    }

    pub fn wants_mouse(&self) -> bool {
        self.parser.screen().mouse_protocol_mode() != MouseProtocolMode::None
    }

    /// Escape sequences that put the real terminal (already in [`DASHBOARD_MODES`]) into
    /// the input modes the agent asked for.
    pub fn terminal_modes(&self) -> String {
        let s = self.parser.screen();
        let mut out = self.modes.replay();
        if s.bracketed_paste() {
            out.push_str("\x1b[?2004h");
        }
        if s.application_cursor() {
            out.push_str("\x1b[?1h");
        }
        if s.application_keypad() {
            out.push_str("\x1b=");
        }
        match s.mouse_protocol_mode() {
            MouseProtocolMode::None
            | MouseProtocolMode::Press
            | MouseProtocolMode::PressRelease => {}
            MouseProtocolMode::ButtonMotion => out.push_str("\x1b[?1002h"),
            MouseProtocolMode::AnyMotion => out.push_str("\x1b[?1003h"),
        }
        let shape = match s.cursor_style() {
            vt100::CursorStyle::Default => 0,
            vt100::CursorStyle::BlinkBlock => 1,
            vt100::CursorStyle::SteadyBlock => 2,
            vt100::CursorStyle::BlinkUnderline => 3,
            vt100::CursorStyle::SteadyUnderline => 4,
            vt100::CursorStyle::BlinkVerticalBar => 5,
            vt100::CursorStyle::SteadyVerticalBar => 6,
        };
        if shape != 0 {
            out.push_str(&format!("\x1b[{shape} q"));
        }
        out
    }

    /// Encode a mouse event at pane cell (`col`, `row`) the way the agent asked for, or
    /// `None` if it doesn't want this kind of event.
    pub fn encode_mouse(&self, m: &Mouse, col: u16, row: u16) -> Option<Vec<u8>> {
        let s = self.parser.screen();
        let button = m.code & 3;
        let wanted = match s.mouse_protocol_mode() {
            MouseProtocolMode::None => false,
            MouseProtocolMode::Press => m.press && !m.is_motion(),
            MouseProtocolMode::PressRelease => !m.is_motion(),
            MouseProtocolMode::ButtonMotion => !m.is_motion() || button != 3,
            MouseProtocolMode::AnyMotion => true,
        };
        if !wanted {
            return None;
        }
        match s.mouse_protocol_encoding() {
            MouseProtocolEncoding::Sgr => Some(
                format!(
                    "\x1b[<{};{};{}{}",
                    m.code,
                    col + 1,
                    row + 1,
                    if m.press { 'M' } else { 'm' }
                )
                .into_bytes(),
            ),
            enc => {
                // X10-style: a release is button 3; values are offset by 32.
                let code = if m.press || m.is_wheel() {
                    m.code
                } else {
                    (m.code & !3) | 3
                };
                let vals = [code as u32 + 32, col as u32 + 33, row as u32 + 33];
                let mut out = b"\x1b[M".to_vec();
                for v in vals {
                    if enc == MouseProtocolEncoding::Utf8 {
                        let c = char::from_u32(v)?;
                        let mut b = [0u8; 4];
                        out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
                    } else {
                        out.push(u8::try_from(v).ok()?);
                    }
                }
                Some(out)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_position_and_size_and_forwards_terminal_queries() {
        let mut p = PaneTerm::new("s1", 10, 40);
        let fx = p.process(b"hello\r\nab\x1b[6n\x1b[5n\x1b[18t");
        assert_eq!(fx.to_agent, b"\x1b[2;3R\x1b[0n\x1b[8;10;40t");
        assert!(fx.to_terminal.is_empty());
        // What Claude Code and Codex ask at startup.
        let fx = p.process(b"\x1b[>0q\x1b[?u\x1b]11;?\x07\x1b]10;?\x1b\\\x1b[c\x1b[?2026$p");
        assert!(fx.to_agent.is_empty());
        assert_eq!(
            String::from_utf8(fx.to_terminal).unwrap(),
            "\x1b[>q\x1b[?u\x1b]11;?\x07\x1b]10;?\x07\x1b[c\x1b[?2026$p"
        );
        // A palette query is a question; setting a colour isn't.
        let fx = p.process(b"\x1b]4;1;?\x07\x1b]4;1;rgb:ff/00/00\x07");
        assert_eq!(fx.to_terminal, b"\x1b]4;1;?\x07");
        assert!(p.process(b"\x07").bell);
    }

    #[test]
    fn mirrors_the_agents_input_modes() {
        let mut p = PaneTerm::new("s1", 10, 40);
        assert_eq!(p.terminal_modes(), "");
        // Claude Code's startup modes.
        p.process(b"\x1b[?2004h\x1b[?1004h\x1b[>4;2m\x1b[>5u");
        assert_eq!(
            p.terminal_modes(),
            "\x1b[>5u\x1b[>4;2m\x1b[?1004h\x1b[?2004h"
        );
        assert!(p.focus_reporting());
        // Codex's: alternate screen, any-motion SGR mouse, bar cursor.
        let mut c = PaneTerm::new("s2", 10, 40);
        c.process(b"\x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h\x1b[?1h\x1b[5 q");
        assert!(c.wants_mouse());
        assert_eq!(c.terminal_modes(), "\x1b[?1h\x1b[?1003h\x1b[5 q");
    }

    #[test]
    fn mouse_reports_in_the_agents_encoding() {
        let wheel = Mouse {
            code: 64,
            col: 50,
            row: 7,
            press: true,
        };
        let mut p = PaneTerm::new("s1", 10, 40);
        assert_eq!(p.encode_mouse(&wheel, 3, 4), None);
        p.process(b"\x1b[?1000h\x1b[?1006h");
        assert_eq!(p.encode_mouse(&wheel, 3, 4).unwrap(), b"\x1b[<64;4;5M");
        let motion = Mouse { code: 35, ..wheel };
        assert_eq!(
            p.encode_mouse(&motion, 3, 4),
            None,
            "no motion in mode 1000"
        );
        p.process(b"\x1b[?1003h\x1b[?1006l");
        assert_eq!(
            p.encode_mouse(&motion, 3, 4).unwrap(),
            b"\x1b[M\x43\x24\x25"
        );
        let release = Mouse {
            code: 0,
            press: false,
            ..wheel
        };
        assert_eq!(
            p.encode_mouse(&release, 0, 0).unwrap(),
            b"\x1b[M\x23\x21\x21"
        );
    }

    #[test]
    fn scrolling_the_pane() {
        let mut p = PaneTerm::new("s1", 3, 10);
        for i in 1..=10 {
            p.process(format!("l{i}\r\n").as_bytes());
        }
        assert_eq!(p.cursor(), Some((2, 0)));
        p.scroll_by(3);
        assert_eq!(p.scroll(), 3);
        assert_eq!(p.cursor(), None, "no cursor while scrolled up");
        assert_eq!(p.screen().contents(), "l6\nl7\nl8");
        p.scroll_by(-10);
        assert_eq!(p.scroll(), 0);
        p.scroll_by(100);
        assert_eq!(p.scroll(), 8);
        p.scroll_to_bottom();
        assert_eq!(p.screen().contents(), "l9\nl10");
    }
}
