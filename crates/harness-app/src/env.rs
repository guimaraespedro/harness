//! The environment agents are started with.
//!
//! A Mac app opened from the Dock or Finder gets launchd's bare environment (`PATH` is
//! `/usr/bin:/bin:/usr/sbin:/sbin`, no `LANG`…), so `claude` or `npx` wouldn't be found.
//! Like VS Code, the app asks the user's login shell for its environment once at startup
//! and starts agents (and the daemon) with that.

use std::collections::BTreeMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MARKER: &str = "__HARNESS_ENV_START__";

/// What a login shell is started with (besides a basic `PATH`): who the user is and what
/// macOS itself sets up for every app.
const KEEP: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "SSH_AUTH_SOCK",
    "__CF_USER_TEXT_ENCODING",
];

/// Variables that describe the app or the terminal it was started from, not the user's
/// setup: agents in the app's terminal view must not see them.
const DROP: &[&str] = &[
    "__CFBundleIdentifier",
    "XPC_SERVICE_NAME",
    "XPC_FLAGS",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "ITERM_SESSION_ID",
    "ITERM_PROFILE",
    "LC_TERMINAL",
    "LC_TERMINAL_VERSION",
    "COLORFGBG",
    "SHLVL",
    "PWD",
    "OLDPWD",
    "_",
    "HARNESS_SESSION_ID",
    "HARNESS_HOOK_TOKEN",
];

/// Ask `shell` (as a login, interactive shell, like a new terminal tab) for its
/// environment. Gives up after `timeout` (a slow or broken shell config).
pub fn login_shell_env(shell: &str, timeout: Duration) -> anyhow::Result<BTreeMap<String, String>> {
    let script = format!("printf '%s' '{MARKER}'; /usr/bin/env -0");
    // Start from a clean slate, like a new terminal tab: whatever launched the app (e.g.
    // `open` run inside another agent) must not leak into the sessions.
    let mut cmd = Command::new(shell);
    cmd.args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .current_dir(dirs::home_dir().unwrap_or_else(|| "/".into()));
    for k in KEEP {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    let mut child = cmd.spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("no stdout"))?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("{shell} took more than {timeout:?} to start");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = reader
        .join()
        .map_err(|_| anyhow::anyhow!("reading the shell's output failed"))?;
    parse_env_output(&out).ok_or_else(|| anyhow::anyhow!("{shell} printed no environment"))
}

/// The `NAME=value\0…` list after the marker.
pub fn parse_env_output(out: &[u8]) -> Option<BTreeMap<String, String>> {
    let text = String::from_utf8_lossy(out);
    let (_, list) = text.rsplit_once(MARKER)?;
    let env: BTreeMap<String, String> = list
        .split('\0')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            let k = k.trim_start_matches('\n');
            (!k.is_empty()).then(|| (k.to_string(), v.to_string()))
        })
        .collect();
    env.contains_key("PATH").then_some(env)
}

/// The user's shell: `$SHELL`, else the account's shell, else `/bin/zsh`.
pub fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/zsh".into())
}

/// When the login shell can't be asked: this process's environment with the usual
/// places programs live added to `PATH`.
pub fn fallback_env() -> BTreeMap<String, String> {
    let mut env = harness_client::client_env();
    let home = dirs::home_dir()
        .map(|h| h.display().to_string())
        .unwrap_or_default();
    let mut path: Vec<String> = env
        .get("PATH")
        .map(|p| p.split(':').map(String::from).collect())
        .unwrap_or_default();
    for extra in [
        "/opt/homebrew/bin".to_string(),
        "/usr/local/bin".to_string(),
        format!("{home}/.local/bin"),
        format!("{home}/.cargo/bin"),
        format!("{home}/.bun/bin"),
        "/usr/bin".to_string(),
        "/bin".to_string(),
        "/usr/sbin".to_string(),
        "/sbin".to_string(),
    ] {
        if !path.contains(&extra) {
            path.push(extra);
        }
    }
    env.insert("PATH".into(), path.join(":"));
    env
}

