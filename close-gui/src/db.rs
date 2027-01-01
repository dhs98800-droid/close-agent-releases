//! SQLite persistence for sessions and messages (P2 task 1).
//!
//! The database lives in the application data dir (same root as journal/trash):
//!   Windows: %LOCALAPPDATA%\Close\close.db
//!   Other:   ~/.local/share/close/close.db
//!
//! A single connection is guarded by a Mutex (rusqlite is not Sync). All access
//! goes through this module.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

/// A session row.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub category: String,
    /// v1.0.96: pinned conversations sort first in the sidebar.
    #[serde(default)]
    pub pinned: bool,
    /// v1.3.0: archived conversations are hidden from the sidebar but keep
    /// every message. `close session unarchive` brings one back.
    #[serde(default)]
    pub archived: bool,
    /// v1.5.0: 'chat' or 'close'. The sidebar shows a tag and the mode switch
    /// needs it without a second request per row.
    #[serde(default = "default_kind")]
    pub kind: String,
    /// v1.7.0: which folder this ordinary conversation lives in. Empty for rows
    /// written before folders existed; the UI reads that as the default folder.
    #[serde(default)]
    pub folder_id: String,
}

fn default_kind() -> String { "chat".to_string() }

/// v5.3.1: persisted Cruise chain of one conversation (see `cruise_chains`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CruiseChainRow {
    /// "idle" (armed, no chain in flight) | "running" | "paused".
    pub state: String,
    /// Last chain outcome / pause reason code.
    pub stop_code: Option<String>,
    /// User-visible explanation that goes with `stop_code`.
    pub stop_message: Option<String>,
    /// Automatic rounds started in this chain (or the last chain).
    pub round: u32,
    pub stalls: u32,
    pub tokens_used: u64,
    pub elapsed_ms: u64,
}

impl Default for CruiseChainRow {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            stop_code: None,
            stop_message: None,
            round: 0,
            stalls: 0,
            tokens_used: 0,
            elapsed_ms: 0,
        }
    }
}



/// Read one `sessions` row from the columns every session query selects:
/// id, title, created_at, updated_at, category, pinned, archived, kind, folder_id.
///
/// v2.2.0: shared so the paged query and the legacy list/search queries cannot
/// drift in their column order or their fallbacks for pre-migration rows.
fn read_session_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        id: r.get(0)?,
        title: r.get(1)?,
        created_at: r.get(2)?,
        updated_at: r.get(3)?,
        category: r.get::<_, String>(4).unwrap_or_else(|_| "Other".to_string()),
        pinned: r.get::<_, i64>(5).unwrap_or(0) != 0,
        archived: r.get::<_, i64>(6).unwrap_or(0) != 0,
        kind: r.get::<_, String>(7).unwrap_or_else(|_| "chat".to_string()),
        folder_id: r.get::<_, String>(8).unwrap_or_else(|_| "default".to_string()),
    })
}

/// v1.7.0: the built-in folder every ordinary conversation falls back to. It is
/// created at open time and cannot be deleted, so a move/delete always has a
/// valid target.
pub const DEFAULT_FOLDER_ID: &str = "default";

/// v2.2.0: page size assumed when a caller asks for paging but not a size.
pub const DEFAULT_SESSION_PAGE_SIZE: u32 = 50;
/// v2.2.0: upper bound on one page so a hostile or buggy ?page_size= cannot
/// ask the server to serialise the whole table in one response.
pub const MAX_SESSION_PAGE_SIZE: u32 = 200;

/// One folder plus how many ordinary conversations it currently holds.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FolderRow {
    pub id: String,
    pub name: String,
    pub created_at: String,
    #[serde(default)]
    pub sort: i64,
    #[serde(default)]
    pub count: i64,
}

/// A message row.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MessageRow {
    pub id: i64,
    pub session_id: String,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
    pub created_at: String,
    /// P11 task 4: event order within a session (monotonic).
    #[serde(default)]
    pub seq: i64,
    /// v1.0.59: attachments (with extracted text) recorded on this message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::dto::AttachmentRef>,
    /// v1.0.102: the assistant's chain-of-thought for this message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
}

/// Read the materialized messages projection rows for one session (the legacy
/// row shape). Used by the projection reconciler and by list_messages.
pub(crate) fn select_messages_legacy_shape(
    conn: &Connection,
    session_id: &str,
) -> anyhow::Result<Vec<MessageRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, session_id, role, content, tool_calls, created_at, seq, attachments, reasoning FROM messages WHERE session_id = ?1 ORDER BY seq ASC, id ASC",
    )?;
    let rows = stmt.query_map(rusqlite::params![session_id], |r| {
        let tc: Option<String> = r.get(4)?;
        let tool_calls = tc.and_then(|s| serde_json::from_str(&s).ok());
        let att: Option<String> = r.get(7)?;
        let attachments = att
            .and_then(|s| serde_json::from_str::<Vec<crate::dto::AttachmentRef>>(&s).ok())
            .unwrap_or_default();
        Ok(MessageRow {
            id: r.get(0)?,
            session_id: r.get(1)?,
            role: r.get(2)?,
            content: r.get(3)?,
            tool_calls,
            created_at: r.get(5)?,
            seq: r.get(6)?,
            attachments,
            reasoning: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// v1.0.123: one background-job row (`bg_jobs`).
///
/// `status` is one of: queued | running | stopping | succeeded | failed |
/// timed_out | canceled | blocked | lost.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BgJobRow {
    pub id: String,
    pub session_id: String,
    pub task_id: Option<String>,
    pub parent_job_id: Option<String>,
    pub depth: i64,
    pub kind: String,
    pub tool: Option<String>,
    pub args_json: Option<String>,
    pub prompt: Option<String>,
    pub status: String,
    pub exit_code: Option<i64>,
    pub pid: Option<i64>,
    pub started_at: String,
    pub deadline_at: Option<String>,
    pub ended_at: Option<String>,
    pub on_finish: String,
    pub on_deadline: String,
    pub wake_prompt: Option<String>,
    pub notified_at: Option<String>,
    pub wake_count: i64,
    pub read_offset: i64,
    pub output_path: Option<String>,
    pub summary: Option<String>,
    pub blocked_reason: Option<String>,
    pub read_only: i64,
    pub cwd: Option<String>,
}

/// v1.0.123: new-job payload for `Db::bg_insert_job`.
#[derive(Debug, Clone)]
pub struct BgJobInsert {
    pub id: String,
    pub session_id: String,
    pub task_id: Option<String>,
    pub parent_job_id: Option<String>,
    pub depth: i64,
    pub kind: String,
    pub tool: Option<String>,
    pub args_json: Option<String>,
    pub prompt: Option<String>,
    pub started_at: String,
    pub deadline_at: Option<String>,
    pub on_finish: String,
    pub on_deadline: String,
    pub wake_prompt: Option<String>,
    pub output_path: Option<String>,
    pub read_only: bool,
    pub cwd: Option<String>,
}

/// v1.0.123: why `bg_insert_job` refused to create a job.
#[derive(Debug)]
pub enum BgInsertError {
    /// The session already holds `active_jobs` of `job_limit` slots.
    Cap { active_jobs: u32, job_limit: u32 },
    /// One unfinished reminder already exists for this session.
    ReminderExists,
    Db(anyhow::Error),
}

impl std::fmt::Display for BgInsertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BgInsertError::Cap { active_jobs, job_limit } => write!(
                f,
                "job limit reached: {{\"active_jobs\":{active_jobs},\"job_limit\":{job_limit}}} — wait for one to finish or call bg_stop, do not queue silently"
            ),
            BgInsertError::ReminderExists => write!(
                f,
                "SELF_REMINDER_EXISTS: this session already has an unfinished reminder; read it with bg_list, or bg_stop it first"
            ),
            BgInsertError::Db(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BgInsertError {}

const BG_JOB_COLUMNS: &str = "id, session_id, task_id, parent_job_id, depth, kind, tool, \
     args_json, prompt, status, exit_code, pid, started_at, deadline_at, ended_at, on_finish, \
     on_deadline, wake_prompt, notified_at, wake_count, read_offset, output_path, summary, \
     blocked_reason, read_only, cwd";

fn bg_job_select_sql() -> String {
    format!("SELECT {BG_JOB_COLUMNS} FROM bg_jobs WHERE id = ?1")
}

/// `?1` = session (empty = any), `?2` = status filter (NULL = any).
fn bg_job_select_where_sql() -> String {
    format!(
        "SELECT {BG_JOB_COLUMNS} FROM bg_jobs WHERE (?1 = '' OR session_id = ?1) AND (?2 IS NULL OR status = ?2)"
    )
}

fn row_to_bg_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<BgJobRow> {
    Ok(BgJobRow {
        id: row.get(0)?,
        session_id: row.get(1)?,
        task_id: row.get(2)?,
        parent_job_id: row.get(3)?,
        depth: row.get(4)?,
        kind: row.get(5)?,
        tool: row.get(6)?,
        args_json: row.get(7)?,
        prompt: row.get(8)?,
        status: row.get(9)?,
        exit_code: row.get(10)?,
        pid: row.get(11)?,
        started_at: row.get(12)?,
        deadline_at: row.get(13)?,
        ended_at: row.get(14)?,
        on_finish: row.get(15)?,
        on_deadline: row.get(16)?,
        wake_prompt: row.get(17)?,
        notified_at: row.get(18)?,
        wake_count: row.get(19)?,
        read_offset: row.get(20)?,
        output_path: row.get(21)?,
        summary: row.get(22)?,
        blocked_reason: row.get(23)?,
        read_only: row.get(24)?,
        cwd: row.get(25)?,
    })
}

/// SQLite-backed store. Internally a single connection guarded by a Mutex.
pub struct Db {
    conn: Mutex<Connection>,
    /// v3.2: identity of this database handle. Checkpoint/recovery events carry
    /// it so opening a database in a new handle/process can tell a live
    /// writer apart from an interrupted tail.
    instance_id: String,
}

/// Build the LIKE pattern for a substring search.
///
/// The user's text is always bound as a PARAMETER, never spliced into the SQL,
/// and its %, _ and \ are escaped so a query of "%" means "a literal percent
/// sign" rather than "every conversation". Keeping this in one place is what
/// stops the title search and the paged search from drifting apart.
fn like_contains(value: &str) -> String {
    format!(
        "%{}%",
        value
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

/// v2.2.0: how a paged session query orders its rows.
///
/// Every ordering ends with the row id as a tie-breaker. updated_at is a
/// second-resolution string, so two conversations touched in the same second
/// are exact ties; with LIMIT/OFFSET a tie lets SQLite hand the same row to
/// two pages and drop another, which is what the id fallback prevents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSort {
    /// Newest first — the sidebar's default.
    Recent,
    /// Title A-to-Z (case-insensitive for ASCII titles).
    Title,
    /// Pinned first, then newest first — the order the sidebar has always used.
    PinnedFirst,
}

impl Default for SessionSort {
    fn default() -> Self {
        SessionSort::PinnedFirst
    }
}

impl SessionSort {
    /// Parse a ?sort= value. An unknown value returns None so the caller can
    /// fall back to the default instead of failing on a stale bookmark.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "recent" | "newest" | "updated" | "updated_at" => Some(SessionSort::Recent),
            "title" | "name" | "alpha" => Some(SessionSort::Title),
            "pinned" | "pinned_first" | "default" => Some(SessionSort::PinnedFirst),
            _ => None,
        }
    }

    /// The ORDER BY tail. Every arm ends in the id so paging is stable.
    fn order_by(self) -> &'static str {
        match self {
            SessionSort::Recent => " ORDER BY updated_at DESC, id DESC",
            SessionSort::Title => " ORDER BY title COLLATE NOCASE ASC, id ASC",
            SessionSort::PinnedFirst => " ORDER BY pinned DESC, updated_at DESC, id DESC",
        }
    }
}

/// v2.2.0: one page request for list_sessions_page.
///
/// The Default is the legacy sidebar view: every non-archived conversation,
/// pinned first, newest first, 50 at a time.
#[derive(Debug, Clone)]
pub struct SessionListOpts {
    /// Only this kind ("chat" | "close" | "close_task"). None = all kinds.
    pub kind: Option<String>,
    /// true also returns archived conversations.
    pub include_archived: bool,
    /// Only archived conversations (the archive view). Wins over
    /// include_archived.
    pub only_archived: bool,
    /// Only conversations filed under this folder.
    pub folder_id: Option<String>,
    /// Title substring; % and _ in it are taken literally.
    pub search: Option<String>,
    pub sort: SessionSort,
    /// 1-based. 0 is treated as page 1.
    pub page: u32,
    /// 0 means DEFAULT_SESSION_PAGE_SIZE; capped at MAX_SESSION_PAGE_SIZE.
    pub page_size: u32,
}

impl Default for SessionListOpts {
    fn default() -> Self {
        SessionListOpts {
            kind: None,
            include_archived: false,
            only_archived: false,
            folder_id: None,
            search: None,
            sort: SessionSort::default(),
            page: 1,
            page_size: DEFAULT_SESSION_PAGE_SIZE,
        }
    }
}

/// v3.1.2 (audit P2 #21): the canonical damaged-database backup path.
/// `close.db` → `close.db.corrupt-<stamp>.db` (same spelling quota.rs
/// counts and prunes), not `close.corrupt-<stamp>.db`.
fn damaged_backup_path(path: &std::path::Path, stamp: u64) -> std::path::PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "close.db".to_string());
    path.with_file_name(format!("{name}.corrupt-{stamp}.db"))
}

fn sidecar_path(path: &std::path::Path, suffix: &str) -> std::path::PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    std::path::PathBuf::from(s)
}

/// v3.1.2 (audit P2 #22): copy the damaged database AND its -wal/-shm sidecars
/// (if present). Returns false when any copy failed, cleaning up partial files.
fn backup_damaged_db(path: &std::path::Path, backup: &std::path::Path) -> bool {
    if std::fs::copy(path, backup).is_err() {
        let _ = std::fs::remove_file(backup);
        return false;
    }
    let mut created = vec![backup.to_path_buf()];
    for suffix in ["-wal", "-shm"] {
        let src = sidecar_path(path, suffix);
        if !src.exists() {
            continue;
        }
        let dst = sidecar_path(backup, suffix);
        if std::fs::copy(&src, &dst).is_err() {
            let _ = std::fs::remove_file(&dst);
            for p in &created {
                let _ = std::fs::remove_file(p);
            }
            return false;
        }
        created.push(dst);
    }
    true
}

/// v3.1.2 (audit P2 #22): the error text only claims a copy was kept when one
/// actually exists on disk.
fn damaged_db_message(detail: &str, path: &std::path::Path, backup: Option<&std::path::Path>) -> String {
    match backup {
        Some(b) => format!(
            "The conversation database is damaged ({detail}). Close Agent did not write to it. A copy was kept at {} — move the damaged file aside to start with a fresh one.",
            b.display()
        ),
        None => format!(
            "The conversation database is damaged ({detail}). Close Agent did not write to it. No backup copy could be created (the damaged file is still at {}) — move the damaged file aside to start with a fresh one.",
            path.display()
        ),
    }
}
/// SQLite errors that mean "another connection is opening/migrating the same
/// fresh file right now", not a corrupt or unusable database.
fn is_transient_db_open_error(e: &anyhow::Error) -> bool {
    let msg = e.to_string().to_ascii_lowercase();
    msg.contains("database is locked")
        || msg.contains("database table is locked")
        || msg.contains("database schema is locked")
        || msg.contains("database is busy")
        || msg.contains("sqlite_busy")
        || msg.contains("sqlite_locked")
        || msg.contains("duplicate column name")
}

impl Db {
    /// Open (or create) the database at `data_root()/close.db`.
    ///
    /// v3.0.6 (I-03): this is the PRODUCTION constructor, and it used to skip
    /// both of the protections `open_at` has carried since v3.0 R8-H2 — the
    /// per-connection `foreign_keys` switch and the integrity pre-flight. The
    /// result was that the tests proved the pragma on a path the app never
    /// takes: in the real GUI the schema's ON DELETE CASCADE never fired (child
    /// rows outlived their session) and a damaged database was written to
    /// anyway, which is exactly the "bad page becomes a lost conversation"
    /// failure the check exists to prevent. It now delegates, so there is one
    /// implementation and no way for the two to drift apart again.
    pub fn open() -> anyhow::Result<Self> {
        let dir = close_core::journal::data_root();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("close.db");
        let db = Self::open_at(&path)?;
        tracing::info!(path = %path.display(), "sqlite database opened");
        Ok(db)
    }

