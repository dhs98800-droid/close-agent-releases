//! Embedded workspace protocol (v1.0.107).
//!
//! The agent drives Close Agent's built-in workspace panel (browser / files /
//! terminal / preview) through this module. It is deliberately dependency-free
//! and UI-agnostic: `close-core` never learns what an iframe is. The desktop
//! layer (`close-gui`) installs a router at startup; the tools in
//! [`crate::tools::workspace`] call it and block until the UI answers.
//!
//! Shape mirrors the proven `ask_user` channel: one global router, a synchronous
//! call, a JSON result, an error string when the UI cannot answer. Unlike
//! `ask_user` the router is process-global (one panel per process, and the tools
//! may run on sub-agent threads), so it is a `Mutex<Option<..>>` rather than a
//! thread-local.

use std::sync::Arc;

use parking_lot::Mutex;

/// Which workspace view a request targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceView {
    Browser,
    Preview,
    Files,
    Terminal,
}

impl WorkspaceView {
    pub fn as_str(self) -> &'static str {
        match self {
            WorkspaceView::Browser => "browser",
            WorkspaceView::Preview => "preview",
            WorkspaceView::Files => "files",
            WorkspaceView::Terminal => "terminal",
        }
    }

    /// Parse a view name as the model writes it. Unknown names return `None`
    /// so the tool can produce an actionable error instead of guessing.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "browser" | "web" => Some(WorkspaceView::Browser),
            "preview" => Some(WorkspaceView::Preview),
            "files" | "file" => Some(WorkspaceView::Files),
            "terminal" | "shell" => Some(WorkspaceView::Terminal),
            _ => None,
        }
    }
}

/// The three operations the model can request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    /// Show something in the panel (open a file / folder / URL, switch view).
    Open,
    /// Perform an interaction inside the panel (click / type / scroll / ...).
    Act,
    /// Read the current page state (url, title, text, interactive elements).
    Read,
}

impl CallKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CallKind::Open => "open",
            CallKind::Act => "act",
            CallKind::Read => "read",
        }
    }
}

/// One request handed to the UI.
#[derive(Debug, Clone)]
pub struct WorkspaceCall {
    pub kind: CallKind,
    /// Action payload; the UI validates it against its own action table.
    pub payload: serde_json::Value,
    /// How long the tool is willing to block, in milliseconds.
    pub timeout_ms: u64,
}

/// Delivers a request to the UI and blocks until it answers.
///
/// `Ok(json)` = the UI executed (or at least answered) the request. The JSON is
/// returned verbatim to the model, so the UI owns the schema of a successful
/// result. `Err(msg)` becomes the tool's error output.
pub type WorkspaceRouter = Arc<dyn Fn(WorkspaceCall) -> Result<serde_json::Value, String> + Send + Sync>;

static ROUTER: Mutex<Option<WorkspaceRouter>> = Mutex::new(None);

/// Install (or clear) the process-wide workspace router.
///
/// Called by `close-gui` once, right before the runtime worker starts building
/// tools. Tests install their own router; `close-cli` leaves it empty, which is
/// why the tools degrade with an explicit "no workspace UI" error there.
pub fn set_router(router: Option<WorkspaceRouter>) {
    *ROUTER.lock() = router;
}

/// Whether a workspace UI is available in this process.
pub fn is_available() -> bool {
    ROUTER.lock().is_some()
}

/// Route a call to the UI. Returns `Err` with a user-readable reason when there
/// is no UI (headless CLI, worker not ready) so the model can adapt instead of
/// retrying blindly.
pub fn call(kind: CallKind, payload: serde_json::Value, timeout_ms: u64) -> Result<serde_json::Value, String> {
    let router = ROUTER.lock().clone();
    match router {
        Some(r) => r(WorkspaceCall { kind, payload, timeout_ms }),
        None => Err(format!(
            "workspace_{}: no workspace UI is connected (headless/CLI mode). \
             Tell the user to open the app window, or use read_file/run_shell instead.",
            kind.as_str()
        )),
    }
}

/// The actions `workspace_act` accepts. Kept here (not in the tool file) so the
/// UI and the tool documentation cannot drift apart.
pub const ACTIONS: [&str; 12] = [
    "click", "move", "type", "scroll", "drag", "key", "select", "back", "forward", "reload", "navigate",
    "zoom",
];

