//! v1.0.126 — the approval card: the tool call waits IN PLACE.
//!
//! 1.0.125 replaced the out-of-band confirmation channel with a two-phase
//! token: the first call answered `confirm_required`, the model repeated the
//! call with `confirm_token`. That removed the ghost-approval failure mode, but
//! it moved the decision into the model's hands: the model had to understand a
//! protocol, and a second call had to be sent for anything to happen.
//!
//! This module implements the shape the release actually wants (the the reference implementation
//! shape): the tool thread PARKS inside the call, the UI shows a card in the
//! conversation, and the click resolves the wait. The model sends ONE call and
//! receives ONE result — the real tool result, or a plain "[user denied] …".
//!
//! THE SIX INVARIANTS (a missing one is an unfinished release)
//!
//! I1  one call is resolved once — the entry is REMOVED from the map before the
//!     decision is sent; a second click sees `approval_not_found` (HTTP 409);
//! I2  a failed send is never silent — `resolve` logs a warning and returns an
//!     error, so the UI can say "this approval is no longer valid" instead of
//!     "approved" while the model heard nothing;
//! I3  the wait has a ceiling — `approval_timeout_secs` (default 600, 0 = the
//!     default); on expiry the call returns `[approval timed out] …`;
//! I4  Stop resolves every wait — `resolve_all*` is called by the runtime's
//!     Cancel/CancelSession arms, and the wait loop also polls the agent's own
//!     cancel flag, so a stopped sub-agent cannot hang;
//! I5  a restart invalidates everything — the map is process memory; persisted
//!     `awaiting_approval` rows are rewritten as `invalidated` at startup;
//! I6  a background job never waits — `bg_scope` is refused before this module
//!     is reached (there is no user to ask).
//!
//! The card's DATA SOURCE is the persisted tool row, not the SSE event. The
//! event is only a hint ("there is a card to click"); a dropped event cannot
//! change a decision.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::confirm::ConfirmPreview;

/// Wait ceiling when the config says 0 / is missing.
pub const DEFAULT_TIMEOUT_SECS: u64 = 10 * 60;

/// What the user decided (or what happened to the wait).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Deny,
    /// No answer before the deadline (I3).
    Timeout,
    /// The task was stopped while waiting (I4).
    Cancelled,
    /// There is no UI to ask (headless CLI, a closed channel). Refuse, do not
    /// silently allow: an approval that nobody saw is not an approval.
    Unavailable,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Everything the UI needs to draw the card and everything the runtime needs to
/// bind it to the persisted tool row.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalView {
    pub approval_id: String,
    pub task_id: String,
    pub session_id: String,
    /// The tool call's unique id — the same `call_id` the tool card carries.
    pub tool_call_id: String,
    pub tool: String,
    /// Arguments as JSON text (bounded). The card can show the raw call even
    /// when it was created for a sub-agent, which has no persisted row.
    pub args_json: String,
    /// One-line summary, bounded for the event payload.
    pub args_summary: String,
    pub preview: ConfirmPreview,
    pub risk_class: Option<String>,
    /// v5.3.1 (T07): one plain sentence about what the risk class can cost
    /// the user, resolved from [crate::safety::risk_explanation] when the
    /// card was built. The card shows it so the decision is an informed one;
    /// it never answers for the user.
    pub risk_explanation: String,
    /// Unix seconds; the UI renders a countdown from this.
    pub expires_at: u64,
    /// ISO-8601 form, for the tool row and for clients that prefer text.
    pub expires_at_iso: String,
}

struct Pending {
    task_id: String,
    session_id: String,
    expires_at: u64,
    tx: Sender<Decision>,
}

fn pending() -> &'static Mutex<HashMap<String, Pending>> {
    static CELL: OnceLock<Mutex<HashMap<String, Pending>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The card of every still-pending approval (v5.3.1, T07).
///
/// "Remember my choice" needs the tool and the arguments of the call the
/// user is answering, and the answer may come from a UI that only holds the
/// id. Entries live exactly as long as their `Pending` twin: inserted by
/// [`register`], removed everywhere [`pending`] loses an entry, and swept by
/// the same expiry retain.
fn views() -> &'static Mutex<HashMap<String, ApprovalView>> {
    static CELL: OnceLock<Mutex<HashMap<String, ApprovalView>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The card of a still-pending approval, for a UI that only holds the id.
pub fn pending_view(approval_id: &str) -> Option<ApprovalView> {
    views()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(approval_id)
        .cloned()
}