    /// Open the database at an explicit path (for tests).
    ///
    /// v3.1.1 (F-G3-01): two connections may open the SAME fresh data
    /// directory at once (the TUI opens its store on the UI thread while the
    /// agent worker opens the shared runtime). Retry transient SQLite lock /
    /// migration races with a short backoff; the migration itself runs under
    /// one IMMEDIATE transaction, so the loser re-checks the columns after the
    /// winner commits instead of issuing a duplicate ALTER TABLE.
    pub fn open_at(path: &PathBuf) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut last: Option<anyhow::Error> = None;
        for attempt in 0..50u64 {
            match Self::open_at_once(path) {
                Ok(db) => return Ok(db),
                Err(e) if attempt < 49 && is_transient_db_open_error(&e) => {
                    last = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(
                        20 + (attempt % 6) * 20,
                    ));
                }
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("could not open the database")))
    }

    fn open_at_once(path: &PathBuf) -> anyhow::Result<Self> {
        let conn = Connection::open(path)?;
        // Set the wait BEFORE any statement that can contend with a sibling
        // connection opening the same fresh file.
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        // v3.0 R8-H2: foreign keys are a PER-CONNECTION switch in SQLite and are
        // OFF by default, so the ON DELETE CASCADE in the schema below would
        // never fire without this line.
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        let db = Self {
            conn: Mutex::new(conn),
            instance_id: uuid::Uuid::new_v4().to_string(),
        };
        // H2: refuse to run on a damaged file. Writing into it is what turns a
        // bad page into a lost conversation.
        db.check_integrity(path)?;
        db.init()?;
        Ok(db)
    }

    /// v1.0.72 (audit P2-8): 30 call sites used `self.conn()`.
    /// One panic anywhere while holding the lock poisons the mutex and every
    /// later request then panics too — the whole GUI stays dead until restart.
    /// A poisoned SQLite connection is still a usable connection, so recover.
    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        match self.conn.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// v1.4.0: let a sibling module (`items`) run statements on the same
    /// connection without duplicating the lock/poison policy above.
    pub(crate) fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let conn = self.conn();
        f(&conn)
    }

    /// v3.0.6 (I-03): is the per-connection foreign-key switch ON?
    ///
    /// Exposed so the production constructor can be pinned by a test: the
    /// pragma lives on the connection this struct owns, so a test that opened a
    /// separate connection could never observe it.
    pub fn foreign_keys_enabled(&self) -> bool {
        self.with_conn(|c| {
            Ok(c.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))? == 1)
        })
        .unwrap_or(false)
    }

    /// v3.0 R8-H2: is this database readable at all?
    ///
    /// quick_check reads every page's structure without the (much slower) index
    /// verification of integrity_check. A failure here means the file must not
    /// be written to: the caller gets a message that names the copy we made, so
    fn check_integrity(&self, path: &PathBuf) -> anyhow::Result<()> {
        let conn = self.conn();
        let verdict: Result<String, _> =
            conn.query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0));
        let detail = match verdict {
            Ok(v) if v.eq_ignore_ascii_case("ok") => return Ok(()),
            Ok(v) => v,
            Err(e) => e.to_string(),
        };
        // Keep the evidence before anything else touches the file.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // v3.1.2 (audit P2 #21/#22): the backup name is `<db>.corrupt-<stamp>.db`
        // (which quota.rs scans and cleans), and the WAL/SHM sidecars are
        // copied too — a WAL-mode database's committed data lives in -wal.
        // If the copy fails the message says so instead of pointing at the
        // original damaged file as if it were the backup.
        let backup_path = damaged_backup_path(path, stamp);
        let kept = if backup_damaged_db(path, &backup_path) {
            Some(backup_path)
        } else {
            None
        };
        let message = damaged_db_message(&detail, path, kept.as_deref());
        tracing::error!(
            db = %path.display(),
            backup = %kept.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "(none)".to_string()),
            detail = %detail,
            "the database failed its integrity check; refusing to write"
        );
        Err(anyhow::anyhow!("{message}"))
    }

    fn init(&self) -> anyhow::Result<()> {
        let conn = self.conn();
        // v1.0.68: WAL + busy_timeout + NORMAL sync. Every write (SSE message
        // append) and every read (the UI polls history/sessions/sub-agents)
        // shares this one connection; in the default rollback journal a write
        // blocks all readers and, with no busy_timeout, contention surfaced as
        // "database is locked" straight to the UI.
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        // Serialise schema + column migrations across connections: the second
        // opener waits here, then sees the columns the first one added.
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT 'New chat',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                profile TEXT NOT NULL DEFAULT '',
                pinned INTEGER NOT NULL DEFAULT 0,
                -- v1.5.0: 'chat' (a normal conversation) or 'close' (the Close
                -- orchestrator). Close gets its own prompt and rail; its tasks
                -- are separate chat sessions.
                kind TEXT NOT NULL DEFAULT 'chat'
            );
            -- v3.2: per-session metadata shared by the ACP bridge and close serve
            -- (working directory for ACP session/list+resume, daemon session cwd).
            CREATE TABLE IF NOT EXISTS session_meta (
                session_id TEXT PRIMARY KEY,
                cwd TEXT
            );
            -- v5.3.1: Cruise chain state per conversation. The on/off switch is
            -- sessions.cruise; this row holds the live chain (idle / running /
            -- paused), the last outcome and the guardrail counters, so a
            -- restart or a fresh window keeps the round, tokens and reason.
            CREATE TABLE IF NOT EXISTS cruise_chains (
                session_id TEXT PRIMARY KEY,
                state TEXT NOT NULL DEFAULT 'idle',
                stop_code TEXT,
                stop_message TEXT,
                round INTEGER NOT NULL DEFAULT 0,
                stalls INTEGER NOT NULL DEFAULT 0,
                tokens_used INTEGER NOT NULL DEFAULT 0,
                elapsed_ms INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            -- v3.0 R8-H2: the cascade is declared here so a new database cannot
            -- grow orphans; older files are healed at open (see init).
            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                tool_calls TEXT,
                created_at TEXT NOT NULL,
                seq INTEGER NOT NULL DEFAULT 0,
                -- v3.2: projection links. event_seq is the session_events seq
                -- that created this projected row; call_id ties tool rows to
                -- tool/call + tool/result events.
                event_seq INTEGER,
                call_id TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, id);
            -- P12 task 2: FTS5 full-text index for retrieval memory. `content`
            -- is tokenized (trigram for CJK+ASCII substring match); the rest
            -- are stored but not indexed.
            CREATE VIRTUAL TABLE IF NOT EXISTS message_fts USING fts5(
                content, session_id UNINDEXED, role UNINDEXED, ts UNINDEXED,
                message_id UNINDEXED, tokenize='trigram'
            );
            CREATE TABLE IF NOT EXISTS plans (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                content TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_plans_session ON plans(session_id);
            -- v1.0.113 usage ledger: one row per finished agent turn.
            CREATE TABLE IF NOT EXISTS usage_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts TEXT NOT NULL,
                session_id TEXT NOT NULL DEFAULT '',
                profile TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                wire_api TEXT NOT NULL DEFAULT '',
                prompt_tokens INTEGER NOT NULL DEFAULT 0,
                completion_tokens INTEGER NOT NULL DEFAULT 0,
                calls INTEGER NOT NULL DEFAULT 0,
                generation_ms INTEGER NOT NULL DEFAULT 0,
                duration_ms INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_usage_ts ON usage_events(ts);
            CREATE INDEX IF NOT EXISTS idx_usage_model ON usage_events(model);
            -- v1.0.123 background jobs: one row per bg_start. The runner owns
            -- the process/thread; this table is the durable truth the UI and
            -- bg_read work from, and what makes "lost after restart" visible.
            CREATE TABLE IF NOT EXISTS bg_jobs (
              id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT, parent_job_id TEXT,
              depth INTEGER NOT NULL DEFAULT 0, kind TEXT NOT NULL, tool TEXT, args_json TEXT,
              prompt TEXT, status TEXT NOT NULL, exit_code INTEGER, pid INTEGER,
              started_at TEXT NOT NULL, deadline_at TEXT, ended_at TEXT,
              on_finish TEXT NOT NULL, on_deadline TEXT NOT NULL, wake_prompt TEXT,
              notified_at TEXT, wake_count INTEGER NOT NULL DEFAULT 0,
              read_offset INTEGER NOT NULL DEFAULT 0, output_path TEXT, summary TEXT,
              blocked_reason TEXT, read_only INTEGER NOT NULL DEFAULT 0, cwd TEXT,
              -- v3.0.6 (I-05): the process that created the job, so a later open of
              -- the same database can tell "its runner died" from "its runner is
              -- another process" instead of declaring everyone's work lost.
              owner_pid INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_bg_jobs_session ON bg_jobs(session_id, started_at);
            CREATE INDEX IF NOT EXISTS idx_bg_jobs_status ON bg_jobs(status);
            -- v1.4.0 Close (Beta): an ITEM is a durable space with a goal and a
            -- living brief; a TASK is one execution session dispatched from it.
            -- The six columns below are the contract; `cwd` (the project folder
            -- the item points at) and `result` (the one-line outcome the review
            -- reads) are documented extensions.
            -- v1.7.0: user-created folders for ORDINARY conversations. The
            -- built-in `default` row is ensured at open time and can never be
            -- deleted; a deleted folder moves its sessions back to it.
            CREATE TABLE IF NOT EXISTS folders (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_at TEXT NOT NULL,
                sort INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS items (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                goal TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'todo',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                brief TEXT NOT NULL DEFAULT '',
                cwd TEXT NOT NULL DEFAULT '',
                -- v1.5.0: the Close conversation that owns this item. Empty for
                -- items created by the CLI or the old panel.
                owner_session TEXT NOT NULL DEFAULT '',
                -- v1.6.1: when the completion summary was requested. Empty until
                -- every task is done AND its review has been written.
                summary_at TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS item_tasks (
                item_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                title TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'queued',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                result TEXT NOT NULL DEFAULT '',
                -- v3.1.2 follow-up: the process that owns the running turn, so a
                -- later open can tell "its runner died" from "another live
                -- process is running it" (same contract as bg_jobs.owner_pid).
                owner_pid INTEGER,
                PRIMARY KEY (item_id, session_id)
            );
            CREATE INDEX IF NOT EXISTS idx_item_tasks_item ON item_tasks(item_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_item_tasks_session ON item_tasks(session_id);
            CREATE INDEX IF NOT EXISTS idx_items_updated ON items(updated_at);
            -- v3.2 present tool: files the model declared as final deliverables.
            CREATE TABLE IF NOT EXISTS presented_deliverables (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                turn INTEGER NOT NULL DEFAULT 0,
                call_id TEXT NOT NULL DEFAULT '',
                path TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                bytes INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_presented_session ON presented_deliverables(session_id, id);
            "#,
        )?;
        // P11 task 4 migration: add `seq` column if missing (old DBs), backfill
        // seq = id so historical ordering matches creation order.
        let has_seq: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(messages)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "seq")
        };
        if !has_seq {
            conn.execute("ALTER TABLE messages ADD COLUMN seq INTEGER NOT NULL DEFAULT 0", [])?;
            conn.execute("UPDATE messages SET seq = id WHERE seq = 0", [])?;
        }
        // v1.0.59 migration: `attachments` JSON column on messages so uploaded
        // files (and their extracted text) survive a restart.
        let has_attachments: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(messages)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "attachments")
        };
        if !has_attachments {
            conn.execute("ALTER TABLE messages ADD COLUMN attachments TEXT", [])?;
        }
        // v1.0.102 migration: `reasoning` — the assistant's chain-of-thought for
        // this message, persisted so it survives a reload AND is echoed back to
        // the model on later turns (it could previously never see its own
        // prior thinking).
        let has_msg_reasoning: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(messages)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "reasoning")
        };
        if !has_msg_reasoning {
            conn.execute("ALTER TABLE messages ADD COLUMN reasoning TEXT", [])?;
        }
        // P12 task 2 migration: add `gist` column to sessions (one-line current
        // orientation header, <=40 chars).
        let has_gist: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "gist")
        };
        if !has_gist {
            conn.execute("ALTER TABLE sessions ADD COLUMN gist TEXT NOT NULL DEFAULT ''", [])?;
        }
        // P13 task 7 migration: add `profile` column (per-session model profile).
        let has_profile: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "profile")
        };
        if !has_profile {
            conn.execute("ALTER TABLE sessions ADD COLUMN profile TEXT NOT NULL DEFAULT ''", [])?;
        }
        // P19 task 2 migration: add `mode` column (per-session plan/do mode).
        let has_mode: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "mode")
        };
        if !has_mode {
            conn.execute("ALTER TABLE sessions ADD COLUMN mode TEXT NOT NULL DEFAULT 'do'", [])?;
        }
        // P33 migration: add `reasoning` column (per-session thinking override,
        // persisted so the chat-header toggle survives a restart).
        let has_reasoning: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "reasoning")
        };
        if !has_reasoning {
            conn.execute("ALTER TABLE sessions ADD COLUMN reasoning TEXT", [])?;
        }
        // v1.0.96: `pinned` — the sidebar pin. Existing databases get the
        // column here; new ones already have it from the CREATE above.
        let has_pinned: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "pinned")
        };
        if !has_pinned {
            conn.execute("ALTER TABLE sessions ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0", [])?;
        }
        // P26 migration: add `settings` column (JSON kv — context calibration pair).
        let has_settings: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "settings")
        };
        if !has_settings {
            conn.execute("ALTER TABLE sessions ADD COLUMN settings TEXT NOT NULL DEFAULT '{}'", [])?;
        }
        // P35 migration: add `category` column (auto or manual conversation category).
        let has_category: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "category")
        };
        if !has_category {
            conn.execute("ALTER TABLE sessions ADD COLUMN category TEXT NOT NULL DEFAULT 'Other'", [])?;
        }
        // v1.5.0 migration: `kind` on sessions ('chat' | 'close').
        let has_kind: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "kind")
        };
        if !has_kind {
            conn.execute("ALTER TABLE sessions ADD COLUMN kind TEXT NOT NULL DEFAULT 'chat'", [])?;
        }
        // v1.3.0 migration: `archived` — a SOFT delete. the reference implementation keeps an archive
        // next to the delete (`thread-store/src/local/archive_thread.rs:15`):
        // deleting a conversation is unrecoverable, archiving is not, and users
        // archive far more often than they really delete.
        let has_archived: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "archived")
        };
        if !has_archived {
            conn.execute("ALTER TABLE sessions ADD COLUMN archived INTEGER NOT NULL DEFAULT 0", [])?;
        }
        // v1.5.0 migration: `owner_session` on items (the Close conversation).
        let has_owner: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(items)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "owner_session")
        };
        if !has_owner {
            conn.execute("ALTER TABLE items ADD COLUMN owner_session TEXT NOT NULL DEFAULT ''", [])?;
        }
        // v1.6.1 migration: `summary_at` on items (completion summary guard).
        let has_summary_at: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(items)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "summary_at")
        };
        if !has_summary_at {
            conn.execute("ALTER TABLE items ADD COLUMN summary_at TEXT NOT NULL DEFAULT ''", [])?;
        }
        // Created AFTER the column exists: an index in the batch above would
        // abort startup on every pre-1.5 database (no such column).
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_items_owner ON items(owner_session)",
            [],
        )?;
        // v1.7.0 migration: `folder_id` on sessions. Guarded like every other
        // column add, so an existing database opens in place — no rebuild, no
        // data loss, and running it twice is a no-op.
        let has_folder_id: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "folder_id")
        };
        if !has_folder_id {
            conn.execute("ALTER TABLE sessions ADD COLUMN folder_id TEXT NOT NULL DEFAULT ''", [])?;
            // Pre-1.7 conversations belong to the built-in folder.
            conn.execute("UPDATE sessions SET folder_id = 'default'", [])?;
        }
        // v5.3.1: Cruise Mode flag on sessions. Guarded like every other
        // column add, so an existing database opens in place; default off.
        let has_cruise: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "cruise")
        };
        if !has_cruise {
            conn.execute("ALTER TABLE sessions ADD COLUMN cruise INTEGER NOT NULL DEFAULT 0", [])?;
        }
        // v1.7.0: the built-in folder. Ensured on EVERY open (idempotent) so a
        // database that predates folders still has somewhere to fall back to.
        conn.execute(
            "INSERT INTO folders (id, name, created_at, sort) VALUES ('default', 'Default', ?1, 0) \
             ON CONFLICT(id) DO NOTHING",
            rusqlite::params![crate::now_iso()],
        )?;
        // v3.0.6 (I-05): the owning pid, added in place for existing databases.
        // Guarded like every other column add, so an old file opens unchanged and
        // running this twice is a no-op.
        let has_owner_pid: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(bg_jobs)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|c| c.ok())
                .collect();
            drop(stmt);
            cols.iter().any(|c| c == "owner_pid")
        };
        if !has_owner_pid {
            conn.execute("ALTER TABLE bg_jobs ADD COLUMN owner_pid INTEGER", [])?;
        }
        // v3.1.2 follow-up: Close item tasks get the same owning-pid marker.
        {
            let has_item_owner: bool = {
                let mut stmt = conn.prepare("PRAGMA table_info(item_tasks)")?;
                let cols: Vec<String> = stmt
                    .query_map([], |r| r.get::<_, String>(1))?
                    .filter_map(|c| c.ok())
                    .collect();
                drop(stmt);
                cols.iter().any(|c| c == "owner_pid")
            };
            if !has_item_owner {
                conn.execute("ALTER TABLE item_tasks ADD COLUMN owner_pid INTEGER", [])?;
            }
        }
        // A dispatched Close task runs in-process: once its owning process is
        // gone, nothing can ever settle it. Converge such rows to "stopped"
        // with an honest note instead of leaving the rail "running" forever.
        match crate::items::recover_interrupted_tasks(&conn) {
            Ok(0) => {}
            Ok(n) => tracing::warn!(rows = n, "marked interrupted close tasks as stopped"),
            Err(e) => tracing::warn!(error = %e, "close task recovery skipped"),
        }
        // v1.0.123: a job whose runner died with the previous process can never
        // finish, so it is converged to `lost` at open time.
        //
        // v3.0.6 (I-05): the sweep used to be an unconditional UPDATE. The
        // database is shared (the CLI opens the same file), so a second open —
        // any second process, or a test re-opening the file — declared the OTHER
        // process's running jobs lost while their threads were still writing
        // output. Nothing healed them: `bg_mark_running` only moves a row out of
        // `queued`. The sweep is now per-row and asks the OS whether the owning
        // pid still exists, which is the only question that distinguishes
        // "its runner died" from "its runner is someone else".
        {
            let mut stmt = conn.prepare(
                "SELECT id, owner_pid FROM bg_jobs WHERE status IN ('queued','running','stopping')",
            )?;
            let rows: Vec<(String, Option<i64>)> = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)))?
                .filter_map(|r| r.ok())
                .collect();
            drop(stmt);
            let now = crate::now_iso();
            for (id, owner) in rows {
                let keep = match owner {
                    // Rows written by this very process: our threads may still be
                    // alive (a test re-opening the same file).
                    Some(pid) if pid == std::process::id() as i64 => true,
                    // A sibling process is running it: not ours to judge.
                    Some(pid) if pid > 0 => crate::process_alive::is_alive(pid as u32),
                    // No owner recorded: a row from before this column existed.
                    // Its runner cannot be proven alive, so keep the old contract.
                    _ => false,
                };
                if !keep {
                    conn.execute(
                        "UPDATE bg_jobs SET status='lost', ended_at=?1 WHERE id=?2",
                        rusqlite::params![now, id],
                    )?;
                }
            }
        }
        // v3.2: create the append-only session_events table, triggers and the
        // messages projection link columns BEFORE the FTS migration, which
        // rebuilds the derived index from messages.
        crate::session_log::ensure_schema(&conn)?;
        // v3.1.2 (G08): old message_fts tables had no message_id (so a search hit
        // could not be located back to a message), and databases written before
        // the P12 backfill had an empty index. The index is derived data: migrate
        // its schema and rebuild it once, safely, at open.
        migrate_message_fts(&conn)?;
        // v3.0 R8-H2: heal databases written before foreign keys existed. A
        // message whose conversation is gone can never be read by anything (the
        // UI lists conversations, then asks for their history), so it is only
        // disk. One statement per child table; new databases cannot produce
        // these rows because the schema now declares the cascade.
        for table in ["messages", "message_fts", "plans"] {
            let sql = format!(
                "DELETE FROM {table} WHERE session_id NOT IN (SELECT id FROM sessions)"
            );
            match conn.execute(&sql, []) {
                Ok(0) => {}
                Ok(n) => tracing::warn!(table = table, rows = n, "removed orphaned rows"),
                // A table that does not exist in an old schema is not an error.
                Err(e) => tracing::debug!(table = table, error = %e, "orphan sweep skipped"),
            }
        }
        conn.execute_batch("COMMIT;")?;
        // v3.2: format migration chain (legacy messages v0 -> event log v4) and
        // crash recovery for interrupted turns / recorded calls without results.
        // These run AFTER the schema transaction commits because each one opens
        // its own IMMEDIATE transaction (session_log::with_tx) and SQLite does
        // not nest BEGIN.
        let now = crate::now_iso();
        let migrated = crate::session_log::migrate_sessions(&conn, &now)?;
        if migrated > 0 {
            tracing::info!(sessions = migrated, "session log format migration complete");
        }
        let (recovered, synthetic) =
            crate::session_log::recover_stale_sessions(&conn, &self.instance_id, &now)?;
        if recovered > 0 {
            tracing::warn!(
                sessions = recovered,
                synthetic_events = synthetic,
                "recovered interrupted session tails (unknown tool outcomes are not replayed)"
            );
        }
        self.maybe_vacuum(&conn);
        Ok(())
    }

    /// v3.0 R8-H2: reclaim a database that has been emptied by deletions.
    ///
    /// Gated twice: a small freelist is not worth a full rewrite, and a huge file
    /// is not worth the IO (VACUUM needs a second copy of the database on disk).
    /// Both limits exist so long-running use cannot turn "compact" into an
    /// out-of-space event.
    fn maybe_vacuum(&self, conn: &Connection) {
        const MIN_FREE_PAGES: i64 = 1024;
        const MAX_BYTES: i64 = 2 * 1024 * 1024 * 1024;
        let free: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0)).unwrap_or(0);
        let pages: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap_or(0);
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap_or(4096);
        let bytes = pages.saturating_mul(page_size);
        if free < MIN_FREE_PAGES {
            return;
        }
        if bytes > MAX_BYTES {
            tracing::warn!(bytes, free_pages = free, "database is too large to compact safely");
            return;
        }
        match conn.execute_batch("VACUUM;") {
            Ok(()) => tracing::info!(free_pages = free, bytes, "database compacted"),
            Err(e) => tracing::warn!(error = %e, "VACUUM failed; the database is still usable"),
        }
    }

    /// v1.5.0: the session's kind. Old rows read as 'chat'.
    pub fn session_kind(&self, id: &str) -> anyhow::Result<String> {
        let conn = self.conn();
        let kind: Option<String> = conn
            .query_row("SELECT kind FROM sessions WHERE id=?1", rusqlite::params![id], |r| r.get(0))
            .optional()?;
        Ok(kind.unwrap_or_else(|| "chat".to_string()))
    }

    /// v1.5.0: create a session with an explicit kind ('chat' or 'close').
    pub fn create_session_kind(
        &self,
        id: &str,
        title: &str,
        ts: &str,
        kind: &str,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        crate::session_log::with_tx(&conn, |tx| {
            tx.execute(
                "INSERT INTO sessions (id, title, created_at, updated_at, kind, folder_id) VALUES (?1, ?2, ?3, ?3, ?4, ?5)",
                rusqlite::params![id, title, ts, kind, DEFAULT_FOLDER_ID],
            )?;
            crate::session_log::on_session_created(tx, id, ts)?;
            Ok(())
        })
    }

    /// The newest non-archived Close orchestrator, if the user has one.
    pub fn latest_close_session(&self) -> anyhow::Result<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT id FROM sessions WHERE kind='close' AND archived=0 ORDER BY updated_at DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    /// Create a new session; returns its id.
    pub fn create_session(&self, id: &str, title: &str, ts: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        crate::session_log::with_tx(&conn, |tx| {
            tx.execute(
                "INSERT INTO sessions (id, title, created_at, updated_at, folder_id) VALUES (?1, ?2, ?3, ?3, ?4)",
                rusqlite::params![id, title, ts, DEFAULT_FOLDER_ID],
            )?;
            crate::session_log::on_session_created(tx, id, ts)?;
            Ok(())
        })
    }

    /// List sessions ordered by updated_at desc.
    ///
    /// v1.3.0: archived conversations are hidden unless `include_archived`.
    pub fn list_sessions(&self) -> anyhow::Result<Vec<SessionRow>> {
        self.list_sessions_filtered(false)
    }

    /// Every conversation, archived ones included (v3.0.6, I-48).
    ///
    /// Used by the export path: an archived conversation is still a conversation
    /// the user may want to export, and looking it up in the non-archived list
    /// answered "not found".
    pub fn list_sessions_including_archived(&self) -> anyhow::Result<Vec<SessionRow>> {
        self.list_sessions_filtered(true)
    }

    /// Archived conversations only.
    pub fn list_archived_sessions(&self) -> anyhow::Result<Vec<SessionRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, title, created_at, updated_at, category, pinned, kind, folder_id FROM sessions \
             WHERE archived = 1 ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SessionRow {
                id: r.get(0)?,
                title: r.get(1)?,
                created_at: r.get(2)?,
                updated_at: r.get(3)?,
                category: r.get::<_, String>(4).unwrap_or_else(|_| "Other".to_string()),
                pinned: r.get::<_, i64>(5).unwrap_or(0) != 0,
                archived: true,
                kind: r.get::<_, String>(6).unwrap_or_else(|_| "chat".to_string()),
                folder_id: r.get::<_, String>(7).unwrap_or_else(|_| "default".to_string()),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    fn list_sessions_filtered(&self, include_archived: bool) -> anyhow::Result<Vec<SessionRow>> {
        let conn = self.conn();
        let sql = if include_archived {
            "SELECT id, title, created_at, updated_at, category, pinned, archived, kind, folder_id FROM sessions \
             ORDER BY pinned DESC, updated_at DESC"
        } else {
            "SELECT id, title, created_at, updated_at, category, pinned, archived, kind, folder_id FROM sessions \
             WHERE archived = 0 ORDER BY pinned DESC, updated_at DESC"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| {
            read_session_row(r)
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// v1.3.0: FORK a conversation at a message boundary.
    ///
    /// Copies the session row and every message up to and including `at`
    /// (all messages when `at` is None) into a NEW session. The source is not
    /// touched — that is what makes this a branch instead of a truncate, and it
    /// is what `session revert` builds on.
    ///
    /// Returns (new_session_id, messages_copied).
    pub fn fork_session(
        &self,
        from: &str,
        at: Option<i64>,
        new_id: &str,
        ts: &str,
    ) -> anyhow::Result<usize> {
        let conn = self.conn();
        // v3.2: the fork is derived from the append-only event log. The prefix
        // up to the cut is copied, a session/end-seed{inherited} marker is
        // appended and an open tail is closed with forked-cause closers
        // (reference buildForkSeed) so the child never re-runs an unknown side effect.
        crate::session_log::fork_session(&conn, from, at, new_id, ts)
    }

    /// v1.3.0: archive / unarchive a conversation (soft delete).
    pub fn set_session_archived(&self, id: &str, archived: bool) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET archived = ?1 WHERE id = ?2",
            rusqlite::params![if archived { 1 } else { 0 }, id],
        )?;
        Ok(())
    }

    /// v1.3.0: search conversations by TITLE.
    ///
    /// The message index (FTS5) covers what was said; this covers what the
    /// conversation is CALLED. the reference implementation searches threads by title
    /// (`thread-store/src/local/search_threads.rs:43`); we did not, so a user
    /// who named a chat could not find it again without remembering a word of
    /// its content.
    pub fn search_sessions(&self, query: &str, include_archived: bool) -> anyhow::Result<Vec<SessionRow>> {
        let q = query.trim();
        if q.is_empty() {
            return self.list_sessions_filtered(include_archived);
        }
        let conn = self.conn();
        let sql = if include_archived {
            "SELECT id, title, created_at, updated_at, category, pinned, archived, kind, folder_id FROM sessions \
             WHERE title LIKE ?1 ESCAPE '\\' ORDER BY pinned DESC, updated_at DESC LIMIT 100"
        } else {
            "SELECT id, title, created_at, updated_at, category, pinned, archived, kind, folder_id FROM sessions \
             WHERE archived = 0 AND title LIKE ?1 ESCAPE '\\' ORDER BY pinned DESC, updated_at DESC LIMIT 100"
        };
        // LIKE wildcards in the user's query are escaped: a query of "%" must
        // find titles containing a literal %, not every conversation.
        let pat = like_contains(q);
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(rusqlite::params![pat], |r| {
            read_session_row(r)
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// v2.2.0: ONE page of conversations, filtered and ordered by SQLite.
    ///
    /// Before this, the list endpoint loaded every row and the UI paged in
    /// memory — fine at 50 conversations, not at 5,000. The WHERE clause is
    /// built once and used twice: inside COUNT(*) for total and in the
    /// LIMIT/OFFSET query for the rows, so total always describes exactly the
    /// set the page was cut from.
    ///
    /// Returns (rows, total) where total counts every match on every page. A
    /// page past the end returns an empty vec and the real total.
    pub fn list_sessions_page(
        &self,
        opts: &SessionListOpts,
    ) -> anyhow::Result<(Vec<SessionRow>, i64)> {
        let conn = self.conn();

        // --- the filter, built once ---
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();

        if opts.only_archived {
            clauses.push("archived = 1");
        } else if !opts.include_archived {
            clauses.push("archived = 0");
        }
        if let Some(kind) = opts.kind.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            clauses.push("kind = ?");
            args.push(kind.to_string().into());
        }
        if let Some(folder) = opts.folder_id.as_deref().filter(|f| !f.is_empty()) {
            if folder == DEFAULT_FOLDER_ID {
                // Rows written before v1.7 can still read as ''; they mean the
                // built-in folder, so the default view must not lose them.
                clauses.push("(folder_id = ? OR folder_id = '')");
            } else {
                clauses.push("folder_id = ?");
            }
            args.push(folder.to_string().into());
        }
        if let Some(q) = opts.search.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            clauses.push("title LIKE ? ESCAPE '\\'");
            args.push(like_contains(q).into());
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };

        // --- total for the WHOLE filter, not for the page ---
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM sessions{where_sql}"),
            rusqlite::params_from_iter(args.iter()),
            |r| r.get(0),
        )?;

        // --- the page ---
        let page_size = if opts.page_size == 0 {
            DEFAULT_SESSION_PAGE_SIZE
        } else {
            opts.page_size.min(MAX_SESSION_PAGE_SIZE)
        } as i64;
        let page = opts.page.max(1) as i64;
        let limit = page_size;
        let offset = (page - 1).saturating_mul(page_size);

        let sql = format!(
            "SELECT id, title, created_at, updated_at, category, pinned, archived, kind, folder_id \
             FROM sessions{where_sql}{} LIMIT ? OFFSET ?",
            opts.sort.order_by()
        );
        let mut args = args;
        args.push(limit.into());
        args.push(offset.into());
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), read_session_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok((out, total))
    }

    /// Delete a session and its messages.
    /// Does this conversation exist?
    ///
    /// v3.0.6 (I-06/I-07): a write route that names an id nobody has used to
    /// answer 200 `{ok:true}` — the UI reported "done" while the database did
    /// nothing. Every such handler now asks this first and answers 404.
    pub fn session_exists(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1",
            rusqlite::params![id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Delete a conversation, its messages and everything else that names it.
    ///
    /// v3.0.6 (I-34): the Close tables were left behind. An item's detail kept
    /// listing the deleted conversation as one of its tasks (a dead link, and a
    /// summary turn that could be dispatched to a session that does not exist),
    /// and a background job row outlived the conversation it belonged to. The
    /// whole delete is one transaction, so a failure half way cannot leave the
    /// transcript gone and the index intact.
    pub fn delete_session(&self, id: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let doomed: anyhow::Result<()> = (|| {
            conn.execute("DELETE FROM messages WHERE session_id = ?1", rusqlite::params![id])?;
            conn.execute("DELETE FROM message_fts WHERE session_id = ?1", rusqlite::params![id])?;
            conn.execute("DELETE FROM plans WHERE session_id = ?1", rusqlite::params![id])?;
            conn.execute("DELETE FROM cruise_chains WHERE session_id = ?1", rusqlite::params![id])?;
            conn.execute("DELETE FROM bg_jobs WHERE session_id = ?1", rusqlite::params![id])?;
            // v3.1.2 follow-up: remember which Close item rows this session
            // owned BEFORE deleting them. Deleting a task conversation removes
            // its item_tasks row; without recomputing, the item kept the old
            // status forever (e.g. in_progress with zero tasks left) and the
            // brief silently lost the fact that a task existed.
            let deleted_tasks: Vec<(String, String)> = {
                let mut stmt = conn
                    .prepare("SELECT item_id, title FROM item_tasks WHERE session_id = ?1")?;
                let rows = stmt
                    .query_map(rusqlite::params![id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            conn.execute("DELETE FROM item_tasks WHERE session_id = ?1", rusqlite::params![id])?;
            if !deleted_tasks.is_empty() {
                let now = crate::now_iso();
                let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
                for (item_id, title) in &deleted_tasks {
                    let block = format!(
                        "\n\n---\n\n**{now}**\n\nTask session deleted: {title} — that task's session log was deleted and the task was removed from the list.\n"
                    );
                    conn.execute(
                        "UPDATE items SET brief = brief || ?1, updated_at=?2 WHERE id=?3",
                        rusqlite::params![block, now, item_id],
                    )?;
                    if seen.insert(item_id.clone()) {
                        let _ = crate::items::recompute_with_conn(&conn, item_id)?;
                    }
                }
            }
            conn.execute(
                "UPDATE items SET owner_session = '' WHERE owner_session = ?1",
                rusqlite::params![id],
            )?;
            // v3.2: the session log is purged only through the explicit delete
            // gate (the append-only trigger refuses every other DELETE).
            crate::session_log::delete_session_log(&conn, id)?;
            conn.execute("DELETE FROM sessions WHERE id = ?1", rusqlite::params![id])?;
            Ok(())
        })();
        match doomed {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Rename a session and touch updated_at.
    /// v1.0.96: pin / unpin a conversation.
    pub fn set_session_pinned(&self, id: &str, pinned: bool) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET pinned = ?1 WHERE id = ?2",
            rusqlite::params![if pinned { 1 } else { 0 }, id],
        )?;
        Ok(())
    }

    pub fn rename_session(&self, id: &str, title: &str, ts: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![title, ts, id],
        )?;
        Ok(())
    }

    /// v1.7.0: every folder, the built-in one always first, the rest by `sort`
    /// and then by creation time. `count` is the number of non-archived ORDINARY
    /// conversations in it: Close sessions have no folder.
    pub fn list_folders(&self) -> anyhow::Result<Vec<FolderRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT f.id, f.name, f.created_at, f.sort, \
             (SELECT COUNT(*) FROM sessions s \
               WHERE s.folder_id = f.id AND s.archived = 0 AND s.kind = 'chat') \
             FROM folders f \
             ORDER BY CASE WHEN f.id = 'default' THEN 0 ELSE 1 END, f.sort ASC, f.created_at ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(FolderRow {
                id: r.get(0)?,
                name: r.get(1)?,
                created_at: r.get(2)?,
                sort: r.get::<_, i64>(3).unwrap_or(0),
                count: r.get::<_, i64>(4).unwrap_or(0),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn folder_exists(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM folders WHERE id = ?1",
            rusqlite::params![id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// v1.7.0: true when ANOTHER folder already carries this name. Renaming a
    /// folder to itself passes `except_id`.
    pub fn folder_name_taken(&self, name: &str, except_id: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM folders WHERE LOWER(name) = LOWER(?1) AND id <> ?2",
            rusqlite::params![name, except_id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    pub fn create_folder(&self, id: &str, name: &str, ts: &str) -> anyhow::Result<()> {
        // Read the next sort value before taking the lock for the insert.
        let sort: i64 = {
            let conn = self.conn();
            conn.query_row("SELECT COALESCE(MAX(sort), 0) + 1 FROM folders", [], |r| r.get(0))?
        };
        let conn = self.conn();
        conn.execute(
            "INSERT INTO folders (id, name, created_at, sort) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![id, name, ts, sort],
        )?;
        Ok(())
    }

    pub fn rename_folder(&self, id: &str, name: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE folders SET name = ?1 WHERE id = ?2",
            rusqlite::params![name, id],
        )?;
        Ok(())
    }

    /// v1.7.0: delete a folder. The built-in one is refused (`Ok(false)`). Its
    /// conversations move back to the default folder — deleting a folder must
    /// never delete a conversation.
    pub fn delete_folder(&self, id: &str) -> anyhow::Result<bool> {
        if id.is_empty() || id == DEFAULT_FOLDER_ID {
            return Ok(false);
        }
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET folder_id = ?1 WHERE folder_id = ?2",
            rusqlite::params![DEFAULT_FOLDER_ID, id],
        )?;
        conn.execute("DELETE FROM folders WHERE id = ?1", rusqlite::params![id])?;
        Ok(true)
    }

    /// v1.7.0: move a conversation into a folder and return the folder it ended
    /// up in. An empty or unknown id falls back to the default folder.
    pub fn set_session_folder(&self, session_id: &str, folder_id: &str) -> anyhow::Result<String> {
        let wanted = folder_id.trim();
        let target = if wanted.is_empty() || !self.folder_exists(wanted)? {
            DEFAULT_FOLDER_ID.to_string()
        } else {
            wanted.to_string()
        };
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET folder_id = ?1 WHERE id = ?2",
            rusqlite::params![target, session_id],
        )?;
        Ok(target)
    }

    /// P35: set the category for a session.
    pub fn set_session_category(&self, id: &str, category: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET category = ?1 WHERE id = ?2",
            rusqlite::params![category, id],
        )?;
        Ok(())
    }

    /// P35: get a session's category (defaults to "Other").
    pub fn session_category(&self, id: &str) -> anyhow::Result<String> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT category FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query_map(rusqlite::params![id], |r| r.get::<_, String>(0))?;
        Ok(rows.next().transpose()?.unwrap_or_else(|| "Other".to_string()))
    }

    /// Get a session's title (empty if not found).
    pub fn session_title(&self, id: &str) -> anyhow::Result<String> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT title FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query_map(rusqlite::params![id], |r| r.get::<_, String>(0))?;
        Ok(rows.next().transpose()?.unwrap_or_default())
    }

    /// P13 task 7: get a session's active profile name (empty = default).
    pub fn session_profile(&self, id: &str) -> anyhow::Result<String> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT profile FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query_map(rusqlite::params![id], |r| r.get::<_, String>(0))?;
        Ok(rows.next().transpose()?.unwrap_or_default())
    }

    /// v1.0.113: clear every session binding to a deleted profile. A dangling
    /// session profile made `/api/profiles` report the deleted name forever and
    /// kept the runtime resolving against a profile that no longer exists.
    pub fn clear_profile_bindings(&self, profile: &str) -> anyhow::Result<usize> {
        let conn = self.conn();
        let n = conn.execute(
            "UPDATE sessions SET profile = '' WHERE profile = ?1",
            rusqlite::params![profile],
        )?;
        Ok(n)
    }

    /// v5.2.1: a renamed profile keeps its sessions. Without this, a binding
    /// stored under the old display name dangled after the rename.
    pub fn rename_profile_bindings(&self, old: &str, new: &str) -> anyhow::Result<usize> {
        let conn = self.conn();
        let n = conn.execute(
            "UPDATE sessions SET profile = ?1 WHERE profile = ?2",
            rusqlite::params![new, old],
        )?;
        Ok(n)
    }

    /// v3.0.5 (B-16): drop EVERY session binding.
    ///
    /// The model is global now, so a binding left over from an earlier
    /// version would point a conversation at a model the user is no longer
    /// using. The column stays (an explicit "this conversation only" action
    /// may use it later); it simply stops deciding anything.
    pub fn clear_all_profile_bindings(&self) -> anyhow::Result<usize> {
        let conn = self.conn();
        let n = conn.execute("UPDATE sessions SET profile = '' WHERE profile <> ''", [])?;
        Ok(n)
    }

    /// P13 task 7: set a session's active profile name.
    pub fn set_session_profile(&self, id: &str, profile: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET profile = ?1 WHERE id = ?2",
            rusqlite::params![profile, id],
        )?;
        Ok(())
    }

    /// v3.1.2 (audit P2 #27): the model/profile THIS conversation actually
    /// ran, from its own usage ledger; falls back to an explicit legacy
    /// per-session binding. None = the session has no recorded model (never
    /// ran / ledger cleared) — callers must say unknown, not the global active
    /// profile of the moment.
    pub fn session_recorded_profile(&self, id: &str) -> anyhow::Result<Option<String>> {
        let conn = self.conn();
        let recorded: Option<(String, String)> = conn
            .query_row(
                "SELECT profile, model FROM usage_events \
                 WHERE session_id = ?1 AND (profile <> '' OR model <> '') \
                 ORDER BY id DESC LIMIT 1",
                rusqlite::params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((profile, model)) = recorded {
            let profile = profile.trim();
            if !profile.is_empty() {
                return Ok(Some(profile.to_string()));
            }
            let model = model.trim();
            if !model.is_empty() {
                return Ok(Some(model.to_string()));
            }
        }
        let bound: Option<String> = conn
            .query_row(
                "SELECT profile FROM sessions WHERE id = ?1",
                rusqlite::params![id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(bound
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty()))
    }

    /// v3.2: record the working directory associated with a session (ACP
    /// session/new + close serve session/create). Stored in close.db so a new
    /// process can list and resume the session.
    pub fn set_session_cwd(&self, id: &str, cwd: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO session_meta (session_id, cwd) VALUES (?1, ?2) \
             ON CONFLICT(session_id) DO UPDATE SET cwd = excluded.cwd",
            rusqlite::params![id, cwd],
        )?;
        Ok(())
    }

    /// v3.2: the working directory recorded for a session, if any.
    pub fn session_cwd(&self, id: &str) -> anyhow::Result<Option<String>> {
        let conn = self.conn();
        let cwd: Option<String> = conn
            .query_row(
                "SELECT cwd FROM session_meta WHERE session_id = ?1",
                rusqlite::params![id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(cwd.filter(|c| !c.trim().is_empty()))
    }

    /// P19 task 2: get a session's mode ("plan" | "do").
    pub fn session_mode(&self, id: &str) -> anyhow::Result<String> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT mode FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query_map(rusqlite::params![id], |r| r.get::<_, String>(0))?;
        Ok(rows.next().transpose()?.unwrap_or_else(|| "do".to_string()))
    }

    // ------------------------------------------------------------------
    // v1.0.123: background jobs (`bg_jobs`)
    //
    // The driver is one rusqlite connection behind a Mutex, and `conn()` is
    // private, so every job read/write lives here as an `impl Db` method. No
    // second connection, no pool.
    // ------------------------------------------------------------------

    /// Insert one background job, enforcing the concurrency cap and the
    /// one-reminder-per-session rule IN THE SAME CONNECTION LOCK.
    ///
    /// The check and the insert must be one transaction: two concurrent
    /// `bg_start` calls would otherwise both pass the count and both insert,
    /// overshooting the cap. `BEGIN IMMEDIATE` takes the write lock up front so
    /// the COUNT it reads cannot be invalidated before the INSERT commits.
    pub fn bg_insert_job(
        &self,
        job: &BgJobInsert,
        cap: Option<u32>,
    ) -> Result<(), BgInsertError> {
        let conn = self.conn();
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| BgInsertError::Db(e.into()))?;
        let result = (|| -> Result<(), BgInsertError> {
            // Cap accounting: only jobs that occupy a slot count.
            let active: u32 = conn
                .query_row(
                    "SELECT COUNT(*) FROM bg_jobs WHERE session_id=?1 AND status IN ('queued','running','stopping')",
                    rusqlite::params![job.session_id],
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n.max(0) as u32)
                .map_err(|e| BgInsertError::Db(e.into()))?;
            if let Some(limit) = cap {
                if active >= limit {
                    return Err(BgInsertError::Cap {
                        active_jobs: active,
                        job_limit: limit,
                    });
                }
            }
            // A session may hold at most ONE unfinished reminder (mirrors the
            // host's SELF_REMINDER_EXISTS contract).
            if job.kind == "reminder" {
                let pending: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM bg_jobs WHERE session_id=?1 AND kind='reminder' AND status IN ('queued','running')",
                        rusqlite::params![job.session_id],
                        |r| r.get(0),
                    )
                    .map_err(|e| BgInsertError::Db(e.into()))?;
                if pending > 0 {
                    return Err(BgInsertError::ReminderExists);
                }
            }
            conn.execute(
                "INSERT INTO bg_jobs (id, session_id, task_id, parent_job_id, depth, kind, tool, \
                 args_json, prompt, status, started_at, deadline_at, on_finish, on_deadline, \
                 wake_prompt, output_path, read_only, cwd, owner_pid) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'queued',?10,?11,?12,?13,?14,?15,?16,?17,?18)",
                rusqlite::params![
                    job.id,
                    job.session_id,
                    job.task_id,
                    job.parent_job_id,
                    job.depth,
                    job.kind,
                    job.tool,
                    job.args_json,
                    job.prompt,
                    job.started_at,
                    job.deadline_at,
                    job.on_finish,
                    job.on_deadline,
                    job.wake_prompt,
                    job.output_path,
                    if job.read_only { 1i64 } else { 0i64 },
                    job.cwd,
                    // v3.0.6 (I-05): who owns this job, so a later open can tell
                    // "its runner died" from "its runner is another process".
                    std::process::id() as i64,
                ],
            )
            .map_err(|e| BgInsertError::Db(e.into()))?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                conn.execute_batch("COMMIT").map_err(|e| BgInsertError::Db(e.into()))?;
                Ok(())
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// One job row by id (None when it does not exist).
    pub fn bg_get(&self, id: &str) -> anyhow::Result<Option<BgJobRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&bg_job_select_sql())?;
        let mut rows = stmt.query(rusqlite::params![id])?;
        match rows.next()? {
            Some(row) => Ok(Some(row_to_bg_job(row)?)),
            None => Ok(None),
        }
    }

    /// The most recent 50 jobs of a session, newest first, optionally filtered
    /// by status. Empty session = every session (used by the API when no
    /// session is active yet).
    pub fn bg_list(&self, session: &str, status: Option<&str>) -> anyhow::Result<Vec<BgJobRow>> {
        let conn = self.conn();
        let sql = format!("{} ORDER BY started_at DESC LIMIT 50", bg_job_select_where_sql());
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params![session, status], |row| row_to_bg_job(row))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Every job still holding a slot, across ALL sessions (the watchdog's
    /// orphan scan needs the global view).
    pub fn bg_active_rows(&self) -> anyhow::Result<Vec<BgJobRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {BG_JOB_COLUMNS} FROM bg_jobs WHERE status IN ('queued','running','stopping') ORDER BY started_at"
        ))?;
        let rows = stmt.query_map([], |row| row_to_bg_job(row))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Number of jobs currently occupying a concurrency slot for `session`.
    pub fn bg_active_count(&self, session: &str) -> anyhow::Result<u32> {
        let conn = self.conn();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM bg_jobs WHERE session_id=?1 AND status IN ('queued','running','stopping')",
            rusqlite::params![session],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u32)
    }

    /// All ids still holding a slot (used by tests / diagnostics).
    pub fn bg_active_ids(&self, session: &str) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id FROM bg_jobs WHERE session_id=?1 AND status IN ('queued','running','stopping') ORDER BY started_at",
        )?;
        let rows = stmt.query_map(rusqlite::params![session], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Transition a job `queued → running` and record the real start time.
    ///
    /// Conditional on `status='queued'` so a `bg_stop` that lands in the spawn
    /// window (before the runner thread starts) cannot be overwritten: the
    /// runner sees `false` and exits without executing anything.
    pub fn bg_mark_running(&self, id: &str, started_at: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n = conn.execute(
            "UPDATE bg_jobs SET status='running', started_at=?1 WHERE id=?2 AND status='queued'",
            rusqlite::params![started_at, id],
        )?;
        Ok(n > 0)
    }

    /// v3.0.11 (audit C3): queued/running/stopping → stopping, ONLY if the job
    /// is still active. Returns whether the row actually moved, so bg_stop can
    /// notice that a runner finished concurrently instead of overwriting it.
    pub fn bg_set_stopping_if_active(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n = conn.execute(
            "UPDATE bg_jobs SET status='stopping' WHERE id=?1 AND status IN ('queued','running','stopping')",
            rusqlite::params![id],
        )?;
        Ok(n > 0)
    }

    /// v3.0.11 (audit C3): compare-and-swap a TERMINAL status from a RUNNING
    /// one. The old finish_job/bg_stop did read-then-unconditional-UPDATE, so
    /// two terminal transitions racing overwrote each other (a canceled job
    /// became succeeded and woke the model; a succeeded job became canceled).
    /// The WHERE clause decides atomically: queued/running/stopping may be
    /// finished; a status that already reached a terminal value is never
    /// overwritten.
    ///
    /// v3.1.1: 'stopping' must be accepted here. bg_stop leaves the row in
    /// 'stopping' when the process has not exited within its wait (for example
    /// a child that takes a moment to handle SIGTERM). bg_stop has returned by
    /// then, so the RUNNER is the only remaining writer; refusing its terminal
    /// write left the job in 'stopping' forever (never notified, still counted
    /// against the concurrency cap). The runner's status has already been
    /// chosen with the cancellation token in mind (a stopped run reports
    /// "canceled"), and bg_stop's own final write stays conditional
    /// (bg_set_canceled_if_active), so whichever writer lands first wins.
    pub fn bg_set_terminal_if_active(
        &self,
        id: &str,
        status: &str,
        exit_code: Option<i32>,
        ended_at: &str,
        summary: Option<&str>,
        blocked_reason: Option<&str>,
    ) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n = conn.execute(
            "UPDATE bg_jobs SET status=?1, exit_code=?2, ended_at=?3, \
             summary = COALESCE(?4, summary), \
             blocked_reason = COALESCE(?5, blocked_reason) \
             WHERE id=?6 AND status IN ('queued','running','stopping')",
            rusqlite::params![status, exit_code, ended_at, summary, blocked_reason, id],
        )?;
        Ok(n > 0)
    }

    /// v3.0.11 (audit C3): bg_stop's final transition to canceled. Allowed
    /// from 'stopping' (which bg_stop itself set) as well as queued/running,
    /// but NEVER from a terminal status — a job that finished in the race
    /// keeps its result.
    pub fn bg_set_canceled_if_active(
        &self,
        id: &str,
        ended_at: &str,
        summary: Option<&str>,
    ) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n = conn.execute(
            "UPDATE bg_jobs SET status='canceled', exit_code=NULL, ended_at=?1, \
             summary = COALESCE(?2, summary) \
             WHERE id=?3 AND status IN ('queued','running','stopping')",
            rusqlite::params![ended_at, summary, id],
        )?;
        Ok(n > 0)
    }

    /// Mark a job `lost` (restart convergence is done in `init`, this is the
    /// manual/test path).
    pub fn bg_mark_lost(&self, id: &str, ts: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE bg_jobs SET status='lost', ended_at=?1 WHERE id=?2 AND status IN ('queued','running','stopping')",
            rusqlite::params![ts, id],
        )?;
        Ok(())
    }

    /// Update the mutable lifecycle columns of one job.
    pub fn bg_update(
        &self,
        id: &str,
        status: Option<&str>,
        exit_code: Option<Option<i32>>,
        pid: Option<Option<u32>>,
        started_at: Option<&str>,
        deadline_at: Option<&str>,
        ended_at: Option<&str>,
        summary: Option<&str>,
        blocked_reason: Option<&str>,
        output_path: Option<&str>,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        let mut sets: Vec<&str> = Vec::new();
        let mut vals: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(v) = status {
            sets.push("status = ?");
            vals.push(Box::new(v.to_string()));
        }
        if let Some(v) = exit_code {
            sets.push("exit_code = ?");
            vals.push(Box::new(v));
        }
        if let Some(v) = pid {
            sets.push("pid = ?");
            vals.push(Box::new(v.map(|p| p as i64)));
        }
        if let Some(v) = started_at {
            sets.push("started_at = ?");
            vals.push(Box::new(v.to_string()));
        }
        if let Some(v) = deadline_at {
            sets.push("deadline_at = ?");
            vals.push(Box::new(v.to_string()));
        }
        if let Some(v) = ended_at {
            sets.push("ended_at = ?");
            vals.push(Box::new(v.to_string()));
        }
        if let Some(v) = summary {
            sets.push("summary = ?");
            vals.push(Box::new(v.to_string()));
        }
        if let Some(v) = blocked_reason {
            sets.push("blocked_reason = ?");
            vals.push(Box::new(v.to_string()));
        }
        if let Some(v) = output_path {
            sets.push("output_path = ?");
            vals.push(Box::new(v.to_string()));
        }
        if sets.is_empty() {
            return Ok(());
        }
        vals.push(Box::new(id.to_string()));
        let sql = format!("UPDATE bg_jobs SET {} WHERE id = ?", sets.join(", "));
        let refs: Vec<&dyn rusqlite::ToSql> = vals.iter().map(|b| b.as_ref()).collect();
        conn.execute(&sql, refs.as_slice())?;
        Ok(())
    }

    /// Record how far the model has read (advisory only — slicing is a pure
    /// function of the requested offset, never of this column).
    pub fn bg_set_read_offset(&self, id: &str, offset: i64) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE bg_jobs SET read_offset=?1 WHERE id=?2",
            rusqlite::params![offset, id],
        )?;
        Ok(())
    }

    /// Claim the ONE completion notification of a job.
    ///
    /// The conditional UPDATE is the lock: two reapers racing for the same
    /// job produce changes()==1 for exactly one of them. Returns false when
    /// another caller already claimed it.
    pub fn bg_claim_notification(&self, id: &str, ts: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n = conn.execute(
            "UPDATE bg_jobs SET notified_at=?1, wake_count=wake_count+1 WHERE id=?2 AND notified_at IS NULL",
            rusqlite::params![ts, id],
        )?;
        Ok(n > 0)
    }

    /// Clear the notification claim so a NEW round of the same job can wake the
    /// model once more (used by `bg_append` → activated).
    pub fn bg_reset_notification(&self, id: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE bg_jobs SET notified_at=NULL WHERE id=?1",
            rusqlite::params![id],
        )?;
        Ok(())
    }

    /// P19 task 2: persist a session's mode.
    pub fn set_session_mode(&self, id: &str, mode: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET mode = ?1 WHERE id = ?2",
            rusqlite::params![mode, id],
        )?;
        Ok(())
    }

    /// P33: get a session's persisted reasoning override (NULL/"" = none, "1" = on, "0" = off).
    pub fn session_reasoning(&self, id: &str) -> anyhow::Result<Option<bool>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT reasoning FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query_map(rusqlite::params![id], |r| r.get::<_, Option<String>>(0))?;
        Ok(rows
            .next()
            .transpose()?
            .flatten()
            .map(|v| v == "1"))
    }

    /// P33: persist a session's reasoning override.
    pub fn set_session_reasoning(&self, id: &str, on: Option<bool>) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET reasoning = ?1 WHERE id = ?2",
            rusqlite::params![on.map(|v| if v { "1" } else { "0" }), id],
        )?;
        Ok(())
    }

    /// v5.3.1: whether Cruise Mode is on for this session (persisted per
    /// conversation). A missing row reads as off.
    pub fn session_cruise(&self, id: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT cruise FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query_map(rusqlite::params![id], |r| r.get::<_, i64>(0))?;
        Ok(rows.next().transpose()?.unwrap_or(0) != 0)
    }

    /// v5.3.1: persist a session's Cruise Mode flag.
    pub fn set_session_cruise(&self, id: &str, on: bool) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET cruise = ?1 WHERE id = ?2",
            rusqlite::params![if on { 1i64 } else { 0i64 }, id],
        )?;
        Ok(())
    }

    /// v5.3.1: read the persisted Cruise chain of a session. None when no
    /// chain was recorded (a fresh conversation, or one whose Cruise is off).
    pub fn cruise_chain(&self, id: &str) -> anyhow::Result<Option<CruiseChainRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT state, stop_code, stop_message, round, stalls, tokens_used, elapsed_ms FROM cruise_chains WHERE session_id = ?1",
        )?;
        let mut rows = stmt.query_map(rusqlite::params![id], |r| {
            Ok(CruiseChainRow {
                state: r.get::<_, String>(0)?,
                stop_code: r.get::<_, Option<String>>(1)?,
                stop_message: r.get::<_, Option<String>>(2)?,
                round: r.get::<_, i64>(3)?.max(0) as u32,
                stalls: r.get::<_, i64>(4)?.max(0) as u32,
                tokens_used: r.get::<_, i64>(5)?.max(0) as u64,
                elapsed_ms: r.get::<_, i64>(6)?.max(0) as u64,
            })
        })?;
        Ok(rows.next().transpose()?)
    }

    /// v5.3.1: write the session's Cruise chain row (upsert).
    pub fn set_cruise_chain(&self, id: &str, row: &CruiseChainRow) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO cruise_chains (session_id, state, stop_code, stop_message, round, stalls, tokens_used, elapsed_ms, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(session_id) DO UPDATE SET
               state = excluded.state,
               stop_code = excluded.stop_code,
               stop_message = excluded.stop_message,
               round = excluded.round,
               stalls = excluded.stalls,
               tokens_used = excluded.tokens_used,
               elapsed_ms = excluded.elapsed_ms,
               updated_at = excluded.updated_at",
            rusqlite::params![
                id,
                row.state,
                row.stop_code,
                row.stop_message,
                row.round as i64,
                row.stalls as i64,
                row.tokens_used as i64,
                row.elapsed_ms as i64,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0),
            ],
        )?;
        Ok(())
    }

    /// v5.3.1: drop a session's Cruise chain row (switching Cruise off).
    pub fn clear_cruise_chain(&self, id: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM cruise_chains WHERE session_id = ?1",
            rusqlite::params![id],
        )?;
        Ok(())
    }

    /// v5.3.1: a chain that was running when the process died cannot be
    /// resumed automatically (that would loop on the same failure). It is
    /// downgraded to paused with a visible reason; the user resumes it.
    pub fn recover_cruise_chains(&self) -> anyhow::Result<usize> {
        let conn = self.conn();
        // Same sentence the core Interrupted reason uses, so a GUI recovery
        // and a terminal recovery read the same.
        let note = close_core::cruise::CruiseStopReason::Interrupted.note();
        let n = conn.execute(
            "UPDATE cruise_chains SET state = 'paused', stop_code = 'interrupted', stop_message = ?1 WHERE state = 'running'",
            rusqlite::params![note],
        )?;
        Ok(n)
    }

    /// v5.3.1: does the newest accepted `todo_write` of this session still have
    /// an open item (`pending` / `in_progress`)? Reads the persisted tool rows
    /// (newest first) so the check is the same in the TUI and the GUI, and works
    /// even after a restart with no live app state.
    ///
    /// A refused `todo_write` (status != ok) did not change the ledger and is
    /// skipped; the first successful one decides. No row at all reads as false.
    pub fn last_todo_open(&self, session_id: &str) -> anyhow::Result<bool> {
        if session_id.is_empty() {
            return Ok(false);
        }
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT tool_calls FROM messages WHERE session_id = ?1 AND role = 'tool' AND tool_calls IS NOT NULL ORDER BY seq DESC, id DESC LIMIT 200",
        )?;
        let rows = stmt.query_map(rusqlite::params![session_id], |r| r.get::<_, String>(0))?;
        for row in rows {
            let Ok(raw) = row else { continue };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let entries: Vec<&serde_json::Value> = match &v {
                serde_json::Value::Array(a) => a.iter().collect(),
                serde_json::Value::Object(_) => vec![&v],
                _ => continue,
            };
            for meta in entries {
                let name = meta.get("name").and_then(|x| x.as_str()).unwrap_or("");
                if name != "todo_write" {
                    continue;
                }
                let status = meta.get("status").and_then(|x| x.as_str()).unwrap_or("");
                if status != "ok" {
                    continue;
                }
                let args = meta.get("args").cloned().unwrap_or(serde_json::Value::Null);
                if let Some(open) = close_core::cruise::open_items_in_todo_args(&args) {
                    return Ok(open);
                }
            }
        }
        Ok(false)
    }

    /// Touch updated_at (called when a message is added).
    pub fn touch_session(&self, id: &str, ts: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute("UPDATE sessions SET updated_at = ?1 WHERE id = ?2", rusqlite::params![ts, id])?;
        Ok(())
    }

    /// Add a message; returns its row id. `seq` is auto-assigned as the next
    /// monotonic value for the session (P11 task 4).
    pub fn add_message(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        tool_calls: Option<&Value>,
        ts: &str,
    ) -> anyhow::Result<i64> {
        self.add_message_full(session_id, role, content, tool_calls, &[], ts)
    }

    /// v1.0.59: like [`add_message`], but records the message's attachments
    /// (with extracted text) so they survive a restart.
    pub fn add_message_full(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        tool_calls: Option<&Value>,
        attachments: &[crate::dto::AttachmentRef],
        ts: &str,
    ) -> anyhow::Result<i64> {
        let conn = self.conn();
        // v3.2: every message is an event appended to the log and projected into
        // the messages table (deriveMessages equivalent).
        crate::session_log::append_message(
            &conn,
            session_id,
            role,
            content,
            tool_calls,
            attachments,
            ts,
        )
    }

    /// v1.0.104: rewrite an existing tool row in place. The runtime persists a
    /// `role='tool'` row the moment a tool STARTS (status `running`) and fills in
    /// the real status/duration when it finishes. Reusing the row keeps the
    /// transcript order stable and — the actual bug — guarantees the card
    /// survives a session switch, a reload, a Stop or a crash that happens while
    /// a (slow, local-model) tool is still running.
    pub fn update_tool_message(
        &self,
        id: i64,
        content: &str,
        tool_calls: Option<&Value>,
    ) -> anyhow::Result<()> {
        if id <= 0 {
            return Ok(());
        }
        let conn = self.conn();
        // v3.2: the tool row is a projection of tool/call + approval/request /
        // tool/result events; record the transition append-only.
        crate::session_log::update_tool_message(&conn, id, content, tool_calls, &crate::now_iso())
    }

    /// v1.0.104: close out every tool row of a session that is still marked
    /// `running` (the turn ended — cancelled, failed or crashed — before the
    /// tool reported back). Without this a replayed transcript would show a
    /// tool card spinning forever.
    /// v1.0.126 (I5): a process restart invalidates every pending approval.
    ///
    /// The waiting thread lived in the previous process; nothing can answer it
    /// now. Rows still marked `awaiting_approval` must say so, not keep a live
    /// card that pretends a click could still work.
    pub fn invalidate_stale_approvals(&self) -> anyhow::Result<usize> {
        let conn = self.conn();
        // v3.2: append approval/decision{invalidated} + tool/result{invalidated}
        // events; the projection rewrites the waiting cards to "expired (restart)".
        crate::session_log::invalidate_stale_approvals(&conn, &crate::now_iso())
    }

    pub fn finalize_running_tool_rows(&self, session_id: &str, status: &str) -> anyhow::Result<usize> {
        let conn = self.conn();
        // v3.2: append tool/result{finalize} events; a cancelled running call is
        // marked outcome=unknown (it may have had a side effect) and is never
        // retried automatically.
        crate::session_log::finalize_running_tool_rows(&conn, session_id, status, &crate::now_iso())
    }

    /// v1.0.102: attach the assistant's chain-of-thought to an already-persisted
    /// message. Kept separate from `add_message_full` so the many existing
    /// call sites stay untouched; the runtime calls this right after it pushes
    /// the assistant entry for a turn.
    pub fn set_message_reasoning(&self, id: i64, reasoning: &str) -> anyhow::Result<()> {
        if id <= 0 || reasoning.trim().is_empty() {
            return Ok(());
        }
        let conn = self.conn();
        crate::session_log::set_message_reasoning(&conn, id, reasoning, &crate::now_iso())
    }

    /// List messages for a session ordered by seq asc (event order): the
    /// projection derived from the append-only event log.
    pub fn list_messages(&self, session_id: &str) -> anyhow::Result<Vec<MessageRow>> {
        let conn = self.conn();
        crate::session_log::list_messages(&conn, session_id)
    }

    /// P17 task 4: truncate a session's history to BEFORE the message with the
    /// given id (delete it and everything after, so the user can re-edit).
    pub fn truncate_messages_from(&self, session_id: &str, from_id: i64) -> anyhow::Result<usize> {
        // v3.2: append-only rewind. The old events stay in session_events and a
        // session/truncated event cuts the projected surface; the event append,
        // projection and FTS rebuild run in one transaction so an unreadable
        // surviving row rolls the whole rewind back.
        let conn = self.conn();
        crate::session_log::truncate_from_message(&conn, session_id, from_id, &crate::now_iso())
    }

    /// v1.0.103: after a retract/truncate, re-derive the session gist from the
    /// last SURVIVING user message. The gist is injected into every request as
    /// an orientation header; leaving the retracted question there leaked it
    /// back to the model even though the message rows were deleted.
    pub fn refresh_gist_after_truncate(&self, session_id: &str) -> anyhow::Result<()> {
        let last_user: Option<String> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT content FROM messages WHERE session_id = ?1 AND role = 'user' ORDER BY seq DESC, id DESC LIMIT 1",
            )?;
            let mut rows = stmt.query_map(rusqlite::params![session_id], |r| r.get::<_, String>(0))?;
            rows.next().transpose()?
        };
        let gist: String = last_user
            .unwrap_or_default()
            .trim()
            .chars()
            .take(40)
            .collect();
        self.set_gist(session_id, &gist)
    }

    /// P25 task 5: persist a chained compaction summary as a replayable message
    /// tagged `{"kind":"compaction"}` and index it in FTS with role='compaction'
    /// so older rounds survive into later turns AND other sessions can recall
    /// them (cross-session memory of prior work).
    pub fn add_compaction_summary(&self, session_id: &str, content: &str, ts: &str) -> anyhow::Result<i64> {
        let conn = self.conn();
        // v3.2: compaction/start + compaction/summary + compaction/end events;
        // the projection appends the system compaction message (and indexes it
        // under role=compaction).
        crate::session_log::add_compaction_summary(&conn, session_id, content, ts)
    }

    /// v4.0.0 (P1-1): persist a manual /compact checkpoint as a real fold —
    /// compaction/start + compaction/summary + compaction/end{shadow range}, so
    /// the projected history drops the shadowed messages.
    pub fn add_compaction_replacement(
        &self,
        session_id: &str,
        content: &str,
        ts: &str,
    ) -> anyhow::Result<i64> {
        let conn = self.conn();
        crate::session_log::add_compaction_replacement(&conn, session_id, content, ts)
    }

    /// v4.0.0 (N2): fold only messages whose event_seq is at or below the
    /// snapshot boundary captured before the model summary started.
    pub fn add_compaction_replacement_until(
        &self,
        session_id: &str,
        content: &str,
        ts: &str,
        boundary_seq: Option<i64>,
    ) -> anyhow::Result<i64> {
        let conn = self.conn();
        crate::session_log::add_compaction_replacement_until(
            &conn,
            session_id,
            content,
            ts,
            boundary_seq,
        )
    }

    /// v4.0.0 (N2): projected rows + max event seq from one consistent read
    /// snapshot, taken before the (slow) model summarizer runs.
    pub fn compaction_snapshot(
        &self,
        session_id: &str,
    ) -> anyhow::Result<(Vec<MessageRow>, i64)> {
        let conn = self.conn();
        crate::session_log::compaction_snapshot(&conn, session_id, &crate::now_iso())
    }

    /// P30: clear all non-system messages from a session (for context compression).
    pub fn clear_non_system_messages(&self, session_id: &str) -> anyhow::Result<usize> {
        let conn = self.conn();
        // v3.2: event-sourced surface replacement (compaction/start +
        // compaction/end{clear_non_system}); the log keeps the full history.
        crate::session_log::clear_non_system(&conn, session_id, &crate::now_iso())
    }

    // ---------------------------------------------------------------
    // v3.2: session event log API (append-only log, projection, checkpoints)
    // ---------------------------------------------------------------

    /// Identity of this database handle (used by checkpoint/recovery events).
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// The session's format/lineage header, if it has one.
    pub fn session_header(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<crate::session_log::SessionHeader>> {
        let conn = self.conn();
        crate::session_log::read_header(&conn, id)
    }

    /// The session log format version (current when no header exists yet).
    pub fn session_format_version(&self, id: &str) -> anyhow::Result<u32> {
        let conn = self.conn();
        crate::session_log::session_format_version(&conn, id)
    }

    /// Read the session's append-only event log with optional filters.
    pub fn session_events(
        &self,
        id: &str,
        type_filter: Option<&str>,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> anyhow::Result<Vec<crate::session_log::SessionEvent>> {
        let conn = self.conn();
        crate::session_log::query_events(&conn, id, type_filter, after_seq, limit)
    }

    /// Telemetry folded from the session event log.
    pub fn session_telemetry(&self, id: &str) -> anyhow::Result<crate::session_log::SessionTelemetry> {
        let conn = self.conn();
        crate::session_log::session_telemetry(&conn, id)
    }

    /// Replay: re-derive the projection from the event log and repair the
    /// materialized messages/FTS rows.
    pub fn replay_session(&self, id: &str) -> anyhow::Result<crate::session_log::ReplayReport> {
        let conn = self.conn();
        crate::session_log::replay_session(&conn, id, &crate::now_iso())
    }

    /// Run crash recovery on one session (idempotent).
    pub fn recover_session(&self, id: &str) -> anyhow::Result<Vec<crate::session_log::SessionEvent>> {
        let conn = self.conn();
        crate::session_log::with_tx(&conn, |tx| {
            crate::session_log::recover_session(
                tx,
                id,
                crate::session_log::CloseCause::Interrupted,
                &self.instance_id,
                &crate::now_iso(),
            )
        })
    }

    /// Begin a turn in the event log; returns the turn number.
    pub fn begin_turn(&self, session: &str, ts: &str) -> anyhow::Result<u64> {
        let conn = self.conn();
        crate::session_log::begin_turn(&conn, session, &self.instance_id, ts)
    }

    /// End the open turn, recording its reason and optional token usage.
    pub fn end_turn(
        &self,
        session: &str,
        reason: &str,
        usage: Option<Value>,
        ts: &str,
    ) -> anyhow::Result<bool> {
        let conn = self.conn();
        crate::session_log::end_turn(&conn, session, reason, usage, ts)
    }

    /// Durable write-ahead checkpoint before a model request (fail-closed).
    pub fn checkpoint_before_request(
        &self,
        session: &str,
        step: u64,
        header: Option<Value>,
        ts: &str,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        crate::session_log::checkpoint_before_request(
            &conn,
            session,
            &self.instance_id,
            step,
            header,
            ts,
        )?;
        Ok(())
    }

    /// Durable write-ahead checkpoint before a top-level tool body (fail-closed).
    pub fn checkpoint_before_tool(
        &self,
        session: &str,
        call_id: &str,
        name: &str,
        args: &str,
        ts: &str,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        crate::session_log::checkpoint_before_tool(&conn, session, call_id, name, args, ts)?;
        Ok(())
    }

    /// Record a settled failed/retried model attempt.
    pub fn append_assistant_attempt(
        &self,
        session: &str,
        attempt: u64,
        max: u64,
        ts: &str,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        crate::session_log::append_assistant_attempt(&conn, session, attempt, max, ts)
    }

    /// P25 task 5: cross-session FTS recall (bm25) — searches every session so
    /// compaction summaries from other conversations are retrievable too.
    /// v3.2 present tool: persist one declared deliverable row.
    pub fn add_presented_deliverable(
        &self,
        session_id: &str,
        turn: i64,
        call_id: &str,
        path: &str,
        description: &str,
        bytes: i64,
        created_at: &str,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO presented_deliverables (session_id, turn, call_id, path, description, bytes, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![session_id, turn, call_id, path, description, bytes, created_at],
        )?;
        Ok(())
    }

    /// v3.2 present tool: presented files for one session, oldest first.
    pub fn list_presented_deliverables(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<serde_json::Value>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT path, description, bytes, turn, call_id, created_at FROM presented_deliverables WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([session_id], |r| {
            let path: String = r.get(0)?;
            let description: String = r.get(1)?;
            let bytes: i64 = r.get(2)?;
            let turn: i64 = r.get(3)?;
            let call_id: String = r.get(4)?;
            let created_at: String = r.get(5)?;
            Ok(serde_json::json!({
                "path": path,
                "description": description,
                "bytes": bytes.max(0) as u64,
                "turn": turn.max(0) as u64,
                "call_id": call_id,
                "created_at": created_at,
            }))
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn recall_cross_session(&self, query: &str, k: usize) -> anyhow::Result<Vec<RecallHit>> {
        let conn = self.conn();
        let q = sanitize_fts_query(query);
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let sql = "SELECT content, role, ts FROM message_fts \
             WHERE message_fts MATCH ?1 \
             ORDER BY bm25(message_fts) LIMIT ?2".to_string();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params![q, k.min(100) as i64], |r| {
            Ok(RecallHit {
                snippet: r.get(0)?,
                role: r.get(1)?,
                ts: r.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Save or replace the active plan for a session (marks previous ones done).
    pub fn save_plan(&self, session_id: &str, content: &str, ts: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        // Mark any existing active plans as superseded.
        conn.execute(
            "UPDATE plans SET status='superseded' WHERE session_id = ?1 AND status='active'",
            rusqlite::params![session_id],
        )?;
        conn.execute(
            "INSERT INTO plans (session_id, content, status, created_at) VALUES (?1, ?2, 'active', ?3)",
            rusqlite::params![session_id, content, ts],
        )?;
        Ok(())
    }

    /// Load the active plan for a session (if any).
    pub fn active_plan(&self, session_id: &str) -> anyhow::Result<Option<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT content FROM plans WHERE session_id = ?1 AND status='active' ORDER BY id DESC LIMIT 1",
        )?;
        let mut rows = stmt.query_map(rusqlite::params![session_id], |r| r.get::<_, String>(0))?;
        Ok(rows.next().transpose()?)
    }

    /// Mark the active plan as completed.
    pub fn complete_plan(&self, session_id: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE plans SET status='completed' WHERE session_id = ?1 AND status='active'",
            rusqlite::params![session_id],
        )?;
        Ok(())
    }

    /// Store the one-line current gist (orientation header) for a session.
    pub fn set_gist(&self, session_id: &str, gist: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET gist = ?1 WHERE id = ?2",
            rusqlite::params![gist, session_id],
        )?;
        Ok(())
    }

    /// Load the one-line current gist for a session (empty if none).
    pub fn get_gist(&self, session_id: &str) -> anyhow::Result<String> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT gist FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query_map(rusqlite::params![session_id], |r| r.get::<_, String>(0))?;
        Ok(rows.next().transpose()?.unwrap_or_default())
    }

    /// P26: store the context-calibration pair for a session — the heuristic
    /// estimate of the last request and the provider's real prompt_tokens for
    /// that same request. Persisted in the session `settings` JSON.
    pub fn set_session_calibration(&self, session_id: &str, heuristic: u64, real: u64) -> anyhow::Result<()> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT settings FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query_map(rusqlite::params![session_id], |r| r.get::<_, String>(0))?;
        let cur = rows.next().transpose()?.unwrap_or_else(|| "{}".to_string());
        let mut v: serde_json::Value = serde_json::from_str(&cur).unwrap_or_else(|_| serde_json::json!({}));
        v["ctx_heuristic"] = serde_json::json!(heuristic);
        v["ctx_real"] = serde_json::json!(real);
        conn.execute(
            "UPDATE sessions SET settings = ?1 WHERE id = ?2",
            rusqlite::params![v.to_string(), session_id],
        )?;
        Ok(())
    }

    /// P26: load the stored calibration pair; `(heuristic, real)` both zero when
    /// no provider has reported usage yet.
    pub fn get_session_calibration(&self, session_id: &str) -> (u64, u64) {
        let conn = self.conn();
        let cur: String = match conn.query_row(
            "SELECT settings FROM sessions WHERE id = ?1",
            rusqlite::params![session_id],
            |r| r.get(0),
        ) {
            Ok(c) => c,
            Err(_) => return (0, 0),
        };
        let v: serde_json::Value = serde_json::from_str(&cur).unwrap_or_else(|_| serde_json::json!({}));
        let h = v.get("ctx_heuristic").and_then(|x| x.as_u64()).unwrap_or(0);
        let r = v.get("ctx_real").and_then(|x| x.as_u64()).unwrap_or(0);
        (h, r)
    }

    /// P12 task 2: full-text retrieval from the FTS5 index via bm25() top-k.
    /// Returns snippet + role + ts for the best matches within a session.
    pub fn recall(
        &self,
        session_id: &str,
        query: &str,
        k: usize,
    ) -> anyhow::Result<Vec<RecallHit>> {
        let conn = self.conn();
        let q = sanitize_fts_query(query);
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let sql = "SELECT content, role, ts FROM message_fts \
             WHERE message_fts MATCH ?1 AND session_id = ?2 \
             ORDER BY bm25(message_fts) LIMIT ?3".to_string();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params![q, session_id, k.min(100) as i64], |r| {
            Ok(RecallHit {
                snippet: r.get(0)?,
                role: r.get(1)?,
                ts: r.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// T1-5: dump every FTS5 row for a session (offline-replayable export).
    pub fn fts_rows(&self, session_id: &str) -> anyhow::Result<Vec<RecallHit>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT content, role, ts FROM message_fts WHERE session_id = ?1 ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![session_id], |r| {
            Ok(RecallHit {
                snippet: r.get(0)?,
                role: r.get(1)?,
                ts: r.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// v1.0.113: persist one finished turn's token usage.
    ///
    /// Recorded even when the provider reports no `usage`: the runtime passes
    /// its own estimate for completion tokens, so the ledger never has holes
    /// that look like "zero usage" on local models.
    pub fn record_usage(
        &self,
        ts: &str,
        session: &str,
        profile: &str,
        model: &str,
        wire_api: &str,
        prompt_tokens: u64,
        completion_tokens: u64,
        calls: u64,
        generation_ms: u64,
        duration_ms: u64,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO usage_events (ts, session_id, profile, model, wire_api, prompt_tokens, completion_tokens, calls, generation_ms, duration_ms)              VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                ts,
                session,
                profile,
                model,
                wire_api,
                prompt_tokens as i64,
                completion_tokens as i64,
                calls as i64,
                generation_ms as i64,
                duration_ms as i64
            ],
        )?;
        Ok(())
    }

    /// v1.0.113: aggregated usage for the dashboard.
    ///
    /// `days` bounds the per-day series (the totals stay all-time). One query
    /// per bucket keeps the code readable; the table is tiny (one row/turn).
    pub fn usage_summary(&self, days: u32) -> anyhow::Result<serde_json::Value> {
        let conn = self.conn();
        let days = days.clamp(1, 365) as i64;

        fn totals(conn: &rusqlite::Connection, filter: &str) -> (u64, u64, u64, u64) {
            let sql = format!(
                "SELECT COALESCE(SUM(prompt_tokens),0), COALESCE(SUM(completion_tokens),0), COALESCE(SUM(calls),0), COUNT(*) FROM usage_events {filter}"
            );
            conn.query_row(&sql, [], |r| {
                Ok((
                    r.get::<_, i64>(0).unwrap_or(0) as u64,
                    r.get::<_, i64>(1).unwrap_or(0) as u64,
                    r.get::<_, i64>(2).unwrap_or(0) as u64,
                    r.get::<_, i64>(3).unwrap_or(0) as u64,
                ))
            })
            .unwrap_or((0, 0, 0, 0))
        }

        let bucket = |filter: &str| {
            let (p, c, calls, turns) = totals(&conn, filter);
            serde_json::json!({
                "prompt_tokens": p,
                "completion_tokens": c,
                "total_tokens": p + c,
                "calls": calls,
                "turns": turns,
            })
        };

        let today = bucket("WHERE date(ts,'localtime') = date('now','localtime')");
        let week = bucket("WHERE date(ts,'localtime') >= date('now','localtime','-6 day')");
        let month = bucket("WHERE date(ts,'localtime') >= date('now','localtime','-29 day')");
        let all = bucket("");

        let mut daily = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT date(ts,'localtime') d, SUM(prompt_tokens), SUM(completion_tokens), SUM(calls), COUNT(*)              FROM usage_events WHERE date(ts,'localtime') >= date('now','localtime', ?1)              GROUP BY d ORDER BY d ASC",
        ) {
            let offset = format!("-{} day", days - 1);
            if let Ok(rows) = stmt.query_map([offset], |r| {
                Ok(serde_json::json!({
                    "date": r.get::<_, String>(0)?,
                    "prompt_tokens": r.get::<_, i64>(1).unwrap_or(0),
                    "completion_tokens": r.get::<_, i64>(2).unwrap_or(0),
                    "total_tokens": r.get::<_, i64>(1).unwrap_or(0) + r.get::<_, i64>(2).unwrap_or(0),
                    "calls": r.get::<_, i64>(3).unwrap_or(0),
                    "turns": r.get::<_, i64>(4).unwrap_or(0),
                }))
            }) {
                daily = rows.filter_map(|r| r.ok()).collect();
            }
        }

        let mut models = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT model, wire_api, SUM(prompt_tokens), SUM(completion_tokens), SUM(calls), COUNT(*)              FROM usage_events GROUP BY model, wire_api ORDER BY SUM(prompt_tokens)+SUM(completion_tokens) DESC LIMIT 50",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok(serde_json::json!({
                    "model": r.get::<_, String>(0)?,
                    "wire_api": r.get::<_, String>(1)?,
                    "prompt_tokens": r.get::<_, i64>(2).unwrap_or(0),
                    "completion_tokens": r.get::<_, i64>(3).unwrap_or(0),
                    "total_tokens": r.get::<_, i64>(2).unwrap_or(0) + r.get::<_, i64>(3).unwrap_or(0),
                    "calls": r.get::<_, i64>(4).unwrap_or(0),
                    "turns": r.get::<_, i64>(5).unwrap_or(0),
                }))
            }) {
                models = rows.filter_map(|r| r.ok()).collect();
            }
        }

        Ok(serde_json::json!({
            "ok": true,
            "today": today,
            "week": week,
            "month": month,
            "all": all,
            "models": models,
            "daily": daily,
        }))
    }
}

