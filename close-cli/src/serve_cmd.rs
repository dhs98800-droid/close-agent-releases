//! close serve: long-lived close-app-server daemon (v3.2).
//!
//! One TCP port serves BOTH:
//!  * HTTP health probes: GET /healthz, /readyz, /version;
//!  * newline-delimited close-app-server 1.2 protocol connections.
//!
//! Persistence: turns, per-turn event logs and session working directories live
//! in <state>/serve.db (SQLite). Queued turns survive a daemon restart and run
//! in FIFO order per session; a turn interrupted by a crash gets a durable
//! terminal error event on recovery; reconnecting clients replay from from_seq.
//! Authentication: every protocol connection must send authenticate with the
//! daemon token before hello; health endpoints expose no secrets.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use close_app_server::{
    negotiate, AgentMode, ApprovalDecision, ClientMessage, ProtocolVersion, ServerMessage,
    SessionSummary, ToolCallArgs, TurnEndReason, PROTOCOL_VERSION, TOOL_RESULT_TEXT_CHARS,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::headless::{self, ProviderOverrides, RunEvent, SessionTarget, TurnOptions};

#[derive(Clone, Debug)]
pub struct ServeConfig {
    pub host: String,
    pub port: u16,
    pub token_file: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub provider: String,
    pub model: Option<String>,
    pub wire: Option<String>,
    pub base_url: Option<String>,
    pub sandbox: Option<String>,
}

impl Default for ServeConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8788,
            token_file: None,
            state_dir: None,
            cwd: None,
            provider: "auto".to_string(),
            model: None,
            wire: None,
            base_url: None,
            sandbox: None,
        }
    }
}

fn ct_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[derive(Clone, Debug)]
struct TurnRow {
    turn_id: String,
    session_id: String,
    prompt: String,
    mode: String,
    status: String,
    request_id: Option<String>,
}

struct Store {
    conn: Connection,
}

