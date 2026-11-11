//! Putting the user's terminal into raw mode and always getting it back out.

use std::io::Write;
use std::sync::Once;

/// Undo anything an agent (or the dashboard) may have switched on (mouse, bracketed paste,
/// app cursor keys, focus events, kitty keyboard flags, xterm modifyOtherKeys, cursor
/// shape) and reset colours / show the cursor. `CSI < 99 u` pops the whole kitty keyboard
/// stack.
pub const RESET_MODES: &str = "\x1b[0m\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\
\x1b[?1015l\x1b[?2004l\x1b[?1004l\x1b[?1l\x1b>\x1b[<99u\x1b[=0;1u\x1b[>4;0m\x1b[0 q";

/// Restore the terminal to normal. Safe to call more than once.
pub fn restore(leave_alternate_screen: bool) {
    let mut out = std::io::stdout();
    if leave_alternate_screen {
        let _ = out.write_all(b"\x1b[?1049l");
    }
    let _ = out.write_all(RESET_MODES.as_bytes());
    let _ = out.flush();
    // Drop key bytes still queued from the agent's keyboard mode (e.g. a key-release
    // report) so they don't get typed into the shell.
    std::thread::sleep(std::time::Duration::from_millis(30));
    unsafe {
        libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
    }
    let _ = crossterm::terminal::disable_raw_mode();
}

/// Install (once) a panic hook that restores the terminal before printing the panic.
pub fn install_panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore(true);
            prev(info);
        }));
    });
}

/// Raw mode for as long as this guard lives.
pub struct RawModeGuard {
    pub leave_alternate_screen: bool,
}

impl RawModeGuard {
    pub fn enter() -> anyhow::Result<Self> {
        install_panic_hook();
        crossterm::terminal::enable_raw_mode()
            .map_err(|e| anyhow::anyhow!("attach needs an interactive terminal ({e})"))?;
        Ok(Self {
            leave_alternate_screen: false,
        })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        restore(self.leave_alternate_screen);
    }
}

/// Current terminal size as (cols, rows), with a sane fallback.
pub fn size() -> (u16, u16) {
    match crossterm::terminal::size() {
        Ok((c, r)) if c > 0 && r > 0 => (c, r),
        _ => (80, 24),
    }
}