/// One retrieval-memory hit (P12 task 2).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RecallHit {
    pub snippet: String,
    pub role: String,
    pub ts: String,
}

/// v3.1.2 (G08): full-text search scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchScope {
    All,
    Title,
    Content,
}

impl Default for SearchScope {
    fn default() -> Self {
        Self::All
    }
}

impl SearchScope {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Some(Self::All),
            "title" | "titles" => Some(Self::Title),
            "content" | "message" | "messages" => Some(Self::Content),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Title => "title",
            Self::Content => "content",
        }
    }
}

pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const MAX_SEARCH_LIMIT: usize = 100;
const SNIPPET_CHARS: usize = 180;

/// Input for one unified title + message full-text search.
#[derive(Debug, Clone)]
pub struct SearchOpts {
    pub query: String,
    pub scope: SearchScope,
    /// true also searches archived conversations.
    pub include_archived: bool,
    /// Only archived conversations (wins over include_archived).
    pub only_archived: bool,
    /// Inclusive ISO-8601 lower bound (date or timestamp).
    pub since: Option<String>,
    /// Inclusive ISO-8601 upper bound (date or timestamp).
    pub until: Option<String>,
    /// 0 = DEFAULT_SEARCH_LIMIT; capped at MAX_SEARCH_LIMIT.
    pub limit: usize,
    pub offset: usize,
}

