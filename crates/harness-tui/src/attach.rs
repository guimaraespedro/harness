//! Attach passthrough: the whole terminal becomes the agent until `Ctrl-]`.
//!
//! Bytes typed by the user go straight to the daemon (and on to the agent); bytes from the
//! daemon go straight to the terminal. Window resizes are forwarded via a callback.

use crate::terminal::{self, RawModeGuard};
use harness_core::DETACH_BYTE;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// How an attach ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachEnd {
    /// The user pressed `Ctrl-]`.
    Detached,
    /// The daemon closed the stream (agent exited, or daemon stopped).
    StreamClosed,
}

/// Other encodings of Ctrl-] used when an agent turns on extended keyboard modes:
/// kitty keyboard protocol and xterm modifyOtherKeys.
const DETACH_SEQUENCES: [&[u8]; 2] = [b"\x1b[93;5u", b"\x1b[27;5;93~"];

/// Position of the first detach key in `buf`: (start, len).
pub fn find_detach(buf: &[u8]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> =
        buf.iter().position(|&b| b == DETACH_BYTE).map(|i| (i, 1));
    for seq in DETACH_SEQUENCES {
        if let Some(i) = buf.windows(seq.len()).position(|w| w == seq) {
            if best.is_none_or(|(b, _)| i < b) {
                best = Some((i, seq.len()));
            }
        }
    }
    best
}

static WINCH: AtomicBool = AtomicBool::new(false);

extern "C" fn on_winch(_: libc::c_int) {
    WINCH.store(true, Ordering::SeqCst);
}

fn install_winch_handler() {
    unsafe {
        libc::signal(
            libc::SIGWINCH,
            on_winch as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
    }
}

/// Tracks whether the agent's output last switched the alternate screen on or off, so we
/// only leave the alternate screen on detach if the agent was in it.
#[derive(Default)]
struct AltScreenTracker {
    on: bool,
    tail: Vec<u8>,
}

impl AltScreenTracker {
    fn feed(&mut self, bytes: &[u8]) {
        let mut hay = std::mem::take(&mut self.tail);
        hay.extend_from_slice(bytes);
        let mut last: Option<(usize, bool)> = None;
        for (seq, on) in [
            (&b"\x1b[?1049h"[..], true),
            (b"\x1b[?1049l", false),
            (b"\x1b[?1047h", true),
            (b"\x1b[?1047l", false),
            (b"\x1b[?47h", true),
            (b"\x1b[?47l", false),
        ] {
            if let Some(i) = hay.windows(seq.len()).rposition(|w| w == seq) {
                if last.is_none_or(|(j, _)| i > j) {
                    last = Some((i, on));
                }
            }
        }
        if let Some((_, on)) = last {
            self.on = on;
        }
        let keep = hay.len().min(8);
        self.tail = hay[hay.len() - keep..].to_vec();
    }
}

/// Run the passthrough on an already-attached stream (the `Attached` response has been
/// read). `resize` is called with (cols, rows) whenever the terminal window changes size.
pub fn run(stream: UnixStream, resize: impl Fn(u16, u16)) -> anyhow::Result<AttachEnd> {
    let mut guard = RawModeGuard::enter()?;
    install_winch_handler();
    WINCH.store(false, Ordering::SeqCst);

    let closed = Arc::new(AtomicBool::new(false));
    let alt = Arc::new(std::sync::Mutex::new(AltScreenTracker::default()));

    // Daemon → terminal.
    let mut from_daemon = stream.try_clone()?;
    let output = {
        let closed = Arc::clone(&closed);
        let alt = Arc::clone(&alt);
        std::thread::spawn(move || {
            let mut out = std::io::stdout();
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                match from_daemon.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut a) = alt.lock() {
                            a.feed(&buf[..n]);
                        }
                        if out.write_all(&buf[..n]).and_then(|_| out.flush()).is_err() {
                            break;
                        }
                    }
                }
            }
            closed.store(true, Ordering::SeqCst);
        })
    };

    // Terminal → daemon, on this thread, polling so we notice resizes and stream end.
    let mut to_daemon = stream;
    let mut buf = [0u8; 4096];
    let end = loop {
        if closed.load(Ordering::SeqCst) {
            break AttachEnd::StreamClosed;
        }
        if WINCH.swap(false, Ordering::SeqCst) {
            let (cols, rows) = terminal::size();
            resize(cols, rows);
        }
        let mut pfd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if rc <= 0 {
            continue; // timeout or EINTR (e.g. SIGWINCH)
        }
        if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
            && pfd.revents & libc::POLLIN == 0
        {
            // Our terminal went away; the agent keeps running in the daemon.
            break AttachEnd::Detached;
        }
        let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break AttachEnd::Detached;
        }
        let data = &buf[..n as usize];
        if let Some((i, _)) = find_detach(data) {
            if i > 0 {
                let _ = to_daemon.write_all(&data[..i]);
            }
            break AttachEnd::Detached;
        }
        if to_daemon.write_all(data).is_err() {
            break AttachEnd::StreamClosed;
        }
    };

    let _ = to_daemon.shutdown(std::net::Shutdown::Both);
    let _ = output.join();
    guard.leave_alternate_screen = alt.lock().map(|a| a.on).unwrap_or(false);
    drop(guard);
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_plain_and_extended_detach_keys() {
        assert_eq!(find_detach(b"abc\x1ddef"), Some((3, 1)));
        assert_eq!(find_detach(b"x\x1b[93;5u"), Some((1, 7)));
        assert_eq!(find_detach(b"\x1b[27;5;93~"), Some((0, 10)));
        assert_eq!(find_detach(b"hello"), None);
    }

    #[test]
    fn tracks_alternate_screen_across_chunks() {
        let mut t = AltScreenTracker::default();
        t.feed(b"hello \x1b[?10");
        t.feed(b"49h app");
        assert!(t.on);
        t.feed(b"\x1b[?1049l");
        assert!(!t.on);
    }
}
