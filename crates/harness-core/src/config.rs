//! User settings from `~/.harness/config.json` (besides custom tools, which the adapters
//! crate reads from the same file).
//!
//! ```json
//! { "notifications": { "bell": true, "os": true }, "enter": "pane",
//!   "summarize": { "tool": "claude", "model": "haiku" },
//!   "review": { "tool": "claude", "model": "opus" }, "chat": true }
//! ```

use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub notifications: Notifications,
    /// What `Enter` on a session in the dashboard does.
    #[serde(default)]
    pub enter: EnterOpens,
    /// Which CLI writes session summaries (M10).
    #[serde(default)]
    pub summarize: SummarizeSettings,
    /// Which CLI reviews pull requests (M12).
    #[serde(default)]
    pub review: ReviewSettings,
    /// `"chat": false`: new sessions in the app (and PR reviews' Discuss) open in the
    /// tool's own terminal view instead of as a chat (M13).
    #[serde(default = "yes")]
    pub chat: bool,
    /// The permission mode new chats start in: the one last picked in a chat (the app
    /// writes it). `None`: Claude Code's own default.
    #[serde(default)]
    pub chat_mode: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            notifications: Default::default(),
            enter: Default::default(),
            summarize: Default::default(),
            review: Default::default(),
            chat: true,
            chat_mode: None,
        }
    }
}

/// `"review": { "tool": "claude", "model": "opus", "instructions": "…" }`: the agent CLI
/// that reviews pull requests (run headless through its adapter), optionally its model, and
/// instructions to use instead of the built-in ones.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReviewSettings {
    #[serde(default = "claude")]
    pub tool: String,
    #[serde(default)]
    pub model: Option<String>,
    /// Replaces the built-in review instructions (keep the answer format in them, or the
    /// review shows as plain text).
    #[serde(default)]
    pub instructions: Option<String>,
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self {
            tool: claude(),
            model: None,
            instructions: None,
        }
    }
}

/// `"summarize": { "tool": "claude", "model": "haiku" }`: the agent CLI that writes
/// session summaries (run headless through its adapter), and optionally its model.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SummarizeSettings {
    #[serde(default = "claude")]
    pub tool: String,
    /// The CLI's own model name; `None` = its default.
    #[serde(default)]
    pub model: Option<String>,
}

fn claude() -> String {
    "claude".into()
}

impl Default for SummarizeSettings {
    fn default() -> Self {
        Self {
            tool: claude(),
            model: None,
        }
    }
}

/// Where `Enter` on a session takes you.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EnterOpens {
    /// Type into it in the dashboard's right pane; the session list stays visible.
    #[default]
    Pane,
    /// Attach full screen (the whole terminal becomes the agent).
    #[serde(alias = "fullscreen", alias = "full_screen")]
    FullScreen,
}

/// What happens when a session starts waiting for you or finishes while you're not
/// attached to it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notifications {
    /// Ring the terminal bell (in the dashboard, and in whatever session you're attached
    /// to).
    #[serde(default = "yes")]
    pub bell: bool,
    /// Show an OS notification (macOS Notification Center / Linux desktop notification).
    #[serde(default = "yes")]
    pub os: bool,
}

fn yes() -> bool {
    true
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            bell: true,
            os: true,
        }
    }
}

impl Settings {
    /// Read settings; a missing file means defaults. A broken file is an error (so a typo
    /// doesn't silently do nothing).
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => anyhow::bail!("reading {}: {e}", path.display()),
        };
        serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("invalid {}: {e}", path.display()))
    }

    /// Like [`load`](Self::load), but falls back to defaults on errors.
    pub fn load_or_default(path: &Path) -> Self {
        Self::load(path).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_overrides() {
        let dir = std::env::temp_dir().join(format!("harness-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("config.json");
        assert!(Settings::load(&f).unwrap().notifications.os);
        std::fs::write(&f, r#"{"tools":{},"notifications":{"os":false}}"#).unwrap();
        let s = Settings::load(&f).unwrap();
        assert!(!s.notifications.os && s.notifications.bell);
        assert_eq!(s.enter, EnterOpens::Pane);
        std::fs::write(&f, r#"{"enter":"full-screen"}"#).unwrap();
        assert_eq!(Settings::load(&f).unwrap().enter, EnterOpens::FullScreen);
        std::fs::write(&f, r#"{"enter":"fullscreen"}"#).unwrap();
        assert_eq!(Settings::load(&f).unwrap().enter, EnterOpens::FullScreen);
        std::fs::write(&f, r#"{"enter":"window"}"#).unwrap();
        assert!(Settings::load(&f).is_err());
        std::fs::write(&f, r#"{"notifications":{"sound":false}}"#).unwrap();
        assert!(Settings::load(&f).is_err());
        assert_eq!(
            Settings::load(&f.with_extension("none"))
                .unwrap()
                .summarize
                .tool,
            "claude"
        );
        std::fs::write(&f, r#"{"summarize":{"model":"haiku"}}"#).unwrap();
        let s = Settings::load(&f).unwrap().summarize;
        assert_eq!(
            (s.tool.as_str(), s.model.as_deref()),
            ("claude", Some("haiku"))
        );
        std::fs::write(
            &f,
            r#"{"review":{"model":"opus","instructions":"Be terse."}}"#,
        )
        .unwrap();
        let r = Settings::load(&f).unwrap().review;
        assert_eq!(r.tool, "claude");
        assert_eq!(r.model.as_deref(), Some("opus"));
        assert_eq!(r.instructions.as_deref(), Some("Be terse."));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