impl Default for SearchOpts {
    fn default() -> Self {
        SearchOpts {
            query: String::new(),
            scope: SearchScope::All,
            include_archived: false,
            only_archived: false,
            since: None,
            until: None,
            limit: DEFAULT_SEARCH_LIMIT,
            offset: 0,
        }
    }
}

/// One highlighted span inside a snippet, in UTF-16 code units so the GUI and
/// the CLI can both slice the string without a char-boundary guess.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct SearchHighlight {
    pub start: usize,
    pub end: usize,
}

/// One message hit: enough to show a snippet and jump to the message.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SearchHit {
    pub message_id: i64,
    pub seq: i64,
    pub role: String,
    pub ts: String,
    pub snippet: String,
    pub highlights: Vec<SearchHighlight>,
    pub score: f64,
}

/// Hits grouped under their conversation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ContentSearchGroup {
    pub session: SessionRow,
    pub hits: Vec<SearchHit>,
    /// Hits of this group in the returned page.
    pub hit_count: usize,
}

/// One unified search answer. The JSON shape is shared by
/// GET /api/sessions/search and close session search --json.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub scope: String,
    /// Every matched conversation (title or content), for legacy callers.
    pub sessions: Vec<SessionRow>,
    pub title_matches: Vec<SessionRow>,
    pub content_groups: Vec<ContentSearchGroup>,
    pub total_sessions: usize,
    pub total_hits: usize,
    pub limit: usize,
    pub offset: usize,
    pub has_more: bool,
    /// ok | rebuilt | degraded
    pub index_status: String,
}

