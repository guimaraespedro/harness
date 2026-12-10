//! SQLite storage (`~/.harness/harness.db`): sessions, so they survive a daemon restart,
//! the folders where hooks are installed, so a crashed daemon's hooks get cleaned up, and
//! the board's cards.

use harness_core::checkout::PastChat;
use harness_core::todo::{clean_notes, clean_text, reorder, AgentStep, Column};
use harness_core::{SessionInfo, SessionKind, SessionState, Status, Todo, WorktreeInfo};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const SCHEMA_VERSION: i64 = 6;

pub struct Store {
    conn: Mutex<Connection>,
}

/// A PR's latest review, as saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedReview {
    /// The commit reviewed.
    pub sha: String,
    pub text: String,
    pub at: u64,
    /// The reviewing CLI.
    pub tool: String,
    /// Its saved conversation id, if it kept one.
    pub conversation: Option<String>,
    /// The worktree it ran in.
    pub worktree: PathBuf,
    /// The session discussing it.
    pub session: Option<String>,
    pub posted_at: Option<u64>,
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
            );
            -- M9: to-do lists, per project (its root folder). Version 5 makes it the
            -- board (see below).
            CREATE TABLE IF NOT EXISTS todos (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                project    TEXT NOT NULL,
                text       TEXT NOT NULL,
                position   INTEGER NOT NULL,
                done       INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                done_at    INTEGER,
                session    TEXT
            );
            -- M10: the latest summary per session, and the fingerprint of what it was
            -- written from (reused while the session hasn't changed, restarts included).
            CREATE TABLE IF NOT EXISTS summaries (
                session TEXT PRIMARY KEY,
                key     TEXT NOT NULL,
                text    TEXT NOT NULL,
                at      INTEGER NOT NULL
            );
            -- M12: PR reviews. The local clone of each GitHub repo, and the latest review
            -- of each PR (`owner/name#n`): the commit reviewed, what the reviewer said, the
            -- reviewer's saved conversation (to continue it), the worktree it ran in, the
            -- session discussing it, and when it was posted to GitHub.
            CREATE TABLE IF NOT EXISTS review_folders (
                repo   TEXT PRIMARY KEY,
                folder TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS pr_reviews (
                pr           TEXT PRIMARY KEY,
                sha          TEXT NOT NULL,
                text         TEXT NOT NULL,
                at           INTEGER NOT NULL,
                tool         TEXT NOT NULL,
                conversation TEXT,
                worktree     TEXT NOT NULL,
                session      TEXT,
                posted_at    INTEGER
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
        if version < 5 {
            // The to-do list became a board: cards in columns, optionally tagged with a
            // project, with notes. Done to-dos go to "Done", started ones to "In progress".
            conn.execute_batch(
                "CREATE TABLE todos_v5 (
                    id         INTEGER PRIMARY KEY AUTOINCREMENT,
                    project    TEXT,
                    text       TEXT NOT NULL,
                    notes      TEXT NOT NULL DEFAULT '',
                    col        TEXT NOT NULL DEFAULT 'todo',
                    position   INTEGER NOT NULL,
                    created_at INTEGER NOT NULL,
                    done_at    INTEGER,
                    session    TEXT,
                    agent      TEXT
                 );
                 INSERT INTO todos_v5 (id, project, text, col, position, created_at, done_at,
                                       session, agent)
                    SELECT id, project, text,
                           CASE WHEN done = 1 THEN 'done'
                                WHEN session IS NOT NULL THEN 'doing'
                                ELSE 'todo' END,
                           position, created_at, done_at, session,
                           CASE WHEN done = 0 AND session IS NOT NULL THEN 'working' END
                    FROM todos;
                 DROP TABLE todos;
                 ALTER TABLE todos_v5 RENAME TO todos;",
            )?;
        }
        if version < 6 {
            // M13: chats, and past chats (sessions closed or ended are kept, with when
            // they ended and the project they belonged to).
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN chat INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE sessions ADD COLUMN ended_at INTEGER;
                 ALTER TABLE sessions ADD COLUMN project TEXT;",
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
                                   auto_title, wt_repo, wt_branch, kind, chat)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18, ?19, ?20)
             ON CONFLICT(id) DO UPDATE SET
                name = ?2, command = ?5, state = ?7, exit_code = ?8, status = ?9,
                status_since = ?10, native_id = ?11, rows = ?12, cols = ?13, model = ?14,
                args = ?15, auto_title = ?16, wt_repo = ?17, wt_branch = ?18, chat = ?20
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
                info.chat,
            ],
        )?;
        Ok(())
    }

    /// The user removed a session (`x`). Its row stays, marked `removed`, so a late save
    /// from the dying session can't bring it back.
    /// `project`: the project it belonged to (it's listed there as a past chat).
    pub fn remove(&self, id: &str, project: &Path) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET state = 'removed', ended_at = ?2, project = ?3 WHERE id = ?1",
            params![id, now_secs() as i64, project.to_string_lossy()],
        )?;
        conn.execute("DELETE FROM summaries WHERE session = ?1", [id])?;
        Ok(())
    }

    /// The saved summary of a session: (key, text, written at).
    pub fn summary(&self, session: &str) -> anyhow::Result<Option<(String, String, u64)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT key, text, at FROM summaries WHERE session = ?1",
                [session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64)),
            )
            .optional()?)
    }

    pub fn save_summary(
        &self,
        session: &str,
        key: &str,
        text: &str,
        at: u64,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO summaries (session, key, text, at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session) DO UPDATE SET key = ?2, text = ?3, at = ?4",
            params![session, key, text, at as i64],
        )?;
        Ok(())
    }

    /// The local clone of each GitHub repo (`owner/name` → folder).
    pub fn review_folders(&self) -> anyhow::Result<BTreeMap<String, PathBuf>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT repo, folder FROM review_folders")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                PathBuf::from(r.get::<_, String>(1)?),
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn set_review_folder(&self, repo: &str, folder: &Path) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO review_folders (repo, folder) VALUES (?1, ?2)
             ON CONFLICT(repo) DO UPDATE SET folder = ?2",
            params![repo, folder.to_string_lossy()],
        )?;
        Ok(())
    }

    /// Every saved PR review, by PR key.
    pub fn pr_reviews(&self) -> anyhow::Result<BTreeMap<String, SavedReview>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT pr, sha, text, at, tool, conversation, worktree, session, posted_at
             FROM pr_reviews",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                SavedReview {
                    sha: r.get(1)?,
                    text: r.get(2)?,
                    at: r.get::<_, i64>(3)? as u64,
                    tool: r.get(4)?,
                    conversation: r.get(5)?,
                    worktree: PathBuf::from(r.get::<_, String>(6)?),
                    session: r.get(7)?,
                    posted_at: r.get::<_, Option<i64>>(8)?.map(|t| t as u64),
                },
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn pr_review(&self, pr: &str) -> anyhow::Result<Option<SavedReview>> {
        Ok(self.pr_reviews()?.remove(pr))
    }

    /// A new review of `pr` replaces the old one (its discussing session and "posted" mark
    /// belong to the old one).
    pub fn save_pr_review(&self, pr: &str, r: &SavedReview) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO pr_reviews (pr, sha, text, at, tool, conversation, worktree, session,
                                     posted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(pr) DO UPDATE SET sha = ?2, text = ?3, at = ?4, tool = ?5,
                conversation = ?6, worktree = ?7, session = ?8, posted_at = ?9",
            params![
                pr,
                r.sha,
                r.text,
                r.at as i64,
                r.tool,
                r.conversation,
                r.worktree.to_string_lossy(),
                r.session,
                r.posted_at.map(|t| t as i64)
            ],
        )?;
        Ok(())
    }

    pub fn set_review_session(&self, pr: &str, session: Option<&str>) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE pr_reviews SET session = ?2 WHERE pr = ?1",
            params![pr, session],
        )?;
        Ok(())
    }

    pub fn set_review_posted(&self, pr: &str, at: u64) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE pr_reviews SET posted_at = ?2 WHERE pr = ?1",
            params![pr, at as i64],
        )?;
        Ok(())
    }

    pub fn delete_pr_review(&self, pr: &str) -> anyhow::Result<()> {
        self.conn()
            .execute("DELETE FROM pr_reviews WHERE pr = ?1", [pr])?;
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
                    rows, cols, model, args, auto_title, wt_repo, wt_branch, kind, chat
             FROM sessions WHERE state = 'stopped' ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], saved_session)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Sessions that were closed or ended and can be continued (agents whose own
    /// conversation id is known), newest first.
    pub fn past_chats(&self) -> anyhow::Result<Vec<PastChat>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, tool, cwd, native_id, chat, model,
                    COALESCE(ended_at, status_since), COALESCE(project, wt_repo)
             FROM sessions
             WHERE state IN ('removed', 'exited') AND kind = 'agent' AND native_id IS NOT NULL
             ORDER BY COALESCE(ended_at, status_since) DESC, id",
        )?;
        let rows = stmt.query_map([], |r| {
            let cwd = PathBuf::from(r.get::<_, String>(3)?);
            let project = r
                .get::<_, Option<String>>(8)?
                .map(PathBuf::from)
                .unwrap_or_else(|| harness_core::listing::project_root(&cwd));
            Ok(PastChat {
                id: r.get(0)?,
                name: r.get(1)?,
                tool: r.get(2)?,
                cwd,
                project,
                native_id: r.get(4)?,
                chat: r.get(5)?,
                model: r.get(6)?,
                ended_at: r.get::<_, i64>(7)?.max(0) as u64,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Bring a past chat back to the list (as stopped, to be resumed). `None` if there's no
    /// such past chat.
    pub fn reopen(&self, id: &str) -> anyhow::Result<Option<SavedSession>> {
        let conn = self.conn();
        let n = conn.execute(
            "UPDATE sessions SET state = 'stopped', ended_at = NULL
             WHERE id = ?1 AND state IN ('removed', 'exited') AND kind = 'agent'",
            [id],
        )?;
        if n == 0 {
            return Ok(None);
        }
        let mut stmt = conn.prepare(
            "SELECT id, name, tool, cwd, command, created_at, status, status_since, native_id,
                    rows, cols, model, args, auto_title, wt_repo, wt_branch, kind, chat
             FROM sessions WHERE id = ?1",
        )?;
        Ok(stmt.query_row([id], saved_session).optional()?)
    }

    /// Forget a past chat for good.
    pub fn forget(&self, id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM sessions WHERE id = ?1 AND state IN ('removed', 'exited')",
            [id],
        )?;
        Ok(())
    }
}

fn saved_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<SavedSession> {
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
            finished_turn: false,
            chat: r.get(17)?,
        },
        rows: r.get(9)?,
        cols: r.get(10)?,
    })
}

