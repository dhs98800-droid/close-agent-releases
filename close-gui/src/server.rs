//! Axum HTTP server —static web files, SSE event stream, and REST API.

use std::sync::Arc;

use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Extension, FromRequest, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{sse::Event, IntoResponse, Response, Sse},
    routing::{delete, get, post},
    Json, Router,
};

use close_app_server::{
    AgentMode as WireMode, PlanItem, PlanStatus, ProtocolVersion, ServerMessage, PROTOCOL_VERSION,
};

use close_core::app_server_bridge::CoreEvent;

use close_core::event::CompactReason;

use close_core::history_reduction::Level;

use close_core::turn_outcome::Terminal;

use futures_util::stream::Stream;

use futures_util::StreamExt;

use serde::Deserialize;

use std::collections::HashMap;

use tokio::sync::broadcast;

use tokio_stream::wrappers::BroadcastStream;

use crate::dto::{AgentStateSnapshot, ApiError, ApiOk, ChatRequest};

use crate::events::AgentEvent;

use crate::state::{AgentCommand, ServerState};

const INDEX_HTML: &str = include_str!("../web/index.html");

/// The single registry for browser-loaded embedded assets.
///
/// Maintenance contract: add one row here when `index.html` references a new
/// local JS/CSS/SVG file. Routing and the unauthenticated static-file exemption
/// both consume this table, so they cannot drift apart. The integration test
/// `v105_static_assets` requests every local asset found in the real HTML.
struct EmbeddedAsset {
    path: &'static str,
    content_type: &'static str,
    source: &'static str,
}

const JAVASCRIPT: &str = "application/javascript; charset=utf-8";

const CSS: &str = "text/css; charset=utf-8";

const JSON: &str = "application/json; charset=utf-8";