impl SearchResponse {
    /// The envelope the HTTP route returns and the CLI --json prints. Same
    /// fields in the same spelling on both surfaces.
    pub fn to_envelope(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}));
        if let Value::Object(map) = &mut v {
            map.insert("ok".to_string(), Value::Bool(true));
        }
        v
    }
}

/// Validate and normalise one ISO-8601 time bound for lexicographic comparison
/// against the stored timestamps (which are YYYY-MM-DDTHH:MM:SSZ). A bare date
/// becomes the start or end of that day. Returns the first 19 characters
/// (YYYY-MM-DDTHH:MM:SS).
pub fn normalize_search_time(raw: &str, upper: bool) -> Result<Option<String>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let b = t.as_bytes();
    let date_ok = b.len() >= 10
        && b[0..4].iter().all(|x| x.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|x| x.is_ascii_digit())
        && b[7] == b'-'
        && b[8..10].iter().all(|x| x.is_ascii_digit());
    if !date_ok {
        return Err(format!(
            "'{raw}' is not an ISO-8601 date or timestamp (expected YYYY-MM-DD or YYYY-MM-DDTHH:MM:SS)"
        ));
    }
    let month: u32 = t[5..7].parse().unwrap_or(0);
    let day: u32 = t[8..10].parse().unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(format!(
            "'{raw}' has an invalid calendar date (month 01-12, day 01-31)"
        ));
    }
    if b.len() == 10 {
        let tail = if upper { "T23:59:59" } else { "T00:00:00" };
        return Ok(Some(format!("{}{}", &t[..10], tail)));
    }
    if b.len() < 19 {
        return Err(format!(
            "'{raw}' is not a complete timestamp (expected YYYY-MM-DD or YYYY-MM-DDTHH:MM:SS)"
        ));
    }
    if !matches!(b[10], b'T' | b't' | b' ') {
        return Err(format!("'{raw}' must separate date and time with T or a space"));
    }
    let time = &b[11..19];
    let time_ok = time[0..2].iter().all(|x| x.is_ascii_digit())
        && time[2] == b':'
        && time[3..5].iter().all(|x| x.is_ascii_digit())
        && time[5] == b':'
        && time[6..8].iter().all(|x| x.is_ascii_digit());
    if !time_ok {
        return Err(format!("'{raw}' has an invalid time (expected HH:MM:SS)"));
    }
    let hh: u32 = t[11..13].parse().unwrap_or(99);
    let mi: u32 = t[14..16].parse().unwrap_or(99);
    let ss: u32 = t[17..19].parse().unwrap_or(99);
    if hh > 23 || mi > 59 || ss > 60 {
        return Err(format!("'{raw}' has an invalid time of day"));
    }
    Ok(Some(format!("{}{}", &t[..10], &t[10..19])))
}