/// The router only PUBLISHES a request; waiting happens in [`wait`].
///
/// Thread-local on purpose. The GUI installs one per task Agent (capturing that
/// task's session and tool-row map), and `spawn_agent` carries the same Arc into
/// sub-agents through `ParentContext`. A process-wide router would let two
/// parallel conversations (or two parallel tests) steal each other's cards.
pub type ApprovalRouter = Arc<dyn Fn(&ApprovalView) + Send + Sync>;

thread_local! {
    static ROUTER: RefCell<Option<ApprovalRouter>> = const { RefCell::new(None) };
}

/// RAII install: the router lives for the enclosing run and is restored on
/// drop (a test or a tool call must not leak a router into the next turn).
pub struct RouterGuard(Option<ApprovalRouter>);

impl RouterGuard {
    pub fn install(router: Option<ApprovalRouter>) -> Self {
        let old = ROUTER.with(|slot| slot.borrow_mut().take());
        ROUTER.with(|slot| *slot.borrow_mut() = router);
        Self(old)
    }
}

impl Drop for RouterGuard {
    fn drop(&mut self) {
        let old = self.0.take();
        ROUTER.with(|slot| *slot.borrow_mut() = old);
    }
}

/// Install `router` for the duration of `f`, restoring the previous one even on
/// panic.
pub fn with_router<T>(router: Option<ApprovalRouter>, f: impl FnOnce() -> T) -> T {
    let _guard = RouterGuard::install(router);
    f()
}

fn notify(view: &ApprovalView) -> bool {
    let router = ROUTER.with(|slot| slot.borrow().clone());
    match router {
        Some(r) => {
            r(view);
            true
        }
        None => false,
    }
}

/// Register a new approval and return its receiver. The id must be unique.
fn register(view: &ApprovalView) -> Receiver<Decision> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut map = pending().lock().unwrap_or_else(|e| e.into_inner());
    let now = now_secs();
    map.retain(|_, p| p.expires_at > now);
    views()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, v| v.expires_at > now);
    map.insert(
        view.approval_id.clone(),
        Pending {
            task_id: view.task_id.clone(),
            session_id: view.session_id.clone(),
            expires_at: view.expires_at,
            tx,
        },
    );
    views()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(view.approval_id.clone(), view.clone());
    rx
}

/// Why a resolution failed. Both cases are a 409 in the API: the UI must never
/// show "approved" for a decision the waiting call did not receive (I2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveError {
    /// No such id: never issued, already resolved, or expired.
    NotFound,
    /// The receiver is gone (the task ended between the click and the send).
    ReceiverDropped,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::NotFound => write!(f, "approval not found (already resolved or expired)"),
            ResolveError::ReceiverDropped => write!(f, "approval receiver is gone"),
        }
    }
}

impl std::error::Error for ResolveError {}

/// Resolve exactly one approval. The entry is removed BEFORE the send (I1).
pub fn resolve(approval_id: &str, decision: Decision) -> Result<(), ResolveError> {
    resolve_with_remember(approval_id, decision, false)
}

/// Resolve one approval and optionally store the choice as a rule (v5.3.1,
/// T07). The remembered decision replaces the CARD only, never a safety
/// gate: the intercept gate consults the rule table before it builds a card,
/// and the sandbox, the path policy and the risk classification all run
/// regardless.
///
/// `remember` applies to a real answer only — an approval or a refusal. A
/// timeout or a cancellation is not an opinion about the tool, and storing
/// one would let a dead turn decide for every future turn.
pub fn resolve_with_remember(
    approval_id: &str,
    decision: Decision,
    remember: bool,
) -> Result<(), ResolveError> {
    let entry = {
        let mut map = pending().lock().unwrap_or_else(|e| e.into_inner());
        map.remove(approval_id)
    };
    // The card goes with the pending entry: taken first ("remember" needs
    // the tool and the arguments), then dropped from the registry.
    let view = views()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(approval_id);
    let Some(entry) = entry else {
        return Err(ResolveError::NotFound);
    };
    if remember {
        let choice = match decision {
            Decision::Approve => Some(crate::approval_memory::Choice::Allow),
            Decision::Deny => Some(crate::approval_memory::Choice::Deny),
            _ => None,
        };
        if let (Some(choice), Some(view)) = (choice, view) {
            let (scope, value) =
                crate::approval_memory::key_for(&view.tool, &view.args_json);
            if let Err(e) = crate::approval_memory::remember(
                &crate::approval_memory::store_path(),
                &view.tool,
                scope,
                &value,
                choice,
            ) {
                // A store problem must not lose the answer the user gave.
                tracing::warn!(approval_id, "approval: could not remember the choice: {e}");
            }
        }
    }
    match entry.tx.send(decision) {
        Ok(()) => Ok(()),
        Err(_) => {
            // I2: this is exactly the 1.0.125 ghost approval. Never swallow it.
            tracing::warn!(
                approval_id,
                decision = decision.as_str(),
                "approval: decision could not be delivered (the waiting call is gone)"
            );
            Err(ResolveError::ReceiverDropped)
        }
    }
}