impl Store {
    fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            r#"
            PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS turns (
                turn_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                prompt TEXT NOT NULL,
                mode TEXT NOT NULL DEFAULT 'do',
                status TEXT NOT NULL,
                request_id TEXT,
                created_at TEXT NOT NULL,
                started_at TEXT,
                finished_at TEXT,
                error TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_turns_session_status ON turns(session_id, status);
            CREATE TABLE IF NOT EXISTS events (
                turn_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                payload TEXT NOT NULL,
                PRIMARY KEY (turn_id, seq)
            );
            CREATE TABLE IF NOT EXISTS serve_sessions (
                session_id TEXT PRIMARY KEY,
                cwd TEXT NOT NULL
            );
            "#,
        )?;
        Ok(Self { conn })
    }

    fn recover_interrupted(&self) -> anyhow::Result<()> {
        let rows: Vec<(String, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT turn_id, session_id FROM turns WHERE status = 'running'")?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for r in mapped {
                out.push(r?);
            }
            out
        };
        let ts = close_gui::now_iso();
        for (turn_id, _session_id) in rows {
            let seq: i64 = self.conn.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM events WHERE turn_id = ?1",
                params![turn_id],
                |r| r.get(0),
            )?;
            let mut next = seq + 1;
            let err_msg = ServerMessage::Error {
                request_id: None,
                turn_id: Some(turn_id.clone()),
                seq: next as u64,
                code: "daemon_restart".to_string(),
                message: "the daemon restarted while this turn was running; it was interrupted".to_string(),
                retryable: true,
                hint: Some("submit the turn again or resume the session".to_string()),
            };
            self.append_event(&turn_id, next as u64, &err_msg)?;
            next += 1;
            let fin = ServerMessage::TurnFinished {
                turn_id: turn_id.clone(),
                seq: next as u64,
                reason: TurnEndReason::Error,
                detail: Some("daemon_restart".to_string()),
            };
            self.append_event(&turn_id, next as u64, &fin)?;
            self.conn.execute(
                "UPDATE turns SET status = 'interrupted', finished_at = ?1, error = ?2 WHERE turn_id = ?3",
                params![ts, "daemon restarted mid-turn", turn_id],
            )?;
        }
        Ok(())
    }

    fn insert_turn(&self, row: &TurnRow) -> anyhow::Result<bool> {
        let exists: Option<String> = self
            .conn
            .query_row(
                "SELECT turn_id FROM turns WHERE turn_id = ?1",
                params![row.turn_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Ok(false);
        }
        let ts = close_gui::now_iso();
        self.conn.execute(
            "INSERT INTO turns (turn_id, session_id, prompt, mode, status, request_id, created_at) VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6)",
            params![row.turn_id, row.session_id, row.prompt, row.mode, row.request_id, ts],
        )?;
        Ok(true)
    }

    fn turn_row(&self, turn_id: &str) -> anyhow::Result<Option<TurnRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT turn_id, session_id, prompt, mode, status, request_id FROM turns WHERE turn_id = ?1",
                params![turn_id],
                |r| {
                    Ok(TurnRow {
                        turn_id: r.get(0)?,
                        session_id: r.get(1)?,
                        prompt: r.get(2)?,
                        mode: r.get(3)?,
                        status: r.get(4)?,
                        request_id: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    fn next_queued(&self, session_id: &str) -> anyhow::Result<Option<TurnRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT turn_id, session_id, prompt, mode, status, request_id FROM turns WHERE session_id = ?1 AND status = 'queued' ORDER BY rowid ASC LIMIT 1",
                params![session_id],
                |r| {
                    Ok(TurnRow {
                        turn_id: r.get(0)?,
                        session_id: r.get(1)?,
                        prompt: r.get(2)?,
                        mode: r.get(3)?,
                        status: r.get(4)?,
                        request_id: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    fn mark_running(&self, turn_id: &str) -> anyhow::Result<bool> {
        let ts = close_gui::now_iso();
        let n = self.conn.execute(
            "UPDATE turns SET status = 'running', started_at = ?1 WHERE turn_id = ?2 AND status = 'queued'",
            params![ts, turn_id],
        )?;
        Ok(n == 1)
    }

    fn finish_turn(&self, turn_id: &str, status: &str, error: Option<&str>) -> anyhow::Result<()> {
        let ts = close_gui::now_iso();
        self.conn.execute(
            "UPDATE turns SET status = ?1, finished_at = ?2, error = ?3 WHERE turn_id = ?4 AND status = 'running'",
            params![status, ts, error, turn_id],
        )?;
        Ok(())
    }

    fn cancel_queued(&self, turn_id: &str) -> anyhow::Result<bool> {
        let ts = close_gui::now_iso();
        let n = self.conn.execute(
            "UPDATE turns SET status = 'cancelled', finished_at = ?1 WHERE turn_id = ?2 AND status = 'queued'",
            params![ts, turn_id],
        )?;
        Ok(n == 1)
    }

    fn append_event(&self, turn_id: &str, seq: u64, msg: &ServerMessage) -> anyhow::Result<()> {
        let payload = serde_json::to_string(msg)?;
        self.conn.execute(
            "INSERT OR REPLACE INTO events (turn_id, seq, payload) VALUES (?1, ?2, ?3)",
            params![turn_id, seq as i64, payload],
        )?;
        Ok(())
    }

    fn last_seq(&self, turn_id: &str) -> anyhow::Result<u64> {
        let seq: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events WHERE turn_id = ?1",
            params![turn_id],
            |r| r.get(0),
        )?;
        Ok(seq.max(0) as u64)
    }

    fn events_after(&self, turn_id: &str, from_seq: u64) -> anyhow::Result<Vec<(u64, ServerMessage)>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, payload FROM events WHERE turn_id = ?1 AND seq > ?2 ORDER BY seq ASC",
        )?;
        let mapped = stmt.query_map(params![turn_id, from_seq as i64], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in mapped {
            let (seq, payload) = row?;
            if let Ok(msg) = serde_json::from_str::<ServerMessage>(&payload) {
                out.push((seq, msg));
            }
        }
        Ok(out)
    }

    fn queue_depth(&self) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM turns WHERE status = 'queued'", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(0)
            .max(0) as usize
    }

    fn queued_for(&self, session_id: &str) -> usize {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM turns WHERE session_id = ?1 AND status = 'queued'",
                params![session_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize
    }

    fn set_session_cwd(&self, session_id: &str, cwd: &str) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO serve_sessions (session_id, cwd) VALUES (?1, ?2) ON CONFLICT(session_id) DO UPDATE SET cwd = excluded.cwd",
            params![session_id, cwd],
        )?;
        Ok(())
    }

    fn session_cwd(&self, session_id: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT cwd FROM serve_sessions WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    fn queued_sessions(&self) -> Vec<String> {
        let Ok(mut stmt) = self
            .conn
            .prepare("SELECT DISTINCT session_id FROM turns WHERE status = 'queued'")
        else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
            return Vec::new();
        };
        rows.filter_map(|r| r.ok()).collect()
    }
}

struct Conn {
    out: Mutex<Box<dyn Write + Send>>,
    subs: Mutex<HashSet<String>>,
    last_seq: Mutex<HashMap<String, u64>>,
    closed: AtomicBool,
}

impl Conn {
    fn send(&self, msg: &ServerMessage) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let Ok(line) = serde_json::to_string(msg) else {
            return;
        };
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        if out.write_all(line.as_bytes()).is_err()
            || out.write_all(b"\n").is_err()
            || out.flush().is_err()
        {
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    fn subscribe(&self, session_id: &str) {
        self.subs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string());
    }

    /// Deliver one turn event for a session if subscribed, never sending the
    /// same seq twice to this connection (replay + live race protection).
    fn send_turn_event(&self, session_id: &str, msg: &ServerMessage) {
        if !self
            .subs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(session_id)
        {
            return;
        }
        if let (Some(turn_id), Some(seq)) = (msg.turn_id(), msg.seq()) {
            let mut last = self.last_seq.lock().unwrap_or_else(|e| e.into_inner());
            let prev = last.get(turn_id).copied().unwrap_or(0);
            if seq <= prev {
                return;
            }
            last.insert(turn_id.to_string(), seq);
        }
        self.send(msg);
    }

    /// Send a replay event even when no subscription filter matches (resume
    /// adds the subscription first, this records last_seq too).
    fn send_replayed(&self, session_id: &str, msg: &ServerMessage) {
        self.subscribe(session_id);
        self.send_turn_event(session_id, msg);
    }
}

struct SessionRtInner {
    running_turn: Option<(String, Arc<AtomicBool>)>,
    worker_started: bool,
}

struct SessionRuntime {
    id: String,
    inner: Mutex<SessionRtInner>,
    cv: Condvar,
}

struct PendingApproval {
    tx: mpsc::Sender<close_core::approval::Decision>,
}

struct Core {
    token: String,
    started: Instant,
    addr: Mutex<Option<SocketAddr>>,
    provider: String,
    model: Option<String>,
    wire: Option<String>,
    base_url: Option<String>,
    sandbox: Option<String>,
    default_cwd: String,
    store: Mutex<Store>,
    sessions: Mutex<HashMap<String, Arc<SessionRuntime>>>,
    conns: Mutex<Vec<Arc<Conn>>>,
    dispatch: Mutex<()>,
    shutting_down: AtomicBool,
    pending_approvals: Mutex<HashMap<String, PendingApproval>>,
    state_file: PathBuf,
    token_source: String,
}

impl Core {
    fn broadcast_turn(&self, session_id: &str, msg: &ServerMessage) {
        let _guard = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        let conns: Vec<Arc<Conn>> = self
            .conns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for conn in &conns {
            conn.send_turn_event(session_id, msg);
        }
        self.conns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| !c.closed.load(Ordering::SeqCst));
    }

    /// Ensure a session row exists in close.db and record cwd for the daemon.
    fn ensure_session_row(
        &self,
        session_id: &str,
        title: Option<&str>,
        cwd: Option<&str>,
    ) -> Result<(String, String), String> {
        let db = close_gui::db::Db::open().map_err(|e| format!("database unavailable: {e}"))?;
        let existing = db
            .list_sessions_including_archived()
            .map_err(|e| format!("database error: {e}"))?
            .into_iter()
            .find(|s| s.id == session_id);
        let cwd_value = match cwd {
            Some(raw) => {
                let p = std::fs::canonicalize(raw)
                    .map_err(|e| format!("cwd is not accessible: {e}"))?;
                if !p.is_dir() {
                    return Err("cwd must be a directory".to_string());
                }
                p.to_string_lossy().to_string()
            }
            None => self
                .store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .session_cwd(session_id)
                .unwrap_or_else(|| self.default_cwd.clone()),
        };
        let (title_out, created_at) = match existing {
            Some(row) => (row.title, row.created_at),
            None => {
                let ts = close_gui::now_iso();
                let t = title
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .unwrap_or("New chat")
                    .to_string();
                db.create_session(session_id, &t, &ts)
                    .map_err(|e| format!("could not create session: {e}"))?;
                (t, ts)
            }
        };
        let _ = db.set_session_cwd(session_id, &cwd_value);
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_session_cwd(session_id, &cwd_value)
            .map_err(|e| format!("could not persist session cwd: {e}"))?;
        Ok((title_out, created_at))
    }

    fn session_cwd(&self, session_id: &str) -> String {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_cwd(session_id)
            .unwrap_or_else(|| self.default_cwd.clone())
    }

    fn ensure_worker(self: &Arc<Self>, session_id: &str) -> Arc<SessionRuntime> {
        let rt = {
            let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(session_id.to_string())
                .or_insert_with(|| {
                    Arc::new(SessionRuntime {
                        id: session_id.to_string(),
                        inner: Mutex::new(SessionRtInner {
                            running_turn: None,
                            worker_started: false,
                        }),
                        cv: Condvar::new(),
                    })
                })
                .clone()
        };
        let start = {
            let mut inner = rt.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.worker_started {
                false
            } else {
                inner.worker_started = true;
                true
            }
        };
        if start {
            let core = self.clone();
            let rt2 = rt.clone();
            let name = format!("serve-{}", &rt.id[..rt.id.len().min(8)]);
            let _ = std::thread::Builder::new().name(name).spawn(move || {
                worker_loop(core, rt2);
            });
        }
        rt
    }

    fn wake(&self, session_id: &str) {
        if let Some(rt) = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
        {
            let _g = rt.inner.lock().unwrap_or_else(|e| e.into_inner());
            rt.cv.notify_all();
        }
    }

    fn request_shutdown(self: &Arc<Self>) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        let sessions: Vec<Arc<SessionRuntime>> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for rt in sessions {
            let inner = rt.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, flag)) = &inner.running_turn {
                flag.store(true, Ordering::SeqCst);
            }
            rt.cv.notify_all();
        }
        // Wake the blocking accept loop with a throwaway connection.
        if let Some(addr) = *self.addr.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(300));
        }
    }

    fn wait_workers_idle(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            let busy = self
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .any(|rt| {
                    rt.inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .running_turn
                        .is_some()
                });
            if !busy || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn publish_msg(
    core: &Arc<Core>,
    session_id: &str,
    turn_id: &str,
    seq: &Arc<std::sync::atomic::AtomicU64>,
    make: impl FnOnce(u64) -> ServerMessage,
) -> ServerMessage {
    let n = seq.fetch_add(1, Ordering::SeqCst) + 1;
    let msg = make(n);
    {
        let store = core.store.lock().unwrap_or_else(|e| e.into_inner());
        let _ = store.append_event(turn_id, n, &msg);
    }
    core.broadcast_turn(session_id, &msg);
    msg
}

fn parse_exit_code(result: &str) -> Option<i32> {
    result.lines().find_map(|line| {
        line.trim()
            .strip_prefix("exit_code=")
            .and_then(|v| v.trim().parse::<i32>().ok())
    })
}

fn worker_loop(core: Arc<Core>, rt: Arc<SessionRuntime>) {
    loop {
        let next = {
            let store = core.store.lock().unwrap_or_else(|e| e.into_inner());
            store.next_queued(&rt.id).ok().flatten()
        };
        if let Some(row) = next {
            run_queued_turn(&core, &rt, row);
            continue;
        }
        if core.shutting_down.load(Ordering::SeqCst) {
            break;
        }
        let inner = rt.inner.lock().unwrap_or_else(|e| e.into_inner());
        let _ = rt.cv.wait_timeout(inner, Duration::from_millis(250));
    }
}

fn run_queued_turn(core: &Arc<Core>, rt: &Arc<SessionRuntime>, row: TurnRow) {
    let started = {
        let store = core.store.lock().unwrap_or_else(|e| e.into_inner());
        store.mark_running(&row.turn_id).unwrap_or(false)
    };
    if !started {
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut inner = rt.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.running_turn = Some((row.turn_id.clone(), cancel.clone()));
    }

    let cwd = core.session_cwd(&rt.id);
    let plan_mode = row.mode == "plan";
    let seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let finished = Arc::new(AtomicBool::new(false));

    // Approval routing: server -> client approval_request, reply via approval_response.
    let approval_router: close_core::approval::ApprovalRouter = {
        let core = core.clone();
        let sid = rt.id.clone();
        let tid = row.turn_id.clone();
        let seq = seq.clone();
        Arc::new(move |view: &close_core::approval::ApprovalView| {
            let (tx, rx) = mpsc::channel();
            core.pending_approvals.lock().unwrap_or_else(|e| e.into_inner()).insert(
                view.approval_id.clone(),
                PendingApproval { tx },
            );
            let digest = close_app_server::args_digest(&view.args_json);
            publish_msg(&core, &sid, &tid, &seq, |seq| ServerMessage::ApprovalRequest {
                turn_id: tid.clone(),
                seq,
                id: view.approval_id.clone(),
                tool: view.tool.clone(),
                args_digest: digest,
                expires_at: view.expires_at.saturating_mul(1000),
            });
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let wait_secs = view.expires_at.saturating_sub(now_secs).max(1);
            let decision = match rx.recv_timeout(Duration::from_secs(wait_secs)) {
                Ok(d) => d,
                Err(_) => close_core::approval::Decision::Timeout,
            };
            let _ = close_core::approval::resolve(&view.approval_id, decision);
            core.pending_approvals
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&view.approval_id);
        })
    };

    let mode = if plan_mode { AgentMode::Plan } else { AgentMode::Do };
    let request_id = row.request_id.clone();
    let turn_id = row.turn_id.clone();
    let mode_label = row.mode.clone();
    let emit: Arc<dyn Fn(RunEvent) + Send + Sync> = {
        let core = core.clone();
        let sid = rt.id.clone();
        let tid = turn_id.clone();
        let seq = seq.clone();
        let finished = finished.clone();
        Arc::new(move |ev| match ev {
            RunEvent::RunStarted { .. } => {
                let tid = tid.clone();
                let request_id = request_id.clone();
                publish_msg(&core, &sid, &tid, &seq, |seq| ServerMessage::TurnStarted {
                    request_id,
                    turn_id: tid.clone(),
                    seq,
                    mode,
                });
                let _ = mode_label;
            }
            RunEvent::TextDelta { delta, .. } => {
                let tid = tid.clone();
                publish_msg(&core, &sid, &tid, &seq, |seq| ServerMessage::MessageDelta {
                    turn_id: tid.clone(),
                    seq,
                    text: delta,
                });
            }
            RunEvent::ToolStarted { call_id, name, args, .. } => {
                let tid = tid.clone();
                publish_msg(&core, &sid, &tid, &seq, |seq| ServerMessage::ToolCallStarted {
                    turn_id: tid.clone(),
                    seq,
                    call_id,
                    name,
                    args: ToolCallArgs::summarize(&args),
                });
            }
            RunEvent::ToolFinished { call_id, ok, duration_ms, result, status, .. } => {
                let tid2 = tid.clone();
                let bounded: String = result.chars().take(TOOL_RESULT_TEXT_CHARS).collect();
                let _ = status;
                publish_msg(&core, &sid, &tid, &seq, |seq| ServerMessage::ToolCallFinished {
                    turn_id: tid2.clone(),
                    seq,
                    call_id,
                    ok,
                    duration_ms,
                    exit_code: parse_exit_code(&result),
                    result: Some(bounded),
                });
            }
            RunEvent::RunFinished { status, answer, error, cancelled, .. } => {
                if status == "error" {
                    let tid2 = tid.clone();
                    let msg = error.unwrap_or_else(|| "turn failed".to_string());
                    publish_msg(&core, &sid, &tid, &seq, |seq| ServerMessage::Error {
                        request_id: None,
                        turn_id: Some(tid2.clone()),
                        seq,
                        code: "turn_failed".to_string(),
                        message: msg,
                        retryable: false,
                        hint: None,
                    });
                    let tid3 = tid.clone();
                    publish_msg(&core, &sid, &tid, &seq, |seq| ServerMessage::TurnFinished {
                        turn_id: tid3.clone(),
                        seq,
                        reason: TurnEndReason::Error,
                        detail: Some("turn_failed".to_string()),
                    });
                } else {
                    let tid2 = tid.clone();
                    let reason = if cancelled {
                        TurnEndReason::Cancelled
                    } else {
                        TurnEndReason::Completed
                    };
                    let _ = answer;
                    publish_msg(&core, &sid, &tid, &seq, |seq| ServerMessage::TurnFinished {
                        turn_id: tid2.clone(),
                        seq,
                        reason,
                        detail: None,
                    });
                }
                finished.store(true, Ordering::SeqCst);
            }
            _ => {}
        })
    };

    let opts = TurnOptions {
        cwd: PathBuf::from(&cwd),
        task: row.prompt.clone(),
        session: SessionTarget::Ensure { id: rt.id.clone(), title: None },
        provider: core.provider.clone(),
        overrides: ProviderOverrides {
            wire: core.wire.clone(),
            base_url: core.base_url.clone(),
            model: core.model.clone(),
        },
        steps: 30,
        reasoning: false,
        reasoning_explicit: false,
        reasoning_effort: None,
        max_tokens: None,
        trace: false,
        sandbox: if plan_mode {
            Some("read-only".to_string())
        } else {
            core.sandbox.clone()
        },
        intercept: if plan_mode {
            Some("block".to_string())
        } else {
            None
        },
        add_dirs: Vec::new(),
        temperature: None,
        output_schema: None,
        prompt_mode: close_core::atelier_prompts::PromptMode::Normal,
        turn_id: Some(turn_id.clone()),
        ask_router: None,
        approval_router: Some(approval_router),
        // v5.3.1: protocol front ends do not expose the worktree flag.
        worktree: None,
    };

    let result = headless::run_turn(&opts, emit, cancel.clone());
    let (final_status, err_text) = match &result {
        Ok(turn) => (
            if turn.cancelled { "cancelled" } else { "completed" }.to_string(),
            None,
        ),
        Err(e) => ("error".to_string(), Some(format!("{e:#}"))),
    };
    if !finished.load(Ordering::SeqCst) {
        let tid = turn_id.clone();
        let msg = err_text.clone().unwrap_or_else(|| "turn ended without a result".to_string());
        publish_msg(core, &rt.id, &tid, &seq, |seq| ServerMessage::Error {
            request_id: None,
            turn_id: Some(tid.clone()),
            seq,
            code: "turn_failed".to_string(),
            message: msg,
            retryable: false,
            hint: None,
        });
        let tid2 = turn_id.clone();
        publish_msg(core, &rt.id, &tid, &seq, |seq| ServerMessage::TurnFinished {
            turn_id: tid2.clone(),
            seq,
            reason: TurnEndReason::Error,
            detail: Some("turn_failed".to_string()),
        });
    }
    {
        let store = core.store.lock().unwrap_or_else(|e| e.into_inner());
        let _ = store.finish_turn(&turn_id, &final_status, err_text.as_deref());
    }
    {
        let mut inner = rt.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.running_turn = None;
        rt.cv.notify_all();
    }
}

