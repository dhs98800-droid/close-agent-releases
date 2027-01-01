//! Shared server state: event broadcast, command channel, state snapshot,
//! the `ask_user` one-shots, and the SQLite-backed session store.
//!
//! v1.0.125: `pending_confirms` / `pending_overrides` are gone. A confirmation
//! is no longer state OUTSIDE the conversation — it is a tool result the model
//! reads (see `close_core::confirm`). `ask_user` remains because its answer was
//! always a tool return value.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::{broadcast, mpsc};

use crate::db::Db;
use crate::dto::{AgentMode, AgentStateSnapshot, HistoryEntry};
use crate::events::AgentEvent;

/// Command sent to the runtime worker.
#[derive(Debug)]
pub enum AgentCommand {
    Chat {
        task_id: String,
        session_id: String,
        input: String,
        mode: AgentMode,
        attachments: Vec<crate::dto::AttachmentRef>,
        /// v3.0.6 (I-27): true when this text is ALREADY a row in the
        /// transcript (a steer the user sent while another turn held the
        /// conversation was persisted when it was queued). The turn then must
        /// not write the same user message a second time — that produced two
        /// identical bubbles in a replayed transcript.
        already_persisted: bool,
    },
    Cancel,
    /// G3: cancel ONE session (leaves other concurrently-running sessions alone).
    CancelSession {
        session: String,
    },
    /// P27: rebuild the provider registry from ~/.close-code/config.toml so
    /// settings/profile edits take effect without restarting the app.
    ReloadProviders,
    /// v3.0 P2: the model opened a fresh context window. Carry the handoff note
    /// and the conversation it came from, so the runtime can create the new
    /// session and the UI can switch to it.
    NewContextWindow {
        handoff: String,
        from_session: String,
    },
}

/// One parked `ask_user` question: the sender that unblocks the waiting tool
/// thread, plus the conversation it was asked in.
///
/// v3.0.6 (I-02): the session is part of the record because "Stop this
/// conversation" has to drop exactly that conversation's parked questions. The
/// map used to be keyed by ask id alone, so the per-session cancel path could
/// not tell which senders belonged to the stopped session. It left them alive,
/// the tool thread stayed blocked in `rx.recv()` (no timeout exists there), the
/// turn never ended, and every later message in that conversation was queued as
/// a steer that never ran — unrecoverable without restarting the process.
pub struct PendingAsk {
    /// Conversation that asked. Empty only when the caller could not name one.
    pub session: String,
    /// Dropping this sender closes the channel, which is how the waiting
    /// `ask_user` call learns the question is gone.
    pub tx: std::sync::mpsc::Sender<String>,
}

/// One queued steer message: the text PLUS what was attached to it, and
/// whether the queueing path already wrote the user row.
///
/// v3.0.11 (audit C2): the queue used to be `(String, String)` — session + text
/// only — so a message sent with attachments while the conversation was busy
/// lost them entirely: the user row was saved without them and the follow-up
/// turn ran with no attachment note. `persisted` records whether a user row
/// exists (only possible when the conversation id was non-empty), so the
/// auto-run turn writes it exactly once.
#[derive(Debug, Clone)]
pub struct SteerMessage {
    pub session: String,
    pub text: String,
    pub attachments: Vec<crate::dto::AttachmentRef>,
    pub persisted: bool,
}

/// v3.2: browser-facing trust fence and advertised URL for close web.
#[derive(Clone, Debug, Default)]
pub struct WebGuard {
    /// Extra authorities the /api Host fence accepts (host or host:port).
    pub trusted_hosts: Vec<String>,
    /// Advertised HTTP(S) root (display only; grants no trust).
    pub public_url: Option<String>,
    /// Whether the listener terminates TLS.
    pub tls: bool,
    /// Explicit test-only exemption for the Host fence (P2-2). Production
    /// startup leaves this false; only test-oriented constructors set it, and
    /// the fence still rejects missing/empty Host when it is false.
    pub allow_missing_host: bool,
}

/// One short-lived, single-use capability for `GET /api/asset?path=…`.
///
/// P2-3: the master API token no longer rides in an image URL (WebView
/// history, screenshots, logs). The WebView asks an authenticated endpoint for
/// a token bound to one path, then spends it on exactly one request.
#[derive(Clone, Debug)]
pub struct AssetToken {
    pub path: String,
    pub expires: std::time::Instant,
}

/// Lifetime of a minted asset token (120 seconds).
pub const ASSET_TOKEN_TTL: std::time::Duration = std::time::Duration::from_secs(120);

/// Shared state for the server and the runtime worker.
/// v5.3.1: the last Cruise chain outcome kept for one conversation, so a
/// freshly opened window still shows why the chain ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CruiseLastOutcome {
    /// Stable machine-readable code: "completed", "no_progress",
    /// "max_continuations", "token_budget", "failed", "blocked", "cancelled",
    /// "stopped", "worker_unavailable".
    pub code: String,
    /// Guardrail sentence (English ASCII) when there is one.
    pub message: Option<String>,
    /// Automatic rounds started in that chain.
    pub round: u32,
}

/// v5.3.1: one conversation's Cruise state as the REST API and the UI see it.
#[derive(Debug, Clone)]
pub struct CruiseStatus {
    pub enabled: bool,
    /// "off" | "on" (armed) | "cruising" | "paused".
    pub phase: &'static str,
    /// Automatic round in flight right now (0 when not cruising).
    pub round: u32,
    /// Rounds of the last or current chain.
    pub last_round: u32,
    pub stalls: u32,
    pub tokens_used: u64,
    pub elapsed_secs: u64,
    pub last: Option<CruiseLastOutcome>,
}

/// v5.3.1: the Cruise guardrails in force right now, read from the same
/// [tools] cruise_* settings the terminal worker reads. Cached per process by
/// Config::load_user_config, so reading it at each round boundary is cheap.
pub fn cruise_limits_now() -> close_core::cruise::CruiseLimits {
    close_core::config::Config::load_user_config()
        .unwrap_or_else(|_| close_core::config::Config::load_auto())
        .tools
        .cruise_limits()
}

