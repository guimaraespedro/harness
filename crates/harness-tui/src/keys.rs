//! Raw terminal input for the dashboard.
//!
//! The dashboard reads the terminal's bytes itself (no crossterm event reader) so that,
//! when the right pane has focus, keys reach the agent byte for byte, exactly as with a
//! full-screen attach. [`KeyParser`] turns bytes into key / mouse events for the
//! dashboard's own keys; [`PaneInput`] splits bytes headed for an agent into what to
//! forward, mouse reports (handled by the dashboard), and the `Ctrl-]` that hands focus
//! back to the list.

use crate::attach::find_detach;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// A mouse report in SGR form (`CSI < b ; x ; y M/m`), 0-based cell coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mouse {
    /// The button code as sent: low 2 bits = button, +4 shift, +8 alt, +16 ctrl,
    /// +32 motion, +64 wheel.
    pub code: u16,
    pub col: u16,
    pub row: u16,
    /// `M` (press / motion) vs `m` (release).
    pub press: bool,
}

const MOUSE_MODS: u16 = 4 | 8 | 16;

impl Mouse {
    pub fn wheel_up(&self) -> bool {
        self.code & !MOUSE_MODS == 64
    }
    pub fn wheel_down(&self) -> bool {
        self.code & !MOUSE_MODS == 65
    }
    pub fn is_wheel(&self) -> bool {
        self.code & 64 != 0
    }
    pub fn is_motion(&self) -> bool {
        self.code & 32 != 0
    }
}

/// One thing the user did, as far as the dashboard is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Key(KeyEvent),
    Mouse(Mouse),
}

/// Parses terminal input bytes into [`Input`]s, one at a time, so that a caller whose
/// mode changes mid-buffer (e.g. `Enter` focuses the pane) can take the rest raw.
#[derive(Default)]
pub struct KeyParser {
    buf: Vec<u8>,
}

enum Parsed {
    /// An event, and how many bytes it used.
    Event(Input, usize),
    /// Bytes to skip (an unknown sequence, a terminal reply…).
    Skip(usize),
    /// The buffer ends in the middle of a sequence.
    Incomplete,
}

fn key(code: KeyCode, mods: KeyModifiers) -> Input {
    Input::Key(KeyEvent::new(code, mods))
}

/// xterm modifier parameter (1 + bitmask) to crossterm modifiers.
fn modifiers(param: u32) -> KeyModifiers {
    let bits = param.saturating_sub(1);
    let mut m = KeyModifiers::NONE;
    if bits & 1 != 0 {
        m |= KeyModifiers::SHIFT;
    }
    if bits & 2 != 0 {
        m |= KeyModifiers::ALT;
    }
    if bits & 4 != 0 {
        m |= KeyModifiers::CONTROL;
    }
    if bits & 8 != 0 {
        m |= KeyModifiers::SUPER;
    }
    m
}

/// A character key: control bytes and uppercase letters get their modifier.
fn char_key(c: char, mut mods: KeyModifiers) -> Input {
    match c {
        '\r' | '\n' => key(KeyCode::Enter, mods),
        '\t' => key(KeyCode::Tab, mods),
        '\x7f' | '\x08' => key(KeyCode::Backspace, mods),
        '\x1b' => key(KeyCode::Esc, mods),
        '\0' => key(KeyCode::Char(' '), mods | KeyModifiers::CONTROL),
        '\x01'..='\x1a' => key(
            KeyCode::Char((b'a' + c as u8 - 1) as char),
            mods | KeyModifiers::CONTROL,
        ),
        '\x1c'..='\x1f' => key(
            KeyCode::Char(['\\', ']', '^', '_'][c as usize - 0x1c]),
            mods | KeyModifiers::CONTROL,
        ),
        c => {
            if c.is_ascii_uppercase() {
                mods |= KeyModifiers::SHIFT;
            }
            key(KeyCode::Char(c), mods)
        }
    }
}