const EMBEDDED_ASSETS: &[EmbeddedAsset] = &[
    EmbeddedAsset {
        path: "/style.css",
        content_type: CSS,
        source: include_str!("../web/style.css"),
    },
    // v3.1.2: shared IME composition guard. Loaded before every slice so a
    // keydown during Chinese/Japanese/Korean composition cannot fire a
    // shortcut or submit half-written text.
    EmbeddedAsset {
        path: "/ime_guard.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/ime_guard.js"),
    },
    // v5.3.1: the one built-in language is English. The catalogue is a schema-v1
    // dictionary file (see docs/i18n.md), served as-is so a third party can
    // download it, edit it into their own language and import it back through
    // the CLI, the TUI or the GUI settings page.
    EmbeddedAsset {
        path: "/lang/en.json",
        content_type: JSON,
        source: include_str!("../web/lang/en.json"),
    },
    // v3.0: the client used to be one 14,871-line app.js. It is split into five
    // contiguous slices, loaded in this order, so one file owns one area and the
    // browser still runs the identical byte stream (see app_js_source below).
    EmbeddedAsset {
        path: "/app-core.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/app-core.js"),
    },
    // v3.0.6: the composer's ONE button (Send/Stop) and what a click means.
    // Registered here because the frontend is embedded with include_str!: a
    // file that exists on disk but not in this table is a 404, and the page
    // would boot without the module its click handler binds through.
    EmbeddedAsset {
        path: "/composer_state.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/composer_state.js"),
    },
    // v5.3.1 (T08/T09): shared local interaction helpers (secret mask, quote
    // rendering, @ session references). Loaded right after composer_state.js
    // and before app-core.js, matching index.html.
    EmbeddedAsset {
        path: "/local_ux.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/local_ux.js"),
    },
    EmbeddedAsset {
        path: "/session_ref.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/session_ref.js"),
    },
    // v5.3.1: the approval prompt subsystem (row, floating card, Enter/Esc
    // keys) in its own slice so app-chat.js stays under the 4000-line budget.
    // Loaded before app-chat.js, matching index.html.
    EmbeddedAsset {
        path: "/approval_float.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/approval_float.js"),
    },
    EmbeddedAsset {
        path: "/app-chat.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/app-chat.js"),
    },
    EmbeddedAsset {
        path: "/app-tools.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/app-tools.js"),
    },
    // v5.0: turn activity blocks, live fold summary, narration, think streamer.
    EmbeddedAsset {
        path: "/activity.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/activity.js"),
    },
    // v4.2.2: cross-platform file drag-and-drop helpers (native Tauri path
    // import + browser HTML5 fallback). Own file so the five slices stay
    // inside their 4000-line budget.
    EmbeddedAsset {
        path: "/drop_import.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/drop_import.js"),
    },
    EmbeddedAsset {
        path: "/app-sessions.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/app-sessions.js"),
    },
    EmbeddedAsset {
        path: "/app-shell.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/app-shell.js"),
    },
    // v3.2: Services & plugins status panel (service registry, plugin lifecycle,
    // profile/bundle/patch layers, config HMR). Kept in its own file so the
    // five client slices stay under the 4000-line budget.
    EmbeddedAsset {
        path: "/services-panel.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/services-panel.js"),
    },
    // v5.3.1: Settings > General language dictionary controls (schema v1,
    // docs/i18n.md): view the active dictionary, export English, import/apply
    // a dictionary, restore English.
    EmbeddedAsset {
        path: "/language-panel.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/language-panel.js"),
    },
    // v3.2: sandbox capability + permission preset + project trust panel.
    EmbeddedAsset {
        path: "/permission-panel.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/permission-panel.js"),
    },
    // v3.1.2: long-term memory panel (settings -> Memory). Its own file keeps
    // the five client slices inside their line budget.
    EmbeddedAsset {
        path: "/memory-panel.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/memory-panel.js"),
    },
    // v3.1.1 (G04): the first-run wizard. Owns its own file so the five client
    // slices stay inside their line budget and the page loads it after the
    // shell whose helpers (t, apiUrl, showToast) it uses.
    EmbeddedAsset {
        path: "/wizard.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/wizard.js"),
    },
    // v3.1.2: the automation panel (schedules / goals / team tasks / workflows / webhooks).
    EmbeddedAsset {
        path: "/automation.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/automation.js"),
    },
    // v1.0.120: continuous-curvature corners (see web/squircle.js).
    // v1.0.122: runs BEFORE app.js so a broken bundle can never leave the
    // splash on screen forever (it did, via one stray identifier).
    EmbeddedAsset {
        path: "/boot-guard.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/boot-guard.js"),
    },
    EmbeddedAsset {
        path: "/squircle.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/squircle.js"),
    },
    // v1.0.133: offline TeX rendering. The fonts are inlined as data URLs in
    // katex.min.css, so no binary asset route and no CDN are needed.
    EmbeddedAsset {
        path: "/katex.min.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/katex.min.js"),
    },
    EmbeddedAsset {
        path: "/katex.min.css",
        content_type: CSS,
        source: include_str!("../web/katex.min.css"),
    },
    EmbeddedAsset {
        path: "/subagent_group.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/subagent_group.js"),
    },
    // v3.0 R6-C: the tool-row table. GENERATED from
    // close-core/data/tool-text.json, which close-cli also reads — one sentence,
    // two front ends. A drift test fails if this file is stale.
    EmbeddedAsset {
        path: "/tool_text.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/tool_text.js"),
    },
    EmbeddedAsset {
        path: "/tool_card.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/tool_card.js"),
    },
    // v3.0 (#14): inline chart blocks. Registered here because the frontend is
    // embedded with include_str! — a file that exists on disk but not in this
    // table is a 404, and the answer would silently lose its charts.
    EmbeddedAsset {
        path: "/chart-block.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/chart-block.js"),
    },
    EmbeddedAsset {
        path: "/icons.svg",
        content_type: "image/svg+xml; charset=utf-8",
        source: include_str!("../web/icons.svg"),
    },
    // v3.2: close web standalone companion (badge + window.CloseWeb status API).
    EmbeddedAsset {
        path: "/web-standalone.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/web-standalone.js"),
    },
    EmbeddedAsset {
        path: "/todo-panel.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/todo-panel.js"),
    },
    // v3.2 (agent loop parity): live loop phase / queue / retry chip. Its own
    // file because the five client slices are capped at 4000 lines each.
    EmbeddedAsset {
        path: "/loop-status.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/loop-status.js"),
    },
    // v5.3.1: Cruise Mode. The runtime switch beside the Send button; the
    // state lives on the conversation and every switch arrives as an event.
    // Registered here because the frontend is embedded with include_str!: a
    // file that exists on disk but not in this table is a 404.
    EmbeddedAsset {
        path: "/cruise.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/cruise.js"),
    },
    // v3.1.1: command palette (Ctrl+K) and the help / shortcuts overlay.
    // Registered here because the frontend is embedded with include_str!: a
    // file that exists on disk but not in this table is a 404.
    EmbeddedAsset {
        path: "/command-palette.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/command-palette.js"),
    },
    // v1.4.0: the sidebar IA table and the Close (Beta) items panel.
    EmbeddedAsset {
        path: "/sidebar-ia.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/sidebar-ia.js"),
    },
    EmbeddedAsset {
        path: "/close-rail.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/close-rail.js"),
    },
    EmbeddedAsset {
        path: "/workspace.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/workspace.js"),
    },
    // v3.0 R7-B: the workbench's tab model (empty state, strip, plus menu,
    // per-tab state). It owns no panel; the panes above stay where they are.
    EmbeddedAsset {
        path: "/ws-tabs.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/ws-tabs.js"),
    },
    // v3.0 R7-C: Review — the deliverables index and the real line diff.
    EmbeddedAsset {
        path: "/review.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/review.js"),
    },
    // v3.0 R8-F1: the canvas. Its own file owns every pixel of it, and a file
    // that is not in this table is a 404 (see the contract above).
    EmbeddedAsset {
        path: "/canvas.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/canvas.js"),
    },
    // v3.0 R8-F2: the second conversation in the workbench.
    EmbeddedAsset {
        path: "/side-chat.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/side-chat.js"),
    },
    // v3.0 (#11): the sub-agent pane of the right-hand workbench.
    // v3.0 R2-E: the image-generation settings panel.
    // v3.0 R20: the shared error-list component. Every pane that shows a
    // list of problems renders it through this one file.
    EmbeddedAsset {
        path: "/error_list.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/error_list.js"),
    },
    EmbeddedAsset {
        path: "/image-settings.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/image-settings.js"),
    },
    EmbeddedAsset {
        path: "/workbench.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/workbench.js"),
    },
    // v3.2: MCP manager drawer and plugin market/extensions panel.
    EmbeddedAsset {
        path: "/mcp-panel.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/mcp-panel.js"),
    },
    EmbeddedAsset {
        path: "/extensions-panel.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/extensions-panel.js"),
    },
    EmbeddedAsset {
        path: "/workspace.css",
        content_type: CSS,
        source: include_str!("../web/workspace.css"),
    },
    // v3.2: present-tool deliverables UI (own JS/CSS files to keep the
    // pre-existing app-*.js slices under the 4000-line budget).
    EmbeddedAsset {
        path: "/tool-parity.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/tool-parity.js"),
    },
    EmbeddedAsset {
        path: "/tool-parity.css",
        content_type: CSS,
        source: include_str!("../web/tool-parity.css"),
    },
    EmbeddedAsset {
        path: "/marked.min.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/marked.min.js"),
    },
    EmbeddedAsset {
        path: "/hljs.common.min.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/hljs.common.min.js"),
    },
    EmbeddedAsset {
        path: "/hljs.github.min.css",
        content_type: CSS,
        source: include_str!("../web/hljs.github.min.css"),
    },
    // v3.2: session event log / checkpoint / telemetry drawer (own file so the
    // five client slices stay inside their 4000-line budget).
    EmbeddedAsset {
        path: "/session-log.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/session-log.js"),
    },
    // v5.1.0: the Atelier mission view (mission cards, witnesses, receipts,
    // budget bars). Own file; read-only over /api/atelier/*.
    EmbeddedAsset {
        path: "/close-missions.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/close-missions.js"),
    },
    // v5.3.1: the session's user-visible git worktree chip (enter / leave,
    // never merges). Own file; read/write over /api/worktree*.
    EmbeddedAsset {
        path: "/worktree.js",
        content_type: JAVASCRIPT,
        source: include_str!("../web/worktree.js"),
    },
];