pub struct ServerState {
    pub event_tx: broadcast::Sender<AgentEvent>,
    pub command_tx: mpsc::UnboundedSender<AgentCommand>,
    pub snapshot: Arc<Mutex<AgentStateSnapshot>>,
    /// P16: pending ask_user one-shots: ask_id -> the parked question.
    ///
    /// v1.0.125: `pending_confirms` and `pending_overrides` were DELETED. They
    /// were the two confirmation channels whose `let _ = tx.send(...)` sites
    /// could drop a user's decision silently (a ghost approval). `ask_user`
    /// stays: its answer is a tool RETURN VALUE, i.e. the decision already lives
    /// in the conversation — the pattern this release makes the only one.
    ///
    /// v3.0.6 (I-02): the value carries its CONVERSATION, not only the sender.
    /// See [`PendingAsk`] for why.
    pub pending_asks: Arc<Mutex<HashMap<String, PendingAsk>>>,
    /// v1.0.126: call_id -> approval_id for the live wait. Used only to clear
    /// the top-bar hint when the call finishes; the decision itself lives in
    /// `close_core::approval`.
    pub approval_by_call: Arc<Mutex<HashMap<String, String>>>,
    /// v3.0.6 (I-09): which conversations have a LIVE turn, and the task id
    /// running it. Keyed by scope (the session id, or the task id when a caller
    /// named no conversation).
    ///
    /// The single `snapshot` describes "the newest turn in this process", which
    /// is not the same question: with two conversations running, A finishing
    /// flipped the global status to `completed` while B was still streaming, so
    /// the Stop button answered 409 `no_active_task` for a task that was right
    /// there. Concurrency is real (the kernel hands out one token per session),
    /// so the truth has to be per-session.
    pub running_turns: Arc<Mutex<HashMap<String, String>>>,
    /// P25 task 4: FIFO queue of messages sent while the agent is busy.
    /// Session-scoped so a steer never leaks into another conversation. The
    /// runtime's steer-poll drains one per turn boundary for the CURRENT
    /// session; cross-session items wait and auto-run afterwards. Each entry
    /// carries its attachments and whether its user row is already persisted.
    pub steer_queue: Arc<Mutex<VecDeque<SteerMessage>>>,
    /// SQLite-backed store for sessions + messages (P2 task 1).
    pub db: Arc<Db>,
    /// The currently active session id (used to scope history reads/writes).
    pub active_session: Arc<Mutex<String>>,
    /// P14 task 4: timestamp of the last model/tool activity (for the stuck
    /// watchdog). Updated by the runtime on any assistant/tool event.
    pub last_activity: Arc<Mutex<std::time::Instant>>,
    /// v1.0.128: how many tool calls are executing RIGHT NOW. The stuck
    /// watchdog must not call a long `cargo build` / `sleep 600` a "model
    /// timeout": while a tool is active, the model is not the one being waited
    /// on. The approval wait also counts as an active tool (the tool thread is
    /// parked), so a 10-minute card never looks like a dead model.
    pub active_tools: Arc<Mutex<HashMap<String, usize>>>,
    /// P28: per-session reasoning override (None = follow profile resolution).
    /// The chat header toggle writes here; the next task run consumes it.
    pub session_reasoning: Arc<Mutex<HashMap<String, Option<bool>>>>,
    /// v5.3.1: task ids scheduled as synthetic Cruise continuations. A Chat
    /// command carrying one of these ids is dropped (never queued as a steer)
    /// when Cruise was switched off or the session became busy.
    ///
    /// The chain itself (round, stalls, tokens, elapsed, last outcome) is
    /// persisted in the `cruise_chains` table; there is no second copy here.
    pub cruise_pending: Arc<Mutex<std::collections::HashSet<String>>>,
    /// v3.0.6: `session id -> the tool names whose schemas are already loaded`.
    ///
    /// The GUI builds one `Agent` per turn, so the Agent's own `loaded_tools`
    /// died at every turn boundary and the manual's "a looked-up schema stays
    /// loaded for the rest of the task" was only true inside one turn. The
    /// runtime hands the SAME set to each turn of a session, which is the
    /// smallest change that makes the promise true (and keeps a fresh
    /// conversation at the small index-only surface).
    pub session_loaded_tools:
        Arc<Mutex<HashMap<String, Arc<parking_lot::RwLock<std::collections::HashSet<String>>>>>>,
    /// v1.0.107: embedded workspace runtime (content origin, roots, tool
    /// bridge one-shots). See `crate::workspace`.
    pub workspace: Arc<crate::workspace::WorkspaceRuntime>,
    /// H1: per-process random API token. The Tauri shell injects it into the
    /// WebView via initialization_script (window.__API_TOKEN__); every API call
    /// must present it (Authorization header, or ?token= for the SSE stream).
    /// Protects the localhost HTTP API from malicious local processes/web pages.
    pub api_token: String,
    /// v3.2: web host fence + advertised URL (close web).
    pub web_guard: Arc<parking_lot::RwLock<WebGuard>>,
    /// P2-3: short-lived single-use tokens for `/api/asset` (token -> path+expiry).
    pub asset_tokens: Arc<Mutex<HashMap<String, AssetToken>>>,
    /// v1.3.5: the self-updater. One instance per server: it owns the state
    /// machine, the download progress and the staged package, so two clicks
    /// cannot start two installs.
    pub update: Arc<close_core::update::Service>,
    /// v3.0.11 (audit P2-12): when the last "write did not land" banner was
    /// broadcast, in epoch millis. Per-state instead of a process-global static
    /// so a fresh server is not silenced by another instance's recent warning.
    last_write_failure_ms: std::sync::atomic::AtomicU64,
}

impl ServerState {
    pub fn new(event_tx: broadcast::Sender<AgentEvent>, command_tx: mpsc::UnboundedSender<AgentCommand>) -> anyhow::Result<Self> {
        Self::new_with_token(event_tx, command_tx, generate_api_token())
    }

    /// Constructor with an explicit per-process API token (H1).
    pub fn new_with_token(
        event_tx: broadcast::Sender<AgentEvent>,
        command_tx: mpsc::UnboundedSender<AgentCommand>,
        api_token: String,
    ) -> anyhow::Result<Self> {
        let db = Db::open()?;
        // On startup, load the most recently updated session (if any).
        let active = db.list_sessions()?.into_iter().next().map(|s| s.id).unwrap_or_default();
        // I5: no approval survives a restart. Rewrite any row a previous
        // process left waiting; the card then says "expired (restart)".
        if let Err(e) = db.invalidate_stale_approvals() {
            tracing::warn!(error = %e, "failed to invalidate stale approvals");
        }
        // v5.3.1: a Cruise round that was running when the process died was
        // not a user choice; it becomes a paused chain the user can resume.
        if let Err(e) = db.recover_cruise_chains() {
            tracing::warn!(error = %e, "failed to recover running Cruise chains");
        }
        Ok(Self {
            event_tx,
            command_tx,
            snapshot: Arc::new(Mutex::new(AgentStateSnapshot::default())),
            pending_asks: Arc::new(Mutex::new(HashMap::new())),
            approval_by_call: Arc::new(Mutex::new(HashMap::new())),
            steer_queue: Arc::new(Mutex::new(VecDeque::new())),
            db: Arc::new(db),
            active_session: Arc::new(Mutex::new(active)),
            last_activity: Arc::new(Mutex::new(std::time::Instant::now())),
            active_tools: Arc::new(Mutex::new(HashMap::new())),
            session_reasoning: Arc::new(Mutex::new(HashMap::new())),
            session_loaded_tools: Arc::new(Mutex::new(HashMap::new())),
            cruise_pending: Arc::new(Mutex::new(std::collections::HashSet::new())),
            running_turns: Arc::new(Mutex::new(HashMap::new())),
            workspace: Arc::new(crate::workspace::WorkspaceRuntime::new()),
            update: close_core::update::Service::new(close_core::update::UpdatePaths::global()),
            last_write_failure_ms: std::sync::atomic::AtomicU64::new(0),
            api_token,
            asset_tokens: Arc::new(Mutex::new(HashMap::new())),
            web_guard: Arc::new(parking_lot::RwLock::new(WebGuard::default())),
        })
    }

    /// Create the state with an explicit DB path (for tests).
    pub fn new_with_db(
        event_tx: broadcast::Sender<AgentEvent>,
        command_tx: mpsc::UnboundedSender<AgentCommand>,
        db: Db,
    ) -> Self {
        Self::new_with_db_and_token(event_tx, command_tx, db, generate_api_token())
    }

    /// Test helper with both an explicit DB and token.
    pub fn new_with_db_and_token(
        event_tx: broadcast::Sender<AgentEvent>,
        command_tx: mpsc::UnboundedSender<AgentCommand>,
        db: Db,
        api_token: String,
    ) -> Self {
        let active = db.list_sessions().unwrap_or_default().into_iter().next().map(|s| s.id).unwrap_or_default();
        if let Err(e) = db.invalidate_stale_approvals() {
            tracing::warn!(error = %e, "failed to invalidate stale approvals");
        }
        if let Err(e) = db.recover_cruise_chains() {
            tracing::warn!(error = %e, "failed to recover running Cruise chains");
        }
        let state = Self {
            event_tx,
            command_tx,
            snapshot: Arc::new(Mutex::new(AgentStateSnapshot::default())),
            pending_asks: Arc::new(Mutex::new(HashMap::new())),
            approval_by_call: Arc::new(Mutex::new(HashMap::new())),
            steer_queue: Arc::new(Mutex::new(VecDeque::new())),
            db: Arc::new(db),
            active_session: Arc::new(Mutex::new(active)),
            last_activity: Arc::new(Mutex::new(std::time::Instant::now())),
            active_tools: Arc::new(Mutex::new(HashMap::new())),
            session_reasoning: Arc::new(Mutex::new(HashMap::new())),
            session_loaded_tools: Arc::new(Mutex::new(HashMap::new())),
            cruise_pending: Arc::new(Mutex::new(std::collections::HashSet::new())),
            running_turns: Arc::new(Mutex::new(HashMap::new())),
            workspace: Arc::new(crate::workspace::WorkspaceRuntime::new()),
            update: close_core::update::Service::new(close_core::update::UpdatePaths::global()),
            last_write_failure_ms: std::sync::atomic::AtomicU64::new(0),
            api_token,
            asset_tokens: Arc::new(Mutex::new(HashMap::new())),
            web_guard: Arc::new(parking_lot::RwLock::new(WebGuard::default())),
        };
        // Test-oriented constructor: explicitly exempt from the missing-Host
        // rejection so tower `oneshot` tests need no Host header. Production
        // (`new_with_token`) never takes this path (P2-2).
        let mut state = state;
        state.web_guard.write().allow_missing_host = true;
        state
    }