/// Decode one UTF-8 character at the start of `b`.
fn utf8_char(b: &[u8]) -> Result<(char, usize), bool> {
    let len = match b[0] {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return Err(false),
    };
    if b.len() < len {
        return Err(true); // incomplete
    }
    match std::str::from_utf8(&b[..len]) {
        Ok(s) => s.chars().next().map(|c| (c, len)).ok_or(false),
        Err(_) => Err(false),
    }
}

fn fields(params: &[u8]) -> Vec<Vec<Option<u32>>> {
    params
        .split(|&b| b == b';')
        .map(|f| {
            f.split(|&b| b == b':')
                .map(|s| std::str::from_utf8(s).ok()?.parse().ok())
                .collect()
        })
        .collect()
}

/// A complete CSI sequence `ESC [ params final`.
fn csi(params: &[u8], fin: u8) -> Option<Input> {
    let (marker, rest) = match params.first() {
        Some(&m @ (b'<' | b'?' | b'>' | b'=')) => (Some(m), &params[1..]),
        _ => (None, params),
    };
    let f = fields(rest);
    let get = |i: usize, j: usize| f.get(i).and_then(|x| x.get(j)).copied().flatten();
    let mods = modifiers(get(1, 0).unwrap_or(1));
    match (marker, fin) {
        (Some(b'<'), b'M' | b'm') => Some(Input::Mouse(Mouse {
            code: get(0, 0)? as u16,
            col: (get(1, 0)?.max(1) - 1) as u16,
            row: (get(2, 0)?.max(1) - 1) as u16,
            press: fin == b'M',
        })),
        (Some(_), _) => None, // replies to queries (`CSI ? … c`, `CSI ? flags u`, …)
        (None, b'A') => Some(key(KeyCode::Up, mods)),
        (None, b'B') => Some(key(KeyCode::Down, mods)),
        (None, b'C') => Some(key(KeyCode::Right, mods)),
        (None, b'D') => Some(key(KeyCode::Left, mods)),
        (None, b'H') => Some(key(KeyCode::Home, mods)),
        (None, b'F') => Some(key(KeyCode::End, mods)),
        (None, b'Z') => Some(key(KeyCode::BackTab, KeyModifiers::SHIFT)),
        (None, b'~') => {
            let code = match get(0, 0)? {
                1 | 7 => KeyCode::Home,
                2 => KeyCode::Insert,
                3 => KeyCode::Delete,
                4 | 8 => KeyCode::End,
                5 => KeyCode::PageUp,
                6 => KeyCode::PageDown,
                // xterm modifyOtherKeys: CSI 27 ; mods ; code ~
                27 => {
                    let c = char::from_u32(get(2, 0)?)?;
                    return Some(char_key(c, modifiers(get(1, 0).unwrap_or(1))));
                }
                _ => return None,
            };
            Some(key(code, mods))
        }
        // kitty keyboard protocol: CSI code[:shifted[:base]] ; mods[:event] [; text] u
        (None, b'u') => {
            let code = get(0, 0)?;
            let shifted = get(0, 1);
            let mut mods = mods;
            let c = match (shifted, mods.contains(KeyModifiers::SHIFT)) {
                (Some(s), true) => char::from_u32(s)?,
                (None, true) => char::from_u32(code)?.to_ascii_uppercase(),
                _ => char::from_u32(code)?,
            };
            if c.is_ascii_uppercase() {
                mods |= KeyModifiers::SHIFT;
            }
            let Input::Key(mut ev) = (match c {
                '\r' | '\t' | '\x7f' | '\x1b' => char_key(c, mods),
                c if c.is_control() => return None,
                c => key(KeyCode::Char(c), mods),
            }) else {
                return None;
            };
            ev.kind = match get(1, 1) {
                Some(2) => KeyEventKind::Repeat,
                Some(3) => KeyEventKind::Release,
                _ => KeyEventKind::Press,
            };
            Some(Input::Key(ev))
        }
        _ => None, // focus in/out, F-keys, cursor position reports…
    }
}

