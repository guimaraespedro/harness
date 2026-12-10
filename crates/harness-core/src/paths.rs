//! Where harness keeps its files. Everything lives under `~/.harness/` unless the
//! `HARNESS_HOME` environment variable points somewhere else (used by tests).

use std::path::PathBuf;

/// Environment variable that overrides the harness home directory.
pub const HOME_ENV: &str = "HARNESS_HOME";

#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
}

impl Paths {
    /// Resolve the harness home from `HARNESS_HOME` or `~/.harness`.
    pub fn from_env() -> anyhow::Result<Self> {
        if let Some(home) = std::env::var_os(HOME_ENV).filter(|v| !v.is_empty()) {
            return Ok(Self {
                home: PathBuf::from(home),
            });
        }
        let user_home = dirs::home_dir()
            .ok_or_else(|| anyhow::anyhow!("could not determine your home directory"))?;
        Ok(Self {
            home: user_home.join(".harness"),
        })
    }

    pub fn at(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn socket(&self) -> PathBuf {
        self.home.join("harness.sock")
    }

    /// Unix socket paths are limited to ~104 bytes on macOS (108 on Linux).
    pub fn check_socket_path(&self) -> anyhow::Result<()> {
        let len = self.socket().as_os_str().len();
        if len >= 104 {
            anyhow::bail!(
                "the harness folder path is too long for a Unix socket ({len} bytes): {}. \
                 Set {HOME_ENV} to a shorter folder.",
                self.home.display()
            );
        }
        Ok(())
    }

    pub fn lock_file(&self) -> PathBuf {
        self.home.join("daemon.lock")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.home.join("logs")
    }

    pub fn scrollback_dir(&self) -> PathBuf {
        self.home.join("scrollback")
    }

    pub fn db_file(&self) -> PathBuf {
        self.home.join("harness.db")
    }

    /// Copies of user files taken before harness edits them.
    pub fn backups_dir(&self) -> PathBuf {
        self.home.join("backups")
    }

    /// Files generated per session (e.g. hook config for CLIs set up at launch), one
    /// folder per session id, deleted when the session ends.
    pub fn run_dir(&self) -> PathBuf {
        self.home.join("run")
    }

    /// Git worktrees created for sessions (`harness new --worktree`, `w`).
    pub fn worktrees_dir(&self) -> PathBuf {
        self.home.join("worktrees")
    }

    /// Worktrees PR reviews run in (M12), one per pull request.
    /// Each chat's history (M13): `<id>.json`.
    pub fn chats_dir(&self) -> PathBuf {
        self.home.join("chats")
    }

    pub fn reviews_dir(&self) -> PathBuf {
        self.home.join("reviews")
    }

    pub fn config_file(&self) -> PathBuf {
        self.home.join("config.json")
    }
}