    /// Headless state for the CLI and the TUI: the same SQLite store and the
    /// same shared tool surface as the desktop runtime, without web-server
    /// side effects.
    ///
    /// * It deliberately does NOT call `invalidate_stale_approvals`: that rule
    ///   is about the GUI restarting, and a terminal command must never rewrite
    ///   an approval card a running desktop window is still showing.
    /// * No conversation is selected at construction. The caller names the turn's
    ///   session with `set_active_session` / `close_ops::set_turn_session`, so a
    ///   headless run never silently reads the most recent conversation.
    pub fn headless(db: Db) -> Self {
        let (event_tx, _event_rx) = broadcast::channel(256);
        let (command_tx, _command_rx) = mpsc::unbounded_channel();
        if let Err(e) = db.recover_cruise_chains() {
            tracing::warn!(error = %e, "failed to recover running Cruise chains");
        }
        Self {
            event_tx,
            command_tx,
            snapshot: Arc::new(Mutex::new(AgentStateSnapshot::default())),
            pending_asks: Arc::new(Mutex::new(HashMap::new())),
            approval_by_call: Arc::new(Mutex::new(HashMap::new())),
            steer_queue: Arc::new(Mutex::new(VecDeque::new())),
            db: Arc::new(db),
            active_session: Arc::new(Mutex::new(String::new())),
            last_activity: Arc::new(Mutex::new(std::time::Instant::now())),
            active_tools: Arc::new(Mutex::new(HashMap::new())),
            session_reasoning: Arc::new(Mutex::new(HashMap::new())),
            session_loaded_tools: Arc::new(Mutex::new(HashMap::new())),
            cruise_pending: Arc::new(Mutex::new(std::collections::HashSet::new())),
            running_turns: Arc::new(Mutex::new(HashMap::new())),
            workspace: Arc::new(crate::workspace::WorkspaceRuntime::new()),
            update: close_core::update::Service::new(close_core::update::UpdatePaths::global()),
            last_write_failure_ms: std::sync::atomic::AtomicU64::new(0),
            api_token: String::new(),
            asset_tokens: Arc::new(Mutex::new(HashMap::new())),
            web_guard: Arc::new(parking_lot::RwLock::new(WebGuard::default())),
        }
    }

    /// P2-3: mint a short-lived single-use token bound to one raw asset path.
    pub fn mint_asset_token(&self, path: &str) -> (String, u64) {
        let token = format!("{}{}", generate_api_token(), generate_api_token());
        let now = std::time::Instant::now();
        let mut map = self.asset_tokens.lock();
        map.retain(|_, v| v.expires > now);
        map.insert(
            token.clone(),
            AssetToken { path: path.to_string(), expires: now + ASSET_TOKEN_TTL },
        );
        (token, ASSET_TOKEN_TTL.as_millis() as u64)
    }

    /// P2-3: spend a one-time asset token. True only when it exists, has not
    /// expired, and was minted for exactly this path.
    pub fn consume_asset_token(&self, token: &str, path: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        let now = std::time::Instant::now();
        let mut map = self.asset_tokens.lock();
        let ok = map
            .get(token)
            .map(|e| e.expires > now && e.path == path)
            .unwrap_or(false);
        if ok {
            map.remove(token);
        }
        ok
    }

    /// v3.0.6: the shared "schemas already on the wire" set for one session.
    ///
    /// First call for a session creates it; every later turn of the same
    /// session gets the same `Arc`, so `tool_help` on turn 3 is still in force
    /// on turn 4 without another discovery round trip.
    pub fn loaded_tools_for(
        &self,
        session: &str,
    ) -> Arc<parking_lot::RwLock<std::collections::HashSet<String>>> {
        let mut map = self.session_loaded_tools.lock();
        map.entry(session.to_string())
            .or_insert_with(|| Arc::new(parking_lot::RwLock::new(std::collections::HashSet::new())))
            .clone()
    }

    /// v1.0.126: rewrite the tool row to `awaiting_approval` and remember the
    /// approval for the top bar. Called by the task's approval router AFTER the
    /// row was created by `on_tool_start`, so a reload can rebuild the card.
    pub fn mark_tool_awaiting_approval(
        &self,
        session: &str,
        row_id: i64,
        view: &close_core::approval::ApprovalView,
    ) {
        let meta = serde_json::json!([{
            "name": view.tool,
            "status": "awaiting_approval",
            "output_truncated": format!("args={} | waiting for approval", tool_args_short(&view.args_json)),
            "call_id": view.tool_call_id,
            "args": view.args_json,
            "approval": {
                "approval_id": view.approval_id,
                "preview": {
                    "affected_count": view.preview.affected_count,
                    "bytes": view.preview.bytes,
                    "targets": view.preview.targets,
                },
                "risk_class": view.risk_class,
                "expires_at": view.expires_at,
                "expires_at_iso": view.expires_at_iso,
            },
        }]);
        if row_id > 0 && !session.is_empty() {
            if let Err(e) = self
                .db
                .update_tool_message(row_id, &format!("{} awaiting_approval", view.tool), Some(&meta))
            {
                tracing::warn!(error = %e, row = row_id, "failed to persist awaiting_approval");
            }
        }
        self.approval_by_call
            .lock()
            .insert(view.tool_call_id.clone(), view.approval_id.clone());
        self.snapshot.lock().waiting_approval = Some(view.approval_id.clone());
    }

    /// Called when the parked call finishes (approved or refused). Removes the
    /// hint only if it still belongs to this call.
    pub fn finish_approval_for_call(&self, call_id: &str) {
        let approval_id = self.approval_by_call.lock().remove(call_id);
        if let Some(id) = approval_id {
            self.clear_waiting_approval(&id);
        }
    }

    /// Clear the top-bar hint once the call is over. Never touches a decision.
    pub fn clear_waiting_approval(&self, approval_id: &str) {
        let mut snap = self.snapshot.lock();
        if snap.waiting_approval.as_deref() == Some(approval_id) {
            snap.waiting_approval = None;
        }
    }

    /// v3.0.6 (I-09): a turn began in `scope` (a session id, or the task id when
    /// the caller named no session). Recorded so "is anything running?" and
    /// "is THIS conversation running?" are both answerable.
    pub fn begin_turn(&self, scope: &str, task_id: &str) {
        if scope.is_empty() {
            return;
        }
        self.running_turns
            .lock()
            .insert(scope.to_string(), task_id.to_string());
    }

    /// The turn in `scope` is over (its thread has finished persisting).
    pub fn end_turn(&self, scope: &str) {
        self.running_turns.lock().remove(scope);
    }

    /// True when this conversation has a live turn right now.
    pub fn turn_running(&self, scope: &str) -> bool {
        self.running_turns.lock().contains_key(scope)
    }

    /// True when ANY conversation has a live turn.
    pub fn any_turn_running(&self) -> bool {
        !self.running_turns.lock().is_empty()
    }