/// The environment for agents and the daemon: the login shell's, cleaned of the app's own
/// variables, with a terminal type matching the app's terminal view, a UTF-8 locale, and
/// harness's own settings (`HARNESS_*`) from the app's environment.
pub fn agent_env(
    mut env: BTreeMap<String, String>,
    app_env: &BTreeMap<String, String>,
    locale: Option<&str>,
) -> BTreeMap<String, String> {
    for k in DROP {
        env.remove(*k);
    }
    env.insert("TERM".into(), "xterm-256color".into());
    env.insert("COLORTERM".into(), "truecolor".into());
    let has_locale = ["LANG", "LC_ALL", "LC_CTYPE"]
        .iter()
        .any(|k| env.get(*k).is_some_and(|v| !v.is_empty()));
    if !has_locale {
        // Like Terminal.app: the Mac's region, in UTF-8.
        let base = locale
            .map(|l| l.split('@').next().unwrap_or(l).to_string())
            .filter(|l| !l.is_empty() && l.is_ascii())
            .unwrap_or_else(|| "en_US".into());
        env.insert("LANG".into(), format!("{base}.UTF-8"));
    }
    for (k, v) in app_env {
        if k.starts_with("HARNESS_") && k != "HARNESS_SESSION_ID" && k != "HARNESS_HOOK_TOKEN" {
            env.insert(k.clone(), v.clone());
        }
    }
    env
}

/// The Mac's region setting (`en_CA`), for `LANG`.
pub fn mac_locale() -> Option<String> {
    let out = Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleLocale"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let l = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!l.is_empty()).then_some(l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_env_after_noise() {
        let out = b"welcome to zsh!\n\x1b]0;title\x07__HARNESS_ENV_START__PATH=/a:/b\0HOME=/Users/me\0MULTI=line1\nline2\0";
        let env = parse_env_output(out).unwrap();
        assert_eq!(env["PATH"], "/a:/b");
        assert_eq!(env["HOME"], "/Users/me");
        assert_eq!(env["MULTI"], "line1\nline2");
        assert!(parse_env_output(b"no marker").is_none());
    }

    #[test]
    fn agent_env_cleans_and_completes() {
        let mut login = BTreeMap::new();
        login.insert("PATH".to_string(), "/opt/homebrew/bin:/usr/bin".to_string());
        login.insert("TERM_PROGRAM".to_string(), "iTerm.app".to_string());
        login.insert("__CFBundleIdentifier".to_string(), "x".to_string());
        login.insert("HARNESS_SESSION_ID".to_string(), "abc".to_string());
        let mut app = BTreeMap::new();
        app.insert("HARNESS_CLAUDE_BIN".to_string(), "/fake".to_string());
        app.insert("HARNESS_SESSION_ID".to_string(), "nope".to_string());
        app.insert("OTHER".to_string(), "x".to_string());
        let env = agent_env(login, &app, Some("en_CA"));
        assert_eq!(env["TERM"], "xterm-256color");
        assert_eq!(env["COLORTERM"], "truecolor");
        assert_eq!(env["LANG"], "en_CA.UTF-8");
        assert_eq!(env["HARNESS_CLAUDE_BIN"], "/fake");
        assert!(!env.contains_key("TERM_PROGRAM"));
        assert!(!env.contains_key("__CFBundleIdentifier"));
        assert!(!env.contains_key("HARNESS_SESSION_ID"));
        assert!(!env.contains_key("OTHER"));

        let mut login = BTreeMap::new();
        login.insert("LANG".to_string(), "fr_FR.UTF-8".to_string());
        assert_eq!(
            agent_env(login, &BTreeMap::new(), Some("en_CA"))["LANG"],
            "fr_FR.UTF-8"
        );
    }

    #[test]
    fn asks_a_real_login_shell_from_a_clean_slate() {
        // Something the app inherited from whatever launched it (e.g. another agent's
        // session markers) must not reach the sessions.
        std::env::set_var("HARNESS_TEST_LEAK_MARKER", "1");
        let env = login_shell_env("/bin/sh", Duration::from_secs(10)).unwrap();
        assert!(env.contains_key("PATH"), "{env:?}");
        assert!(env.contains_key("HOME"), "{env:?}");
        assert!(!env.contains_key("HARNESS_TEST_LEAK_MARKER"), "{env:?}");
    }

    #[test]
    fn fallback_has_homebrew() {
        assert!(fallback_env()["PATH"].contains("/opt/homebrew/bin"));
    }
}
