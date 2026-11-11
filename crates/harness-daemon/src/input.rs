//! Reconstructing lines the user types into an agent, to title sessions whose CLI doesn't
//! report prompts through hooks. Best effort: plain typing, backspace, Ctrl-U / Ctrl-W
//! and pastes work; cursor movement and escape sequences are ignored (dropped).

/// Longest line kept (bytes); a longer one is still used, cut to this.
const MAX_LINE: usize = 4096;

#[derive(Default)]
pub struct LineTracker {
    line: String,
    /// Bytes of an incomplete UTF-8 character.
    partial: Vec<u8>,
    esc: Esc,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Esc {
    #[default]
    None,
    /// After ESC.
    Start,
    /// Inside `ESC [ …` (until a final byte 0x40..=0x7e).
    Csi,
    /// Inside `ESC O x` (one more byte).
    Ss3,
    /// Inside `ESC ] …` (until BEL or ESC \).
    Osc,
}

impl LineTracker {
    /// Feed typed bytes; returns every line completed by Enter.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut done = Vec::new();
        for &b in bytes {
            match self.esc {
                Esc::Start => {
                    self.esc = match b {
                        b'[' => Esc::Csi,
                        b'O' => Esc::Ss3,
                        b']' => Esc::Osc,
                        _ => Esc::None, // Alt+key
                    };
                    continue;
                }
                Esc::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        self.esc = Esc::None;
                    }
                    continue;
                }
                Esc::Ss3 => {
                    self.esc = Esc::None;
                    continue;
                }
                Esc::Osc => {
                    if b == 0x07 || b == 0x1b {
                        self.esc = Esc::None;
                    }
                    continue;
                }
                Esc::None => {}
            }
            match b {
                0x1b => {
                    self.partial.clear();
                    self.esc = Esc::Start;
                }
                b'\r' | b'\n' => {
                    let line = std::mem::take(&mut self.line);
                    self.partial.clear();
                    if !line.trim().is_empty() {
                        done.push(line);
                    }
                }
                0x7f | 0x08 => {
                    self.partial.clear();
                    self.line.pop();
                }
                0x15 => self.line.clear(), // Ctrl-U
                0x17 => {
                    // Ctrl-W: delete the last word.
                    let trimmed = self.line.trim_end().len();
                    self.line.truncate(trimmed);
                    let cut = self.line.rfind(' ').map(|i| i + 1).unwrap_or(0);
                    self.line.truncate(cut);
                }
                0x03 => self.line.clear(), // Ctrl-C
                b'\t' => self.push_char(' '),
                b if b < 0x20 => {}
                b if b < 0x80 => self.push_char(b as char),
                b => {
                    self.partial.push(b);
                    match std::str::from_utf8(&self.partial) {
                        Ok(s) => {
                            let s = s.to_string();
                            self.partial.clear();
                            for c in s.chars() {
                                self.push_char(c);
                            }
                        }
                        Err(e) if e.error_len().is_some() => self.partial.clear(),
                        Err(_) => {} // wait for the rest of the character
                    }
                }
            }
        }
        done
    }

    fn push_char(&mut self, c: char) {
        if self.line.len() < MAX_LINE {
            self.line.push(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_editing_and_escape_sequences() {
        let mut t = LineTracker::default();
        assert!(t.feed(b"fix the lo").is_empty());
        assert_eq!(t.feed(b"ginn\x7f bug\r"), ["fix the login bug"]);
        // Arrow keys, kitty-style key reports and focus events are dropped.
        assert_eq!(
            t.feed(b"\x1b[Aadd\x1b[I tests\x1bOD\x1b[97;5u\r"),
            ["add tests"]
        );
        assert_eq!(t.feed(b"oops\x15redo it\r"), ["redo it"]);
        assert_eq!(t.feed(b"one two\x17three\r"), ["one three"]);
        assert!(t.feed(b"\r\r  \r").is_empty());
        // UTF-8 split across reads, and a bracketed paste.
        assert_eq!(t.feed("caf".as_bytes()), Vec::<String>::new());
        let e = "é".as_bytes();
        assert!(t.feed(&e[..1]).is_empty());
        assert_eq!(t.feed(&[&e[1..], b"\r"].concat()), ["café"]);
        assert_eq!(t.feed(b"\x1b[200~pasted text\x1b[201~\r"), ["pasted text"]);
    }
}
