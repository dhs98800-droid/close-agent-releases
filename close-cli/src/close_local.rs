//! v5.0.0 — local, GUI-free execution backend for Close mode.
//!
//! Close mode used to run only inside the desktop process: `close_plan` /
//! `close_dispatch` / `close_stop` sent `AgentCommand`s over
//! `ServerState::command_tx`, and `close close` / `close item dispatch` talked
//! HTTP to the app's `runtime.json`. A CLI or TUI process has no consumer on
//! that channel, so Close could not run without the GUI.
//!
//! This module installs a [`LocalCloseRuntime`] into `close_gui::close_ops`
//! (the pluggable backend slot). It executes each dispatched item task as one
//! headless turn in a background thread, settles the task row in the shared
//! SQLite store, runs the advisory review and the one completion-summary turn
//! on the owning Close session, and honours per-session cancellation both
//! in-process (cancel flag) and across processes (the worker polls the task
//! row's status in the shared store, so `close item stop-all` in another
//! process stops it).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use close_gui::close_ops::{self, LocalCloseRuntime as CloseRuntimeBackend, LocalTaskRequest};
use close_gui::db::Db;
use close_gui::items;
use parking_lot::Mutex;

use crate::headless::{self, RunEvent, SessionTarget, TurnOptions};

/// Environment variable carrying a serialized [`DetachedTaskSpec`] to a
/// detached local worker process. Internal: never a CLI surface.
pub const DETACHED_ENV: &str = "CLOSE_LOCAL_TASK_SPEC";