/// True when `action` is one of [`ACTIONS`] (case-insensitive).
pub fn is_action(s: &str) -> bool {
    let a = s.trim().to_ascii_lowercase();
    ACTIONS.iter().any(|x| *x == a)
}

// ---------------------------------------------------------------------------
// Wire protocol (v1.0.109-C)
// ---------------------------------------------------------------------------

/// Version of the tool ↔ panel protocol.
///
/// Bumped whenever the item shapes below change in a way an older page would
/// misread. The page checks it in `hello` and refuses to drive a panel it does
/// not understand instead of guessing — the same rule the reference implementation applies to its
/// app-server clients.
pub const PROTOCOL_VERSION: u32 = 2;

/// Capabilities this build can negotiate. The page enables a feature only when
/// the server announces it, so a new page against an old server degrades to
/// polling instead of breaking.
pub const CAPABILITIES: [&str; 4] = ["claim", "replay", "long_poll", "items"];

/// One entry in the workspace's append-only item log.
///
/// This is the whole point of the protocol layer: the panel no longer reacts to
/// whatever shape a broadcast happened to have. It consumes a **sequenced log**
/// and renders it, so a reloaded or reconnected page can resume from a cursor
/// (`since=<seq>`) and see exactly what it missed — including the outcome of a
/// request it never had a chance to execute.
///
/// Terminal items are kept so that "what happened while I was away?" is
/// answerable; the log is bounded, and truncation is reported explicitly.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkspaceItem {
    /// The agent asked for something to be performed.
    Request {
        seq: u64,
        request_id: String,
        kind: String,
        payload: serde_json::Value,
        timeout_ms: u64,
        /// Milliseconds since the call arrived (lets a late client skip stale work).
        arrived_ms: u64,
    },
    /// A panel produced the terminal answer.
    Answered {
        seq: u64,
        request_id: String,
        ok: bool,
        /// The page's JSON, verbatim (also what the tool returned).
        result: serde_json::Value,
    },
    /// Nothing answered in time; `reason` is the model-facing explanation.
    Expired {
        seq: u64,
        request_id: String,
        reason: String,
    },
    /// An `open` intent was queued for the desired-state slot.
    ///
    /// `open` is idempotent, so it is the one request shape the server will
    /// re-deliver through a second channel; logging it keeps the two channels
    /// replayable as one story.
    Deferred { seq: u64, request_id: String },
}

impl WorkspaceItem {
    pub fn seq(&self) -> u64 {
        match self {
            WorkspaceItem::Request { seq, .. }
            | WorkspaceItem::Answered { seq, .. }
            | WorkspaceItem::Expired { seq, .. }
            | WorkspaceItem::Deferred { seq, .. } => *seq,
        }
    }

    pub fn request_id(&self) -> &str {
        match self {
            WorkspaceItem::Request { request_id, .. }
            | WorkspaceItem::Answered { request_id, .. }
            | WorkspaceItem::Expired { request_id, .. }
            | WorkspaceItem::Deferred { request_id, .. } => request_id,
        }
    }