    /// The task id running in `scope`, if any.
    pub fn running_task_for(&self, scope: &str) -> Option<String> {
        self.running_turns.lock().get(scope).cloned()
    }

    /// Park one `ask_user` question against the conversation that asked it.
    pub fn park_ask(&self, ask_id: &str, session: &str, tx: std::sync::mpsc::Sender<String>) {
        self.pending_asks.lock().insert(
            ask_id.to_string(),
            PendingAsk {
                session: session.to_string(),
                tx,
            },
        );
    }

    /// Drop every parked question of ONE conversation; returns how many were
    /// released. Dropping the sender closes the channel, so the tool thread
    /// blocked in `rx.recv()` returns the "this question expired" error and the
    /// turn ends (v3.0.6, I-02: the per-session Stop used to skip this).
    pub fn drain_asks_for_session(&self, session: &str) -> usize {
        let mut map = self.pending_asks.lock();
        let ids: Vec<String> = map
            .iter()
            .filter(|(_, a)| a.session == session)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            map.remove(id);
        }
        ids.len()
    }

    /// Drop every parked question in the process (global Stop).
    pub fn drain_all_asks(&self) -> usize {
        let mut map = self.pending_asks.lock();
        let n = map.len();
        // Dropping the senders is the point: each closed channel unblocks one
        // waiting tool thread.
        map.clear();
        n
    }

    /// v1.0.128: mark one tool call as executing for this TASK. Per-task, so a
    /// long tool in conversation B cannot hide a genuinely silent model in
    /// conversation A.
    pub fn tool_started(&self, task_id: &str) {
        *self
            .active_tools
            .lock()
            .entry(task_id.to_string())
            .or_insert(0) += 1;
        *self.last_activity.lock() = std::time::Instant::now();
    }

    /// Mark one tool call as finished (ok / error / denied / timeout / cancelled
    /// all reach on_tool). Saturating, so a stray finish cannot underflow and
    /// hide a real stuck state later.
    pub fn tool_finished(&self, task_id: &str) {
        let mut map = self.active_tools.lock();
        if let Some(n) = map.get_mut(task_id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                map.remove(task_id);
            }
        }
        drop(map);
        *self.last_activity.lock() = std::time::Instant::now();
    }

    pub fn active_tool_count(&self, task_id: &str) -> usize {
        self.active_tools
            .lock()
            .get(task_id)
            .copied()
            .unwrap_or(0)
    }

    /// A task end must not leave a stale count behind (a killed thread may never
    /// reach on_tool).
    pub fn reset_active_tools(&self, task_id: &str) {
        self.active_tools.lock().remove(task_id);
    }

    /// The current active session id.
    pub fn active_session_id(&self) -> String {
        self.active_session.lock().clone()
    }

    /// P25 task 4: enqueue a user message received while the agent is running.
    /// Scoped by session so a message typed in another conversation is never
    /// injected into the currently running one.
    pub fn queue_steer(&self, session: &str, text: String) {
        self.queue_steer_message(session, text, Vec::new(), false);
    }

    /// v3.0.11 (audit C2): enqueue a steer with everything the turn needs —
    /// its attachments, and whether the user row was already persisted.
    pub fn queue_steer_message(
        &self,
        session: &str,
        text: String,
        attachments: Vec<crate::dto::AttachmentRef>,
        persisted: bool,
    ) {
        self.steer_queue.lock().push_back(SteerMessage {
            session: session.to_string(),
            text,
            attachments,
            persisted,
        });
    }

    /// P25 task 4: dequeue the next steer message for `session` (FIFO), if any.
    /// Items queued for OTHER sessions are left in place.
    pub fn pop_steer_message(&self, session: &str) -> Option<SteerMessage> {
        // v3.0.6 (I-27): this only looked at the FRONT of the queue, so with
        // [B] waiting, a steer the user sent in A sat behind it and was never
        // injected into A's turn — the `SteerQueued` event promised delivery
        // that did not happen. Remove the first entry that belongs to THIS
        // conversation.
        let mut q = self.steer_queue.lock();
        let idx = q.iter().position(|m| m.session == session)?;
        q.remove(idx)
    }

    /// Text-only view kept for callers that do not need attachments.
    pub fn pop_steer(&self, session: &str) -> Option<String> {
        self.pop_steer_message(session).map(|m| m.text)
    }

    /// Pop the front steer regardless of session (used to auto-run queued
    /// cross-session messages after the current task finishes).
    pub fn pop_any_steer_message(&self) -> Option<SteerMessage> {
        self.steer_queue.lock().pop_front()
    }

    /// Text-only view kept for existing callers/tests.
    pub fn pop_any_steer(&self) -> Option<(String, String)> {
        self.pop_any_steer_message().map(|m| (m.session, m.text))
    }

    /// v3.1.1: drop every in-memory trace of a deleted conversation.
    ///
    /// Deleting a session deleted its SQLite rows but left the per-session
    /// state maps alive: a steer queued while the turn was busy stayed in
    /// `steer_queue`, and the next task end in ANY conversation popped it,
    /// made the deleted id the active session and ran a brand-new turn on a
    /// conversation the user had just deleted. The same leak kept reasoning
    /// overrides and loaded-tool sets for every conversation ever visited.
    pub fn forget_session(&self, session: &str) {
        if session.is_empty() {
            return;
        }
        self.steer_queue.lock().retain(|m| m.session != session);
        self.session_reasoning.lock().remove(session);
        self.session_loaded_tools.lock().remove(session);
        let _ = self.db.clear_cruise_chain(session);
    }

    /// v5.3.1: a real user message starts a new Cruise chain: guard counters
    /// reset and the previous outcome line is retired. The on/off switch is
    /// untouched.
    pub fn cruise_guard_reset(&self, session: &str) {
        if session.is_empty() {
            return;
        }
        if self.db.session_cruise(session).unwrap_or(false) {
            self.cruise_save_chain(session, &crate::db::CruiseChainRow::default());
            // Tell every window the previous outcome line (for example
            // "Task finished") belongs to the old chain and is now retired.
            self.broadcast(AgentEvent::CruiseStateChanged {
                session_id: session.to_string(),
                enabled: true,
                phase: "on".to_string(),
                reason: None,
                reason_code: Some("new_task".to_string()),
                round: 0,
                tokens_used: 0,
                elapsed_secs: 0,
            });
        } else {
            let _ = self.db.clear_cruise_chain(session);
        }
    }

    fn cruise_chain_or_default(&self, session: &str) -> crate::db::CruiseChainRow {
        self.db
            .cruise_chain(session)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    fn cruise_save_chain(&self, session: &str, row: &crate::db::CruiseChainRow) {
        if let Err(e) = self.db.set_cruise_chain(session, row) {
            tracing::warn!(session = %session, error = %e, "failed to persist Cruise chain");
        }
    }

    /// v5.3.1: ask the core Cruise state machine (decide_round) what a
    /// settled round means, then write the chain record back: state, stop
    /// reason, note and the guard counters (rounds, stalls, tokens, elapsed).
    pub fn cruise_decide_round(
        &self,
        session: &str,
        limits: &close_core::cruise::CruiseLimits,
        facts: &close_core::cruise::CruiseRoundFacts,
    ) -> close_core::cruise::CruiseRoundResult {
        let mut row = self.cruise_chain_or_default(session);
        let mut guard = close_core::cruise::CruiseGuard {
            continuations: row.round,
            stalls: row.stalls,
            tokens_used: row.tokens_used,
            elapsed_ms: row.elapsed_ms,
        };
        let result = close_core::cruise::decide_round(&mut guard, limits, facts);
        row.round = guard.continuations;
        row.stalls = guard.stalls;
        row.tokens_used = guard.tokens_used;
        row.elapsed_ms = guard.elapsed_ms;
        row.state = result.state.as_wire().to_string();
        row.stop_code = result.stop_reason.map(|r| r.as_wire().to_string());
        row.stop_message = if result.note.trim().is_empty() {
            None
        } else {
            Some(result.note.clone())
        };
        self.cruise_save_chain(session, &row);
        result
    }

    /// v5.3.1: announce the outcome of decide_round to every window:
    /// CruiseCompleted for a finished chain (state idle), or a paused
    /// CruiseStateChanged with the core stop reason and note.
    pub fn cruise_announce_round_result(
        &self,
        session: &str,
        result: &close_core::cruise::CruiseRoundResult,
    ) {
        if session.is_empty() {
            return;
        }
        let st = self.cruise_status(session);
        if result.state == close_core::cruise::CruiseChainState::Idle {
            self.broadcast(AgentEvent::CruiseCompleted {
                session_id: session.to_string(),
                round: st.last_round,
                reason: Some(result.note.clone()),
                stop_reason: result.stop_reason.map(|r| r.as_wire().to_string()),
                tokens_used: st.tokens_used,
                elapsed_secs: st.elapsed_secs,
            });
        } else if result.state == close_core::cruise::CruiseChainState::Paused {
            self.broadcast(AgentEvent::CruiseStateChanged {
                session_id: session.to_string(),
                enabled: true,
                phase: "paused".to_string(),
                reason: Some(result.note.clone()),
                reason_code: result.stop_reason.map(|r| r.as_wire().to_string()),
                round: st.last_round,
                tokens_used: st.tokens_used,
                elapsed_secs: st.elapsed_secs,
            });
        }
    }

    /// v5.3.1: true while an automatic Cruise round is running.
    pub fn cruise_chain_running(&self, session: &str) -> bool {
        self.cruise_chain_or_default(session).state == "running"
    }

    /// v5.3.1: true while the chain is paused (a queued synthetic continuation
    /// must be dropped instead of starting a round).
    pub fn cruise_chain_paused(&self, session: &str) -> bool {
        self.cruise_chain_or_default(session).state == "paused"
    }

    /// v5.3.1: switch Cruise on for a session (persisted, fresh chain) and
    /// tell every connected window.
    pub fn cruise_enable(&self, session: &str) {
        if session.is_empty() {
            return;
        }
        if let Err(e) = self.db.set_session_cruise(session, true) {
            tracing::warn!(session = %session, error = %e, "failed to persist Cruise flag");
        }
        self.cruise_save_chain(session, &crate::db::CruiseChainRow::default());
        self.broadcast(AgentEvent::CruiseStateChanged {
            session_id: session.to_string(),
            enabled: true,
            phase: "on".to_string(),
            reason: None,
            reason_code: None,
            round: 0,
            tokens_used: 0,
            elapsed_secs: 0,
        });
    }

    /// v5.3.1: switch Cruise off on purpose (persisted, chain dropped) and
    /// tell every connected window. Nothing is resumable after this.
    pub fn cruise_turn_off(&self, session: &str) {
        if session.is_empty() {
            return;
        }
        if let Err(e) = self.db.set_session_cruise(session, false) {
            tracing::warn!(session = %session, error = %e, "failed to persist Cruise flag");
        }
        let _ = self.db.clear_cruise_chain(session);
        self.broadcast(AgentEvent::CruiseStateChanged {
            session_id: session.to_string(),
            enabled: false,
            phase: "off".to_string(),
            reason: None,
            reason_code: Some("turned_off".to_string()),
            round: 0,
            tokens_used: 0,
            elapsed_secs: 0,
        });
    }

    /// v5.3.1: pause the chain (keeps Cruise on, resumable) with a visible
    /// reason, persist it, and announce it. No automatic round starts while
    /// paused. Used for GUI environment reasons (busy, worker unavailable)
    /// and the Stop gesture; model/runtime reasons come from decide_round.
    pub fn cruise_pause(&self, session: &str, code: &str, message: Option<&str>) {
        if session.is_empty() || !self.db.session_cruise(session).unwrap_or(false) {
            return;
        }
        let mut row = self.cruise_chain_or_default(session);
        row.state = "paused".to_string();
        row.stop_code = Some(code.to_string());
        row.stop_message = message
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        self.cruise_save_chain(session, &row);
        self.broadcast(AgentEvent::CruiseStateChanged {
            session_id: session.to_string(),
            enabled: true,
            phase: "paused".to_string(),
            reason: row.stop_message.clone(),
            reason_code: Some(code.to_string()),
            round: row.round,
            tokens_used: row.tokens_used,
            elapsed_secs: row.elapsed_ms / 1000,
        });
    }

    /// v5.3.1: the Stop gesture while a Cruise round is live pauses the chain
    /// instead of switching the mode off, so the user can resume it. The
    /// reason code is the core wire name cancelled. On an idle armed session
    /// there is nothing to pause and the mode is left on.
    pub fn cruise_pause_on_stop(&self, session: &str) {
        if session.is_empty() || !self.db.session_cruise(session).unwrap_or(false) {
            return;
        }
        let running = self.cruise_chain_running(session) || self.turn_running(session);
        if !running {
            return;
        }
        self.cruise_pause(
            session,
            close_core::cruise::CruiseStopReason::Cancelled.as_wire(),
            Some("Cruise paused: you stopped the turn. Send a message or /cruise resume to continue."),
        );
    }

    /// v5.3.1: start a fresh resumable chain (paused/armed/idle -> running).
    /// The guard starts at zero: the resumed Continue round is a new chain
    /// over the same conversation and does not consume an automatic-round
    /// slot (the first automatic continuation after it is round 1).
    pub fn cruise_resume(&self, session: &str) -> anyhow::Result<()> {
        if let Err(e) = self.db.set_session_cruise(session, true) {
            tracing::warn!(session = %session, error = %e, "failed to persist Cruise flag");
        }
        let row = crate::db::CruiseChainRow {
            state: "running".to_string(),
            stop_code: None,
            stop_message: None,
            round: 0,
            stalls: 0,
            tokens_used: 0,
            elapsed_ms: 0,
        };
        self.db.set_cruise_chain(session, &row)?;
        Ok(())
    }

    /// v5.3.1: one conversation's Cruise state as the REST API and the UI read
    /// it: persisted on/off, live chain phase, round, guard usage and the last
    /// chain outcome.
    pub fn cruise_status(&self, session: &str) -> CruiseStatus {
        let enabled = self.db.session_cruise(session).unwrap_or(false);
        let row = self.cruise_chain_or_default(session);
        let phase = if !enabled {
            "off"
        } else if row.state == "running" {
            "cruising"
        } else if row.state == "paused" {
            "paused"
        } else {
            "on"
        };
        let round = if enabled && row.state == "running" {
            row.round
        } else {
            0
        };
        let last = row.stop_code.as_ref().map(|code| CruiseLastOutcome {
            code: code.clone(),
            message: row.stop_message.clone(),
            round: row.round,
        });
        CruiseStatus {
            enabled,
            phase,
            round,
            last_round: row.round,
            stalls: row.stalls,
            tokens_used: row.tokens_used,
            elapsed_secs: row.elapsed_ms / 1000,
            last,
        }
    }

    /// v5.3.1: remember a task id as a synthetic Cruise continuation, so the
    /// Chat arm can drop it instead of steering it when Cruise is off/busy.
    pub fn mark_cruise_pending(&self, task_id: &str) {
        self.cruise_pending.lock().insert(task_id.to_string());
    }

    /// True exactly once for a marked synthetic task id.
    pub fn take_cruise_pending(&self, task_id: &str) -> bool {
        self.cruise_pending.lock().remove(task_id)
    }

    /// Drop a pending marker (the command channel refused the command).
    pub fn clear_cruise_pending(&self, task_id: &str) {
        self.cruise_pending.lock().remove(task_id);
    }

    /// v5.3.1: the scopes of every conversation with a live turn right now.
    pub fn running_scopes(&self) -> Vec<String> {
        self.running_turns.lock().keys().cloned().collect()
    }

    /// v4.3.0: drop every queued steer message for one conversation (without
    /// touching its reasoning/tool caches). CancelSession uses this so a task
    /// queued behind a busy turn cannot start AFTER the user stopped it.
    pub fn drop_steers_for_session(&self, session: &str) -> usize {
        if session.is_empty() {
            return 0;
        }
        let mut q = self.steer_queue.lock();
        let before = q.len();
        q.retain(|m| m.session != session);
        before - q.len()
    }

    /// Switch the active session.
    pub fn set_active_session(&self, id: String) {
        *self.active_session.lock() = id;
    }

    /// Append a message to the active session's history in SQLite.
    /// `tool_summary` is serialized as the message's tool_calls JSON.
    pub fn push_history(&self, role: &str, content: String, tool_summary: Option<Vec<crate::dto::ToolSummary>>) -> u64 {
        let session = self.active_session_id();
        if session.is_empty() {
            return 0;
        }
        let ts = crate::now_iso();
        let tc = tool_summary.map(|v| serde_json::to_value(&v).unwrap_or(serde_json::json!([])));
        match self.db.add_message(&session, role, &content, tc.as_ref(), &ts) {
            Ok(id) => {
                let _ = self.db.touch_session(&session, &ts);
                id as u64
            }
            Err(e) => {
                // v3.0.11 (audit P2-12): a write that did not land must reach the
                // user, the same way push_history_to_with_attachments does — a
                // bare warn! left them watching a reply that a reload drops.
                tracing::error!(session = %session, role = %role, error = %e, "failed to persist message");
                self.report_write_failure(&format!(
                    "This message was not written to the local database ({e}): it will not appear in the conversation after a refresh. Disk space or a database lock may be the cause."
                ));
                0
            }
        }
    }

    /// Append a message to a specific session's history in SQLite.
    pub fn push_history_to(
        &self,
        session: &str,
        role: &str,
        content: String,
        tool_summary: Option<Vec<crate::dto::ToolSummary>>,
    ) -> u64 {
        self.push_history_to_with_attachments(session, role, content, tool_summary, &[])
    }

    /// v1.0.59: like [`push_history_to`], but records the message's attachments
    /// (with extracted text) so they persist across a restart.
    pub fn push_history_to_with_attachments(
        &self,
        session: &str,
        role: &str,
        content: String,
        tool_summary: Option<Vec<crate::dto::ToolSummary>>,
        attachments: &[crate::dto::AttachmentRef],
    ) -> u64 {
        if session.is_empty() {
            return 0;
        }
        let ts = crate::now_iso();
        let tc = tool_summary.map(|v| serde_json::to_value(&v).unwrap_or(serde_json::json!([])));
        match self
            .db
            .add_message_full(session, role, &content, tc.as_ref(), attachments, &ts)
        {
            Ok(id) => {
                let _ = self.db.touch_session(session, &ts);
                id as u64
            }
            Err(e) => {
                // v3.0.6 (I-25): this used to be a `warn!` and a 0. The turn
                // then kept broadcasting `assistant_done` and `status:
                // completed`, so the user watched a reply that a reload would not
                // contain — a silent data loss with a success story attached.
                // Every caller of this function ignores the 0, so the failure is
                // surfaced HERE, once, as a visible event.
                tracing::error!(session = %session, role = %role, error = %e, "failed to persist message");
                self.report_write_failure(&format!(
                    "This message was not written to the local database ({e}): it will not appear in the conversation after a refresh. Disk space or a database lock may be the cause."
                ));
                0
            }
        }
    }

    /// Tell the user that a write did not happen (v3.0.6, I-25).
    ///
    /// Rate-limited: a broken database fails every row, and one honest banner is
    /// information while a hundred of them are noise.
    fn report_write_failure(&self, message: &str) {
        use std::sync::atomic::Ordering;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let last = self.last_write_failure_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) < 5_000 {
            return;
        }
        self.last_write_failure_ms.store(now, Ordering::Relaxed);
        self.broadcast(AgentEvent::Error {
            task_id: None,
            message: message.to_string(),
        });
    }

    /// Load a specific session's history as HistoryEntry list.
    pub fn history_for(&self, session: &str) -> Vec<HistoryEntry> {
        if session.is_empty() {
            return Vec::new();
        }
        match self.db.list_messages(session) {
            Ok(rows) => rows
                .into_iter()
                .map(|r| {
                    let tool_summary = r.tool_calls.as_ref().and_then(|v| serde_json::from_value(v.clone()).ok());
                    HistoryEntry {
                        id: r.id as u64,
                        role: r.role.clone(),
                        content: r.content.clone(),
                        ts: r.created_at.clone(),
                        tool_summary,
                        seq: r.seq,
                        attachments: r.attachments.clone(),
                        reasoning: r.reasoning.clone(),
                    }
                })
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e, "failed to load history");
                Vec::new()
            }
        }
    }

    /// Load the active session's history as HistoryEntry list.
    pub fn history_clone(&self) -> Vec<HistoryEntry> {
        let session = self.active_session_id();
        self.history_for(&session)
    }

    /// P11 task 4: persist a tool event as an independent history entry so the
    /// event order (text -> tool -> text) survives a reload.
    pub fn push_history_tool(
        &self,
        session: &str,
        tool_name: &str,
        status: &str,
        duration_ms: u64,
        args_summary: &str,
    ) -> u64 {
        if session.is_empty() {
            return 0;
        }
        let ts = crate::now_iso();
        let content = format!("{} {}", tool_name, status);
        let args_short = tool_args_short(args_summary);
        let meta = serde_json::json!([{
            "name": tool_name,
            "status": status,
            "output_truncated": format!("args={} | {}ms", args_short, duration_ms),
        }]);
        match self.db.add_message(session, "tool", &content, Some(&meta), &ts) {
            Ok(id) => {
                let _ = self.db.touch_session(session, &ts);
                id as u64
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to persist tool event");
                0
            }
        }
    }

    /// P11 task 4 / v1.0.104: persist a tool event the moment the tool STARTS.
    ///
    /// This is the fix for "the tool-call UI vanishes after switching away and
    /// back". A tool row used to be written only when the tool FINISHED, so the
    /// whole lifetime of a running tool existed only in the live SSE stream.
    /// With a local (Ollama) model a single tool easily runs for minutes — the
    /// user switches conversation, comes back, the transcript is re-read from
    /// SQLite and every in-flight tool card is simply not there. Writing the row
    /// at start (and updating it in place on finish) makes the DB, not the event
    /// stream, the source of truth.
    ///
    /// v1.0.104 (audit **C-04 / R-01**): the row now also carries the tool
    /// call's **identity** and its **arguments**, so a replayed card is the same
    /// card the live stream would have produced.
    ///
    /// Returns the row id so the finish hook can update the same row.
    pub fn push_history_tool_start(
        &self,
        session: &str,
        tool_name: &str,
        args: &str,
        call_id: &str,
    ) -> i64 {
        if session.is_empty() {
            return 0;
        }
        let ts = crate::now_iso();
        let meta = serde_json::json!([{
            "name": tool_name,
            "status": "running",
            "output_truncated": format!("args={} | 0ms", tool_args_short(args)),
            "call_id": call_id,
            "args": compact_tool_args(args),
        }]);
        match self
            .db
            .add_message(session, "tool", &format!("{tool_name} running"), Some(&meta), &ts)
        {
            Ok(id) => {
                let _ = self.db.touch_session(session, &ts);
                id
            }
            Err(e) => {
                // v3.0.11 (audit P2-12): same user-visible failure path as a
                // dropped message row — the tool card will otherwise vanish on
                // the next reload with nothing said.
                tracing::error!(session = %session, tool = %tool_name, error = %e, "failed to persist tool start");
                self.report_write_failure(&format!(
                    "This tool record was not written to the local database ({e}): it will not appear in the conversation after a refresh. Disk space or a database lock may be the cause."
                ));
                0
            }
        }
    }

    /// v1.0.104: fill in a tool row created by [`Self::push_history_tool_start`].
    /// `row_id == 0` (the insert failed) falls back to appending a fresh row so a
    /// tool is never silently missing from the transcript.
    ///
    /// v1.0.104 (audit **R-01**): the finished row also carries the tool's
    /// RESULT and ERROR. 1.0.104 persisted only `{name, status, output_truncated}`
    /// — the tool's output was never written, so no replay could show it and
    /// the "execution record" did not exist in the data layer at all.
    pub fn finish_history_tool(
        &self,
        row_id: i64,
        session: &str,
        tool_name: &str,
        status: &str,
        duration_ms: u64,
        args: &str,
        call_id: &str,
        result: &str,
        error: Option<&str>,
    ) {
        let meta = serde_json::json!([{
            "name": tool_name,
            "status": status,
            "output_truncated": format!("args={} | {}ms", tool_args_short(args), duration_ms),
            "call_id": call_id,
            "args": compact_tool_args(args),
            "result": crate::events::truncate_output(result),
            // Keep the error field bounded exactly like result; a huge failed
            // output must not bloat the history row either.
            "error": error.map(crate::events::truncate_output),
            // v4.0.0 QA (B2): explicit settled outcome (nested run_code calls
            // and top-level calls alike); only unfinished rows stay unknown.
            "outcome": status,
        }]);
        if row_id > 0 {
            if self
                .db
                .update_tool_message(row_id, &format!("{tool_name} {status}"), Some(&meta))
                .is_ok()
            {
                return;
            }
        }
        let _ = self.push_history_tool(session, tool_name, status, duration_ms, args);
    }

    /// v1.0.104: the turn ended while some tool rows were still `running`
    /// (Stop, error, crash). Close them so a replay never shows a spinner that
    /// will never resolve.
    pub fn finalize_running_tools(&self, session: &str) {
        if session.is_empty() {
            return;
        }
        match self.db.finalize_running_tool_rows(session, "cancelled") {
            Ok(n) if n > 0 => tracing::info!(session = %session, rows = n, "closed unfinished tool rows"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "failed to finalize running tool rows"),
        }
    }

    /// P30: clear all non-system messages from a session (context compression).
    pub fn clear_history_except_system(&self, session: &str) {
        if let Err(e) = self.db.clear_non_system_messages(session) {
            tracing::warn!(error = %e, session = %session, "failed to clear non-system messages");
        }
    }

    /// Broadcast an event to all SSE subscribers.
    ///
    /// v3.0.6 (I-26): this used to refuse to send once the ring buffer held
    /// 1900 of its 2048 slots — and that single guard dropped the event for
    /// EVERY subscriber, including the ones keeping up, who then never saw a
    /// `Lagged` signal and so never learned to resync. Dropping an
    /// `assistant_done` that way left a bubble spinning forever. `send` on a
    /// broadcast channel never blocks: a slow subscriber is the only one that
    /// misses anything, and it is told so. There is nothing to protect the
    /// worker thread from, so the gate is gone.
    pub fn broadcast(&self, evt: AgentEvent) {
        let _ = self.event_tx.send(evt);
    }

    /// A lifecycle event that must never be dropped. Identical to [`broadcast`]
    /// now that nothing drops events at the send site; kept as a name because it
    /// documents the intent at the call sites that use it.
    pub fn broadcast_critical(&self, evt: AgentEvent) {
        let _ = self.event_tx.send(evt);
    }

    /// v1.1.0 (P0-3/P0-4): forward one loop event from close-core.
    ///
    /// The core emits these as JSON strings through `Agent::with_event_sink`;
    /// mapping happens here so the core keeps no dependency on this crate's
    /// protocol. A turn outcome is a lifecycle fact (the transcript shows how
    /// the turn ended), so it is never dropped under pressure; pressure and
    /// compaction hints are advisory and use the normal path.
    pub fn broadcast_loop_json(&self, json: &str) {
        self.broadcast_loop_json_for(json, None)
    }

    /// v3.0.6 (I-11): the loop event, attributed to the turn that produced it.
    ///
    /// close-core's loop events carry no transport identity, so this used to
    /// fill the gap from the PROCESS-WIDE snapshot: with two conversations
    /// running, A's "how this turn ended" line and its compaction row were
    /// stamped with B's task id (or with nothing, in which case the frontend's
    /// session filter dropped them). The turn thread knows its own task id, so
    /// the closure that forwards these events now passes it in.
    pub fn broadcast_loop_json_for(&self, json: &str, task: Option<&str>) {
        let owned = task.map(str::to_string);
        match AgentEvent::from_core_loop_json(json) {
            // A turn outcome is a lifecycle fact: never dropped, and it carries
            // the turn that produced it (handled at the bottom of this match).
            Some(AgentEvent::AdvisorConsulted {
                model,
                verdict,
                trigger,
                latency_ms,
                calls,
                failures,
                advice,
                ..
            }) => {
                // The core event has no task id; the turn that forwarded it
                // knows its own. Without this the frontend's session filter
                // would drop the chip (it is a session-scoped event).
                let task_id = owned.clone();
                self.broadcast(AgentEvent::AdvisorConsulted {
                    task_id,
                    model,
                    verdict,
                    trigger,
                    latency_ms,
                    calls,
                    failures,
                    advice,
                });
            }
            Some(AgentEvent::TurnHeartbeat {
                elapsed_secs,
                steps,
                tool,
                ..
            }) => {
                // v3.0.3 F5.2: the beat is turn-scoped, so it carries the task
                // that is actually running it (the core event does not).
                let task_id = owned.clone();
                self.broadcast(AgentEvent::TurnHeartbeat {
                    task_id,
                    elapsed_secs,
                    steps,
                    tool,
                });
            }
            // v3.0.6 (I-11): these four are turn-scoped but reach this module
            // without an id. Stamp the forwarding turn's id so the browser's
            // per-conversation filter can place them, instead of leaking them
            // into whichever conversation happens to be visible.
            Some(AgentEvent::ContextPressure { pressure, used, window, .. }) => {
                self.broadcast(AgentEvent::ContextPressure {
                    task_id: owned,
                    pressure,
                    used,
                    window,
                })
            }
            Some(AgentEvent::ContextCompacted {
                step,
                tokens_before,
                tokens_after,
                kept,
                summarized,
                dropped,
                reason,
                ..
            }) => self.broadcast(AgentEvent::ContextCompacted {
                task_id: owned,
                step,
                tokens_before,
                tokens_after,
                kept,
                summarized,
                dropped,
                reason,
            }),
            Some(AgentEvent::TurnOutcome {
                terminal,
                downgrade_reason,
                evidence,
                stage,
                cause,
                limit_secs,
                ..
            }) => self.broadcast_critical(AgentEvent::TurnOutcome {
                // v3.0.6 (I-11): the verdict about how THIS turn ended used to
                // be stamped with the process-wide current task id, so a
                // concurrent conversation could render "this turn failed" for a
                // turn that had nothing to do with it.
                task_id: owned,
                terminal,
                downgrade_reason,
                evidence,
                stage,
                cause,
                limit_secs,
            }),
            Some(AgentEvent::JudgeFallback {
                tool,
                decision,
                category,
                timeout_ms,
                ..
            }) => self.broadcast(AgentEvent::JudgeFallback {
                task_id: owned,
                tool,
                decision,
                category,
                timeout_ms,
            }),
            Some(AgentEvent::LoopState {
                phase,
                turn,
                step,
                queued_turn,
                queued_step,
                ..
            }) => self.broadcast(AgentEvent::LoopState {
                task_id: owned,
                turn,
                step,
                phase,
                queued_turn,
                queued_step,
            }),
            Some(AgentEvent::RetryScheduled {
                retry_id,
                turn,
                step,
                provider,
                mode,
                retry,
                max_retries,
                delay_ms,
                code,
                message,
                ..
            }) => self.broadcast(AgentEvent::RetryScheduled {
                task_id: owned,
                retry_id,
                turn,
                step,
                provider,
                mode,
                retry,
                max_retries,
                delay_ms,
                code,
                message,
            }),
            Some(AgentEvent::RetryStarted {
                retry_id,
                turn,
                step,
                retry,
                ..
            }) => self.broadcast(AgentEvent::RetryStarted {
                task_id: owned,
                retry_id,
                turn,
                step,
                retry,
            }),
            Some(evt) => self.broadcast(evt),
            None => tracing::debug!("ignored unknown loop event"),
        }
    }

    /// Update the snapshot and broadcast a StatusChanged event.
    pub fn set_status(&self, status: &str, task_id: Option<&str>) {
        let mut snap = self.snapshot.lock();
        snap.status = status.to_string();
        snap.current_task_id = task_id.map(|s| s.to_string());
        let task = snap.current_task_id.clone();
        drop(snap);
        self.broadcast(AgentEvent::StatusChanged {
            status: status.to_string(),
            task_id: task,
        });
    }

    /// Snapshot clone for GET /api/state.
    pub fn snapshot_clone(&self) -> AgentStateSnapshot {
        let mut snap = self.snapshot.lock().clone();
        snap.active_session_id = self.active_session_id();
        snap
    }
}