impl Store {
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

/// The columns of a card, in `todo_row`'s order.
const TODO_COLS: &str =
    "id, project, text, notes, col, position, created_at, done_at, session, agent";

fn todo_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Todo> {
    Ok(Todo {
        id: r.get(0)?,
        project: r.get::<_, Option<String>>(1)?.map(PathBuf::from),
        text: r.get(2)?,
        notes: r.get(3)?,
        column: Column::parse(&r.get::<_, String>(4)?).unwrap_or_default(),
        position: r.get(5)?,
        created_at: r.get::<_, i64>(6)?.max(0) as u64,
        done_at: r.get::<_, Option<i64>>(7)?.map(|t| t.max(0) as u64),
        session: r.get(8)?,
        agent: r
            .get::<_, Option<String>>(9)?
            .and_then(|a| AgentStep::parse(&a)),
    })
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The board's cards.
impl Store {
    pub fn todos(&self) -> anyhow::Result<Vec<Todo>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TODO_COLS} FROM todos ORDER BY col, position, id"
        ))?;
        let rows = stmt.query_map([], todo_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn todo(&self, id: i64) -> anyhow::Result<Todo> {
        self.conn()
            .query_row(
                &format!("SELECT {TODO_COLS} FROM todos WHERE id = ?1"),
                [id],
                todo_row,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("that card no longer exists"))
    }

    /// Add a card at the end of `column`.
    pub fn add_todo(
        &self,
        project: Option<&Path>,
        text: &str,
        notes: &str,
        column: Column,
    ) -> anyhow::Result<Todo> {
        let text = clean_text(text).ok_or_else(|| anyhow::anyhow!("a card needs a title"))?;
        let id = {
            let conn = self.conn();
            let next: i64 = conn.query_row(
                "SELECT COALESCE(MAX(position) + 1, 0) FROM todos WHERE col = ?1",
                [column.key()],
                |r| r.get(0),
            )?;
            let done_at = (column == Column::Done).then(|| now_secs() as i64);
            conn.execute(
                "INSERT INTO todos (project, text, notes, col, position, created_at, done_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    project.map(|p| p.to_string_lossy().into_owned()),
                    text,
                    clean_notes(notes),
                    column.key(),
                    next,
                    now_secs() as i64,
                    done_at
                ],
            )?;
            conn.last_insert_rowid()
        };
        self.todo(id)
    }

    /// Change a card's title and notes.
    pub fn edit_todo(&self, id: i64, text: &str, notes: &str) -> anyhow::Result<Todo> {
        let text = clean_text(text).ok_or_else(|| anyhow::anyhow!("a card needs a title"))?;
        self.todo(id)?;
        self.conn().execute(
            "UPDATE todos SET text = ?2, notes = ?3 WHERE id = ?1",
            params![id, text, clean_notes(notes)],
        )?;
        self.todo(id)
    }

    /// Tag a card with a project (`None`: no project).
    pub fn tag_todo(&self, id: i64, project: Option<&Path>) -> anyhow::Result<Todo> {
        self.todo(id)?;
        self.conn().execute(
            "UPDATE todos SET project = ?2 WHERE id = ?1",
            params![id, project.map(|p| p.to_string_lossy().into_owned())],
        )?;
        self.todo(id)
    }

    /// Move a card into `column`, before card `before` (`None`: at the end). Going into
    /// "Done" records when; leaving it forgets that.
    pub fn move_todo(&self, id: i64, column: Column, before: Option<i64>) -> anyhow::Result<Todo> {
        let t = self.todo(id)?;
        {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let ids: Vec<i64> = {
                let mut stmt =
                    tx.prepare("SELECT id FROM todos WHERE col = ?1 ORDER BY position, id")?;
                let rows = stmt.query_map([column.key()], |r| r.get(0))?;
                rows.collect::<Result<_, _>>()?
            };
            for (pos, x) in reorder(&ids, id, before).into_iter().enumerate() {
                tx.execute(
                    "UPDATE todos SET position = ?2 WHERE id = ?1",
                    params![x, pos as i64],
                )?;
            }
            if t.column != column {
                let done_at = match (t.done(), column == Column::Done) {
                    (false, true) => Some(now_secs() as i64),
                    (true, true) => t.done_at.map(|d| d as i64),
                    _ => None,
                };
                tx.execute(
                    "UPDATE todos SET col = ?2, done_at = ?3 WHERE id = ?1",
                    params![id, column.key(), done_at],
                )?;
            }
            tx.commit()?;
        }
        self.todo(id)
    }

    /// Done: to the top of "Done". Not done: back to the end of "To do".
    pub fn set_todo_done(&self, id: i64, done: bool) -> anyhow::Result<Todo> {
        let t = self.todo(id)?;
        match (t.done(), done) {
            (false, true) => {
                let first: Option<i64> = self
                    .conn()
                    .query_row(
                        "SELECT id FROM todos WHERE col = 'done' ORDER BY position, id LIMIT 1",
                        [],
                        |r| r.get(0),
                    )
                    .optional()?;
                self.move_todo(id, Column::Done, first)
            }
            (true, false) => self.move_todo(id, Column::Todo, None),
            _ => Ok(t),
        }
    }

    pub fn delete_todo(&self, id: i64) -> anyhow::Result<()> {
        self.todo(id)?;
        self.conn()
            .execute("DELETE FROM todos WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Delete those of `ids` that are done. Returns how many went.
    pub fn clear_done_todos(&self, ids: &[i64]) -> anyhow::Result<usize> {
        let conn = self.conn();
        let mut n = 0;
        for id in ids {
            n += conn.execute("DELETE FROM todos WHERE id = ?1 AND col = 'done'", [id])?;
        }
        Ok(n)
    }

    /// A session was started for the card: it's in progress, its agent working.
    pub fn link_todo(&self, id: i64, session: &str) -> anyhow::Result<Todo> {
        self.move_todo(id, Column::Doing, None)?;
        self.conn().execute(
            "UPDATE todos SET session = ?2, agent = 'working' WHERE id = ?1",
            params![id, session],
        )?;
        self.todo(id)
    }

    /// The card's agent moved on (see [`harness_core::todo::auto_move`]).
    pub fn auto_move_todo(&self, id: i64, column: Column, step: AgentStep) -> anyhow::Result<()> {
        self.move_todo(id, column, None)?;
        self.conn().execute(
            "UPDATE todos SET agent = ?2 WHERE id = ?1",
            params![id, step.key()],
        )?;
        Ok(())
    }

    /// The session was killed: cards it was working on (not done yet) go back to "To do".
    pub fn unlink_todos(&self, session: &str) -> anyhow::Result<()> {
        let ids: Vec<i64> = {
            let conn = self.conn();
            let mut stmt =
                conn.prepare("SELECT id FROM todos WHERE session = ?1 AND col != 'done'")?;
            let rows = stmt.query_map([session], |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for id in ids {
            self.move_todo(id, Column::Todo, None)?;
            self.conn().execute(
                "UPDATE todos SET session = NULL, agent = NULL WHERE id = ?1",
                [id],
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_are_kept_per_session_and_go_with_it() {
        let store = Store::in_memory().unwrap();
        assert_eq!(store.summary("a").unwrap(), None);
        store.save_summary("a", "k1", "Asked: x", 10).unwrap();
        store.save_summary("a", "k2", "Asked: y", 20).unwrap();
        assert_eq!(
            store.summary("a").unwrap(),
            Some(("k2".into(), "Asked: y".into(), 20))
        );
        store.remove("a", Path::new("/p")).unwrap();
        assert_eq!(store.summary("a").unwrap(), None);
    }

    #[test]
    fn pr_reviews_and_folders() {
        let store = Store::in_memory().unwrap();
        assert!(store.review_folders().unwrap().is_empty());
        store
            .set_review_folder("acme/app", Path::new("/src/a"))
            .unwrap();
        store
            .set_review_folder("acme/app", Path::new("/src/b"))
            .unwrap();
        assert_eq!(
            store.review_folders().unwrap().get("acme/app"),
            Some(&PathBuf::from("/src/b"))
        );
        let r = SavedReview {
            sha: "abc".into(),
            text: "Verdict: looks good".into(),
            at: 5,
            tool: "claude".into(),
            conversation: Some("uuid".into()),
            worktree: "/h/reviews/acme-app-1".into(),
            session: None,
            posted_at: None,
        };
        store.save_pr_review("acme/app#1", &r).unwrap();
        store.set_review_session("acme/app#1", Some("s1")).unwrap();
        store.set_review_posted("acme/app#1", 9).unwrap();
        let got = store.pr_review("acme/app#1").unwrap().unwrap();
        assert_eq!(
            (got.session.as_deref(), got.posted_at),
            (Some("s1"), Some(9))
        );
        // A new review replaces the old one, session and posted mark included.
        store.save_pr_review("acme/app#1", &r).unwrap();
        assert_eq!(store.pr_review("acme/app#1").unwrap(), Some(r));
        store.delete_pr_review("acme/app#1").unwrap();
        assert!(store.pr_reviews().unwrap().is_empty());
    }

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
            finished_turn: false,
            chat: false,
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
        store.remove("a", Path::new("/p")).unwrap();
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
    fn board_add_edit_tag_move_done_delete() {
        use harness_core::BoardFilter;
        let store = Store::in_memory().unwrap();
        let p = Path::new("/repo");
        let a = store
            .add_todo(
                Some(p),
                "  first\n thing ",
                "  line one  \nline two\n\n",
                Column::Todo,
            )
            .unwrap();
        assert_eq!(a.text, "first thing");
        assert_eq!(a.notes, "  line one\nline two");
        assert_eq!(a.project.as_deref(), Some(p));
        let b = store.add_todo(None, "personal", "", Column::Todo).unwrap();
        let c = store.add_todo(Some(p), "third", "", Column::Todo).unwrap();
        assert!(store.add_todo(None, "  ", "", Column::Todo).is_err());
        let col = |s: &Store, c: Column| {
            let all = s.todos().unwrap();
            harness_core::todo::column_cards(&all, c, &BoardFilter::All)
                .iter()
                .map(|t| t.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(col(&store, Column::Todo), [a.id, b.id, c.id]);
        // Reorder within the column, and across columns.
        store.move_todo(c.id, Column::Todo, Some(a.id)).unwrap();
        assert_eq!(col(&store, Column::Todo), [c.id, a.id, b.id]);
        store.move_todo(a.id, Column::Review, None).unwrap();
        assert_eq!(col(&store, Column::Todo), [c.id, b.id]);
        assert_eq!(col(&store, Column::Review), [a.id]);
        // Edit and tag.
        let e = store.edit_todo(b.id, "mine", "notes").unwrap();
        assert_eq!((e.text.as_str(), e.notes.as_str()), ("mine", "notes"));
        assert!(store.edit_todo(b.id, " ", "").is_err());
        assert_eq!(
            store.tag_todo(b.id, Some(p)).unwrap().project.as_deref(),
            Some(p)
        );
        assert_eq!(store.tag_todo(b.id, None).unwrap().project, None);
        // Done goes to the top of "Done", with the time; undone back to "To do".
        let d = store.set_todo_done(a.id, true).unwrap();
        assert!(d.done() && d.done_at.is_some());
        store.set_todo_done(c.id, true).unwrap();
        assert_eq!(col(&store, Column::Done), [c.id, a.id]);
        let u = store.set_todo_done(c.id, false).unwrap();
        assert_eq!((u.column, u.done_at), (Column::Todo, None));
        assert_eq!(col(&store, Column::Todo), [b.id, c.id]);
        // Clear only deletes done cards.
        assert_eq!(store.clear_done_todos(&[a.id, b.id]).unwrap(), 1);
        assert!(store.todo(a.id).is_err());
        store.delete_todo(c.id).unwrap();
        assert_eq!(store.todos().unwrap().len(), 1);
    }

    #[test]
    fn a_started_card_follows_its_agent_and_goes_back_when_killed() {
        let store = Store::in_memory().unwrap();
        let a = store.add_todo(None, "a", "", Column::Todo).unwrap();
        let b = store.add_todo(None, "b", "", Column::Todo).unwrap();
        let t = store.link_todo(a.id, "s1").unwrap();
        assert_eq!(t.column, Column::Doing);
        assert_eq!(t.agent, Some(AgentStep::Working));
        assert_eq!(t.session.as_deref(), Some("s1"));
        store
            .auto_move_todo(a.id, Column::Review, AgentStep::Finished)
            .unwrap();
        let t = store.todo(a.id).unwrap();
        assert_eq!(
            (t.column, t.agent),
            (Column::Review, Some(AgentStep::Finished))
        );
        // Killed: back to "To do", unless it's done.
        store.link_todo(b.id, "s1").unwrap();
        store.set_todo_done(b.id, true).unwrap();
        store.unlink_todos("s1").unwrap();
        let t = store.todo(a.id).unwrap();
        assert_eq!((t.column, t.session, t.agent), (Column::Todo, None, None));
        let t = store.todo(b.id).unwrap();
        assert_eq!((t.column, t.session.as_deref()), (Column::Done, Some("s1")));
    }

    #[test]
    fn version_4_todos_become_cards() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE todos (id INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL,
                    text TEXT NOT NULL, position INTEGER NOT NULL,
                    done INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
                    done_at INTEGER, session TEXT);
                 INSERT INTO todos VALUES (1, '/p', 'open one', 0, 0, 1, NULL, NULL);
                 INSERT INTO todos VALUES (2, '/p', 'started', 1, 0, 2, NULL, 's1');
                 INSERT INTO todos VALUES (3, '/p', 'ticked', 2, 1, 3, 9, 's2');
                 PRAGMA user_version = 4;",
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let t = |id| store.todo(id).unwrap();
        assert_eq!(t(1).column, Column::Todo);
        assert_eq!(t(1).project.as_deref(), Some(Path::new("/p")));
        assert_eq!(
            (t(2).column, t(2).agent),
            (Column::Doing, Some(AgentStep::Working))
        );
        assert_eq!((t(3).column, t(3).done_at), (Column::Done, Some(9)));
        // New cards don't reuse ids, and a project is optional now.
        assert_eq!(store.add_todo(None, "x", "", Column::Todo).unwrap().id, 4);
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