fn send_error(
    conn: &Conn,
    code: &str,
    message: impl Into<String>,
    request_id: Option<String>,
    turn_id: Option<String>,
    retryable: bool,
    hint: Option<&str>,
) {
    conn.send(&ServerMessage::Error {
        request_id,
        turn_id,
        seq: 0,
        code: code.to_string(),
        message: message.into(),
        retryable,
        hint: hint.map(str::to_string),
    });
}

fn ack(
    conn: &Conn,
    negotiated: Option<ProtocolVersion>,
    command: &str,
    turn_id: Option<String>,
    duplicate: bool,
    request_id: Option<String>,
) {
    let Some(rid) = request_id.filter(|s| !s.trim().is_empty()) else {
        return;
    };
    if negotiated.map(|v| v.minor >= 1).unwrap_or(false) {
        conn.send(&ServerMessage::CommandAck {
            request_id: Some(rid),
            command: command.to_string(),
            turn_id,
            duplicate,
        });
    }
}

fn mode_label(mode: AgentMode) -> &'static str {
    match mode {
        AgentMode::Plan => "plan",
        AgentMode::Do => "do",
    }
}

fn handle_http(core: &Arc<Core>, stream: &mut TcpStream, first_line: &str, reader: &mut BufReader<TcpStream>) {
    // Drain headers.
    loop {
        let mut h = String::new();
        match reader.read_line(&mut h) {
            Ok(0) => break,
            Ok(_) => {
                if h.trim().is_empty() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let method = first_line.split_whitespace().next().unwrap_or("GET");
    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
    let (status, body) = if method != "GET" && method != "HEAD" {
        (405u16, serde_json::json!({ "error": "method_not_allowed" }))
    } else {
        match path {
            "/healthz" | "/health" => {
                let sessions = close_gui::db::Db::open()
                    .and_then(|db| db.list_sessions_including_archived())
                    .map(|rows| rows.len())
                    .unwrap_or(0);
                let queue_depth = core
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .queue_depth();
                (
                    200,
                    serde_json::json!({
                        "status": "ok",
                        "service": "close-serve",
                        "version": env!("CARGO_PKG_VERSION"),
                        "protocol": PROTOCOL_VERSION.to_string(),
                        "pid": std::process::id(),
                        "uptime_ms": core.started.elapsed().as_millis() as u64,
                        "sessions": sessions,
                        "queue_depth": queue_depth,
                    }),
                )
            }
            "/readyz" | "/ready" => {
                if core.shutting_down.load(Ordering::SeqCst) {
                    (503, serde_json::json!({ "status": "draining" }))
                } else {
                    (200, serde_json::json!({ "status": "ready" }))
                }
            }
            "/version" => (
                200,
                serde_json::json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "protocol": PROTOCOL_VERSION.to_string(),
                }),
            ),
            _ => (404, serde_json::json!({ "error": "not_found" })),
        }
    };
    let body_text = body.to_string();
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        503 => "Service Unavailable",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body_text.len()
    );
    let _ = stream.write_all(head.as_bytes());
    if method != "HEAD" {
        let _ = stream.write_all(body_text.as_bytes());
    }
    let _ = stream.flush();
}