/// FIX: axum's default request-body limit is 2 MB, but the UI advertises a
/// 200 MB per-file cap — every real image/PDF upload was rejected before the
/// handler ran. Raise the limit on the upload route to comfortably cover
/// multiple 200 MB files in one multipart request.
const MAX_UPLOAD_BYTES: usize = 512 * 1024 * 1024;

/// v3.0.6 (I-31): the per-file ceiling the UI advertises. The route limit above
/// is the whole REQUEST, so without this one 512 MB file was "fine" and the
/// handler held a second copy in memory (bytes + data.clone()) — about 1 GB of
/// resident memory for one upload.
pub(crate) const MAX_UPLOAD_FILE_BYTES: u64 = 200 * 1024 * 1024;

/// And how many files one request may carry. A multipart body with 10k tiny
/// fields is a cheap way to make the handler loop for a long time.
const MAX_UPLOAD_FILES: usize = 20;

// ---------------------------------------------------------------------------
// Static files
// ---------------------------------------------------------------------------

/// v1.0.108: the app's own document is served over loopback HTTP, so
/// `tauri.conf.json`'s `app.security.csp` never reaches it — that config only
/// applies to pages Tauri serves itself from `tauri://`. The UI therefore
/// shipped with *no* script-level defences and, worse, no
/// `frame-ancestors`/`X-Frame-Options`: any page that could guess the port
/// (fixed at 8787 by default) could frame the real UI and redress its buttons
/// (Allow / Delete session / confirm-tool).
///
/// The policy below is the HTTP-origin equivalent of the tauri CSP, minus what
/// a loopback page cannot use: scripts stay same-origin (the UI has no inline
/// `<script>` and calls no `eval`), inline *styles* are allowed because
/// `index.html` has a `<style>` block and the chat writes `style="…"` on
/// generated nodes, and `frame-src` keeps the workspace content origin
/// (`http://127.0.0.1:<ws_port>`) framable while `frame-ancestors 'none'` denies
/// the reverse — nobody may frame *us*.
const APP_CSP: &str = "default-src 'self'; \
script-src 'self'; \
style-src 'self' 'unsafe-inline'; \
img-src 'self' data: blob: http: https:; \
font-src 'self' data:; \
media-src 'self' data: blob:; \
connect-src 'self'; \
frame-src http://127.0.0.1:* http://localhost:*; \
child-src http://127.0.0.1:* http://localhost:*; \
object-src 'none'; \
base-uri 'self'; \
form-action 'none'; \
frame-ancestors 'none'";

