//! Telling the user a session needs them: OS notifications, and a terminal bell that's
//! safe to slip into an attached agent's output.

use std::io::Write;
use std::path::PathBuf;

/// Tests set this to a file: notifications are appended to it (`title\tbody` lines)
/// instead of being shown, so test runs don't fill the notification center.
pub const NOTIFY_LOG_ENV: &str = "HARNESS_NOTIFY_LOG";

pub struct Notifier {
    log: Option<PathBuf>,
}

impl Notifier {
    pub fn from_env() -> Self {
        let log = std::env::var_os(NOTIFY_LOG_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        if log.is_none() {
            set_macos_app();
        }
        Self { log }
    }

    /// Show an OS notification (in the background; never blocks or fails).
    pub fn show(&self, title: &str, body: &str) {
        if let Some(path) = &self.log {
            let line = format!("{title}\t{body}\n");
            let res = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .and_then(|mut f| f.write_all(line.as_bytes()));
            if let Err(e) = res {
                tracing::warn!("writing {}: {e}", path.display());
            }
            return;
        }
        let (title, body) = (title.to_string(), body.to_string());
        let spawned = std::thread::Builder::new()
            .name("notify".into())
            .spawn(move || {
                if let Err(e) = notify_rust::Notification::new()
                    .summary(&title)
                    .body(&body)
                    .show()
                {
                    tracing::warn!("showing a notification failed: {e}");
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("notification thread: {e}");
        }
    }
}

/// On macOS a notification is shown as coming from an app. Use the terminal the daemon was
/// started from (so it has that terminal's icon and notification settings) when we know
/// it; otherwise notify-rust's default.
fn set_macos_app() {
    #[cfg(target_os = "macos")]
    {
        let bundle = match std::env::var("TERM_PROGRAM").as_deref() {
            Ok("iTerm.app") => "com.googlecode.iterm2",
            Ok("Apple_Terminal") => "com.apple.Terminal",
            Ok("WezTerm") => "com.github.wez.wezterm",
            Ok("ghostty") => "com.mitchellh.ghostty",
            Ok("vscode") => "com.microsoft.VSCode",
            _ => return,
        };
        if let Err(e) = notify_rust::set_application(bundle) {
            tracing::debug!("set_application({bundle}): {e:?}");
        }
    }
}

/// Follows an agent's output to know when it's between escape sequences and characters,
/// so a bell (`BEL`) can be inserted without changing what's drawn. (`BEL` ends an OSC
/// string, e.g. a window-title change, so it must not land inside one.)
#[derive(Default)]
pub struct SafePoint {
    state: Seq,
    /// UTF-8 continuation bytes still expected.
    utf8_left: u8,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Seq {
    #[default]
    Ground,
    Escape,
    /// `ESC [` … final byte.
    Csi,
    /// `ESC ]`, `ESC P`, `ESC _`, `ESC ^`, `ESC X` … until `BEL` or `ESC \`.
    Str,
    /// `ESC` inside a string (`ESC \` ends it).
    StrEscape,
    /// `ESC (` etc.: one more byte.
    Charset,
}

impl SafePoint {
    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.state = match self.state {
                Seq::Ground => {
                    if self.utf8_left > 0 && b & 0xc0 == 0x80 {
                        self.utf8_left -= 1;
                        continue;
                    }
                    self.utf8_left = match b {
                        0xc0..=0xdf => 1,
                        0xe0..=0xef => 2,
                        0xf0..=0xf7 => 3,
                        _ => 0,
                    };
                    if b == 0x1b {
                        Seq::Escape
                    } else {
                        Seq::Ground
                    }
                }
                Seq::Escape => match b {
                    b'[' => Seq::Csi,
                    b']' | b'P' | b'_' | b'^' | b'X' => Seq::Str,
                    b'(' | b')' | b'*' | b'+' | b'#' | b'%' | b' ' => Seq::Charset,
                    _ => Seq::Ground,
                },
                Seq::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        Seq::Ground
                    } else {
                        Seq::Csi
                    }
                }
                Seq::Str => match b {
                    0x07 => Seq::Ground,
                    0x1b => Seq::StrEscape,
                    _ => Seq::Str,
                },
                Seq::StrEscape => match b {
                    b'\\' => Seq::Ground,
                    0x1b => Seq::StrEscape,
                    _ => Seq::Str,
                },
                Seq::Charset => Seq::Ground,
            };
        }
    }

    /// A bell can be written now.
    pub fn safe(&self) -> bool {
        self.state == Seq::Ground && self.utf8_left == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_points() {
        let mut s = SafePoint::default();
        assert!(s.safe());
        s.feed(b"hello \x1b[3");
        assert!(!s.safe());
        s.feed(b"1m red");
        assert!(s.safe());
        s.feed(b"\x1b]0;my ti");
        assert!(!s.safe());
        s.feed(b"tle\x07");
        assert!(s.safe());
        s.feed(b"\x1b]8;;http://x\x1b");
        assert!(!s.safe());
        s.feed(b"\\link");
        assert!(s.safe());
        let e = "é".as_bytes();
        s.feed(&e[..1]);
        assert!(!s.safe());
        s.feed(&e[1..]);
        assert!(s.safe());
        s.feed(b"\x1b(");
        assert!(!s.safe());
        s.feed(b"B");
        assert!(s.safe());
    }

    #[test]
    fn notification_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.log");
        let n = Notifier {
            log: Some(path.clone()),
        };
        n.show("a", "b");
        n.show("c", "d");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "a\tb\nc\td\n");
    }
}