/// Resolve every pending approval belonging to one task. Returns how many were
/// addressed (I4 — Stop must not leave a thread parked).
pub fn resolve_all_for_task(task_id: &str, decision: Decision) -> usize {
    resolve_matching(|p| p.task_id == task_id, decision)
}

/// Resolve every pending approval belonging to one conversation (CancelSession).
pub fn resolve_all_for_session(session_id: &str, decision: Decision) -> usize {
    resolve_matching(|p| p.session_id == session_id, decision)
}

/// Resolve everything (the absolute Stop, and the startup sweep).
pub fn resolve_all(decision: Decision) -> usize {
    resolve_matching(|_| true, decision)
}

fn resolve_matching(match_fn: impl Fn(&Pending) -> bool, decision: Decision) -> usize {
    let mut taken: Vec<(String, Pending)> = Vec::new();
    {
        let mut map = pending().lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<String> = map
            .iter()
            .filter(|(_, p)| match_fn(p))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(p) = map.remove(&id) {
                taken.push((id, p));
            }
        }
    }
    let mut n = 0usize;
    for (id, p) in taken {
        let _ = views()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        if p.tx.send(decision).is_ok() {
            n += 1;
        } else {
            tracing::warn!(approval_id = %id, "approval: pending call already gone");
        }
    }
    n
}

/// Remove an entry without sending (used by the wait loop on timeout/cancel).
fn withdraw(approval_id: &str) {
    let mut map = pending().lock().unwrap_or_else(|e| e.into_inner());
    map.remove(approval_id);
    let _ = views()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(approval_id);
}

/// Block until the decision arrives, the deadline passes, or the task is
/// stopped. This is the whole point: the caller does not return to the model
/// until there is a real answer.
pub fn wait(
    rx: Receiver<Decision>,
    approval_id: &str,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Decision {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(flag) = cancel {
            if flag.load(Ordering::Relaxed) {
                withdraw(approval_id);
                return Decision::Cancelled;
            }
        }
        let now = Instant::now();
        if now >= deadline {
            withdraw(approval_id);
            return Decision::Timeout;
        }
        let slice = (deadline - now).min(Duration::from_millis(50));
        match rx.recv_timeout(slice) {
            Ok(d) => return d,
            Err(RecvTimeoutError::Timeout) => continue,
            // A real decision always uses `send` (Deny/Cancelled included). A
            // sender is dropped when the entry expires and another request's
            // `retain` sweeps it, or when the process tears down. Report the
            // documented timeout instead of a misleading "cancelled".
            Err(RecvTimeoutError::Disconnected) => return Decision::Timeout,
        }
    }
}

/// Ask the UI and wait for the answer. Returns `Unavailable` when no router is
/// installed (headless), which the caller turns into a refusal.
pub fn request(
    view: ApprovalView,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Decision {
    let approval_id = view.approval_id.clone();
    let rx = register(&view);
    if !notify(&view) {
        withdraw(&approval_id);
        return Decision::Unavailable;
    }
    wait(rx, &approval_id, timeout, cancel)
}

/// Ceiling for the argument payload on an approval card. The card is local UI
/// data, not a transcript copy — but it must remain VALID JSON: cutting a JSON
/// string at a byte budget produced an unparseable blob that the GUI rendered
/// as "parameters unavailable" for the very call the user was approving.
pub const ARGS_JSON_MAX_CHARS: usize = 4_000;

/// Bound an argument payload while keeping it parseable. Small payloads pass
/// through untouched; larger ones are parsed and their string values clipped
/// before falling back to a valid envelope, so the card always shows the call.
pub fn bounded_args_json(raw: &str) -> String {
    if raw.chars().count() <= ARGS_JSON_MAX_CHARS {
        return raw.to_string();
    }
    let original_chars = raw.chars().count();
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return serde_json::json!({
            "_truncated": true,
            "original_chars": original_chars,
        })
        .to_string();
    };
    for budget in [600usize, 240, 100, 40, 0] {
        let mut candidate = value.clone();
        clip_json_strings(&mut candidate, budget);
        if let Ok(out) = serde_json::to_string(&candidate) {
            if out.chars().count() <= ARGS_JSON_MAX_CHARS {
                return out;
            }
        }
    }
    let preview: String = raw.chars().take(1_500).collect();
    serde_json::json!({
        "_truncated": true,
        "original_chars": original_chars,
        "preview": preview,
    })
    .to_string()
}