/// Image/file extensions that may be served to the webview.
const ASSET_EXT_ALLOW: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "avif", "ico", "pdf",
];

// ---------------------------------------------------------------------------
// v2.2.1: close-app-server protocol bridge -> GET /api/events
// ---------------------------------------------------------------------------
//
// The wire vocabulary a front end speaks (`ServerMessage`, `PROTOCOL_VERSION`,
// `PlanItem`) lives in `close-app-server`, and `close_core::app_server_bridge` is
// the pure translation table between it and close-core's event model. That
// bridge existed but was never wired to a transport; this section is the
// transport.
//
// Why a tap instead of a call at every emission site: every existing emission
// point — tool start/finish, turn start/finish, plan steps, compaction — already
// funnels through `ServerState::broadcast` / `broadcast_critical` into ONE
// `broadcast::Sender<AgentEvent>`. Subscribing to that stream sees all of them
// without touching the runtime worker, and it keeps a slow protocol client from
// ever standing between a tool and the turn that runs it.
//
// The mutable state below is the caller's half of the bridge contract the
// module documents: the per-turn `seq`, the "this turn already closed" set, and
// the bounded ring that makes a slow subscriber drop instead of block.

/// Frames buffered per subscriber.
///
/// Bounded on purpose. When a subscriber falls this far behind, `broadcast`
/// drops frames for THAT subscriber only and its stream emits a `lag` frame;
/// the publisher (a live turn) never waits.
pub const PROTOCOL_EVENTS_CAPACITY: usize = 1024;