/// Parse the event at the start of `b` (non-empty).
fn parse(b: &[u8]) -> Parsed {
    if b[0] != 0x1b {
        return match utf8_char(b) {
            Ok((c, n)) => Parsed::Event(char_key(c, KeyModifiers::NONE), n),
            Err(true) => Parsed::Incomplete,
            Err(false) => Parsed::Skip(1),
        };
    }
    // A lone ESC at the end of what the terminal sent is the Esc key.
    let Some(&next) = b.get(1) else {
        return Parsed::Event(key(KeyCode::Esc, KeyModifiers::NONE), 1);
    };
    match next {
        b'[' => {
            let mut i = 2;
            while i < b.len() && (0x20..=0x3f).contains(&b[i]) {
                i += 1;
            }
            let Some(&fin) = b.get(i) else {
                return Parsed::Incomplete;
            };
            if !(0x40..=0x7e).contains(&fin) {
                return Parsed::Skip(i); // malformed: drop what we've seen
            }
            let params = &b[2..i];
            if params == b"200" && fin == b'~' {
                // Bracketed paste (only if something turned it on): type the text.
                return Parsed::Skip(i + 1);
            }
            match csi(params, fin) {
                Some(ev) => Parsed::Event(ev, i + 1),
                None => Parsed::Skip(i + 1),
            }
        }
        b'O' => match b.get(2) {
            None => Parsed::Incomplete,
            Some(&c) => {
                let code = match c {
                    b'A' => KeyCode::Up,
                    b'B' => KeyCode::Down,
                    b'C' => KeyCode::Right,
                    b'D' => KeyCode::Left,
                    b'H' => KeyCode::Home,
                    b'F' => KeyCode::End,
                    b'M' => KeyCode::Enter,
                    _ => return Parsed::Skip(3),
                };
                Parsed::Event(key(code, KeyModifiers::NONE), 3)
            }
        },
        // OSC / DCS / APC strings (e.g. a terminal's reply to a colour query): skip to
        // BEL or ST.
        b']' | b'P' | b'_' | b'^' => {
            let mut i = 2;
            while i < b.len() {
                if b[i] == 0x07 {
                    return Parsed::Skip(i + 1);
                }
                if b[i] == 0x1b && b.get(i + 1) == Some(&b'\\') {
                    return Parsed::Skip(i + 2);
                }
                i += 1;
            }
            Parsed::Incomplete
        }
        0x1b => Parsed::Event(key(KeyCode::Esc, KeyModifiers::NONE), 1),
        _ => match utf8_char(&b[1..]) {
            // Alt+key.
            Ok((c, n)) => Parsed::Event(char_key(c, KeyModifiers::ALT), 1 + n),
            Err(true) => Parsed::Incomplete,
            Err(false) => Parsed::Skip(1),
        },
    }
}

impl KeyParser {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next complete event, or `None` when the buffer is empty or ends mid-sequence.
    pub fn next_event(&mut self) -> Option<Input> {
        loop {
            if self.buf.is_empty() {
                return None;
            }
            match parse(&self.buf) {
                Parsed::Event(ev, n) => {
                    self.buf.drain(..n);
                    return Some(ev);
                }
                Parsed::Skip(n) => {
                    self.buf.drain(..n.max(1));
                }
                Parsed::Incomplete => return None,
            }
        }
    }

    /// Everything not parsed yet, raw (to hand to an agent).
    pub fn take_raw(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }

    /// Drop a sequence that never completed.
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

/// What to do with bytes typed while the pane has focus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneChunk {
    /// Forward to the agent as is.
    Bytes(Vec<u8>),
    Mouse(Mouse),
    /// `Ctrl-]`: focus goes back to the list; these are the bytes after it.
    Detach(Vec<u8>),
}

/// Splits bytes typed while the pane has focus. Everything is forwarded untouched except
/// the detach key (in any keyboard mode, see [`find_detach`]) and SGR mouse reports (the
/// dashboard always has the mouse on; it decides whether the agent gets them).
#[derive(Default)]
pub struct PaneInput {
    /// The start of a mouse report cut off at the end of the last read.
    partial: Vec<u8>,
}