fn clip_json_strings(value: &mut serde_json::Value, budget: usize) {
    match value {
        serde_json::Value::String(s) => {
            if s.chars().count() > budget {
                let mut clipped: String = s.chars().take(budget).collect();
                clipped.push_str("...[truncated]");
                *s = clipped;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                clip_json_strings(item, budget);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                clip_json_strings(item, budget);
            }
        }
        _ => {}
    }
}

/// Build a request id. A UUID (no dashes) is the only identity the UI and the
/// waiter share; it is never derived from tool/args, so two identical calls get
/// two distinct cards.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string().replace('-', "")
}

/// Number of approvals currently parked waiting for a decision.
pub fn pending_count() -> usize {
    pending()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .len()
}

/// Sorted ids of every parked approval (service-tree diagnostics).
pub fn pending_ids() -> Vec<String> {
    let mut v: Vec<String> = pending()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect();
    v.sort();
    v
}

/// Effective wait in seconds: 0 / missing means the documented default.
pub fn timeout_secs(configured: u32) -> u64 {
    if configured == 0 {
        DEFAULT_TIMEOUT_SECS
    } else {
        u64::from(configured)
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn iso8601(secs: u64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(secs as i64, 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| format!("{secs}"))
}

/// Test hook: forget every outstanding approval (never touches a live waiter's
/// channel beyond dropping the sender).
/// Tests in this process share one approval map. Any test that waits, resolves
/// everything, or clears the map must hold this lock, or it will steal another
/// test's pending call (the sender is dropped → the waiter sees "cancelled").
#[cfg(test)]
pub fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[doc(hidden)]
pub fn clear_for_tests() {
    pending()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(id: &str, task: &str, session: &str) -> ApprovalView {
        ApprovalView {
            approval_id: id.to_string(),
            task_id: task.to_string(),
            session_id: session.to_string(),
            tool_call_id: "call-1".to_string(),
            tool: "delete_file".to_string(),
            args_json: r#"{"path":"a.txt"}"#.to_string(),
            args_summary: "path: a.txt".to_string(),
            preview: ConfirmPreview::default(),
            risk_class: Some("deletion".to_string()),
            risk_explanation: crate::safety::risk_explanation("deletion").to_string(),
            expires_at: now_secs() + 60,
            expires_at_iso: iso8601(now_secs() + 60),
        }
    }

    #[test]
    fn a_decision_reaches_the_waiting_call_and_the_id_is_single_use() {
        let _g = test_guard();
        clear_for_tests();
        let id = new_id();
        let (tx, rx) = std::sync::mpsc::channel();
        pending()
            .lock()
            .unwrap()
            .insert(id.clone(), Pending {
                task_id: "t".into(),
                session_id: "s".into(),
                expires_at: now_secs() + 60,
                tx,
            });
        assert_eq!(resolve(&id, Decision::Approve), Ok(()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), Decision::Approve);
        assert_eq!(resolve(&id, Decision::Deny), Err(ResolveError::NotFound));
    }

    #[test]
    fn a_dropped_receiver_is_reported_not_swallowed() {
        let _g = test_guard();
        clear_for_tests();
        let id = new_id();
        let (tx, rx) = std::sync::mpsc::channel::<Decision>();
        drop(rx);
        pending()
            .lock()
            .unwrap()
            .insert(id.clone(), Pending {
                task_id: "t".into(),
                session_id: "s".into(),
                expires_at: now_secs() + 60,
                tx,
            });
        assert_eq!(resolve(&id, Decision::Approve), Err(ResolveError::ReceiverDropped));
        // The entry was removed, so a retry cannot pretend to succeed.
        assert_eq!(resolve(&id, Decision::Approve), Err(ResolveError::NotFound));
    }

    #[test]
    fn the_wait_times_out_instead_of_hanging() {
        let _g = test_guard();
        clear_for_tests();
        let id = new_id();
        let (tx, rx) = std::sync::mpsc::channel();
        pending()
            .lock()
            .unwrap()
            .insert(id.clone(), Pending {
                task_id: "t".into(),
                session_id: "s".into(),
                expires_at: now_secs() + 60,
                tx,
            });
        let started = Instant::now();
        let d = wait(rx, &id, Duration::from_millis(150), None);
        assert_eq!(d, Decision::Timeout);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(resolve(&id, Decision::Approve), Err(ResolveError::NotFound));
    }

    #[test]
    fn cancel_resolves_every_wait_of_a_task() {
        let _g = test_guard();
        clear_for_tests();
        let mut receivers = Vec::new();
        for i in 0..3 {
            let id = format!("a{i}");
            let (tx, rx) = std::sync::mpsc::channel();
            pending()
                .lock()
                .unwrap()
                .insert(id, Pending {
                    task_id: "the-task".into(),
                    session_id: "s".into(),
                    expires_at: now_secs() + 60,
                    tx,
                });
            receivers.push(rx);
        }
        assert_eq!(resolve_all_for_task("other", Decision::Cancelled), 0);
        assert_eq!(resolve_all_for_task("the-task", Decision::Cancelled), 3);
        for rx in receivers {
            assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), Decision::Cancelled);
        }
    }

    #[test]
    fn a_dropped_sender_reports_timeout_not_cancelled() {
        let _g = test_guard();
        clear_for_tests();
        let (tx, rx) = std::sync::mpsc::channel::<Decision>();
        drop(tx);
        let d = wait(rx, "gone", Duration::from_secs(30), None);
        assert_eq!(d, Decision::Timeout);
    }

    #[test]
    fn a_stop_flag_unblocks_the_wait_without_a_resolution() {
        let _g = test_guard();
        clear_for_tests();
        let id = new_id();
        let (tx, rx) = std::sync::mpsc::channel();
        pending()
            .lock()
            .unwrap()
            .insert(id.clone(), Pending {
                task_id: "t".into(),
                session_id: "s".into(),
                expires_at: now_secs() + 60,
                tx,
            });
        let flag = Arc::new(AtomicBool::new(false));
        let f = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            f.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let d = wait(rx, &id, Duration::from_secs(30), Some(&flag));
        assert_eq!(d, Decision::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_router_receives_the_card_data_and_can_resolve() {
        let _g = test_guard();
        clear_for_tests();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = seen.clone();
        let router: ApprovalRouter = Arc::new(move |v: &ApprovalView| {
            sink.lock().unwrap().push(format!("{}:{}", v.approval_id, v.tool));
            let _ = resolve(&v.approval_id, Decision::Approve);
        });
        let v = view(&new_id(), "t", "s");
        let d = with_router(Some(router), || {
            request(v, Duration::from_secs(2), None)
        });
        assert_eq!(d, Decision::Approve);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn no_router_refuses_instead_of_allowing() {
        let _g = test_guard();
        clear_for_tests();
        let d = with_router(None, || {
            request(view(&new_id(), "t", "s"), Duration::from_secs(2), None)
        });
        assert_eq!(d, Decision::Unavailable);
    }

    #[test]
    fn resolve_all_counts_only_delivered_decisions() {
        let _g = test_guard();
        clear_for_tests();
        let (tx_ok, rx_ok) = std::sync::mpsc::channel();
        let (tx_dead, rx_dead) = std::sync::mpsc::channel::<Decision>();
        drop(rx_dead);
        {
            let mut map = pending().lock().unwrap();
            map.insert("ok".into(), Pending {
                task_id: "t".into(), session_id: "s".into(),
                expires_at: now_secs() + 60, tx: tx_ok,
            });
            map.insert("dead".into(), Pending {
                task_id: "t".into(), session_id: "s".into(),
                expires_at: now_secs() + 60, tx: tx_dead,
            });
        }
        assert_eq!(resolve_all(Decision::Cancelled), 1);
        assert_eq!(rx_ok.recv_timeout(Duration::from_secs(1)).unwrap(), Decision::Cancelled);
    }

    #[test]
    fn timeout_secs_uses_the_documented_default_for_zero() {
        let _g = test_guard();
        assert_eq!(timeout_secs(0), DEFAULT_TIMEOUT_SECS);
        assert_eq!(timeout_secs(30), 30);
    }
}