/// v1.0.104: one shared truncation rule for the `args=` preview that the tool
/// card shows. `chars()` (not bytes) so a CJK path/query is never cut mid-glyph.
pub(crate) fn tool_args_short(args: &str) -> String {
    if args.chars().count() > 80 {
        let cut: String = args.chars().take(77).collect();
        format!("{cut}...")
    } else {
        args.to_string()
    }
}

/// v3.1.1: the largest string VALUE kept inside one persisted tool-call
/// argument object, and the hard ceiling on the serialized arguments text.
///
/// The live wire already clips tool payloads (`TOOL_OUTPUT_MAX_CHARS`, the
/// protocol's 200-char args preview), but the history row stored the model's
/// raw arguments verbatim — a single `write_file` of an 18 KB file (or a
/// 200 KB patch) wrote its whole content into SQLite TWICE (the tool row and
/// the assistant row's tool_summary), and `/api/history` replayed it on
/// every page load. Over a long-running window that turned into megabytes of
/// JSON per 60-message page.
pub const PERSISTED_TOOL_ARGS_MAX_CHARS: usize = 4000;
/// One argument string value is clipped here before the whole-object cap.
const PERSISTED_TOOL_ARG_VALUE_CHARS: usize = 1500;

fn clip_arg_string_to(s: &str, budget: usize) -> String {
    let count = s.chars().count();
    if count <= budget {
        return s.to_string();
    }
    let head: String = s.chars().take(budget).collect();
    format!("{head}...[truncated {} chars]", count - budget)
}