/// Per-turn bookkeeping owned by ONE mutex.
///
/// v3.0.11 (audit P2-5): `seq` and `finished` used to be two mutexes, and
/// `next_seq` locked seq -> finished while `mark_finished` locked
/// finished -> seq — a lock-order inversion that could deadlock the bridge tap.
/// One mutex makes the order irrelevant and lets eviction look at both maps
/// atomically.
struct TurnBookkeeping {
    /// turn_id -> last seq handed out.
    seq: HashMap<String, u64>,
    /// Turns whose `turn_finished` was already sent. The GUI can report the same
    /// ending twice (a loop outcome and then `assistant_done`); the wire allows
    /// exactly one, so first-wins.
    finished: std::collections::HashSet<String>,
    /// Completion order, oldest first: eviction only drops turns listed here so
    /// a live turn's seq is never reset just because other turns filled the map.
    finished_order: std::collections::VecDeque<String>,
}

/// The per-router bridge hub: a bounded ring plus the per-turn bookkeeping the
/// pure translation table explicitly leaves to its caller.
pub struct ProtocolBridge {
    tx: broadcast::Sender<Arc<str>>,
    turns: parking_lot::Mutex<TurnBookkeeping>,
}

/// The SSE body: a hello (or a refusal), then protocol frames.
type EventStream =
    futures_util::stream::BoxStream<'static, Result<Event, std::convert::Infallible>>;

#[derive(Debug, Default, Deserialize)]
struct EventsQuery {
    /// Optional `?protocol_version=major.minor`; omitted means "this build's".
    protocol_version: Option<String>,
}

#[derive(Deserialize)]
struct TogglePluginBody {
    id: String,
    #[serde(default)]
    name: Option<String>,
    enabled: bool,
}

