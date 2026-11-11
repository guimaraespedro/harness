//! SQLite storage (`~/.harness/harness.db`): sessions, so they survive a daemon restart, and
//! the folders where hooks are installed, so a crashed daemon's hooks get cleaned up.

use harness_core::{SessionInfo, SessionKind, SessionState, Status, WorktreeInfo};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const SCHEMA_VERSION: i64 = 3;

pub struct Store {
    conn: Mutex<Connection>,
}

/// A session as saved in the database.
#[derive(Debug, Clone)]
pub struct SavedSession {
    pub info: SessionInfo,
    pub rows: u16,
    pub cols: u16,
}

fn state_str(s: &SessionState) -> (&'static str, Option<i32>) {
    match s {
        SessionState::Running => ("running", None),
        SessionState::Exited { code } => ("exited", *code),
        SessionState::Stopped => ("stopped", None),
    }
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            anyhow::bail!(
                "the harness database was written by a newer version of harness (schema {version})"
            );
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id           TEXT PRIMARY KEY,
                name         TEXT NOT NULL,
                tool         TEXT NOT NULL,
                cwd          TEXT NOT NULL,
                command      TEXT NOT NULL,
                created_at   INTEGER NOT NULL,
                state        TEXT NOT NULL,
                exit_code    INTEGER,
                status       TEXT NOT NULL,
                status_since INTEGER NOT NULL,
                native_id    TEXT,
                rows         INTEGER NOT NULL,
                cols         INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS hook_installs (
                tool TEXT NOT NULL,
                cwd  TEXT NOT NULL,
                PRIMARY KEY (tool, cwd)
            );",
        )?;
        if version < 2 {
            // M4: what's needed to resume a session, its title and its worktree. A fresh
            // database gets these too (the CREATE above is the v1 shape).
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN model TEXT;
                 ALTER TABLE sessions ADD COLUMN args TEXT NOT NULL DEFAULT '[]';
                 ALTER TABLE sessions ADD COLUMN auto_title INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE sessions ADD COLUMN wt_repo TEXT;
                 ALTER TABLE sessions ADD COLUMN wt_branch TEXT;",
            )?;
        }
        if version < 3 {
            // M6: agent or plain terminal. Older sessions are all agents.
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN kind TEXT NOT NULL DEFAULT 'agent';",
            )?;
        }
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn save(&self, info: &SessionInfo, rows: u16, cols: u16) -> anyhow::Result<()> {
        let (state, code) = state_str(&info.state);
        self.conn().execute(
            "INSERT INTO sessions (id, name, tool, cwd, command, created_at, state, exit_code,
                                   status, status_since, native_id, rows, cols, model, args,
                                   auto_title, wt_repo, wt_branch, kind)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18, ?19)
             ON CONFLICT(id) DO UPDATE SET
                name = ?2, command = ?5, state = ?7, exit_code = ?8, status = ?9,
                status_since = ?10, native_id = ?11, rows = ?12, cols = ?13, model = ?14,
                args = ?15, auto_title = ?16, wt_repo = ?17, wt_branch = ?18
             -- A removed session stays removed, even if a save was already on its way.
             WHERE sessions.state != 'removed'",
            params![
                info.id,
                info.name,
                info.tool,
                info.cwd.to_string_lossy(),
                serde_json::to_string(&info.command)?,
                info.created_at as i64,
                state,
                code,
                info.status.as_str(),
                info.status_since as i64,
                info.native_id,
                rows,
                cols,
                info.model,
                serde_json::to_string(&info.args)?,
                info.auto_title,
                info.worktree
                    .as_ref()
                    .map(|w| w.repo.to_string_lossy().into_owned()),
                info.worktree.as_ref().map(|w| w.branch.clone()),
                info.kind.as_str(),
            ],
        )?;
        Ok(())
    }

    /// The user removed a session (`x`). Its row stays, marked `removed`, so a late save
    /// from the dying session can't bring it back.
    pub fn remove(&self, id: &str) -> anyhow::Result<()> {
        self.conn()
            .execute("UPDATE sessions SET state = 'removed' WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Sessions to show after a daemon start. Sessions that were still running when the
    /// previous daemon went away are marked `stopped`; sessions that had already exited
    /// are left out (they stay in the database).
    pub fn load_for_restart(&self) -> anyhow::Result<Vec<SavedSession>> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET state = 'stopped' WHERE state = 'running'",
            [],
        )?;
        let mut stmt = conn.prepare(
            "SELECT id, name, tool, cwd, command, created_at, status, status_since, native_id,
                    rows, cols, model, args, auto_title, wt_repo, wt_branch, kind
             FROM sessions WHERE state = 'stopped' ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |r| {
            let command: String = r.get(4)?;
            let status: String = r.get(6)?;
            let args: String = r.get(12)?;
            let worktree = match (r.get::<_, Option<String>>(14)?, r.get(15)?) {
                (Some(repo), Some(branch)) => Some(WorktreeInfo {
                    repo: PathBuf::from(repo),
                    branch,
                }),
                _ => None,
            };
            let kind: String = r.get(16)?;
            Ok(SavedSession {
                info: SessionInfo {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    tool: r.get(2)?,
                    cwd: PathBuf::from(r.get::<_, String>(3)?),
                    command: serde_json::from_str(&command).unwrap_or_default(),
                    created_at: r.get::<_, i64>(5)?.max(0) as u64,
                    state: SessionState::Stopped,
                    attached: 0,
                    status: Status::parse(&status).unwrap_or_default(),
                    status_since: r.get::<_, i64>(7)?.max(0) as u64,
                    native_id: r.get(8)?,
                    model: r.get(11)?,
                    args: serde_json::from_str(&args).unwrap_or_default(),
                    auto_title: r.get(13)?,
                    worktree,
                    kind: SessionKind::parse(&kind).unwrap_or_default(),
                },
                rows: r.get(9)?,
                cols: r.get(10)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn session_state(&self, id: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT state FROM sessions WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn add_hook_install(&self, tool: &str, cwd: &Path) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO hook_installs (tool, cwd) VALUES (?1, ?2)",
            params![tool, cwd.to_string_lossy()],
        )?;
        Ok(())
    }

    pub fn remove_hook_install(&self, tool: &str, cwd: &Path) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM hook_installs WHERE tool = ?1 AND cwd = ?2",
            params![tool, cwd.to_string_lossy()],
        )?;
        Ok(())
    }

    pub fn hook_installs(&self) -> anyhow::Result<Vec<(String, PathBuf)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT tool, cwd FROM hook_installs")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                PathBuf::from(r.get::<_, String>(1)?),
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str, state: SessionState) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            name: format!("name-{id}"),
            tool: "claude".into(),
            cwd: "/tmp/p".into(),
            command: vec!["claude".into(), "--x".into()],
            created_at: 100,
            state,
            attached: 1,
            status: Status::Waiting,
            status_since: 150,
            native_id: Some("native".into()),
            model: Some("opus".into()),
            args: vec!["--verbose".into()],
            auto_title: true,
            worktree: Some(WorktreeInfo {
                repo: "/tmp/repo".into(),
                branch: "harness/a".into(),
            }),
            kind: SessionKind::Agent,
        }
    }

    #[test]
    fn running_sessions_come_back_stopped_and_exited_ones_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.db");
        {
            let store = Store::open(&path).unwrap();
            store
                .save(&info("a", SessionState::Running), 30, 100)
                .unwrap();
            store
                .save(&info("b", SessionState::Exited { code: Some(0) }), 24, 80)
                .unwrap();
            let mut renamed = info("a", SessionState::Running);
            renamed.name = "renamed".into();
            store.save(&renamed, 30, 100).unwrap();
        }
        let store = Store::open(&path).unwrap();
        let loaded = store.load_for_restart().unwrap();
        assert_eq!(loaded.len(), 1);
        let s = &loaded[0];
        assert_eq!(s.info.id, "a");
        assert_eq!(s.info.name, "renamed");
        assert_eq!(s.info.state, SessionState::Stopped);
        assert_eq!(s.info.command, vec!["claude", "--x"]);
        assert_eq!(s.info.native_id.as_deref(), Some("native"));
        assert_eq!(s.info.status, Status::Waiting);
        assert_eq!((s.rows, s.cols), (30, 100));
        assert_eq!(s.info.model.as_deref(), Some("opus"));
        assert_eq!(s.info.args, vec!["--verbose"]);
        assert!(s.info.auto_title);
        assert_eq!(s.info.worktree.as_ref().unwrap().branch, "harness/a");
        assert_eq!(s.info.kind, SessionKind::Agent);
        assert_eq!(store.session_state("b").unwrap().as_deref(), Some("exited"));
    }

    #[test]
    fn terminals_come_back_as_terminals() {
        let store = Store::in_memory().unwrap();
        let mut t = info("t", SessionState::Running);
        t.kind = SessionKind::Terminal;
        t.tool = "shell".into();
        store.save(&t, 24, 80).unwrap();
        let loaded = store.load_for_restart().unwrap();
        assert_eq!(loaded[0].info.kind, SessionKind::Terminal);
    }

    #[test]
    fn removed_sessions_stay_removed() {
        let store = Store::in_memory().unwrap();
        store
            .save(&info("a", SessionState::Running), 24, 80)
            .unwrap();
        store.remove("a").unwrap();
        // The session's exit handler saves it once more after the kill.
        store
            .save(&info("a", SessionState::Exited { code: None }), 24, 80)
            .unwrap();
        assert_eq!(
            store.session_state("a").unwrap().as_deref(),
            Some("removed")
        );
        assert!(store.load_for_restart().unwrap().is_empty());
    }

    #[test]
    fn migrates_a_version_1_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, name TEXT NOT NULL,
                    tool TEXT NOT NULL, cwd TEXT NOT NULL, command TEXT NOT NULL,
                    created_at INTEGER NOT NULL, state TEXT NOT NULL, exit_code INTEGER,
                    status TEXT NOT NULL, status_since INTEGER NOT NULL, native_id TEXT,
                    rows INTEGER NOT NULL, cols INTEGER NOT NULL);
                 INSERT INTO sessions VALUES ('old', 'proj', 'claude', '/p', '[\"claude\"]',
                    1, 'running', NULL, 'idle', 1, 'n1', 24, 80);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let loaded = store.load_for_restart().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].info.native_id.as_deref(), Some("n1"));
        assert!(loaded[0].info.args.is_empty() && loaded[0].info.worktree.is_none());
        assert_eq!(loaded[0].info.kind, SessionKind::Agent);
        // Opening again doesn't try to add the columns twice.
        drop(store);
        Store::open(&path).unwrap();
    }

    #[test]
    fn hook_installs_roundtrip() {
        let store = Store::in_memory().unwrap();
        store.add_hook_install("claude", Path::new("/a")).unwrap();
        store.add_hook_install("claude", Path::new("/a")).unwrap();
        store.add_hook_install("claude", Path::new("/b")).unwrap();
        store
            .remove_hook_install("claude", Path::new("/a"))
            .unwrap();
        assert_eq!(
            store.hook_installs().unwrap(),
            vec![("claude".to_string(), PathBuf::from("/b"))]
        );
    }
}