fn clip_arg_string(s: &str) -> String {
    clip_arg_string_to(s, PERSISTED_TOOL_ARG_VALUE_CHARS)
}

fn compact_arg_value_to(value: &mut serde_json::Value, budget: usize) {
    match value {
        serde_json::Value::String(s) => {
            if s.chars().count() > budget {
                *s = clip_arg_string_to(s, budget);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                compact_arg_value_to(item, budget);
            }
        }
        serde_json::Value::Object(map) => {
            for (_k, v) in map.iter_mut() {
                compact_arg_value_to(v, budget);
            }
        }
        _ => {}
    }
}

fn compact_arg_value(value: &mut serde_json::Value) {
    compact_arg_value_to(value, PERSISTED_TOOL_ARG_VALUE_CHARS);
}

/// Clip a persisted tool-call argument string without destroying its JSON
/// shape: a valid argument object keeps its path/command fields (and stays
/// parseable for replay) while every oversized string value is shortened.
/// Arguments that are not JSON at all are cut on a character boundary.
///
/// v3.1.1: when the whole object still exceeds the ceiling after the first
/// value clip (several large values, e.g. multi_edit's edits array), the old
/// code chopped the SERIALIZED JSON at the ceiling and appended a marker — an
/// unparseable fragment that lost every field. String values are now tightened
/// in steps instead, and a pathological object that still cannot fit (thousands
/// of tiny entries) degrades to a VALID bounded JSON envelope.
pub fn compact_tool_args(args: &str) -> String {
    if args.chars().count() <= PERSISTED_TOOL_ARG_VALUE_CHARS {
        return args.to_string();
    }
    const SUFFIX: &str = "...[truncated]";
    let Ok(value) = serde_json::from_str::<serde_json::Value>(args) else {
        // Not JSON at all: cut on a character boundary (historical behaviour).
        let budget = PERSISTED_TOOL_ARGS_MAX_CHARS.saturating_sub(SUFFIX.chars().count());
        let head: String = args.chars().take(budget).collect();
        return format!("{head}{SUFFIX}");
    };
    let mut last: Option<String> = None;
    for budget in [
        PERSISTED_TOOL_ARG_VALUE_CHARS,
        800,
        400,
        200,
        100,
        50,
        20,
        0,
    ] {
        let mut candidate = value.clone();
        compact_arg_value_to(&mut candidate, budget);
        let Ok(out) = serde_json::to_string(&candidate) else { continue };
        if out.chars().count() <= PERSISTED_TOOL_ARGS_MAX_CHARS {
            return out;
        }
        last = Some(out);
    }
    // Even all strings reduced to a marker did not fit: keep a bounded VALID
    // object that says what happened and carries a preview of the compacted
    // JSON, instead of a half-cut fragment no parser accepts.
    let source = last.unwrap_or_else(|| args.to_string());
    let original_chars = args.chars().count();
    let mut preview_len = PERSISTED_TOOL_ARGS_MAX_CHARS.min(1000);
    loop {
        let preview: String = source.chars().take(preview_len).collect();
        let envelope = serde_json::json!({
            "_truncated": true,
            "original_chars": original_chars,
            "preview": preview,
        });
        let out = envelope.to_string();
        if out.chars().count() <= PERSISTED_TOOL_ARGS_MAX_CHARS || preview_len == 0 {
            return out;
        }
        preview_len = preview_len * 3 / 4;
    }
}