#[derive(Debug, Default, serde::Deserialize)]
struct CloseSessionQuery {
    /// `?new=1` starts a fresh Close conversation instead of reopening the last.
    new: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct CloseStateQuery {
    session: Option<String>,
}

// ---------------------------------------------------------------------------
// v1.4.0 Close (Beta) — items
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct ItemCreateBody {
    title: String,
    #[serde(default)]
    goal: String,
    #[serde(default)]
    cwd: String,
}

#[derive(Debug, serde::Deserialize)]
struct ItemDispatchBody {
    title: String,
    #[serde(default)]
    prompt: String,
}

#[derive(Debug, serde::Deserialize)]
struct ItemStatusBody {
    status: String,
}

#[derive(Debug, Default, Deserialize)]
struct SessionExportQuery {
    /// Output format: json (default) | md.
    format: Option<String>,
}

/// The body of a keyring action. Every field is optional: an empty body
/// is the old "retry everything" call, which keeps working.
#[derive(Debug, Clone, Default, Deserialize)]
struct KeyringAction {
    /// One slot ("profile:x", "provider:y", "model", "image").
    /// Empty means every reference.
    #[serde(default)]
    slot: String,
}

/// v3.0 R20: a key the user typed, and the slot it belongs to.
#[derive(Debug, Clone, Default, Deserialize)]
struct KeyringWrite {
    #[serde(default)]
    slot: String,
    #[serde(default)]
    key: String,
}

// ── v2.1.1: the command rule table (settings → Safety → Permission rules) ─────
//
// close-core/src/permission_rules.rs decides shell commands by prefix, but the
// only way to fill that table was to export CLOSE_PERMISSION_ALLOW / _DENY in
// a shell profile: invisible from the app and impossible to change there. The
// two routes below give the settings drawer that surface. They change no
// decision logic — the gate keeps calling Rules::from_env().
//
// The gate itself still runs on Rules::from_env(); what these routes add is the
// file they write plus `seed_permission_env_from_file`, which folds that file
// into the environment at boot — so a saved table really does apply on the next
// launch instead of being a write nothing reads.
//
// Precedence belongs to the runtime, not to this file: an environment list,
// when it has at least one rule, WINS over the JSON file (the bridge never
// overwrites an exported variable). A save is therefore "next launch" data,
// which is why both responses carry `restart_required` and say which source
// each column came from.

const PERMISSION_RULES_FILE: &str = close_core::permission_rules::RULES_FILE_NAME;

const PERMISSION_RULES_ALLOW_ENV: &str = "CLOSE_PERMISSION_ALLOW";

const PERMISSION_RULES_DENY_ENV: &str = "CLOSE_PERMISSION_DENY";

/// What the startup bridge copied OUT of the file, per column.
///
/// Needed to tell a variable the user exported from one this process seeded
/// itself: without it, saving a new table would make GET report "comes from
/// CLOSE_PERMISSION_ALLOW" for a variable nobody exported.
static SEEDED_PERMISSION_RULES: std::sync::Mutex<Option<(Vec<String>, Vec<String>)>> =
    std::sync::Mutex::new(None);

/// One rule is a command prefix; longer than this is a pasted script, not a rule.
const PERMISSION_RULE_MAX_CHARS: usize = 200;

/// Ceiling that keeps the whole table readable and the settings pane usable.
const PERMISSION_RULE_MAX_ENTRIES: usize = 200;

/// v3.0.6 (I-31): how large an image the preview route will inline as base64.
/// 32 MB of PNG is already a 43 MB data URI on the wire.
const MAX_PREVIEW_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

/// v3.0.6 (I-31): how many entries one `GET /api/files` walk may collect.
/// 5000 entries is a large project; more than that is a disk, not a workspace.
const MAX_TREE_ENTRIES: usize = 5_000;

/// v3.0.11 (audit P2-3): one byte ceiling for BOTH text preview routes and
/// ONE truncation rule: the ceiling is measured in BYTES, and a cut is moved
/// back to a UTF-8 character boundary so the string is never split mid-char.
/// Invalid UTF-8 is decoded lossily (replacement chars) instead of failing the
/// whole preview with a 500 `read_failed`.
const MAX_PREVIEW_TEXT_BYTES: usize = 200 * 1024;

/// The workbench tab set lives beside the config, in the data directory the
/// rest of the app uses (and honours CLOSE_CODE_DATA_DIR for a QA run).
const WORKBENCH_FILE: &str = "workbench.json";

/// A tab set is a handful of ids and URLs. Anything past this is not a layout
/// any user produced, so it is refused instead of written.
const WORKBENCH_MAX_BYTES: usize = 64 * 1024;

// v3.0 R8-F1 / F2: the canvas grid and the side conversation's own state.
//
// Both are small JSON documents that belong to the WORKBENCH, not to a
// conversation: losing one must never lose a message. So they follow the tab
// set's rules exactly (data root, validated shape, size cap, temp file +
// rename), and a corrupt file reads as null — the pane then starts empty,
// which is a state a user can act on.

const CANVAS_FILE: &str = "canvas.json";

const SIDECHAT_FILE: &str = "sidechat.json";

/// Card lists and a session id are bytes, not documents. Anything past this is
/// not something a user produced, so it is refused instead of written.
const PANE_STATE_MAX_BYTES: usize = 256 * 1024;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// JSON extractor that tolerates a UTF-8 BOM prefix (some clients send one;
/// serde's default extractor rejects it with "expected value at line 1 column 1").
struct BomJson<T>(T);

/// The client slices, in load order, rejoined into one text.
///
/// The split is an authoring boundary, not a runtime one: the browser receives
/// the same concatenation it always did. Source-pinning tests (runtime.rs,
/// v104_vendor_adaptation, v300_*) assert against the client as one document, so
/// they read it through here instead of including a file that no longer exists.
///
/// The UI strings are not part of this text: the page fetches the effective
/// dictionary from `/api/i18n/bootstrap`, which merges the active user
/// dictionary over the built-in English catalogue.
pub fn app_js_source() -> String {
    const SLICES: &[&str] = &[
        include_str!("../web/app-core.js"),
        include_str!("../web/approval_float.js"),
        include_str!("../web/app-chat.js"),
        include_str!("../web/app-tools.js"),
        include_str!("../web/activity.js"),
        include_str!("../web/app-sessions.js"),
        include_str!("../web/app-shell.js"),
    ];
    SLICES.concat()
}

mod agents;
mod assets;
mod atelier;
mod automation;
pub(crate) mod files;
mod folders;
mod i18n;
mod permissions;
mod protocol;
mod providers;
mod routing;
mod services;
mod sessions;
mod settings;
mod tools;
mod worktree;

use assets::api_asset;
use assets::api_asset_token;
use assets::api_cli_open;
use assets::api_sound;
pub(crate) use assets::asset_private_state;
use assets::asset_private_state_in;
use assets::path_is_under;
use assets::path_is_under_impl;
use assets::resolve_asset_path;
use assets::resolve_deepest;
use assets::serve_embedded_asset;
use atelier::api_atelier_mission;
use atelier::api_atelier_mission_pause;
use atelier::api_atelier_mission_resume;
use atelier::api_atelier_mission_stop;
use atelier::api_atelier_missions;
use automation::api_goal_command;
use automation::api_goal_create;
use automation::api_goal_get;
use automation::api_ralph_run;
use automation::api_schedule_create;
use automation::api_schedule_delete;
use automation::api_schedule_history;
use automation::api_schedule_list;
use automation::api_schedule_patch;
use automation::api_schedule_run;
use automation::api_schedule_tick;
use automation::api_schedule_view;
use automation::api_team_create;
use automation::api_team_get;
use automation::api_team_list;
use automation::api_team_mode;
use automation::api_team_update;
use automation::api_webhook_delete;
use automation::api_webhook_get;
use automation::api_webhook_notifications;
use automation::api_webhook_notifications_read;
use automation::api_webhook_patch;
use automation::api_webhook_test;
use automation::api_webhook_trigger;
use automation::api_webhooks_create;
use automation::api_webhooks_list;
use automation::api_workflow_run;
use automation::api_workflow_run_get;
use automation::api_workflow_runs;
use automation::api_workflows_delete;
use automation::api_workflows_list;
use automation::api_workflows_save;
use agents::api_agents_interrupt;
use agents::api_agents_list;
use agents::api_agents_send;
use agents::api_agents_wait;
use automation::auto_session;
use automation::auto_target_from_body;
use automation::load_cfg_for_write;
use automation::schedule_timing_from_body;
use files::api_files_content;
use files::api_files_tree;
use files::api_image_get;
use files::api_image_put;
use files::api_image_test;
use files::api_preimage;
use files::api_upload;
use files::is_task_id_component;
use files::preview_path_allowed;
use files::preview_roots;
use files::read_preview_text_blocking;
use files::resolve_preview_path;
use files::resolve_preview_path_in;
use files::sanitize_filename;
use files::sanitize_session_id;
use folders::api_folder_delete;
use folders::api_folder_rename;
use folders::api_folders_create;
use folders::api_folders_list;
use folders::api_net_egress;
use folders::api_session_folder;
use folders::intercept_effective;
use folders::intercept_source;
use folders::resolve_model;
use folders::validate_folder_name;
use i18n::api_i18n_activate;
use i18n::api_i18n_bootstrap;
use i18n::api_i18n_export;
use i18n::api_i18n_import;
use i18n::api_i18n_reset;
use i18n::api_i18n_status;
use permissions::api_allowlist_delete;
use permissions::api_allowlist_get;
use permissions::api_permission_rules_get;
use permissions::api_permission_rules_put;
use permissions::api_permissions_presets;
use permissions::api_project_trust_get;
use permissions::api_project_trust_post;
use permissions::api_sandbox_status;
use permissions::api_set_approval_policy;
use permissions::api_set_permission_preset;
use permissions::ascii_message;
use permissions::error_response;
use permissions::json_content_type;
use permissions::parse_judge_timeout_value;
use permissions::parse_max_turn_secs_value;
use permissions::permission_column_from_env;
use permissions::permission_env_list;
use permissions::permission_rules_path;
use permissions::read_permission_rules_file;
use permissions::remember_seeded_permission_lists;
use permissions::seed_permission_env_from_file;
use permissions::seeded_permission_lists;
use permissions::split_permission_list;
use permissions::status_workspace;
use permissions::validate_permission_list;
use protocol::active_plan_text;
use protocol::events;
pub use protocol::hello_frame;
pub use protocol::lag_frame;
pub use protocol::plan_items_from_text;
use protocol::protocol_error_frame;
pub use protocol::spawn_protocol_bridge;
use protocol::strip_plan_marker;
pub use protocol::terminal_from_loop;
use providers::api_approve;
use providers::api_ask;
use providers::api_cancel;
use providers::api_chat;
use providers::api_client_log;
use providers::api_hanging_kill;
use providers::api_hardware;
use providers::api_models;
use providers::api_models_discover;
use providers::api_platform;
use providers::api_setup_folders;
use providers::api_setup_local;
use providers::api_setup_test;
use providers::api_task_estimate;
use providers::api_undo;
use providers::api_update_cancel;
use providers::api_update_check;
use providers::api_update_download;
use providers::api_update_install;
use providers::api_update_status;
use providers::api_usage;
use providers::api_vendors;
use providers::api_vendors_post;
use routing::api_auth;
use routing::api_healthz;
use routing::api_readyz;
use routing::api_web_info;
use routing::authoritative_port;
use routing::authority_host;
use routing::constant_time_eq_str;
use routing::embedded_asset;
use routing::host_allowed;
use routing::index;
use routing::query_param;
pub use routing::router;
use services::api_events;
use services::api_profile_reload;
use services::api_services;
use services::api_services_toggle_plugin;
use services::api_state;
use services::api_tokenizer;
use sessions::api_close_session;
use sessions::api_close_state;
use sessions::api_history;
use sessions::api_item_dispatch;
use sessions::api_item_get;
use sessions::api_item_status;
use sessions::api_item_stop_all;
use sessions::api_item_task_cancel;
use sessions::api_items_create;
use sessions::api_items_list;
use sessions::api_reasoning_get;
use sessions::api_reasoning_post;
use sessions::api_session_active;
use sessions::api_session_archive;
use sessions::api_session_cancel;
use sessions::api_session_cruise_get;
use sessions::api_session_cruise_post;
use sessions::api_session_delete;
use sessions::api_session_events;
use sessions::api_session_export;
use sessions::api_session_fork;
use sessions::api_session_recover;
use sessions::api_session_rename;
use sessions::api_session_replay;
use sessions::api_session_telemetry;
use sessions::api_session_truncate;
use sessions::api_session_unarchive;
use sessions::api_sessions_create;
use sessions::api_sessions_list;
use sessions::api_sessions_running;
use sessions::api_sessions_search;
use sessions::export_attachment_filename;
use sessions::session_dtos;
use settings::api_advisor_get;
use settings::api_advisor_post;
use settings::api_keyring_migrate;
use settings::api_keyring_plaintext;
use settings::api_keyring_put;
use settings::api_keyring_reseal;
use settings::api_keyring_retry;
use settings::api_keyring_retry_slot;
use settings::api_keyring_status;
use settings::api_model_set;
use settings::api_profile_active;
use settings::api_profiles_get;
use settings::api_profiles_post;
use settings::api_settings_get;
use settings::api_settings_post;
use settings::global_active_model;
use settings::global_active_profile;
use settings::key_failure_sentence;
use tools::api_canvas_get;
use tools::api_canvas_put;
use tools::api_changes;
use tools::api_compact;
use tools::api_deliverables;
use tools::api_jobs;
use tools::api_memory_add;
use tools::api_memory_delete;
use tools::api_memory_list;
use tools::api_plan_get;
use tools::api_sidechat_get;
use tools::api_sidechat_put;
use tools::api_subagents;
use tools::api_subagents_unknown;
use tools::api_subagents_unknown_clear;
use tools::api_skills_list;
use tools::api_tools_delete;
use tools::api_tools_list;
use tools::api_workbench_get;
use tools::api_workbench_put;
use tools::compact_session_blocking;
use tools::format_epoch;
use tools::pane_state_path;
use tools::read_pane_state;
use tools::workbench_path;
use tools::write_pane_state;
use worktree::api_worktree_enter;
use worktree::api_worktree_exit;
use worktree::api_worktree_get;

#[cfg(test)]
mod asset_path_tests;
#[cfg(test)]
mod asset_tests;
#[cfg(test)]
mod permission_rules_route_tests;
#[cfg(test)]
mod preview_path_tests;