/// If `b` starts with an SGR mouse report: Some(Ok(len)), or Some(Err(())) if it's cut
/// off. `None` if it isn't one.
fn mouse_len(b: &[u8]) -> Option<Result<usize, ()>> {
    // (A lone ESC or `ESC [` at the end is a key, not the start of a cut-off report.)
    let prefix = b"\x1b[<";
    if !b.starts_with(prefix) {
        return None;
    }
    let mut i = prefix.len();
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b';') {
        i += 1;
    }
    match b.get(i) {
        None => Some(Err(())),
        Some(b'M' | b'm') => Some(Ok(i + 1)),
        Some(_) => None,
    }
}

impl PaneInput {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<PaneChunk> {
        let mut data = std::mem::take(&mut self.partial);
        data.extend_from_slice(bytes);
        let mut out = Vec::new();
        let (data, rest) = match find_detach(&data) {
            Some((i, n)) => (&data[..i], Some(data[i + n..].to_vec())),
            None => (&data[..], None),
        };
        let mut plain = Vec::new();
        let mut i = 0;
        while i < data.len() {
            if data[i] == 0x1b {
                match mouse_len(&data[i..]) {
                    Some(Ok(n)) => {
                        if !plain.is_empty() {
                            out.push(PaneChunk::Bytes(std::mem::take(&mut plain)));
                        }
                        let mut p = KeyParser::default();
                        p.push(&data[i..i + n]);
                        if let Some(Input::Mouse(m)) = p.next_event() {
                            out.push(PaneChunk::Mouse(m));
                        }
                        i += n;
                        continue;
                    }
                    Some(Err(())) if rest.is_none() => {
                        self.partial = data[i..].to_vec();
                        break;
                    }
                    _ => {}
                }
            }
            plain.push(data[i]);
            i += 1;
        }
        if !plain.is_empty() {
            out.push(PaneChunk::Bytes(plain));
        }
        if let Some(rest) = rest {
            out.push(PaneChunk::Detach(rest));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(bytes: &[u8]) -> Vec<Input> {
        let mut p = KeyParser::default();
        p.push(bytes);
        std::iter::from_fn(|| p.next_event()).collect()
    }

    fn k(code: KeyCode) -> Input {
        key(code, KeyModifiers::NONE)
    }

    #[test]
    fn plain_keys_arrows_and_control() {
        assert_eq!(
            events(b"jk\r\x1b[A\x1bOB\x1b[1;5C\t\x1b[Z\x7f\x15"),
            [
                k(KeyCode::Char('j')),
                k(KeyCode::Char('k')),
                k(KeyCode::Enter),
                k(KeyCode::Up),
                k(KeyCode::Down),
                key(KeyCode::Right, KeyModifiers::CONTROL),
                k(KeyCode::Tab),
                key(KeyCode::BackTab, KeyModifiers::SHIFT),
                k(KeyCode::Backspace),
                key(KeyCode::Char('u'), KeyModifiers::CONTROL),
            ]
        );
        assert_eq!(
            events("R é".as_bytes()),
            [
                key(KeyCode::Char('R'), KeyModifiers::SHIFT),
                k(KeyCode::Char(' ')),
                k(KeyCode::Char('é')),
            ]
        );
        assert_eq!(
            events(b"\x1b[5~\x1b[6~\x1b[3~\x1b[H\x1b[4~"),
            [
                k(KeyCode::PageUp),
                k(KeyCode::PageDown),
                k(KeyCode::Delete),
                k(KeyCode::Home),
                k(KeyCode::End),
            ]
        );
    }

    #[test]
    fn esc_alt_and_split_sequences() {
        assert_eq!(events(b"\x1b"), [k(KeyCode::Esc)]);
        assert_eq!(
            events(b"\x1bx"),
            [key(KeyCode::Char('x'), KeyModifiers::ALT)]
        );
        // A sequence cut off by the read waits for the rest.
        let mut p = KeyParser::default();
        p.push(b"j\x1b[1;");
        assert_eq!(p.next_event(), Some(k(KeyCode::Char('j'))));
        assert_eq!(p.next_event(), None);
        p.push(b"2A");
        assert_eq!(p.next_event(), Some(key(KeyCode::Up, KeyModifiers::SHIFT)));
        // ... and the rest can be taken raw.
        p.push(b"\x1b[93;5u");
        assert_eq!(p.take_raw(), b"\x1b[93;5u");
        assert!(p.is_empty());
    }

    #[test]
    fn extended_keyboard_encodings() {
        // Keys still kitty-encoded right after leaving an agent that turned it on.
        assert_eq!(
            events(b"\x1b[106u\x1b[106;5u\x1b[106;2u\x1b[13u\x1b[27u\x1b[106;1:3u"),
            [
                k(KeyCode::Char('j')),
                key(KeyCode::Char('j'), KeyModifiers::CONTROL),
                key(KeyCode::Char('J'), KeyModifiers::SHIFT),
                k(KeyCode::Enter),
                k(KeyCode::Esc),
                Input::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('j'),
                    KeyModifiers::NONE,
                    KeyEventKind::Release
                )),
            ]
        );
        assert_eq!(
            events(b"\x1b[27;5;99~\x1b[93::93;5u"),
            [
                key(KeyCode::Char('c'), KeyModifiers::CONTROL),
                key(KeyCode::Char(']'), KeyModifiers::CONTROL),
            ]
        );
    }