    /// `request` | `answered` | `expired` | `deferred` — the tag the page switches on.
    pub fn kind_str(&self) -> &'static str {
        match self {
            WorkspaceItem::Request { .. } => "request",
            WorkspaceItem::Answered { .. } => "answered",
            WorkspaceItem::Expired { .. } => "expired",
            WorkspaceItem::Deferred { .. } => "deferred",
        }
    }

    pub fn with_seq(self, seq: u64) -> Self {
        match self {
            WorkspaceItem::Request { request_id, kind, payload, timeout_ms, arrived_ms, .. } => {
                WorkspaceItem::Request { seq, request_id, kind, payload, timeout_ms, arrived_ms }
            }
            WorkspaceItem::Answered { request_id, ok, result, .. } => {
                WorkspaceItem::Answered { seq, request_id, ok, result }
            }
            WorkspaceItem::Expired { request_id, reason, .. } => {
                WorkspaceItem::Expired { seq, request_id, reason }
            }
            WorkspaceItem::Deferred { request_id, .. } => {
                WorkspaceItem::Deferred { seq, request_id }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_parse_accepts_aliases_and_rejects_noise() {
        assert_eq!(WorkspaceView::parse("Browser"), Some(WorkspaceView::Browser));
        assert_eq!(WorkspaceView::parse("files"), Some(WorkspaceView::Files));
        assert_eq!(WorkspaceView::parse("shell"), Some(WorkspaceView::Terminal));
        assert_eq!(WorkspaceView::parse("nonsense"), None);
    }

    #[test]
    fn call_without_router_errors_with_actionable_text() {
        let _g = crate::test_support::lock_env();
        set_router(None);
        let err = call(CallKind::Open, serde_json::json!({}), 1000).unwrap_err();
        assert!(err.contains("no workspace UI"), "got: {err}");
        assert!(err.contains("workspace_open"), "must name the tool: {err}");
    }

    #[test]
    fn router_receives_payload_and_returns_json() {
        // The router is process-global: serialize with the other tests that set it.
        let _g = crate::test_support::lock_env();
        let router: WorkspaceRouter = Arc::new(|c: WorkspaceCall| {
            assert_eq!(c.kind, CallKind::Act);
            assert_eq!(c.payload["action"], "click");
            assert_eq!(c.timeout_ms, 1234);
            Ok(serde_json::json!({"ok": true}))
        });
        set_router(Some(router));
        let out = call(CallKind::Act, serde_json::json!({"action": "click"}), 1234).unwrap();
        assert_eq!(out["ok"], true);
        assert!(is_available());
        set_router(None);
        assert!(!is_available(), "router must be clearable (test isolation)");
    }

    #[test]
    fn actions_cover_the_documented_set() {
        for a in ["click", "type", "scroll", "drag", "navigate", "zoom"] {
            assert!(is_action(a), "{a} must be a valid action");
        }
        assert!(!is_action("teleport"));
        assert_eq!(ACTIONS.len(), 12);
    }

    // ---- protocol (v1.0.109-C) -------------------------------------------

    fn item_tags() -> Vec<(&'static str, WorkspaceItem)> {
        vec![
            (
                "request",
                WorkspaceItem::Request {
                    seq: 1,
                    request_id: "r1".into(),
                    kind: "read".into(),
                    payload: serde_json::json!({"what": "state"}),
                    timeout_ms: 12_000,
                    arrived_ms: 0,
                },
            ),
            (
                "answered",
                WorkspaceItem::Answered {
                    seq: 2,
                    request_id: "r1".into(),
                    ok: true,
                    result: serde_json::json!({"ok": true}),
                },
            ),
            (
                "expired",
                WorkspaceItem::Expired {
                    seq: 3,
                    request_id: "r2".into(),
                    reason: "panel silent".into(),
                },
            ),
            (
                "deferred",
                WorkspaceItem::Deferred {
                    seq: 4,
                    request_id: "r3".into(),
                },
            ),
        ]
    }

    #[test]
    fn item_tags_are_the_wire_contract_the_page_switches_on() {
        for (tag, item) in item_tags() {
            let v = serde_json::to_value(&item).unwrap();
            assert_eq!(v["type"], tag, "{v}");
            assert_eq!(v["seq"], item.seq(), "{v}");
            assert_eq!(v["request_id"], item.request_id(), "{v}");
            assert_eq!(item.kind_str(), tag);
            let back: WorkspaceItem = serde_json::from_value(v).unwrap();
            assert_eq!(back, item, "items must round-trip");
        }
    }

    #[test]
    fn with_seq_replaces_the_cursor_without_touching_the_payload() {
        for (_, item) in item_tags() {
            let bumped = item.clone().with_seq(99);
            assert_eq!(bumped.seq(), 99);
            assert_eq!(bumped.request_id(), item.request_id());
            assert_eq!(bumped.kind_str(), item.kind_str());
        }
    }

    #[test]
    fn the_protocol_advertises_a_version_and_capabilities() {
        assert_eq!(PROTOCOL_VERSION, 2, "bump only with a documented change");
        for cap in ["claim", "replay", "long_poll", "items"] {
            assert!(CAPABILITIES.contains(&cap), "{cap} must be advertised");
        }
    }
}