/// Validate both time bounds and the ordering between them.
pub fn normalize_search_time_range(
    since: Option<&str>,
    until: Option<&str>,
) -> Result<(Option<String>, Option<String>), String> {
    let s = match since {
        Some(v) => normalize_search_time(v, false)?,
        None => None,
    };
    let u = match until {
        Some(v) => normalize_search_time(v, true)?,
        None => None,
    };
    if let (Some(a), Some(b)) = (&s, &u) {
        if a > b {
            return Err(format!("time range start ({a}) is after its end ({b})"));
        }
    }
    Ok((s, u))
}

fn create_message_fts(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS message_fts USING fts5(\
            content, session_id UNINDEXED, role UNINDEXED, ts UNINDEXED, \
            message_id UNINDEXED, tokenize='trigram');",
    )?;
    Ok(())
}

pub(crate) fn insert_message_fts(
    conn: &Connection,
    message_id: i64,
    content: &str,
    session_id: &str,
    role: &str,
    ts: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO message_fts (content, session_id, role, ts, message_id) VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![content, session_id, role, ts, message_id],
    )?;
    Ok(())
}

fn is_compaction_marker(tool_calls: Option<&str>) -> bool {
    tool_calls
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| {
            v.get("kind")
                .and_then(|k| k.as_str())
                .map(|k| k == "compaction")
        })
        .unwrap_or(false)
}

/// Whether a message belongs in the FTS index and under which role.
/// user/assistant prose is indexed as-is; system rows exist for compaction
/// summaries (P25 task 5), which are indexed as role='compaction' just like
/// add_compaction_summary writes them. Turn-outcome/compaction-notice system
/// rows are not prose and are skipped.
pub(crate) fn fts_role_for(role: &str, tool_calls: Option<&str>) -> Option<&'static str> {
    match role {
        "user" => Some("user"),
        "assistant" => Some("assistant"),
        "system" if is_compaction_marker(tool_calls) => Some("compaction"),
        _ => None,
    }
}

/// Rebuild the FTS rows for one session or (session_id = None) the whole table.
/// Propagates every read/write error and runs inside the caller's transaction.
fn rebuild_fts_where(
    conn: &rusqlite::Connection,
    session_id: Option<&str>,
) -> anyhow::Result<()> {
    if let Some(id) = session_id {
        conn.execute(
            "DELETE FROM message_fts WHERE session_id = ?1",
            rusqlite::params![id],
        )?;
    } else {
        conn.execute("DELETE FROM message_fts", [])?;
    }
    let survivors: Vec<(i64, String, String, String, String, Option<String>)> = {
        let mut stmt = conn.prepare(
            "SELECT id, session_id, content, role, created_at, tool_calls FROM messages \
             WHERE (?1 IS NULL OR session_id = ?1) ORDER BY id",
        )?;
        let rows = stmt.query_map(rusqlite::params![session_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, sid, content, role, ts, tool_calls) in survivors {
        let Some(fts_role) = fts_role_for(&role, tool_calls.as_deref()) else {
            continue;
        };
        if content.trim().is_empty() {
            continue;
        }
        insert_message_fts(conn, id, &content, &sid, fts_role, &ts)?;
    }
    Ok(())
}

/// v3.1.2 (audit P2 #23): rebuild one session's FTS rows from its messages.
pub(crate) fn rebuild_session_fts(conn: &rusqlite::Connection, session_id: &str) -> anyhow::Result<()> {
    rebuild_fts_where(conn, Some(session_id))
}

fn table_has_column(conn: &Connection, table: &str, needle: &str) -> anyhow::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|c| c.ok())
        .collect();
    Ok(cols.iter().any(|c| c == needle))
}

/// v3.1.2 (G08): old message_fts tables have no message_id column, so a hit
/// cannot be tied to a message; pre-P12 databases also have an empty index.
/// Both are derived-data problems: migrate / rebuild once at open.
fn migrate_message_fts(conn: &Connection) -> anyhow::Result<()> {
    if !table_has_column(conn, "message_fts", "message_id")? {
        conn.execute_batch("DROP TABLE IF EXISTS message_fts;")?;
        create_message_fts(conn)?;
        rebuild_fts_where(conn, None)?;
        tracing::info!("message_fts migrated: message_id column added and index rebuilt");
        return Ok(());
    }
    let indexable: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE (role IN ('user','assistant') OR \
             (role = 'system' AND instr(COALESCE(tool_calls,''), '\"kind\":\"compaction\"') > 0)) \
             AND trim(content) != ''",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let indexed: i64 = conn
        .query_row("SELECT COUNT(*) FROM message_fts", [], |r| r.get(0))
        .unwrap_or(0);
    if indexable > 0 && indexed == 0 {
        rebuild_fts_where(conn, None)?;
        tracing::info!(rows = indexable, "message_fts backfilled from existing messages");
    }
    Ok(())
}

fn recreate_message_fts(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch("DROP TABLE IF EXISTS message_fts;")?;
    create_message_fts(conn)?;
    rebuild_fts_where(conn, None)?;
    Ok(())
}

fn push_archive_clause(
    clauses: &mut Vec<String>,
    alias: &str,
    only_archived: bool,
    include_archived: bool,
) {
    if only_archived {
        clauses.push(format!("{alias}.archived = 1"));
    } else if !include_archived {
        clauses.push(format!("{alias}.archived = 0"));
    }
}

fn push_time_clauses(
    clauses: &mut Vec<String>,
    args: &mut Vec<rusqlite::types::Value>,
    column: &str,
    since: &Option<String>,
    until: &Option<String>,
) {
    if let Some(s) = since {
        clauses.push(format!("substr({column}, 1, 19) >= ?"));
        args.push(s.clone().into());
    }
    if let Some(u) = until {
        clauses.push(format!("substr({column}, 1, 19) <= ?"));
        args.push(u.clone().into());
    }
}

struct RawHit {
    message_id: i64,
    seq: i64,
    session_id: String,
    role: String,
    ts: String,
    content: String,
    score: f64,
}

struct ContentOutcome {
    hits: Vec<RawHit>,
    total_hits: usize,
    session_ids: Vec<String>,
}

fn read_session_by_id(conn: &Connection, id: &str) -> anyhow::Result<Option<SessionRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, title, created_at, updated_at, category, pinned, archived, kind, folder_id \
         FROM sessions WHERE id = ?1",
    )?;
    let mut rows = stmt.query_map(rusqlite::params![id], read_session_row)?;
    Ok(rows.next().transpose()?)
}

fn lower_chars(s: &str) -> Vec<char> {
    s.chars().map(|c| c.to_ascii_lowercase()).collect()
}

fn find_char_occurrences(hay: &[char], needle: &[char]) -> Vec<(usize, usize)> {
    if needle.is_empty() || hay.len() < needle.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()] == *needle {
            out.push((i, i + needle.len()));
        }
        i += 1;
    }
    out
}

