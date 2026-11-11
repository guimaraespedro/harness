//! Terminal modes the vt100 emulator doesn't track but that matter for how keys reach the
//! agent: the kitty keyboard protocol stack, xterm modifyOtherKeys, and focus reporting.
//! We watch the agent's output for them and re-send them when a client attaches, so the
//! client's terminal encodes keys the way the agent expects.

const MAX_CSI_LEN: usize = 64;
const MAX_KITTY_STACK: usize = 32;

#[derive(Default)]
enum Scan {
    #[default]
    Ground,
    Esc,
    Csi(Vec<u8>),
}

#[derive(Default)]
pub struct ModeTracker {
    scan: Scan,
    /// Kitty keyboard flags when the stack is empty (set via `CSI = flags ; mode u`).
    kitty_base: u32,
    kitty_stack: Vec<u32>,
    modify_other_keys: u32,
    focus_reporting: bool,
}

fn num(s: &[u8]) -> Option<u32> {
    std::str::from_utf8(s).ok()?.parse().ok()
}

impl ModeTracker {
    pub fn process(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.scan = match std::mem::take(&mut self.scan) {
                Scan::Ground | Scan::Esc if b == 0x1b => Scan::Esc,
                Scan::Ground => Scan::Ground,
                Scan::Esc if b == b'[' => Scan::Csi(Vec::new()),
                Scan::Esc => Scan::Ground,
                Scan::Csi(mut buf) => match b {
                    0x20..=0x3f if buf.len() < MAX_CSI_LEN => {
                        buf.push(b);
                        Scan::Csi(buf)
                    }
                    0x40..=0x7e => {
                        self.csi(&buf, b);
                        Scan::Ground
                    }
                    0x1b => Scan::Esc,
                    _ => Scan::Ground,
                },
            };
        }
    }

    fn kitty_top(&mut self) -> &mut u32 {
        match self.kitty_stack.last_mut() {
            Some(top) => top,
            None => &mut self.kitty_base,
        }
    }

    fn csi(&mut self, params: &[u8], fin: u8) {
        let (prefix, rest) = match params.first() {
            Some(&p @ (b'>' | b'<' | b'=' | b'?')) => (Some(p), &params[1..]),
            _ => (None, params),
        };
        let fields: Vec<&[u8]> = rest.split(|&b| b == b';').collect();
        match (prefix, fin) {
            (Some(b'>'), b'u') => {
                if self.kitty_stack.len() >= MAX_KITTY_STACK {
                    self.kitty_stack.remove(0);
                }
                self.kitty_stack.push(num(fields[0]).unwrap_or(0));
            }
            (Some(b'<'), b'u') => {
                let n = num(fields[0]).unwrap_or(1).max(1) as usize;
                let keep = self.kitty_stack.len().saturating_sub(n);
                if n > self.kitty_stack.len() {
                    self.kitty_base = 0;
                }
                self.kitty_stack.truncate(keep);
            }
            (Some(b'='), b'u') => {
                let flags = num(fields[0]).unwrap_or(0);
                let mode = fields.get(1).and_then(|f| num(f)).unwrap_or(1);
                let top = self.kitty_top();
                match mode {
                    2 => *top |= flags,
                    3 => *top &= !flags,
                    _ => *top = flags,
                }
            }
            (Some(b'>'), b'm') if num(fields[0]) == Some(4) => {
                self.modify_other_keys = fields.get(1).and_then(|f| num(f)).unwrap_or(0);
            }
            (Some(b'?'), b'h' | b'l') if fields.iter().any(|f| num(f) == Some(1004)) => {
                self.focus_reporting = fin == b'h';
            }
            _ => {}
        }
    }

    /// The agent asked for focus-in / focus-out reports (`CSI ? 1004 h`).
    pub fn focus_reporting(&self) -> bool {
        self.focus_reporting
    }

    /// Escape sequences that put a fresh terminal into the tracked modes.
    pub fn replay(&self) -> String {
        let mut out = String::new();
        if self.kitty_base != 0 {
            out.push_str(&format!("\x1b[={};1u", self.kitty_base));
        }
        for flags in &self.kitty_stack {
            out.push_str(&format!("\x1b[>{flags}u"));
        }
        if self.modify_other_keys != 0 {
            out.push_str(&format!("\x1b[>4;{}m", self.modify_other_keys));
        }
        if self.focus_reporting {
            out.push_str("\x1b[?1004h");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_claude_code_keyboard_modes() {
        let mut t = ModeTracker::default();
        // What Claude Code sends at startup in iTerm2, split across chunks.
        t.process(b"hi\x1b[?1004h\x1b[>4;2m\x1b[");
        t.process(b">5u more text");
        assert_eq!(t.replay(), "\x1b[>5u\x1b[>4;2m\x1b[?1004h");
        t.process(b"\x1b[<u\x1b[>4;0m\x1b[?1004l");
        assert_eq!(t.replay(), "");
    }

    #[test]
    fn kitty_set_and_pop_semantics() {
        let mut t = ModeTracker::default();
        t.process(b"\x1b[=1;1u\x1b[>3u\x1b[=4;2u");
        assert_eq!(t.replay(), "\x1b[=1;1u\x1b[>7u");
        t.process(b"\x1b[<5u");
        assert_eq!(t.replay(), "");
    }
}