fn handle_conn(mut stream: TcpStream, core: Arc<Core>) {
    let Ok(read_stream) = stream.try_clone() else {
        return;
    };
    let Ok(write_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_stream);
    let conn = Arc::new(Conn {
        out: Mutex::new(Box::new(write_stream)),
        subs: Mutex::new(HashSet::new()),
        last_seq: Mutex::new(HashMap::new()),
        closed: AtomicBool::new(false),
    });

    let mut first = String::new();
    match reader.read_line(&mut first) {
        Ok(0) | Err(_) => return,
        Ok(_) => {}
    }
    let trimmed = first.trim();
    if trimmed.starts_with("GET ") || trimmed.starts_with("HEAD ") || trimmed.starts_with("POST ") || trimmed.starts_with("PUT ") {
        handle_http(&core, &mut stream, trimmed, &mut reader);
        return;
    }
    core.conns
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(conn.clone());

    let mut authenticated = false;
    let mut handshaked = false;
    let mut negotiated: Option<ProtocolVersion> = None;
    let mut auth_failures = 0u32;
    let mut pending_line = Some(first);
    let mut alive = true;

    while alive {
        let line = match pending_line.take() {
            Some(l) => l,
            None => {
                let mut buf = String::new();
                match reader.read_line(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => buf,
                }
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cmd: ClientMessage = match serde_json::from_str(trimmed) {
            Ok(c) => c,
            Err(e) => {
                send_error(
                    &conn,
                    "invalid_command",
                    format!("frame is not a close-app-server command: {e}"),
                    None,
                    None,
                    false,
                    None,
                );
                break;
            }
        };

        if !authenticated {
            match &cmd {
                ClientMessage::Authenticate { id, token } => {
                    if ct_eq(token.trim(), &core.token) {
                        authenticated = true;
                        // Auth precedes hello, so the negotiated version is not
                        // known yet: always answer a correlated authenticate.
                        if let Some(rid) = id.clone().filter(|s| !s.trim().is_empty()) {
                            conn.send(&ServerMessage::CommandAck {
                                request_id: Some(rid),
                                command: "authenticate".to_string(),
                                turn_id: None,
                                duplicate: false,
                            });
                        }
                    } else {
                        auth_failures += 1;
                        send_error(
                            &conn,
                            "unauthorized",
                            "invalid daemon token",
                            id.clone(),
                            None,
                            true,
                            Some("send authenticate with the token from serve.json (or CLOSE_SERVE_TOKEN)"),
                        );
                        if auth_failures >= 3 {
                            break;
                        }
                    }
                }
                other => {
                    auth_failures += 1;
                    send_error(
                        &conn,
                        "unauthorized",
                        "authenticate before any other command",
                        other.request_id().map(str::to_string),
                        None,
                        true,
                        Some("send authenticate first"),
                    );
                    if auth_failures >= 3 {
                        break;
                    }
                }
            }
            continue;
        }

        if !handshaked {
            match cmd {
                ClientMessage::Hello { id, protocol_version, .. } => match negotiate(protocol_version) {
                    Ok(mut hello) => {
                        if let ServerMessage::HelloAck { protocol_version: v, .. } = &hello {
                            negotiated = Some(*v);
                        }
                        hello.set_request_id(id);
                        conn.send(&hello);
                        handshaked = true;
                    }
                    Err(err) => {
                        let mut msg = err.into_message();
                        msg.set_request_id(id);
                        conn.send(&msg);
                        break;
                    }
                },
                ClientMessage::Authenticate { id, .. } => {
                    ack(&conn, negotiated, "authenticate", None, true, id);
                }
                ClientMessage::Shutdown { id } => {
                    ack(&conn, negotiated, "shutdown", None, false, id);
                    break;
                }
                other => {
                    send_error(
                        &conn,
                        "handshake_required",
                        format!("command {} arrived before hello; send hello first", other.tag()),
                        other.request_id().map(str::to_string),
                        None,
                        true,
                        Some("send hello after authenticate"),
                    );
                }
            }
            continue;
        }

        match cmd {
            ClientMessage::Hello { id, .. } => {
                send_error(
                    &conn,
                    "already_handshaked",
                    "hello was already accepted",
                    id,
                    None,
                    false,
                    None,
                );
            }
            ClientMessage::Authenticate { id, .. } => {
                ack(&conn, negotiated, "authenticate", None, true, id);
            }
            ClientMessage::Ping { id } => {
                let sessions = close_gui::db::Db::open()
                    .and_then(|db| db.list_sessions_including_archived())
                    .map(|rows| rows.len())
                    .unwrap_or(0);
                let queue_depth = core
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .queue_depth();
                conn.send(&ServerMessage::Pong {
                    request_id: id,
                    status: "ok".to_string(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    protocol_version: negotiated.unwrap_or(PROTOCOL_VERSION),
                    uptime_ms: core.started.elapsed().as_millis() as u64,
                    sessions,
                    queue_depth,
                });
            }
            ClientMessage::CreateSession { id, session_id, title, cwd } => {
                if session_id.trim().is_empty() {
                    send_error(&conn, "invalid_command", "create_session needs session_id", id, None, false, None);
                    continue;
                }
                match core.ensure_session_row(&session_id, title.as_deref(), cwd.as_deref()) {
                    Ok((title_out, created_at)) => {
                        conn.subscribe(&session_id);
                        conn.send(&ServerMessage::SessionCreated {
                            request_id: id,
                            session_id,
                            title: title_out,
                            created_at,
                        });
                    }
                    Err(msg) => {
                        send_error(&conn, "invalid_command", msg, id, None, false, None);
                    }
                }
            }
            ClientMessage::ListSessions { id, include_archived } => {
                let rows = match close_gui::db::Db::open() {
                    Ok(db) => {
                        let res = if include_archived {
                            db.list_sessions_including_archived()
                        } else {
                            db.list_sessions()
                        };
                        match res {
                            Ok(r) => r,
                            Err(e) => {
                                send_error(&conn, "handler_error", format!("database error: {e}"), id, None, true, None);
                                continue;
                            }
                        }
                    }
                    Err(e) => {
                        send_error(&conn, "handler_error", format!("database unavailable: {e}"), id, None, true, None);
                        continue;
                    }
                };
                let sessions: Vec<SessionSummary> = rows
                    .into_iter()
                    .map(|row| {
                        let running = core
                            .sessions
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .get(&row.id)
                            .map(|rt| {
                                rt.inner
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .running_turn
                                    .is_some()
                            })
                            .unwrap_or(false);
                        let (cwd, queued) = {
                            let store = core.store.lock().unwrap_or_else(|e| e.into_inner());
                            (store.session_cwd(&row.id), store.queued_for(&row.id))
                        };
                        SessionSummary {
                            session_id: row.id,
                            title: row.title,
                            created_at: row.created_at,
                            updated_at: row.updated_at,
                            cwd,
                            running,
                            queued,
                        }
                    })
                    .collect();
                conn.send(&ServerMessage::SessionList { request_id: id, sessions });
            }
            ClientMessage::SubmitTurn { id, session_id, turn_id, prompt, mode } => {
                if session_id.trim().is_empty() || turn_id.trim().is_empty() {
                    send_error(&conn, "invalid_command", "submit_turn needs session_id and turn_id", id, Some(turn_id), false, None);
                    continue;
                }
                if prompt.trim().is_empty() {
                    send_error(&conn, "invalid_command", "submit_turn needs a non-empty prompt", id, Some(turn_id), false, None);
                    continue;
                }
                if let Err(msg) = core.ensure_session_row(&session_id, None, None) {
                    send_error(&conn, "invalid_command", msg, id, Some(turn_id), false, None);
                    continue;
                }
                conn.subscribe(&session_id);
                let row = TurnRow {
                    turn_id: turn_id.clone(),
                    session_id: session_id.clone(),
                    prompt,
                    mode: mode_label(mode).to_string(),
                    status: "queued".to_string(),
                    request_id: id.clone(),
                };
                let inserted = core
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert_turn(&row)
                    .unwrap_or(false);
                if !inserted {
                    let existing = core
                        .store
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .turn_row(&turn_id)
                        .ok()
                        .flatten();
                    match existing {
                        Some(r) if r.session_id == session_id => {
                            ack(&conn, negotiated, "submit_turn", Some(turn_id), true, id);
                        }
                        _ => {
                            send_error(
                                &conn,
                                "invalid_command",
                                format!("turn_id {turn_id} already exists on another session"),
                                id,
                                Some(turn_id),
                                false,
                                None,
                            );
                        }
                    }
                    continue;
                }
                ack(&conn, negotiated, "submit_turn", Some(turn_id.clone()), false, id);
                core.ensure_worker(&session_id);
                core.wake(&session_id);
            }
            ClientMessage::StartTurn { id, turn_id, prompt, mode } => {
                if turn_id.trim().is_empty() {
                    send_error(&conn, "invalid_command", "start_turn needs turn_id", id, Some(turn_id), false, None);
                    continue;
                }
                if prompt.trim().is_empty() {
                    send_error(&conn, "invalid_command", "start_turn needs a non-empty prompt", id, Some(turn_id), false, None);
                    continue;
                }
                let session_id = "default".to_string();
                if let Err(msg) = core.ensure_session_row(&session_id, None, None) {
                    send_error(&conn, "invalid_command", msg, id, Some(turn_id), false, None);
                    continue;
                }
                conn.subscribe(&session_id);
                let row = TurnRow {
                    turn_id: turn_id.clone(),
                    session_id: session_id.clone(),
                    prompt,
                    mode: mode_label(mode).to_string(),
                    status: "queued".to_string(),
                    request_id: id.clone(),
                };
                let inserted = core
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert_turn(&row)
                    .unwrap_or(false);
                if !inserted {
                    ack(&conn, negotiated, "start_turn", Some(turn_id), true, id);
                    continue;
                }
                ack(&conn, negotiated, "start_turn", Some(turn_id.clone()), false, id);
                core.ensure_worker(&session_id);
                core.wake(&session_id);
            }
            ClientMessage::CancelTurn { id, turn_id, reason } => {
                if turn_id.trim().is_empty() {
                    send_error(&conn, "invalid_command", "cancel_turn needs turn_id", id, Some(turn_id), false, None);
                    continue;
                }
                let row = core
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .turn_row(&turn_id)
                    .ok()
                    .flatten();
                let Some(row) = row else {
                    send_error(
                        &conn,
                        "unknown_turn",
                        format!("no such turn: {turn_id}"),
                        id,
                        Some(turn_id),
                        false,
                        Some("use the turn_id returned by submit_turn"),
                    );
                    continue;
                };
                match row.status.as_str() {
                    "queued" => {
                        let cancelled = core
                            .store
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .cancel_queued(&turn_id)
                            .unwrap_or(false);
                        ack(&conn, negotiated, "cancel_turn", Some(turn_id.clone()), !cancelled, id);
                        if cancelled {
                            let last = core
                                .store
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .last_seq(&turn_id)
                                .unwrap_or(0);
                            let msg = ServerMessage::TurnFinished {
                                turn_id: turn_id.clone(),
                                seq: last + 1,
                                reason: TurnEndReason::Cancelled,
                                detail: Some(
                                    reason
                                        .clone()
                                        .filter(|r| !r.trim().is_empty())
                                        .unwrap_or_else(|| "cancelled_before_start".to_string()),
                                ),
                            };
                            {
                                let store = core.store.lock().unwrap_or_else(|e| e.into_inner());
                                let _ = store.append_event(&turn_id, last + 1, &msg);
                            }
                            core.broadcast_turn(&row.session_id, &msg);
                            core.wake(&row.session_id);
                        }
                    }
                    "running" => {
                        let flag = core
                            .sessions
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .get(&row.session_id)
                            .and_then(|rt| {
                                rt.inner
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .running_turn
                                    .clone()
                            });
                        let mut cancelled = false;
                        if let Some((tid, flag)) = flag {
                            if tid == turn_id {
                                flag.store(true, Ordering::SeqCst);
                                cancelled = true;
                            }
                        }
                        ack(&conn, negotiated, "cancel_turn", Some(turn_id), !cancelled, id);
                    }
                    _ => {
                        ack(&conn, negotiated, "cancel_turn", Some(turn_id), true, id);
                    }
                }
            }
            ClientMessage::Resume { id, session, turn_id, from_seq } => {
                if turn_id.trim().is_empty() {
                    send_error(&conn, "invalid_command", "resume needs turn_id", id, Some(turn_id), false, None);
                    continue;
                }
                let row = core
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .turn_row(&turn_id)
                    .ok()
                    .flatten();
                let Some(row) = row else {
                    send_error(
                        &conn,
                        "unknown_turn",
                        format!("no such turn: {turn_id}"),
                        id,
                        Some(turn_id),
                        false,
                        Some("resume a turn that was started on this daemon"),
                    );
                    continue;
                };
                if let Some(s) = session.as_deref().filter(|s| !s.trim().is_empty()) {
                    if s != row.session_id {
                        send_error(
                            &conn,
                            "session_unsupported",
                            format!("turn {turn_id} belongs to another session"),
                            id,
                            Some(turn_id),
                            false,
                            None,
                        );
                        continue;
                    }
                }
                ack(&conn, negotiated, "resume", Some(turn_id.clone()), false, id);
                conn.subscribe(&row.session_id);
                let _guard = core.dispatch.lock().unwrap_or_else(|e| e.into_inner());
                let events = core
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .events_after(&turn_id, from_seq)
                    .unwrap_or_default();
                for (_, msg) in events {
                    conn.send_replayed(&row.session_id, &msg);
                }
            }
            ClientMessage::ApprovalResponse { id, decision } => {
                if id.trim().is_empty() {
                    send_error(&conn, "invalid_command", "approval_response needs id", Some(id), None, false, None);
                    continue;
                }
                let pending = core
                    .pending_approvals
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                match pending {
                    Some(p) => {
                        let decision = match decision {
                            ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways => {
                                close_core::approval::Decision::Approve
                            }
                            ApprovalDecision::Deny => close_core::approval::Decision::Deny,
                        };
                        let _ = p.tx.send(decision);
                        ack(&conn, negotiated, "approval_response", None, false, Some(id));
                    }
                    None => {
                        send_error(
                            &conn,
                            "approval_unknown",
                            format!("no pending approval {id}"),
                            Some(id),
                            None,
                            false,
                            None,
                        );
                    }
                }
            }
            ClientMessage::ApproveTool { id, call_id, .. } => {
                send_error(
                    &conn,
                    "approval_unknown",
                    format!("no pending approval for call {call_id}; answer approval_request with approval_response"),
                    id,
                    None,
                    false,
                    Some("use approval_response with the approval id"),
                );
            }
            ClientMessage::SetMode { id, mode: _mode } => {
                ack(&conn, negotiated, "set_mode", None, false, id);
            }
            ClientMessage::Shutdown { id } => {
                ack(&conn, negotiated, "shutdown", None, false, id);
                core.request_shutdown();
                alive = false;
            }
            ClientMessage::ListSessions { .. } | ClientMessage::Ping { .. } => {}
            ClientMessage::Unknown => {
                send_error(
                    &conn,
                    "unknown_command",
                    "unknown command type",
                    None,
                    None,
                    false,
                    None,
                );
            }
        }
    }
    conn.closed.store(true, Ordering::SeqCst);
    core.conns
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|c| !c.closed.load(Ordering::SeqCst));
}

fn resolve_token(cfg: &ServeConfig) -> anyhow::Result<(String, String)> {
    if let Ok(t) = std::env::var("CLOSE_SERVE_TOKEN") {
        let t = t.trim().to_string();
        if !t.is_empty() {
            return Ok((t, "env:CLOSE_SERVE_TOKEN".to_string()));
        }
    }
    if let Some(path) = &cfg.token_file {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("--token-file {}: {e}", path.display()))?;
        let token = raw.trim().to_string();
        if token.is_empty() {
            anyhow::bail!("--token-file {} is empty", path.display());
        }
        return Ok((token, format!("file:{}", path.display())));
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    Ok((token, "generated".to_string()))
}

#[derive(Serialize)]
struct ServeStateFile<'a> {
    pid: u32,
    host: &'a str,
    port: u16,
    token: &'a str,
    protocol: &'a str,
    version: &'a str,
    started_at: String,
}

pub fn run(cfg: ServeConfig) -> anyhow::Result<()> {
    let (token, token_source) = resolve_token(&cfg)?;
    let state_dir = cfg
        .state_dir
        .clone()
        .unwrap_or_else(|| close_core::journal::data_root().join("serve"));
    std::fs::create_dir_all(&state_dir)?;
    let state_file = state_dir.join("serve.json");
    let db_path = state_dir.join("serve.db");
    let cwd = match &cfg.cwd {
        Some(dir) => std::fs::canonicalize(dir)
            .map_err(|e| anyhow::anyhow!("--cwd {}: {e}", dir.display()))?,
        None => std::env::current_dir()?,
    };
    let listener = TcpListener::bind((cfg.host.as_str(), cfg.port))
        .map_err(|e| anyhow::anyhow!("cannot bind {}:{}: {e}", cfg.host, cfg.port))?;
    let addr = listener.local_addr()?;
    let core = Arc::new(Core {
        token: token.clone(),
        started: Instant::now(),
        addr: Mutex::new(Some(addr)),
        provider: cfg.provider.clone(),
        model: cfg.model.clone(),
        wire: cfg.wire.clone(),
        base_url: cfg.base_url.clone(),
        sandbox: cfg.sandbox.clone(),
        default_cwd: cwd.to_string_lossy().to_string(),
        store: Mutex::new(Store::open(&db_path)?),
        sessions: Mutex::new(HashMap::new()),
        conns: Mutex::new(Vec::new()),
        dispatch: Mutex::new(()),
        shutting_down: AtomicBool::new(false),
        pending_approvals: Mutex::new(HashMap::new()),
        state_file: state_file.clone(),
        token_source,
    });
    {
        let store = core.store.lock().unwrap_or_else(|e| e.into_inner());
        store.recover_interrupted()?;
    }
    let host_str = addr.ip().to_string();
    let state = ServeStateFile {
        pid: std::process::id(),
        host: &host_str,
        port: addr.port(),
        token: &core.token,
        protocol: "1.2",
        version: env!("CARGO_PKG_VERSION"),
        started_at: close_gui::now_iso(),
    };
    write_private(&state_file, serde_json::to_string_pretty(&state)?.as_bytes())?;
    let port_out = addr.port();
    println!(
        "close serve: protocol=1.2 listening on {host}:{port} health=http://{host}:{port}/healthz state={state} token_source={source}",
        host = host_str,
        port = port_out,
        state = state_file.display(),
        source = core.token_source
    );
    let _ = std::io::stdout().flush();

    // Resume persisted queued turns before accepting new connections.
    let queued_sessions = {
        let store = core.store.lock().unwrap_or_else(|e| e.into_inner());
        store.queued_sessions()
    };
    for sid in queued_sessions {
        let _ = core.ensure_session_row(&sid, None, None);
        core.ensure_worker(&sid);
    }

    for stream in listener.incoming() {
        if core.shutting_down.load(Ordering::SeqCst) {
            break;
        }
        match stream {
            Ok(s) => {
                let core = core.clone();
                let _ = std::thread::Builder::new()
                    .name("serve-conn".to_string())
                    .spawn(move || handle_conn(s, core));
            }
            Err(_) => continue,
        }
    }
    core.shutting_down.store(true, Ordering::SeqCst);
    core.wait_workers_idle(Duration::from_secs(2));
    let _ = std::fs::remove_file(&core.state_file);
    Ok(())
}