fn merge_ranges(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if s >= e {
            continue;
        }
        if let Some(last) = out.last_mut() {
            if s <= last.1 {
                if e > last.1 {
                    last.1 = e;
                }
                continue;
            }
        }
        out.push((s, e));
    }
    out
}

/// Cut a short excerpt around the first match and return highlight spans in
/// UTF-16 code units (what JavaScript strings use), relative to the excerpt.
fn build_snippet(content: &str, terms: &[String], max_chars: usize) -> (String, Vec<SearchHighlight>) {
    let chars: Vec<char> = content.chars().collect();
    if chars.is_empty() {
        return (String::new(), Vec::new());
    }
    let lower = lower_chars(content);
    let lowered_terms: Vec<Vec<char>> = terms
        .iter()
        .filter(|t| !t.is_empty())
        .map(|t| lower_chars(t))
        .collect();
    let mut occ: Vec<(usize, usize)> = Vec::new();
    for term in &lowered_terms {
        occ.extend(find_char_occurrences(&lower, term));
    }
    occ.sort_unstable();
    let max_chars = max_chars.max(40);
    let first = occ.first().map(|(s, _)| *s).unwrap_or(0);
    let mut start = first.saturating_sub(40);
    if chars.len() >= max_chars {
        start = start.min(chars.len() - max_chars);
    }
    let end = (start + max_chars).min(chars.len());
    let leading = start > 0;
    let trailing = end < chars.len();
    let mut snippet_chars: Vec<char> = Vec::new();
    if leading {
        snippet_chars.push('…');
    }
    let base = snippet_chars.len();
    for c in &chars[start..end] {
        snippet_chars.push(if c.is_control() || *c == '\n' || *c == '\r' || *c == '\t' {
            ' '
        } else {
            *c
        });
    }
    if trailing {
        snippet_chars.push('…');
    }
    let mut hl_chars: Vec<(usize, usize)> = Vec::new();
    for (s, e) in occ {
        if e <= start || s >= end {
            continue;
        }
        let ns = s.max(start) - start + base;
        let ne = e.min(end) - start + base;
        if ne > ns {
            hl_chars.push((ns, ne));
        }
    }
    let hl_chars = merge_ranges(hl_chars);
    let mut utf16_prefix: Vec<usize> = Vec::with_capacity(snippet_chars.len() + 1);
    utf16_prefix.push(0);
    for c in &snippet_chars {
        let last = *utf16_prefix.last().unwrap();
        utf16_prefix.push(last + c.len_utf16());
    }
    let highlights = hl_chars
        .into_iter()
        .map(|(s, e)| SearchHighlight {
            start: utf16_prefix[s],
            end: utf16_prefix[e],
        })
        .collect();
    (snippet_chars.into_iter().collect(), highlights)
}

fn fts_match_expression(terms: &[String]) -> String {
    terms
        .iter()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn query_content_fts(
    conn: &Connection,
    terms: &[String],
    include_archived: bool,
    only_archived: bool,
    since: &Option<String>,
    until: &Option<String>,
    limit: usize,
    offset: usize,
) -> rusqlite::Result<ContentOutcome> {
    let base = "FROM message_fts \
        JOIN messages m ON m.id = CAST(message_fts.message_id AS INTEGER) \
            AND m.session_id = message_fts.session_id \
        JOIN sessions s ON s.id = m.session_id";
    let mut clauses = vec!["message_fts MATCH ?".to_string()];
    let mut args: Vec<rusqlite::types::Value> = vec![fts_match_expression(terms).into()];
    push_archive_clause(&mut clauses, "s", only_archived, include_archived);
    push_time_clauses(&mut clauses, &mut args, "m.created_at", since, until);
    let where_sql = format!(" WHERE {}", clauses.join(" AND "));
    let total_hits: i64 = conn.query_row(
        &format!("SELECT COUNT(*) {base}{where_sql}"),
        rusqlite::params_from_iter(args.iter()),
        |r| r.get(0),
    )?;
    let session_ids: Vec<String> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT m.session_id {base}{where_sql} ORDER BY m.session_id"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
            r.get::<_, String>(0)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut row_args = args;
    row_args.push((limit as i64).into());
    row_args.push((offset as i64).into());
    let sql = format!(
        "SELECT m.id, m.seq, m.session_id, m.role, m.created_at, m.content, bm25(message_fts) AS rank \
         {base}{where_sql} ORDER BY rank ASC, m.id DESC LIMIT ? OFFSET ?"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(row_args.iter()), |r| {
        let rank: f64 = r.get::<_, f64>(6).unwrap_or(0.0);
        Ok(RawHit {
            message_id: r.get(0)?,
            seq: r.get(1)?,
            session_id: r.get(2)?,
            role: r.get(3)?,
            ts: r.get(4)?,
            content: r.get(5)?,
            score: -rank,
        })
    })?;
    let mut hits = Vec::new();
    for row in rows {
        hits.push(row?);
    }
    Ok(ContentOutcome {
        hits,
        total_hits: total_hits.max(0) as usize,
        session_ids,
    })
}

fn query_content_like(
    conn: &Connection,
    terms: &[String],
    include_archived: bool,
    only_archived: bool,
    since: &Option<String>,
    until: &Option<String>,
    limit: usize,
    offset: usize,
) -> rusqlite::Result<ContentOutcome> {
    let base = "FROM messages m JOIN sessions s ON s.id = m.session_id";
    let mut clauses = vec![
        "(m.role IN ('user','assistant') OR (m.role = 'system' AND instr(COALESCE(m.tool_calls,''), '\"kind\":\"compaction\"') > 0))".to_string(),
        "trim(m.content) != ''".to_string(),
    ];
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    for t in terms {
        clauses.push("m.content LIKE ? ESCAPE '\\'".to_string());
        args.push(like_contains(t).into());
    }
    push_archive_clause(&mut clauses, "s", only_archived, include_archived);
    push_time_clauses(&mut clauses, &mut args, "m.created_at", since, until);
    let where_sql = format!(" WHERE {}", clauses.join(" AND "));
    let total_hits: i64 = conn.query_row(
        &format!("SELECT COUNT(*) {base}{where_sql}"),
        rusqlite::params_from_iter(args.iter()),
        |r| r.get(0),
    )?;
    let session_ids: Vec<String> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT m.session_id {base}{where_sql} ORDER BY m.session_id"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
            r.get::<_, String>(0)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut row_args = args;
    row_args.push((limit as i64).into());
    row_args.push((offset as i64).into());
    let sql = format!(
        "SELECT m.id, m.seq, m.session_id, m.role, m.created_at, m.content, 0.0 \
         {base}{where_sql} ORDER BY s.updated_at DESC, m.id DESC LIMIT ? OFFSET ?"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(row_args.iter()), |r| {
        Ok(RawHit {
            message_id: r.get(0)?,
            seq: r.get(1)?,
            session_id: r.get(2)?,
            role: r.get(3)?,
            ts: r.get(4)?,
            content: r.get(5)?,
            score: 0.0,
        })
    })?;
    let mut hits = Vec::new();
    for row in rows {
        hits.push(row?);
    }
    Ok(ContentOutcome {
        hits,
        total_hits: total_hits.max(0) as usize,
        session_ids,
    })
}

impl Db {
    /// v3.1.2 (G08): unified search over conversation titles and message
    /// content. Uses the FTS5 trigram index for normal queries, falls back to
    /// LIKE for sub-3-character queries (trigram cannot match them) or when the
    /// index is unavailable, and rebuilds a missing index on demand.
    /// The empty query keeps the old contract: list conversations.
    pub fn search_all(&self, opts: &SearchOpts) -> anyhow::Result<SearchResponse> {
        let q = opts.query.trim().to_string();
        let scope = opts.scope;
        let limit = if opts.limit == 0 {
            DEFAULT_SEARCH_LIMIT
        } else {
            opts.limit.min(MAX_SEARCH_LIMIT)
        };
        let offset = opts.offset;
        let (since, until) =
            normalize_search_time_range(opts.since.as_deref(), opts.until.as_deref())
                .map_err(|e| anyhow::anyhow!(e))?;

        if q.is_empty() {
            let rows = if opts.only_archived {
                self.list_archived_sessions()?
            } else {
                self.list_sessions_filtered(opts.include_archived)?
            };
            let total_sessions = rows.len();
            return Ok(SearchResponse {
                query: String::new(),
                scope: scope.as_str().to_string(),
                sessions: rows,
                title_matches: Vec::new(),
                content_groups: Vec::new(),
                total_sessions,
                total_hits: 0,
                limit,
                offset,
                has_more: false,
                index_status: "ok".to_string(),
            });
        }

        let conn = self.conn();
        let terms: Vec<String> = q.split_whitespace().map(|t| t.to_string()).collect();

        // ---- title matches (literal substring, LIKE wildcards escaped) ----
        let mut title_matches: Vec<SessionRow> = Vec::new();
        if scope != SearchScope::Content {
            let mut clauses = vec!["title LIKE ? ESCAPE '\\'".to_string()];
            let mut args: Vec<rusqlite::types::Value> = vec![like_contains(&q).into()];
            push_archive_clause(&mut clauses, "sessions", opts.only_archived, opts.include_archived);
            push_time_clauses(&mut clauses, &mut args, "sessions.updated_at", &since, &until);
            let sql = format!(
                "SELECT id, title, created_at, updated_at, category, pinned, archived, kind, folder_id \
                 FROM sessions WHERE {} ORDER BY pinned DESC, updated_at DESC LIMIT 100",
                clauses.join(" AND ")
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), read_session_row)?;
            for row in rows {
                title_matches.push(row?);
            }
        }

        // ---- message content ----
        let mut content_groups: Vec<ContentSearchGroup> = Vec::new();
        let mut total_hits = 0usize;
        let mut content_session_ids: Vec<String> = Vec::new();
        let mut index_status = "ok".to_string();
        let mut page_hit_count = 0usize;

        if scope != SearchScope::Title {
            let use_fts = terms.iter().all(|t| t.chars().count() >= 3);
            let outcome: ContentOutcome = if use_fts {
                let first = query_content_fts(
                    &conn,
                    &terms,
                    opts.include_archived,
                    opts.only_archived,
                    &since,
                    &until,
                    limit,
                    offset,
                );
                match first {
                    Ok(o) => o,
                    Err(err) => {
                        tracing::warn!(error = %err, "full-text search failed");
                        let mut retried = None;
                        let table_exists: bool = conn
                            .query_row(
                                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='message_fts'",
                                [],
                                |row| row.get::<_, i64>(0),
                            )
                            .map(|n| n > 0)
                            .unwrap_or(false);
                        if !table_exists {
                            tracing::warn!("message_fts table is missing; rebuilding it from saved messages");
                        }
                        if !table_exists && recreate_message_fts(&conn).is_ok() {
                            match query_content_fts(
                                &conn,
                                &terms,
                                opts.include_archived,
                                opts.only_archived,
                                &since,
                                &until,
                                limit,
                                offset,
                            ) {
                                Ok(o) => {
                                    index_status = "rebuilt".to_string();
                                    retried = Some(o);
                                }
                                Err(e2) => {
                                    tracing::warn!(error = %e2, "full-text search still failing after rebuild; using LIKE");
                                }
                            }
                        }
                        match retried {
                            Some(o) => o,
                            None => {
                                index_status = "degraded".to_string();
                                query_content_like(
                                    &conn,
                                    &terms,
                                    opts.include_archived,
                                    opts.only_archived,
                                    &since,
                                    &until,
                                    limit,
                                    offset,
                                )?
                            }
                        }
                    }
                }
            } else {
                query_content_like(
                    &conn,
                    &terms,
                    opts.include_archived,
                    opts.only_archived,
                    &since,
                    &until,
                    limit,
                    offset,
                )?
            };

            total_hits = outcome.total_hits;
            content_session_ids = outcome.session_ids;
            page_hit_count = outcome.hits.len();
            let mut group_index: HashMap<String, usize> = HashMap::new();
            for raw in outcome.hits {
                let idx = match group_index.get(&raw.session_id) {
                    Some(&i) => i,
                    None => {
                        let Some(session) = read_session_by_id(&conn, &raw.session_id)? else {
                            continue;
                        };
                        let i = content_groups.len();
                        content_groups.push(ContentSearchGroup {
                            session,
                            hits: Vec::new(),
                            hit_count: 0,
                        });
                        group_index.insert(raw.session_id.clone(), i);
                        i
                    }
                };
                let role = if raw.role == "system" {
                    "compaction".to_string()
                } else {
                    raw.role
                };
                let (snippet, highlights) = build_snippet(&raw.content, &terms, SNIPPET_CHARS);
                content_groups[idx].hits.push(SearchHit {
                    message_id: raw.message_id,
                    seq: raw.seq,
                    role,
                    ts: raw.ts,
                    snippet,
                    highlights,
                    score: raw.score,
                });
                content_groups[idx].hit_count += 1;
            }
        }

        // ---- legacy union list + accurate session total ----
        let mut session_id_set: HashSet<String> = HashSet::new();
        let mut sessions: Vec<SessionRow> = Vec::new();
        for r in &title_matches {
            if session_id_set.insert(r.id.clone()) {
                sessions.push(r.clone());
            }
        }
        for g in &content_groups {
            if session_id_set.insert(g.session.id.clone()) && sessions.len() < 100 {
                sessions.push(g.session.clone());
            }
        }
        for sid in &content_session_ids {
            session_id_set.insert(sid.clone());
        }
        let total_sessions = session_id_set.len();
        let total_hits_final = total_hits;
        let has_more = scope != SearchScope::Title && offset.saturating_add(page_hit_count) < total_hits_final;

        Ok(SearchResponse {
            query: q,
            scope: scope.as_str().to_string(),
            sessions,
            title_matches,
            content_groups,
            total_sessions,
            total_hits: total_hits_final,
            limit,
            offset,
            has_more,
            index_status,
        })
    }
}