    #[test]
    fn mouse_and_terminal_replies() {
        assert_eq!(
            events(b"\x1b[<64;10;5M\x1b[<0;1;1m"),
            [
                Input::Mouse(Mouse {
                    code: 64,
                    col: 9,
                    row: 4,
                    press: true
                }),
                Input::Mouse(Mouse {
                    code: 0,
                    col: 0,
                    row: 0,
                    press: false
                }),
            ]
        );
        // Replies to queries an agent sent are not keys.
        assert_eq!(
            events(b"\x1b[?62;22c\x1b]11;rgb:0000/0000/0000\x1b\\\x1b[?5u\x1b[Iq"),
            [k(KeyCode::Char('q'))]
        );
    }

    #[test]
    fn pane_input_forwards_everything_but_detach_and_mouse() {
        let mut p = PaneInput::default();
        assert_eq!(
            p.feed(b"hi\x1b[A\x1b[97;5u"),
            [PaneChunk::Bytes(b"hi\x1b[A\x1b[97;5u".to_vec())]
        );
        assert_eq!(
            p.feed(b"a\x1b[<65;3;4Mb"),
            [
                PaneChunk::Bytes(b"a".to_vec()),
                PaneChunk::Mouse(Mouse {
                    code: 65,
                    col: 2,
                    row: 3,
                    press: true
                }),
                PaneChunk::Bytes(b"b".to_vec()),
            ]
        );
        // Detach in every encoding; what follows is for the list.
        for seq in [
            &b"\x1d"[..],
            b"\x1b[93;5u",
            b"\x1b[93::93;5u",
            b"\x1b[27;5;93~",
        ] {
            let mut input = b"x".to_vec();
            input.extend_from_slice(seq);
            input.extend_from_slice(b"\x1b[B");
            assert_eq!(
                p.feed(&input),
                [
                    PaneChunk::Bytes(b"x".to_vec()),
                    PaneChunk::Detach(b"\x1b[B".to_vec())
                ],
                "{seq:?}"
            );
        }
        // A lone Esc is sent right away.
        assert_eq!(p.feed(b"\x1b"), [PaneChunk::Bytes(b"\x1b".to_vec())]);
        // A mouse report cut in two.
        assert_eq!(p.feed(b"z\x1b[<64;1"), [PaneChunk::Bytes(b"z".to_vec())]);
        assert_eq!(
            p.feed(b";2M"),
            [PaneChunk::Mouse(Mouse {
                code: 64,
                col: 0,
                row: 1,
                press: true
            })]
        );
    }
}