struct Inner {
    /// Worker turns (tasks + summary turns).
    workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
    /// Off-thread review/verdict work.
    aux: Mutex<Vec<std::thread::JoinHandle<()>>>,
    /// session id -> cancel flag for the turns owned by this process.
    cancel: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

/// The local Close runtime. Cheap to clone; all state lives in `Inner`.
#[derive(Clone)]
pub struct LocalCloseRuntime {
    inner: Arc<Inner>,
}

static INSTANCE: std::sync::OnceLock<Arc<LocalCloseRuntime>> = std::sync::OnceLock::new();

fn instance() -> Arc<LocalCloseRuntime> {
    INSTANCE
        .get_or_init(|| {
            let rt = Arc::new(LocalCloseRuntime {
                inner: Arc::new(Inner {
                    workers: Mutex::new(Vec::new()),
                    aux: Mutex::new(Vec::new()),
                    cancel: Mutex::new(HashMap::new()),
                }),
            });
            // Startup convergence: a crashed process leaves dispatched tasks in
            // queued/running/reviewing. Opening the shared store already runs
            // the sweep in Db::init; run it once more explicitly for a runtime
            // installed against an already-open database.
            if let Ok(db) = Db::open() {
                let _ = items::recover_interrupted(&db);
            }
            rt
        })
        .clone()
}

/// Register the factory close-gui's shared tool surface calls to install the
/// local backend. Safe to call any number of times.
pub fn register_factory() {
    close_ops::set_local_runtime_factory(|| instance() as Arc<dyn CloseRuntimeBackend>);
}

/// Ensure the local runtime exists AND is installed into close-gui's slot.
pub fn ensure_installed() -> Arc<LocalCloseRuntime> {
    register_factory();
    let rt = instance();
    close_ops::install_local_runtime(rt.clone());
    rt
}

/// Wait until every turn/review this process started has finished.
pub fn wait_all() {
    ensure_installed().wait_all();
}

fn pick_cwd(raw: &str) -> PathBuf {
    let p = raw.trim();
    if !p.is_empty() {
        let pb = PathBuf::from(p);
        if pb.is_dir() {
            return pb;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn noop_emit() -> Arc<dyn Fn(RunEvent) + Send + Sync> {
    Arc::new(|_| {})
}

fn spawn_stop_watcher(
    session_id: String,
    cancel: Arc<AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    let db = Db::open().ok()?;
    std::thread::Builder::new()
        .name("close-local-watch".to_string())
        .spawn(move || loop {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            // Cross-process stop: `close item stop-all` / `close_stop` move the
            // row to stopped in the shared store; detect it and cancel the turn.
            if let Ok(Some(status)) = items::task_status_for(&db, &session_id) {
                if status == items::TASK_STOPPED {
                    cancel.store(true, Ordering::Relaxed);
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        })
        .ok()
}

impl LocalCloseRuntime {
    /// Total time spent waiting for queued background work of this process.
    pub fn wait_all(&self) {
        loop {
            let workers: Vec<_> = {
                let mut g = self.inner.workers.lock();
                std::mem::take(&mut *g)
            };
            for h in workers {
                let _ = h.join();
            }
            let aux: Vec<_> = {
                let mut g = self.inner.aux.lock();
                std::mem::take(&mut *g)
            };
            for h in aux {
                let _ = h.join();
            }
            let more = !self.inner.workers.lock().is_empty() || !self.inner.aux.lock().is_empty();
            if !more {
                break;
            }
        }
    }

    /// Is this process running a turn for `session_id`?
    pub fn owns_session(&self, session_id: &str) -> bool {
        self.inner.cancel.lock().contains_key(session_id)
    }

    /// Request cancellation of one worker session owned by this process.
    pub fn cancel_session(&self, session_id: &str) -> bool {
        match self.inner.cancel.lock().get(session_id) {
            Some(flag) => {
                flag.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    fn track_worker(&self, handle: std::thread::JoinHandle<()>) {
        self.inner.workers.lock().push(handle);
    }

    fn track_aux(&self, handle: std::thread::JoinHandle<()>) {
        self.inner.aux.lock().push(handle);
    }

    /// Run one worker turn to completion, settle its task row, and start the
    /// review/summary pipeline when it completed.
    fn run_task_turn(&self, req: LocalTaskRequest, cancel: Arc<AtomicBool>) {
        let db = match Db::open() {
            Ok(db) => db,
            Err(e) => {
                tracing::warn!(error = %e, session = %req.session_id, "local Close worker: database open failed");
                self.inner.cancel.lock().remove(&req.session_id);
                return;
            }
        };
        // queued -> running, the same transition the GUI runtime performs.
        let _ = items::mark_task_running(&db, &req.session_id);
        let watcher = spawn_stop_watcher(req.session_id.clone(), cancel.clone());
        let title: String = format!("[Close] {}", req.title).chars().take(80).collect();
        let opts = TurnOptions {
            cwd: pick_cwd(&req.cwd),
            task: req.prompt.clone(),
            session: SessionTarget::Ensure {
                id: req.session_id.clone(),
                title: Some(title),
            },
            provider: "auto".to_string(),
            steps: 30,
            ..Default::default()
        };
        let result = headless::run_turn(&opts, noop_emit(), cancel.clone());
        let was_cancelled = cancel.load(Ordering::Relaxed);
        // stop the watcher (reusing the flag as its exit signal).
        cancel.store(true, Ordering::Relaxed);
        if let Some(h) = watcher {
            let _ = h.join();
        }
        self.inner.cancel.lock().remove(&req.session_id);
        let (status, answer) = match result {
            Ok(turn) => (
                if turn.cancelled || was_cancelled {
                    "cancelled"
                } else {
                    "completed"
                },
                turn.answer.clone(),
            ),
            Err(e) => (
                if was_cancelled { "cancelled" } else { "failed" },
                format!("{e:#}"),
            ),
        };
        self.settle_and_review(&db, &req, status, &answer);
    }

    fn settle_and_review(
        &self,
        db: &Db,
        req: &LocalTaskRequest,
        status: &str,
        answer: &str,
    ) {
        let item_id = match items::settle_task(db, &req.session_id, status, answer) {
            Ok(Some(id)) => id,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(error = %e, session = %req.session_id, "local Close worker: settle failed");
                return;
            }
        };
        // v1.6.1 parity: fold the finished worker back into the Close chat.
        if let Ok(Some(owner)) = items::owner_for_item(db, &item_id) {
            if !owner.trim().is_empty() {
                let title = items::task_title_for(db, &req.session_id)
                    .unwrap_or_else(|| "task".to_string());
                let card =
                    close_gui::runtime::close_task_card(&title, status, &req.session_id, answer);
                let ts = close_gui::now_iso();
                if let Err(e) = db.add_message(&owner, "assistant", &card, None, &ts) {
                    tracing::warn!(error = %e, "local Close worker: failed to fold task card");
                }
                let _ = db.touch_session(&owner, &ts);
            }
        }
        if status != "completed" {
            return;
        }
        // Review + completion-summary run off this thread, like the GUI.
        let this = self.clone();
        let item_id = item_id.clone();
        let sid = req.session_id.clone();
        let contract = req.prompt.clone();
        let answer = answer.to_string();
        match std::thread::Builder::new()
            .name("close-local-review".to_string())
            .spawn(move || this.review_and_summarize(&item_id, &sid, &contract, &answer))
        {
            Ok(h) => self.track_aux(h),
            Err(e) => tracing::warn!(error = %e, "local Close reviewer failed to start"),
        }
    }

    fn review_and_summarize(
        &self,
        item_id: &str,
        session_id: &str,
        contract: &str,
        answer: &str,
    ) {
        let db = match Db::open() {
            Ok(db) => db,
            Err(e) => {
                tracing::warn!(error = %e, item = %item_id, "local Close review: database open failed");
                return;
            }
        };
        let _ = items::set_task_reviewing(&db, session_id);
        let item_title = items::get_item(&db, item_id)
            .ok()
            .flatten()
            .map(|d| d.item.title)
            .unwrap_or_default();
        let task_title =
            items::task_title_for(&db, session_id).unwrap_or_else(|| "task".to_string());
        let (text, model) = items::review_answer(&item_title, &task_title, contract, answer);
        let note = match model {
            Some(m) => format!("Review ({m}): {text}"),
            None => text,
        };
        if let Err(e) = items::append_brief(&db, item_id, &format!("Review verdict: {note}")) {
            tracing::warn!(error = %e, "local Close review: failed to append the brief");
        }
        let _ = items::finish_review(&db, session_id);
        let owner = match items::take_summary_token(&db, item_id) {
            Ok(Some(owner)) => owner,
            _ => return,
        };
        if let Err(e) = self.start_summary_thread(&owner) {
            let _ = items::release_summary_token(&db, item_id);
            tracing::warn!(error = %e, item = %item_id, "local Close summary turn failed to start; token released");
        }
    }

    fn start_summary_thread(&self, owner_session: &str) -> anyhow::Result<()> {
        let this = self.clone();
        let owner = owner_session.to_string();
        let handle = std::thread::Builder::new()
            .name("close-local-summary".to_string())
            .spawn(move || this.run_summary_turn(&owner))
            .map_err(|e| anyhow::anyhow!("could not start local Close summary turn: {e}"))?;
        self.track_worker(handle);
        Ok(())
    }

    fn run_summary_turn(&self, owner_session: &str) {
        let opts = TurnOptions {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            task: close_ops::SUMMARY_PROMPT.to_string(),
            session: SessionTarget::Ensure {
                id: owner_session.to_string(),
                title: None,
            },
            provider: "auto".to_string(),
            steps: 30,
            ..Default::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let result = headless::run_turn(&opts, noop_emit(), cancel);
        let ok = matches!(&result, Ok(turn) if !turn.cancelled);
        if !ok {
            if let Ok(db) = Db::open() {
                if let Ok(Some(item)) = items::item_for_session(&db, owner_session) {
                    let _ = items::release_summary_token(&db, &item.id);
                }
            }
            match result {
                Ok(_) => tracing::warn!(session = %owner_session, "local Close summary turn was cancelled; token released"),
                Err(e) => tracing::warn!(error = %e, session = %owner_session, "local Close summary turn failed; token released"),
            }
        }
    }
}

impl LocalCloseRuntime {
    fn dispatch_task_inner(&self, req: LocalTaskRequest) -> anyhow::Result<()> {
        let cancel = Arc::new(AtomicBool::new(false));
        self.inner
            .cancel
            .lock()
            .insert(req.session_id.clone(), cancel.clone());
        let this = self.clone();
        let sid = req.session_id.clone();
        let handle = match std::thread::Builder::new()
            .name("close-local-task".to_string())
            .spawn(move || this.run_task_turn(req, cancel))
        {
            Ok(h) => h,
            Err(e) => {
                self.inner.cancel.lock().remove(&sid);
                return Err(anyhow::anyhow!("could not start local Close worker: {e}"));
            }
        };
        self.track_worker(handle);
        Ok(())
    }
}

impl CloseRuntimeBackend for LocalCloseRuntime {
    fn dispatch_task(&self, req: LocalTaskRequest) -> anyhow::Result<()> {
        self.dispatch_task_inner(req)
    }

    fn cancel_session(&self, session_id: &str) -> bool {
        match self.inner.cancel.lock().get(session_id) {
            Some(flag) => {
                flag.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    fn start_summary(&self, owner_session: &str) -> anyhow::Result<()> {
        self.start_summary_thread(owner_session)
    }
}

// ---------------------------------------------------------------------------
// Helpers used by the CLI commands
// ---------------------------------------------------------------------------

/// Open the latest Close conversation (or create one with `fresh`), using the
/// same rows and defaults as the GUI's POST /api/close/session.
pub fn open_close_session(db: &Db, fresh: bool) -> anyhow::Result<String> {
    if !fresh {
        if let Some(id) = db.latest_close_session()? {
            return Ok(id);
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let ts = close_gui::now_iso();
    db.create_session_kind(&id, "Close", &ts, "close")?;
    Ok(id)
}

/// Run one goal turn in the Close conversation (local, no HTTP/GUI).
pub fn run_close_goal(session_id: &str, goal: &str) -> anyhow::Result<headless::TurnResult> {
    let _ = ensure_installed();
    let opts = TurnOptions {
        cwd: std::env::current_dir()?,
        task: goal.to_string(),
        session: SessionTarget::Resume(session_id.to_string()),
        provider: "auto".to_string(),
        steps: 30,
        ..Default::default()
    };
    let cancel = Arc::new(AtomicBool::new(false));
    headless::run_turn(&opts, noop_emit(), cancel)
}

/// The last non-empty assistant message of a session, read from the shared DB.
pub fn last_assistant_message(db: &Db, session_id: &str) -> Option<String> {
    let rows = db.list_messages(session_id).ok()?;
    rows.into_iter()
        .rev()
        .find(|m| m.role == "assistant" && !m.content.trim().is_empty())
        .map(|m| m.content)
}

/// Dispatch one item task into this process (used by `close item dispatch
/// --wait`). The task row and worker session must already exist.
pub fn dispatch_local_task(req: LocalTaskRequest) -> anyhow::Result<()> {
    let rt = ensure_installed();
    rt.dispatch_task_inner(req)
}

/// Cancel a task owned by another process by marking its row stopped in the
/// shared store (the owning process polls it). Used as a belt-and-braces path
/// when `cancel_session` reports the session is not local.
pub fn mark_stopped_note(db: &Db, session_id: &str, note: &str) -> anyhow::Result<bool> {
    items::mark_task_stopped_now(db, session_id, note)
}

// ---------------------------------------------------------------------------
// Detached worker process (local `close item dispatch` without --wait)
// ---------------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize)]
struct DetachedTaskSpec {
    session_id: String,
    title: String,
    prompt: String,
    cwd: String,
}

/// Child-process entry: run one already-dispatched task and exit. Called from
/// `main()` when [`DETACHED_ENV`] is set, before argument parsing.
pub fn run_detached_worker_from_env() -> anyhow::Result<()> {
    close_core::tool_surface::set_run_surface(close_core::tool_surface::RunSurface::Cli);
    let raw = std::env::var(DETACHED_ENV)
        .map_err(|_| anyhow::anyhow!("{DETACHED_ENV} is not set"))?;
    let spec: DetachedTaskSpec = serde_json::from_str(&raw)
        .map_err(|e| anyhow::anyhow!("invalid {DETACHED_ENV}: {e}"))?;
    let db = Db::open()?;
    // This process now owns the row: the parent updates owner_pid right after
    // spawning us, and we repeat it so the startup sweep never treats the row
    // as orphaned while we run.
    let _ = items::set_task_owner_pid(&db, &spec.session_id, std::process::id() as i64);
    let rt = ensure_installed();
    let cancel = Arc::new(AtomicBool::new(false));
    rt.inner
        .cancel
        .lock()
        .insert(spec.session_id.clone(), cancel.clone());
    let req = LocalTaskRequest {
        item_id: String::new(),
        session_id: spec.session_id,
        title: spec.title,
        goal: String::new(),
        note: String::new(),
        instructions: String::new(),
        cwd: spec.cwd,
        prompt: spec.prompt,
    };
    rt.run_task_turn(req, cancel);
    rt.wait_all();
    Ok(())
}

/// Spawn a detached local worker process for one dispatched task. Returns the
/// child pid; the task row's owner_pid is moved to it immediately so a startup
/// sweep in the child (or another process) leaves it alone.
pub fn spawn_detached_task(
    session_id: &str,
    title: &str,
    prompt: &str,
    cwd: &str,
) -> anyhow::Result<u32> {
    let exe = std::env::current_exe()?;
    let spec = DetachedTaskSpec {
        session_id: session_id.to_string(),
        title: title.to_string(),
        prompt: prompt.to_string(),
        cwd: cwd.to_string(),
    };
    let child = std::process::Command::new(exe)
        .env(DETACHED_ENV, serde_json::to_string(&spec)?)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| anyhow::anyhow!("could not start the local Close worker process: {e}"))?;
    let pid = child.id();
    if let Ok(db) = Db::open() {
        let _ = items::set_task_owner_pid(&db, session_id, pid as i64);
    }
    Ok(pid)
}