/// Sanitize an arbitrary recall query into a safe FTS5 match expression.
/// Quotes are doubled and the whole query is split into space-separated quoted
/// phrases joined by OR so any term may match (trigram tokenizer handles CJK).
fn sanitize_fts_query(query: &str) -> String {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| {
            let cleaned: String = t
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-' || c.is_alphabetic())
                .collect();
            cleaned
        })
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    terms.join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(dead_code)]
    fn test_db(tag: &str) -> Db {
        let dir = std::env::temp_dir().join(format!("close_db_test_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();
        // Keep a marker so cleanup can remove the dir on drop is not automatic;
        // we clean up manually at the end of each test.
        std::mem::forget(dir); // avoid auto-cleanup complexities; tests remove manually
        db
    }

    #[test]
    fn create_list_rename_delete_session() {
        let dir = std::env::temp_dir().join(format!("close_db_sess_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();

        db.create_session("s1", "New chat", "2026-01-01T00:00:00Z").unwrap();
        db.create_session("s2", "Conversation B", "2026-01-02T00:00:00Z").unwrap();
        let sessions = db.list_sessions().unwrap();
        assert_eq!(sessions.len(), 2);
        // s2 has later updated_at → first in desc order.
        assert_eq!(sessions[0].id, "s2");

        db.rename_session("s1", "Renamed title", "2026-01-03T00:00:00Z").unwrap();
        let sessions = db.list_sessions().unwrap();
        assert_eq!(sessions[0].id, "s1", "renamed session touched → most recent");
        assert_eq!(sessions[0].title, "Renamed title");

        db.delete_session("s1").unwrap();
        assert_eq!(db.list_sessions().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_calibration_roundtrip() {
        let dir = std::env::temp_dir().join(format!("close_db_cal_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();
        let id = "cal_sess";
        db.create_session(id, "cal", "t0").unwrap();
        assert_eq!(db.get_session_calibration(id), (0, 0), "no calibration yet");
        db.set_session_calibration(id, 12_345, 22_000).unwrap();
        assert_eq!(db.get_session_calibration(id), (12_345, 22_000));
        db.set_session_calibration(id, 100, 250).unwrap();
        assert_eq!(db.get_session_calibration(id), (100, 250), "overwrite wins");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compaction_summary_is_replayable_and_cross_session_recallable() {
        let dir = std::env::temp_dir().join(format!("close_db_comp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();

        db.create_session("a", "Session A", "t0").unwrap();
        db.create_session("b", "Session B", "t0").unwrap();
        // Summary written BEFORE later rounds, so a tail truncation keeps it.
        db.add_compaction_summary("a", "# Historical conversation compaction summary (chained)\n- refactor the config parser\n## UPDATE_INSTRUCTIONS\n...", "t1").unwrap();
        db.add_message("a", "user", "keep improving", None, "t2").unwrap();
        db.add_message("a", "assistant", "fixed the edge cases", None, "t3").unwrap();

        // Replayable: appears in list_messages as a system row.
        let rows = db.list_messages("a").unwrap();
        assert!(rows.iter().any(|r| r.role == "system" && r.content.contains("chained")), "summary is replayable");

        // Truncate the TAIL (later rounds) → summary survives AND the FTS
        // rebuild keeps it indexable (role='compaction').
        let u2 = db.add_message("a", "user", "truncated question", None, "t4").unwrap();
        let removed = db.truncate_messages_from("a", u2).unwrap();
        assert_eq!(removed, 1);
        assert!(db.list_messages("a").unwrap().iter().any(|r| r.role == "system"), "summary survives truncation");

        // Same-session recall finds the compaction summary.
        let hits = db.recall("a", "compaction summary", 5).unwrap();
        assert!(hits.iter().any(|h| h.role == "compaction"), "compaction indexed in FTS: {hits:?}");

        // Cross-session recall from session B finds session A's summary.
        let cross = db.recall_cross_session("compaction summary", 5).unwrap();
        assert!(cross.iter().any(|h| h.role == "compaction" && h.snippet.contains("chained")), "cross-session hit: {cross:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_session_cascades_messages_plans_fts() {
        let dir = std::env::temp_dir().join(format!("close_db_del_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();

        db.create_session("s", "S", "t0").unwrap();
        db.add_message("s", "user", "hello world", None, "t1").unwrap();
        db.add_message("s", "assistant", "hi", None, "t2").unwrap();
        db.save_plan("s", "Step 1", "t3").unwrap();

        db.delete_session("s").unwrap();
        assert_eq!(db.list_sessions().unwrap().len(), 0, "session gone");
        assert_eq!(db.list_messages("s").unwrap().len(), 0, "messages cascaded");
        assert_eq!(db.active_plan("s").unwrap(), None, "plans cascaded");
        assert!(db.recall("s", "hello", 5).unwrap().is_empty(), "fts cascaded");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v103_truncate_refreshes_gist_to_last_surviving_user() {
        let dir = std::env::temp_dir().join(format!("close_db_gist_v103_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();
        db.create_session("s", "S", "t0").unwrap();
        let u1 = db.add_message("s", "user", "first question", None, "t1").unwrap();
        db.add_message("s", "assistant", "a1", None, "t2").unwrap();
        let u2 = db.add_message("s", "user", "the retracted question", None, "t3").unwrap();
        db.set_gist("s", "the retracted question").unwrap();

        db.truncate_messages_from("s", u2).unwrap();
        db.refresh_gist_after_truncate("s").unwrap();
        assert_eq!(db.get_gist("s").unwrap(), "first question",
            "gist must not keep leaking the retracted question to the model");

        // Truncating everything clears the gist instead of leaving a stale one.
        db.truncate_messages_from("s", u1).unwrap();
        db.refresh_gist_after_truncate("s").unwrap();
        assert_eq!(db.get_gist("s").unwrap(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncate_messages_from_drops_tail_and_preserves_order() {
        let dir = std::env::temp_dir().join(format!("close_db_trunc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();
        db.create_session("s", "S", "t0").unwrap();

        let u1 = db.add_message("s", "user", "q1", None, "t1").unwrap();
        db.add_message("s", "assistant", "a1", None, "t2").unwrap();
        let u2 = db.add_message("s", "user", "q2", None, "t3").unwrap();
        db.add_message("s", "assistant", "a2", None, "t4").unwrap();

        // Truncate from u2 (the second user message) — q2+a2 dropped, q1+a1 kept.
        let removed = db.truncate_messages_from("s", u2).unwrap();
        assert_eq!(removed, 2, "q2+a2 removed");
        let msgs = db.list_messages("s").unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].content, "q1");
        assert_eq!(msgs[1].content, "a1");
        assert!(msgs[0].id == u1, "u1 preserved");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_and_list_messages_roundtrip() {
        let dir = std::env::temp_dir().join(format!("close_db_msg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();

        db.create_session("s", "t", "t0").unwrap();
        db.add_message("s", "user", "hello", None, "t1").unwrap();
        let tc = serde_json::json!([{"name": "read_file", "args": {}}]);
        db.add_message("s", "assistant", "hi", Some(&tc), "t2").unwrap();

        let msgs = db.list_messages("s").unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[1].role, "assistant");
        assert!(msgs[1].tool_calls.is_some(), "tool_calls should round-trip");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v102_message_reasoning_roundtrips() {
        let dir = std::env::temp_dir().join(format!("close_db_reason_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();
        db.create_session("s", "t", "t0").unwrap();
        let id = db.add_message("s", "assistant", "answer", None, "t1").unwrap();
        assert!(db.list_messages("s").unwrap()[0].reasoning.is_none());
        db.set_message_reasoning(id, "my chain of thought").unwrap();
        let msgs = db.list_messages("s").unwrap();
        assert_eq!(msgs[0].reasoning.as_deref(), Some("my chain of thought"));
        // Empty / blank reasoning is a no-op, and id<=0 is ignored.
        db.set_message_reasoning(id, "   ").unwrap();
        db.set_message_reasoning(0, "x").unwrap();
        assert_eq!(db.list_messages("s").unwrap()[0].reasoning.as_deref(), Some("my chain of thought"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn messages_are_scoped_to_session() {
        let dir = std::env::temp_dir().join(format!("close_db_scope_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();

        db.create_session("a", "A", "t0").unwrap();
        db.create_session("b", "B", "t0").unwrap();
        db.add_message("a", "user", "in A", None, "t1").unwrap();
        db.add_message("b", "user", "in B", None, "t1").unwrap();

        let a = db.list_messages("a").unwrap();
        let b = db.list_messages("b").unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        assert!(a[0].content.contains("A"));
        assert!(b[0].content.contains("B"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_save_load_complete_cycle() {
        let dir = std::env::temp_dir().join(format!("close_db_plan_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();

        db.create_session("s", "t", "t0").unwrap();
        // No plan yet.
        assert_eq!(db.active_plan("s").unwrap(), None);

        db.save_plan("s", "Step 1: scan\nStep 2: sort", "t1").unwrap();
        let plan = db.active_plan("s").unwrap().unwrap();
        assert!(plan.contains("Step 1"));

        // Saving a new plan supersedes the old one.
        db.save_plan("s", "New plan", "t2").unwrap();
        assert_eq!(db.active_plan("s").unwrap().unwrap(), "New plan");

        // Complete marks it done.
        db.complete_plan("s").unwrap();
        assert_eq!(db.active_plan("s").unwrap(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plans_are_scoped_to_session() {
        let dir = std::env::temp_dir().join(format!("close_db_plan_scope_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();

        db.create_session("a", "A", "t0").unwrap();
        db.create_session("b", "B", "t0").unwrap();
        db.save_plan("a", "plan A", "t1").unwrap();
        db.save_plan("b", "plan B", "t1").unwrap();

        assert_eq!(db.active_plan("a").unwrap().unwrap(), "plan A");
        assert_eq!(db.active_plan("b").unwrap().unwrap(), "plan B");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn messages_are_ordered_by_seq() {
        let dir = std::env::temp_dir().join(format!("close_db_seq_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();

        db.create_session("s", "S", "t0").unwrap();
        // Simulate the text→tool→text order.
        db.add_message("s", "user", "organize files", None, "t1").unwrap();
        db.add_message("s", "tool", "python_exec ok", Some(&serde_json::json!({"name":"python_exec","status":"ok"})), "t2").unwrap();
        db.add_message("s", "assistant", "done", None, "t3").unwrap();

        let rows = db.list_messages("s").unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[1].role, "tool");
        assert_eq!(rows[2].role, "assistant");
        // seq must be monotonic and match insertion order.
        assert!(rows[0].seq < rows[1].seq && rows[1].seq < rows[2].seq);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_sessions_are_a_kind_and_are_reused() {
        let path = std::env::temp_dir().join(format!(
            "close-kind-{}-{}.db",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let db = Db::open_at(&path).unwrap();
        db.create_session_kind("c1", "Close", "2026-01-01T00:00:00Z", "close").unwrap();
        db.create_session("s1", "chat", "2026-01-02T00:00:00Z").unwrap();
        assert_eq!(db.session_kind("c1").unwrap(), "close");
        assert_eq!(db.session_kind("s1").unwrap(), "chat");
        assert_eq!(db.session_kind("missing").unwrap(), "chat");
        assert_eq!(db.latest_close_session().unwrap().as_deref(), Some("c1"));
    }

    #[test]
    fn migration_backfills_seq_for_old_rows() {
        // Create a legacy DB without the seq column, then reopen and verify the
        // migration backfills seq = id.
        let dir = std::env::temp_dir().join(format!("close_db_mig_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.db");

        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT 'New chat', created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
                 CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT NOT NULL, tool_calls TEXT, created_at TEXT NOT NULL);
                 CREATE TABLE plans (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, content TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', created_at TEXT NOT NULL);
                 INSERT INTO sessions (id,title,created_at,updated_at) VALUES ('s','S','t0','t0');
                 INSERT INTO messages (session_id,role,content,created_at) VALUES ('s','user','hi','t1');",
            ).unwrap();
        }

        let db = Db::open_at(&path).unwrap();
        let rows = db.list_messages("s").unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].seq > 0, "migration must backfill seq");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fts_recall_hits_old_rounds_and_full_text_preserved() {
        let dir = std::env::temp_dir().join(format!("close_db_fts_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();
        db.create_session("s", "S", "t0").unwrap();

        // Round 1 carries a distinctive keyword; later rounds are unrelated.
        db.add_message("s", "user", "remember this passphrase quantumzebra42", None, "t1").unwrap();
        db.add_message("s", "assistant", "ok, noted", None, "t2").unwrap();
        for i in 2..=15 {
            db.add_message("s", "user", &format!("round {} ordinary question", i), None, &format!("t{}", i * 2 - 1)).unwrap();
            db.add_message("s", "assistant", &format!("round {} ordinary answer", i), None, &format!("t{}", i * 2)).unwrap();
        }

        // Full text must still be present (no rewrite/deletion).
        let all = db.list_messages("s").unwrap();
        assert!(all.iter().any(|m| m.content.contains("quantumzebra42")), "old full text must be preserved");

        // recall must hit the old keyword.
        let hits = db.recall("s", "quantumzebra42", 5).unwrap();
        assert!(!hits.is_empty(), "recall should hit the archived keyword");
        assert!(hits[0].snippet.contains("quantumzebra42"));

        // recall must be session-scoped.
        let other = db.recall("other-session", "quantumzebra42", 5).unwrap();
        assert!(other.is_empty(), "recall must be scoped to session");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fts_recall_skips_tool_and_empty_content() {
        let dir = std::env::temp_dir().join(format!("close_db_fts_skip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();
        db.create_session("s", "S", "t0").unwrap();

        // Tool event + empty assistant should NOT enter the FTS index.
        db.add_message("s", "tool", "python_exec ok", Some(&serde_json::json!({"name":"python_exec"})), "t1").unwrap();
        db.add_message("s", "assistant", "", None, "t2").unwrap();
        db.add_message("s", "user", "unique recall phrase kangaroo7", None, "t3").unwrap();

        let tool_hits = db.recall("s", "python_exec", 5).unwrap();
        assert!(tool_hits.is_empty(), "tool events must not be indexed");
        let user_hits = db.recall("s", "kangaroo7", 5).unwrap();
        assert!(!user_hits.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gist_roundtrips() {
        let dir = std::env::temp_dir().join(format!("close_db_gist_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();
        db.create_session("s", "S", "t0").unwrap();

        assert_eq!(db.get_gist("s").unwrap(), "");
        db.set_gist("s", "organize downloads folder").unwrap();
        assert_eq!(db.get_gist("s").unwrap(), "organize downloads folder");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;

    /// v1.0.96: pinning must (a) sort the row first regardless of age, and
    /// (b) survive a reopen — i.e. the column really is persisted, not just
    /// kept in memory.
    #[test]
    fn pin_sorts_first_and_survives_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        {
            let db = Db::open_at(&path).unwrap();
            db.create_session("old", "Oldest", "2026-01-01T00:00:00Z").unwrap();
            db.create_session("new", "Newest", "2026-03-01T00:00:00Z").unwrap();
            // Default order: newest first.
            let rows = db.list_sessions().unwrap();
            assert_eq!(rows[0].id, "new");
            assert!(!rows[0].pinned);
            db.set_session_pinned("old", true).unwrap();
            let rows = db.list_sessions().unwrap();
            assert_eq!(rows[0].id, "old", "pinned row must lead the list");
            assert!(rows[0].pinned);
        }
        // Reopen: the pin is still there.
        let db = Db::open_at(&path).unwrap();
        let rows = db.list_sessions().unwrap();
        assert_eq!(rows[0].id, "old");
        assert!(rows[0].pinned, "pin must be persisted");
        db.set_session_pinned("old", false).unwrap();
        assert_eq!(db.list_sessions().unwrap()[0].id, "new");
    }
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    /// v1.0.113: the ledger must aggregate per bucket, per model and survive a
    /// reopen. Timestamps are real ISO strings because the SQL buckets by
    /// `date(ts,'localtime')`.
    #[test]
    fn usage_ledger_aggregates_by_day_and_model_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.db");
        let now = chrono::Utc::now().to_rfc3339();
        let yesterday = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
        {
            let db = Db::open_at(&path).unwrap();
            db.record_usage(&now, "s1", "p1", "claude-sonnet-4", "anthropic", 100, 20, 2, 1000, 2000)
                .unwrap();
            db.record_usage(&now, "s1", "p1", "claude-sonnet-4", "anthropic", 50, 10, 1, 500, 900)
                .unwrap();
            db.record_usage(&yesterday, "s2", "p2", "deepseek-chat", "openai", 300, 30, 3, 3000, 4000)
                .unwrap();
            let v = db.usage_summary(30).unwrap();
            assert_eq!(v["today"]["prompt_tokens"], 150);
            assert_eq!(v["today"]["completion_tokens"], 30);
            assert_eq!(v["today"]["total_tokens"], 180);
            assert_eq!(v["all"]["total_tokens"], 510);
            assert_eq!(v["models"].as_array().unwrap().len(), 2);
            assert_eq!(v["daily"].as_array().unwrap().len(), 2);
        }
        // Reopen: the ledger is on disk, not in memory.
        let db = Db::open_at(&path).unwrap();
        let v = db.usage_summary(30).unwrap();
        assert_eq!(v["all"]["total_tokens"], 510);
        assert_eq!(v["all"]["turns"], 3);
    }

    /// The dashboard is polled; an empty ledger must return zeros, not an error.
    #[test]
    fn usage_summary_on_empty_ledger_is_zero_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_at(&dir.path().join("empty.db")).unwrap();
        let v = db.usage_summary(30).unwrap();
        assert_eq!(v["today"]["total_tokens"], 0);
        assert_eq!(v["all"]["turns"], 0);
        assert!(v["models"].as_array().unwrap().is_empty());
    }
}

#[cfg(test)]
mod v130_archive_tests {
    use super::*;

    fn tmp_db(tag: &str) -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "close_db_arch_{tag}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.db");
        let db = Db::open_at(&path).unwrap();
        (db, dir)
    }

    #[test]
    fn archive_hides_a_conversation_without_deleting_it() {
        let (db, dir) = tmp_db("hide");
        db.create_session("s1", "Keep me", "2026-01-01T00:00:00Z").unwrap();
        db.create_session("s2", "Also me", "2026-01-02T00:00:00Z").unwrap();
        db.set_session_archived("s1", true).unwrap();

        let live = db.list_sessions().unwrap();
        assert_eq!(live.len(), 1, "archived conversations leave the sidebar");
        assert_eq!(live[0].id, "s2");

        let archived = db.list_archived_sessions().unwrap();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].id, "s1");
        assert!(archived[0].archived);
        // The messages are still there — this is not a delete.
        assert!(db.session_title("s1").unwrap() == "Keep me");

        db.set_session_archived("s1", false).unwrap();
        assert_eq!(db.list_sessions().unwrap().len(), 2, "unarchive restores it");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn title_search_matches_substrings_and_escapes_wildcards() {
        let (db, dir) = tmp_db("search");
        db.create_session("a", "Deploy the AWS stack", "2026-01-01T00:00:00Z").unwrap();
        db.create_session("b", "100% coverage plan", "2026-01-02T00:00:00Z").unwrap();
        db.create_session("c", "unrelated", "2026-01-03T00:00:00Z").unwrap();

        let hit = db.search_sessions("aws", false).unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].id, "a");

        // A literal '%' must not become a wildcard: this is the bug a raw LIKE
        // would have (it would match every row).
        let pct = db.search_sessions("100%", false).unwrap();
        assert_eq!(pct.len(), 1, "percent must be literal");
        assert_eq!(pct[0].id, "b");
        assert_eq!(db.search_sessions("%", false).unwrap().len(), 1, "a bare % must not match everything");

        // An empty query lists instead of matching nothing.
        assert_eq!(db.search_sessions("  ", false).unwrap().len(), 3);

        // Archived rows are excluded unless asked for.
        db.set_session_archived("a", true).unwrap();
        assert_eq!(db.search_sessions("aws", false).unwrap().len(), 0);
        assert_eq!(db.search_sessions("aws", true).unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }
}


#[cfg(test)]
mod v130_fork_tests {
    use super::*;

    fn tmp_db(tag: &str) -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "close_db_fork_{tag}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open_at(&dir.join("test.db")).unwrap();
        (db, dir)
    }

    #[test]
    fn fork_copies_a_prefix_and_leaves_the_source_alone() {
        let (db, dir) = tmp_db("prefix");
        db.create_session("src", "Build the thing", "2026-01-01T00:00:00Z").unwrap();
        for (i, text) in ["one", "two", "three"].iter().enumerate() {
            db.add_message("src", "user", text, None, &format!("2026-01-0{}T00:00:00Z", i + 1))
                .unwrap();
        }
        let all = db.list_messages("src").unwrap();
        assert_eq!(all.len(), 3);
        let at = all[1].id;

        let n = db
            .fork_session("src", Some(at), "fork1", "2026-01-09T00:00:00Z")
            .unwrap();
        assert_eq!(n, 2, "the prefix up to the boundary is copied");
        let forked = db.list_messages("fork1").unwrap();
        assert_eq!(forked.len(), 2);
        assert_eq!(forked[0].content, "one");
        assert_eq!(forked[1].content, "two");
        assert_eq!(db.session_title("fork1").unwrap(), "Build the thing (fork)");
        assert_eq!(db.list_messages("src").unwrap().len(), 3, "source is untouched");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fork_without_a_boundary_copies_everything() {
        let (db, dir) = tmp_db("all");
        db.create_session("src", "T", "2026-01-01T00:00:00Z").unwrap();
        db.add_message("src", "user", "a", None, "2026-01-01T00:00:01Z").unwrap();
        db.add_message("src", "assistant", "b", None, "2026-01-01T00:00:02Z").unwrap();
        assert_eq!(db.fork_session("src", None, "fork2", "2026-01-02T00:00:00Z").unwrap(), 2);
        assert_eq!(db.list_messages("fork2").unwrap().len(), 2);
        assert!(db.fork_session("nope", None, "x", "2026-01-02T00:00:00Z").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// v3.1.2 (audit P2 #21/#22): backup naming matches quota.rs, WAL sidecars
    /// are copied, and a failed copy is not described as "kept at <original>".
    #[test]
    fn damaged_backup_copies_wal_and_reports_failure_honestly() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("close.db");
        std::fs::write(&src, b"bad db").unwrap();
        std::fs::write(sidecar_path(&src, "-wal"), b"wal-bytes").unwrap();

        let backup = damaged_backup_path(&src, 12345);
        assert_eq!(backup.file_name().unwrap().to_string_lossy(), "close.db.corrupt-12345.db");
        assert!(backup_damaged_db(&src, &backup));
        assert_eq!(std::fs::read(&backup).unwrap(), b"bad db");
        let backup_wal = sidecar_path(&backup, "-wal");
        assert_eq!(
            std::fs::read(&backup_wal).unwrap(),
            b"wal-bytes",
            "the committed WAL data must be copied with the damaged main db"
        );

        // A copy that cannot be written returns false and leaves nothing.
        let missing = dir.path().join("no-such-dir").join("copy.db");
        assert!(!backup_damaged_db(&src, &missing));
        assert!(!missing.exists());

        // The failure message must not claim a copy was kept at the original.
        let failed = damaged_db_message("boom", &src, None);
        assert!(!failed.contains("A copy was kept at"), "{failed}");
        assert!(failed.contains("No backup copy could be created"), "{failed}");
        let kept = damaged_db_message("boom", &src, Some(&backup));
        assert!(kept.contains("A copy was kept at"), "{kept}");
        assert!(kept.contains("close.db.corrupt-12345.db"), "{kept}");
    }
}