/// H1: random per-process API token (hex). Generated fresh each server start so
/// a leaked token only helps until the next restart. UUID v4 uses the platform
/// crypto RNG, so the token is not guessable by local pages/processes.
pub fn generate_api_token() -> String {
    uuid::Uuid::new_v4().to_string().replace('-', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> Arc<ServerState> {
        let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
        let (command_tx, _) = mpsc::unbounded_channel::<AgentCommand>();
        let dir = std::env::temp_dir().join(format!("close_state_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::Db::open_at(&dir.join("t.db")).unwrap();
        Arc::new(ServerState::new_with_db(event_tx, command_tx, db))
    }

    #[test]
    fn steer_queue_is_fifo() {
        let st = test_state();
        st.queue_steer("s", "first".into());
        st.queue_steer("s", "second".into());
        st.queue_steer("other", "third".into());
        assert_eq!(st.pop_steer("s").as_deref(), Some("first"));
        assert_eq!(st.pop_steer("s").as_deref(), Some("second"));
        // A steer queued for ANOTHER session must not be drained by this one.
        assert_eq!(st.pop_steer("s"), None, "foreign steer stays queued");
        assert_eq!(
            st.pop_any_steer(),
            Some(("other".to_string(), "third".to_string()))
        );
        assert_eq!(st.pop_any_steer(), None, "queue drains to empty");
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("close_state_test_{}", std::process::id())));
    }

    #[test]
    fn tokens_are_unique_and_nonempty() {
        let a = generate_api_token();
        let b = generate_api_token();
        assert!(!a.is_empty() && !b.is_empty(), "tokens must be non-empty");
        assert_ne!(a, b, "tokens must be unique per process");
        assert!(a.len() >= 32, "token should be at least 32 chars, got {}: {}", a.len(), a);
    }
}
