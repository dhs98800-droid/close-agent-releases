//! Embedded workspace server (v1.0.107, hardened in v1.0.108).
//!
//! Two jobs, both owned here:
//!
//! 1. **The content origin.** A second axum listener on a random loopback port
//!    serves one document per *capability handle* — `/d/<handle>/…`, where the
//!    32-hex handle is minted by the app origin only, expires (12 h) and is
//!    evicted LRU (512 entries). The URL therefore carries no shared secret: a
//!    page opened here learns its own handle and nothing else, and a handle
//!    resolves to exactly one document (plus that document's own folder, or its
//!    own host when proxied). It is deliberately a *different origin* from the
//!    app, so a generated page can never read `window.__API_TOKEN__`, the app
//!    DOM, or this server's authenticated API. The injected [`BRIDGE_JS`] is the
//!    only channel, and it only speaks DOM primitives over `postMessage`.
//!
//! 2. **The tool bridge.** `workspace_open/act/read` block on a one-shot that the
//!    UI resolves through `POST /api/workspace/result` — the same pattern the
//!    proven `ask_user` channel uses. A timeout turns into an actionable error
//!    instead of a hung agent loop.
//!
//! Everything here is read-only against the filesystem, gated by the roots
//! **and** `close_core::path_policy` (system dirs / credentials refused). The
//! roots are `tools.allowed_dirs` when the user configured any — v1.0.108 made
//! that a restriction rather than a hint — plus the scratch temp dir; with no
//! configured roots they default to the process cwd and the home directory.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{sse::Event, IntoResponse, Response, Sse},
    routing::{get, post},
    Json, Router,
};
use parking_lot::Mutex;
use tokio_stream::wrappers::UnboundedReceiverStream;

use crate::events::AgentEvent;
use crate::state::ServerState;

/// The user's home directory (`HOME` on unix, `USERPROFILE` on Windows).
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// Random hex token for the content origin (never the API token).
fn random_token(len: usize) -> String {
    let mut out = String::new();
    while out.len() < len {
        out.push_str(&uuid::Uuid::new_v4().to_string().replace('-', ""));
    }
    out.truncate(len);
    out
}

/// The in-page bridge, injected into every HTML document the content origin
/// serves. Kept as a separate .js file so it can be linted/read as source, and
/// served with `no-store` so a bridge update is never masked by a cache.
pub const BRIDGE_JS: &str = include_str!("../web/workspace_bridge.js");

/// Upper bounds that keep a hostile/huge page from eating the app's memory.
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_TREE_ENTRIES: usize = 400;
const MAX_EXEC_OUTPUT: usize = 2 * 1024 * 1024;
const EXEC_TIMEOUT: Duration = Duration::from_secs(120);

/// v3.1.2 (audit P2 #18): tests shorten the streaming-command timeout with
/// CLOSE_WORKSPACE_EXEC_TIMEOUT_SECS; production keeps the 120s constant.
fn exec_timeout() -> Duration {
    std::env::var("CLOSE_WORKSPACE_EXEC_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map(Duration::from_secs)
        .unwrap_or(EXEC_TIMEOUT)
}
/// How long a minted document handle stays valid.
const HANDLE_TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// Hard cap on live handles (LRU-evicted) so a long session cannot grow forever.
const MAX_HANDLES: usize = 512;
/// Redirect hops the proxy will follow, each one re-vetted by `guard_url`.
const MAX_REDIRECTS: usize = 5;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Workspace runtime state, owned by [`ServerState`].
/// One minted document: the only thing a content-origin handle can resolve to.
#[derive(Clone)]
pub enum HandleKind {
    /// A local file. `dir` is the sole directory its relative requests may read
    /// from — the document's own folder, never "the filesystem".
    File { path: PathBuf, dir: PathBuf },
    /// A remote page reached through the proxy.
    Proxy { url: reqwest::Url },
    /// The "nothing open yet" page.
    Blank,
}

/// Capability table: opaque handle → the one document it names.
///
/// Content-origin URLs are `/d/<handle>/…`, and a handle can only be minted by
/// the **app origin** (which requires the API token). A page therefore never
/// receives a path-shaped URL it could bend into another file: its own handle
/// resolves to exactly one document, relative subresource requests stay inside
/// that document's folder (or that document's host, for proxied pages), and the
/// handle itself is unguessable.
pub struct Handles {
    map: HashMap<String, (HandleKind, std::time::Instant)>,
    order: std::collections::VecDeque<String>,
}

impl Handles {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: std::collections::VecDeque::new(),
        }
    }

    fn insert(&mut self, kind: HandleKind) -> String {
        let handle = random_token(32);
        self.map
            .insert(handle.clone(), (kind, std::time::Instant::now()));
        self.order.push_back(handle.clone());
        while self.order.len() > MAX_HANDLES {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
        handle
    }

    /// Look a handle up, enforcing the TTL and refreshing its LRU position.
    ///
    /// v3.0.6 (I-36): two semantics were wrong. The timestamp was reset on every
    /// hit, so the documented "expires after 12 h" was really "expires 12 h
    /// after it was last used" — a handle in constant use never expired. And the
    /// eviction order was mint order, never touched on a hit, so a document the
    /// user was working in was dropped after 512 later mints as if it were idle.
    /// Expiry is now fixed at mint time, and a hit moves the handle to the young
    /// end of the queue.
    fn get(&mut self, handle: &str) -> Option<HandleKind> {
        let (kind, at) = self.map.get(handle)?.clone();
        if at.elapsed() > HANDLE_TTL {
            self.map.remove(handle);
            self.order.retain(|h| h != handle);
            return None;
        }
        if let Some(pos) = self.order.iter().position(|h| h == handle) {
            self.order.remove(pos);
            self.order.push_back(handle.to_string());
        }
        Some(kind)
    }
}

/// How long a panel heartbeat keeps the panel "alive" (v1.0.109).
///
/// The pane polls `GET /api/workspace/desired` every 1.5 s, so a healthy panel
/// is never close to this bound. An occluded WKWebView (WebKit throttles timers
/// of a hidden/occluded page to roughly one per minute) or a page whose JS died
/// crosses it within a few seconds — and that is exactly what must be detected:
/// such a page **cannot** answer, so waiting out the tool's full budget only
/// costs the model a round trip plus a misleading error.
pub const PANEL_ALIVE_MS: u64 = 8_000;

/// Re-send offsets for the request event (v1.0.109).
///
/// One broadcast is a best-effort frame and the panel can miss it (reload in
/// progress, throttled timer, dropped SSE frame). Re-broadcasting the *same*
/// request id is safe: the page de-duplicates on `request_id`.
const RETRY_AT_MS: [u64; 2] = [450, 1_400];

/// A tool → panel request parked while the tool thread blocks.
///
/// v1.0.109 keeps the whole call (not just the reply channel) so the panel can
/// recover a request it never heard: `GET /api/workspace/desired` lists what is
/// still pending and the page claims it by id. Since v1.0.109-B the claim is
/// recorded here too, so exactly one panel owns a request at a time.
pub struct PendingCall {
    pub sender: std::sync::mpsc::Sender<String>,
    pub kind: String,
    pub payload: serde_json::Value,
    pub timeout_ms: u64,
    pub created: std::time::Instant,
    /// Which panel claimed it (`None` = nobody has picked it up yet).
    pub owner: Option<String>,
    pub claimed_at: Option<std::time::Instant>,
}

/// How long a claim stays exclusive before another panel may steal it.
///
/// The claiming page both answers and keeps polling, so a healthy page releases
/// the request by answering it long before this. Crossing it means the page died
/// mid-execution (or began a reload), and the request must become available
/// again instead of dying with it.
pub const CLAIM_TTL_MS: u64 = 6_000;

/// How long before the *same* panel is offered a request again.
///
/// A page that claimed a request and then reloaded has no memory of it; the
/// server therefore repeats the offer. A page that is still working on it
/// de-duplicates by id, so a repeat costs nothing.
pub const REDELIVER_MS: u64 = 1_500;

/// What to do with one parked request when `asking` wants work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// Nobody owns it yet.
    New,
    /// This panel owned it and enough time passed that it may have lost it.
    Redeliver,
    /// Owned by another panel that has gone quiet: take it over.
    Steal,
    /// Owned and still fresh — do not touch.
    Skip,
}

impl Claim {
    pub fn as_str(self) -> &'static str {
        match self {
            Claim::New => "new",
            Claim::Redeliver => "redeliver",
            Claim::Steal => "steal",
            Claim::Skip => "skip",
        }
    }
}

/// Pure claim decision, so the exclusivity rules can be tested without sleeping.
pub fn claim_decision(
    current: Option<&str>,
    claimed_age_ms: Option<u64>,
    asking: &str,
) -> Claim {
    match (current, claimed_age_ms) {
        (None, _) => Claim::New,
        (Some(owner), age) if owner == asking => match age {
            Some(ms) if ms >= REDELIVER_MS => Claim::Redeliver,
            // No timestamp (should not happen) still belongs to us.
            None => Claim::Redeliver,
            _ => Claim::Skip,
        },
        (Some(_), Some(ms)) if ms >= CLAIM_TTL_MS => Claim::Steal,
        (Some(_), _) => Claim::Skip,
    }
}

/// Liveness of the embedded panel, refreshed by its poll/heartbeat.
#[derive(Default)]
pub struct PanelLiveness {
    pub last_seen: Option<std::time::Instant>,
    pub beats: u64,
    /// The last panel id that polled (v1.0.109-C). Proves a *page* is driving
    /// the channel, not merely that some HTTP client once said hello.
    pub last_owner: Option<String>,
}

/// The append-only item log (v1.0.109-C).
///
/// The panel consumes a sequenced log instead of ad-hoc event shapes, which is
/// what makes a reload recoverable: it asks for everything after its cursor and
/// re-renders. The ring is bounded; when a cursor predates what is still held,
/// the reply says `truncated` rather than silently skipping the gap.
pub struct Journal {
    next_seq: u64,
    ring: std::collections::VecDeque<close_core::workspace::WorkspaceItem>,
    dropped: u64,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            next_seq: 0,
            ring: std::collections::VecDeque::new(),
            dropped: 0,
        }
    }
}

/// How many items the log keeps. A long agent session produces two items per
/// call, so 256 covers the last ~128 calls — enough to explain "what happened"
/// without becoming a memory leak.
const ITEM_LOG_MAX: usize = 256;

impl Journal {
    fn push(&mut self, item: close_core::workspace::WorkspaceItem) -> u64 {
        self.next_seq += 1;
        let seq = self.next_seq;
        self.ring.push_back(item.with_seq(seq));
        while self.ring.len() > ITEM_LOG_MAX {
            self.ring.pop_front();
            self.dropped += 1;
        }
        seq
    }

    /// Items after `since`, plus whether the request fell outside the ring.
    fn since(&self, since: u64) -> (Vec<close_core::workspace::WorkspaceItem>, bool) {
        // Either the wanted history was evicted, or the cursor belongs to a
        // previous process (it can only be ahead of us after a restart).
        let truncated = since < self.dropped || since > self.next_seq;
        let items = self
            .ring
            .iter()
            .filter(|i| i.seq() > since)
            .cloned()
            .collect();
        (items, truncated)
    }

    fn cursor(&self) -> u64 {
        self.next_seq
    }
}

pub struct WorkspaceRuntime {
    /// Bound port of the content origin (0 until the listener is up).
    pub content_port: Arc<Mutex<u16>>,
    /// Directories the workspace may read from.
    pub roots: Arc<Mutex<Vec<PathBuf>>>,
    /// Minted document capabilities (see [`Handles`]).
    pub handles: Arc<Mutex<Handles>>,
    /// Pending tool → UI requests: request_id → parked call.
    pub pending: Arc<Mutex<HashMap<String, PendingCall>>>,
    /// Whether a live panel has checked in recently.
    pub panel: Arc<Mutex<PanelLiveness>>,
    /// Sequenced request/answer history (v1.0.109-C).
    pub journal: Arc<Mutex<Journal>>,
    /// Terminal runs currently streaming (pid → label) for the kill switch.
    pub running_commands: Arc<Mutex<HashMap<u32, String>>>,
    /// Desired-state slot: the last `open` the server wants the panel to show.
    ///
    /// SSE is a best-effort channel — a reloaded, occluded or throttled WebView
    /// can miss the event entirely, and the tool used to sit there for its whole
    /// budget and then report a bare timeout. The server therefore records the
    /// intent here; the panel polls it (1.5 s) and converges even when the event
    /// was lost. `seq` makes the poll idempotent: the page applies a new value
    /// exactly once.
    pub desired: Arc<Mutex<(u64, Option<serde_json::Value>)>>,
}

/// Build the readable roots.
///
/// v1.0.108 made `tools.allowed_dirs` the whole read surface; v1.0.131 narrows
/// that back to the **agent's** write scope only.
///
/// The panel is read-only, and the user's complaint was concrete: with the
/// agent scoped to `~/Desktop/工作`, `workspace_open` refused `~/Desktop` and
/// `~/workspace` with "outside the workspace roots" — the panel could not show
/// the user their own files. So the configured dirs still decide the agent's
/// cwd, but the panel's readable roots are configured dirs **plus** `$HOME`
/// (and the temp dir, where generated artefacts land). `path_policy` still
/// refuses credentials and system directories on every path.
fn roots_from(
    configured: &[PathBuf],
    cwd: Option<PathBuf>,
    home: Option<PathBuf>,
    temp: PathBuf,
) -> Vec<PathBuf> {
    let configured: Vec<PathBuf> = configured
        .iter()
        .filter(|d| !d.as_os_str().is_empty())
        .cloned()
        .collect();
    let mut roots: Vec<PathBuf> = Vec::new();
    if configured.is_empty() {
        if let Some(c) = cwd {
            roots.push(c);
        }
        if let Some(h) = home {
            roots.push(h);
        }
    } else {
        roots.extend(configured);
        // v1.0.131: the panel may read the user's own home even when the agent
        // is scoped to a subdirectory of it. Read-only, path_policy still runs.
        if let Some(h) = home {
            roots.push(h);
        }
    }
    roots.push(temp);
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut dedup: Vec<PathBuf> = Vec::new();
    for r in roots {
        let canon = std::fs::canonicalize(&r).unwrap_or(r);
        if !seen.iter().any(|s| *s == canon) {
            seen.push(canon.clone());
            dedup.push(canon);
        }
    }
    dedup
}

impl WorkspaceRuntime {
    pub fn new() -> Self {
        let configured = close_core::config::Config::load_auto().tools.allowed_dirs;
        let roots = roots_from(
            &configured,
            std::env::current_dir().ok(),
            home_dir(),
            std::env::temp_dir(),
        );
        Self {
            content_port: Arc::new(Mutex::new(0)),
            roots: Arc::new(Mutex::new(roots)),
            handles: Arc::new(Mutex::new(Handles::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            panel: Arc::new(Mutex::new(PanelLiveness::default())),
            journal: Arc::new(Mutex::new(Journal::default())),
            running_commands: Arc::new(Mutex::new(HashMap::new())),
            desired: Arc::new(Mutex::new((0, None))),
        }
    }

    /// Append one item to the log and return its sequence number.
    pub fn log_item(&self, item: close_core::workspace::WorkspaceItem) -> u64 {
        self.journal.lock().push(item)
    }

    /// The current cursor (last assigned sequence).
    pub fn cursor(&self) -> u64 {
        self.journal.lock().cursor()
    }

    /// The panel polled or answered: it is alive *now*.
    pub fn panel_touch(&self) {
        self.panel_touch_owner("");
    }

    /// Keep the panel alive without counting a beat.
    ///
    /// A held long-poll touches liveness on every tick so it cannot be declared
    /// dead mid-wait; `beats` must still mean "requests seen", not "ticks spent".
    pub fn panel_tick(&self) {
        self.panel.lock().last_seen = Some(std::time::Instant::now());
    }

    /// Same, but remembers which panel id showed up.
    pub fn panel_touch_owner(&self, owner: &str) {
        let mut p = self.panel.lock();
        p.last_seen = Some(std::time::Instant::now());
        p.beats += 1;
        if !owner.is_empty() {
            p.last_owner = Some(owner.to_string());
        }
    }

    /// The panel id last seen on the channel (`None` = nothing has polled).
    pub fn panel_owner(&self) -> Option<String> {
        self.panel.lock().last_owner.clone()
    }

    /// Heartbeats observed so far (diagnostics).
    pub fn panel_beats(&self) -> u64 {
        self.panel.lock().beats
    }

    /// Milliseconds since the panel last checked in (`None` = never).
    pub fn panel_age_ms(&self) -> Option<u64> {
        self.panel
            .lock()
            .last_seen
            .map(|t| t.elapsed().as_millis() as u64)
    }

    /// A panel whose heartbeat is fresh enough to be able to answer.
    pub fn panel_alive(&self) -> bool {
        matches!(self.panel_age_ms(), Some(ms) if ms <= PANEL_ALIVE_MS)
    }

    pub fn port(&self) -> u16 {
        *self.content_port.lock()
    }

    /// `http://127.0.0.1:<port>` of the content origin (empty until bound).
    pub fn origin(&self) -> String {
        let port = self.port();
        if port == 0 {
            String::new()
        } else {
            format!("http://127.0.0.1:{port}")
        }
    }

    /// Mint a capability URL for a local file.
    ///
    /// Refusals name the reason so the UI can show it verbatim.
    pub fn url_for_path(&self, path: &Path) -> Result<String, String> {
        let real = std::fs::canonicalize(path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        if real.is_dir() {
            return Err(format!("{} is a folder", real.display()));
        }
        if let Some(reason) = content_denied(&real) {
            return Err(reason);
        }
        // v1.0.109: a dead content origin used to produce `Ok("")`, i.e. a
        // capability URL that is the empty string — which the preview rendered
        // as `<img src="">`, a silent blank. Say it out loud instead.
        if self.port() == 0 {
            return Err(
                "the workspace content server is not running, so files cannot be shown in the \
                 panel. Restart Close Agent; if it stays down, the loopback port is blocked."
                    .to_string(),
            );
        }
        let dir = real
            .parent()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("/"));
        let handle = self.handles.lock().insert(HandleKind::File { path: real, dir });
        Ok(self.doc_url(&handle))
    }

    /// Compatibility wrapper: an empty string means "cannot be opened".
    pub fn file_url(&self, path: &Path) -> String {
        self.url_for_path(path).unwrap_or_default()
    }

    /// Mint a capability URL for a remote page (already vetted by `guard_url`).
    pub fn url_for_remote(&self, url: reqwest::Url) -> String {
        let handle = self.handles.lock().insert(HandleKind::Proxy { url });
        self.doc_url(&handle)
    }

    /// Mint a capability URL for the "nothing open yet" page.
    pub fn blank_url(&self) -> String {
        let handle = self.handles.lock().insert(HandleKind::Blank);
        self.doc_url(&handle)
    }

    pub fn doc_url(&self, handle: &str) -> String {
        let port = self.port();
        if port == 0 {
            return String::new();
        }
        format!("{}/d/{}/", self.origin(), handle)
    }

    pub fn handle_get(&self, handle: &str) -> Option<HandleKind> {
        self.handles.lock().get(handle)
    }

    pub fn roots_snapshot(&self) -> Vec<String> {
        self.roots
            .lock()
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    }
}

impl Default for WorkspaceRuntime {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Path policy
// ---------------------------------------------------------------------------

fn expand_tilde(raw: &str) -> String {
    let raw = raw.trim();
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        if let Some(home) = home_dir() {
            let rest = raw.trim_start_matches('~').trim_start_matches(['/', '\\']);
            return home.join(rest).to_string_lossy().to_string();
        }
    }
    raw.to_string()
}

/// Resolve a model/user supplied path to a real path inside the allowed roots.
///
/// Refusals are explicit and human-readable: the UI shows them verbatim, and the
/// agent gets them as a tool error, so "why can't I open this" never has to be
/// guessed.
pub fn resolve_path(raw: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let expanded = expand_tilde(raw);
    if expanded.trim().is_empty() {
        return Err("empty path".to_string());
    }
    let mut candidate = PathBuf::from(&expanded);
    if candidate.is_relative() {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        candidate = cwd.join(candidate);
    }
    let real = std::fs::canonicalize(&candidate)
        .map_err(|_| format!("path not found: {expanded}"))?;
    if let Some(reason) = close_core::path_policy::refusal(&real) {
        return Err(format!(
            "refused: {} is in a protected location ({})",
            real.display(),
            reason.reason()
        ));
    }
    // Roots may arrive as a symlinked spelling (`/var` vs `/private/var` on
    // macOS), while `real` is always canonical, so compare canonical roots.
    let inside = roots.iter().any(|r| {
        let canon = std::fs::canonicalize(r).unwrap_or_else(|_| r.clone());
        real.starts_with(&canon)
    });
    if !inside {
        return Err(format!(
            "refused: {} is outside the workspace roots",
            real.display()
        ));
    }
    Ok(real)
}

fn mime_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "cjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "map" => "application/json; charset=utf-8",
        "txt" | "log" | "ini" | "cfg" | "conf" | "env" => "text/plain; charset=utf-8",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "csv" | "tsv" => "text/csv; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "rs" | "toml" | "py" | "ts" | "tsx" | "jsx" | "go" | "c" | "h" | "cpp" | "hpp" | "java"
        | "kt" | "swift" | "rb" | "php" | "sh" | "zsh" | "bash" | "yml" | "yaml" | "sql" => {
            "text/plain; charset=utf-8"
        }
        _ => "application/octet-stream",
    }
}

fn is_html(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "html" | "htm"
    )
}

/// Inject the bridge script into an HTML document.
///
/// Inserted before `</body>` when present (so page scripts that touch
/// `document.body` at load still see a complete body), appended otherwise.
/// A document that already carries the marker is left alone — refreshing a page
/// must not stack bridges.
pub fn inject_bridge(html: &str, bridge_src: &str) -> String {
    const MARKER: &str = "data-close-bridge";
    if html.contains(MARKER) {
        return html.to_string();
    }
    let tag = format!(
        "<script src=\"{bridge_src}\" {MARKER}=\"1\" defer></script>"
    );
    let lower = html.to_ascii_lowercase();
    if let Some(idx) = lower.rfind("</body>") {
        let mut out = String::with_capacity(html.len() + tag.len());
        out.push_str(&html[..idx]);
        out.push_str(&tag);
        out.push_str(&html[idx..]);
        out
    } else {
        format!("{html}{tag}")
    }
}

// ---------------------------------------------------------------------------
// Content origin (second listener, per-document capabilities, read-only)
// ---------------------------------------------------------------------------

/// Paths the content origin must never serve, whatever handle points at them.
///
/// Three layers, because one is not enough:
///   1. `close_core::path_policy` — system directories and classic credential
///      files (the policy every other file tool already obeys).
///   2. The agent's own private state — journal, trash, database, audit log,
///      exactly the set `/api/asset` already filters (see
///      [`crate::server::asset_private_state`]).
///   3. A name-based guard for key material, dot-directories that hold
///      credentials, and SQLite files.
fn content_denied(path: &Path) -> Option<String> {
    if let Some(reason) = close_core::path_policy::refusal(path) {
        return Some(format!(
            "refused: {} is in a protected location ({})",
            path.display(),
            reason.reason()
        ));
    }
    if crate::server::asset_private_state(path) {
        return Some(format!(
            "refused: {} is Close Agent's own private state",
            path.display()
        ));
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    for marker in [
        "/.close/",
        "/.close-code/",
        "/.close-journal/",
        "/.ssh/",
        "/.aws/",
        "/.kube/",
        "/.config/gcloud/",
        "/.azure/",
        "/.terraform.d/",
        "/.gnupg/",
        "/.config/gh/",
        "/.docker/",
        "/keychains/",
    ] {
        if lower.contains(marker) || lower.ends_with(marker.trim_end_matches('/')) {
            return Some(format!(
                "refused: {} holds credentials Close Agent will not serve",
                path.display()
            ));
        }
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let credential_like = matches!(
        name.as_str(),
        ".env" | "credentials" | "cookies" | ".netrc" | "known_hosts"
            | ".npmrc" | ".pypirc" | ".vault-token" | ".git-credentials"
            | "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519"
    ) || name.starts_with(".env.")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.ends_with(".kdbx")
        || name.ends_with(".db")
        || name.ends_with(".db-wal")
        || name.ends_with(".db-shm")
        || name.ends_with(".sqlite")
        || name.ends_with(".sqlite3");
    if credential_like {
        return Some(format!(
            "refused: {} looks like a credential or database file",
            path.display()
        ));
    }
    None
}

/// Content-Security-Policy for a served document.
///
/// `connect-src 'self'` and `form-action 'none'` are the exfiltration stop: a
/// document may talk to its own handle (that is how its own assets and in-page
/// `fetch()` calls work) and to nothing else. A *local* document may read its
/// sibling files, so it additionally gets no network at all; a proxied page can
/// reach no local file, so it keeps its CDN assets.
fn csp_for(kind: &HandleKind) -> String {
    let assets = match kind {
        HandleKind::Proxy { .. } => {
            "default-src 'self' data: blob: 'unsafe-inline' 'unsafe-eval' https: http:"
        }
        _ => "default-src 'self' data: blob: 'unsafe-inline' 'unsafe-eval'",
    };
    format!(
        "{assets}; connect-src 'self'; form-action 'none'; base-uri 'self'; \
         frame-ancestors http://127.0.0.1:* http://localhost:*"
    )
}

fn content_headers(mime: &str, cache: &'static str, kind: &HandleKind) -> [(header::HeaderName, String); 5] {
    [
        (header::CONTENT_TYPE, mime.to_string()),
        (header::CACHE_CONTROL, cache.to_string()),
        (header::CONTENT_SECURITY_POLICY, csp_for(kind)),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        (
            header::REFERRER_POLICY,
            "no-referrer".to_string(),
        ),
    ]
}

fn plain(status: StatusCode, msg: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        msg.to_string(),
    )
        .into_response()
}

const BLANK_HTML: &str = "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Close Agent</title>\
<style>html,body{height:100%;margin:0;background:#fff;color:#6B6B6B;font:13px -apple-system,system-ui,sans-serif;display:flex;align-items:center;justify-content:center}</style>\
</head><body><div>Nothing open yet</div></body></html>";

fn bridge_src(origin: &str, handle: &str) -> String {
    format!("{origin}/d/{handle}/__bridge.js")
}

fn bridge_response() -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        BRIDGE_JS.to_string(),
    )
        .into_response()
}

/// Router of the content origin (no API, no writes, no URL-shaped file paths).
pub fn content_router(state: Arc<ServerState>) -> Router {
    Router::new()
        .route("/d/{handle}", get(content_doc))
        // The minted URL has a trailing slash on purpose: relative subresource
        // requests resolve against it.
        .route("/d/{handle}/", get(content_doc_slash))
        .route("/d/{handle}/{*rest}", get(content_sub))
        .route("/__health", get(|| async { "ok" }))
        .with_state(state)
}

async fn content_doc(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path(handle): axum::extract::Path<String>,
) -> Response {
    serve_handle(state, handle, String::new()).await
}

async fn content_doc_slash(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path(handle): axum::extract::Path<String>,
) -> Response {
    serve_handle(state, handle, String::new()).await
}

async fn content_sub(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path((handle, rest)): axum::extract::Path<(String, String)>,
) -> Response {
    serve_handle(state, handle, rest).await
}

/// `/d/<handle>/<rest>` — the whole content surface.
///
/// There is no token comparison here to bypass: the handle *is* the capability,
/// it is unguessable, it expires, and it names exactly one document.
async fn serve_handle(state: Arc<ServerState>, handle: String, rest: String) -> Response {
    let Some(kind) = state.workspace.handle_get(&handle) else {
        return plain(
            StatusCode::NOT_FOUND,
            "unknown or expired document handle — reopen the file in the workspace",
        );
    };
    let rel = percent_decode(&rest);
    let rel = rel.trim_start_matches('/').to_string();
    if rel == "__bridge.js" {
        return bridge_response();
    }
    if rel.is_empty() {
        return serve_document(&state, &handle, &kind).await;
    }
    match &kind {
        HandleKind::File { dir, .. } => serve_file(&state, &handle, dir, &rel),
        HandleKind::Proxy { url } => serve_proxy_ref(&handle, url, &rel).await,
        HandleKind::Blank => plain(StatusCode::NOT_FOUND, "the blank page has no resources"),
    }
}

/// The document a handle names (the only thing an empty path can resolve to).
async fn serve_document(state: &Arc<ServerState>, handle: &str, kind: &HandleKind) -> Response {
    let origin = state.workspace.origin();
    let src = bridge_src(&origin, handle);
    match kind {
        HandleKind::Blank => {
            let body = inject_bridge(BLANK_HTML, &src);
            (StatusCode::OK, content_headers("text/html; charset=utf-8", "no-store", kind), body)
                .into_response()
        }
        HandleKind::File { path, .. } => {
            if let Some(reason) = content_denied(path) {
                return plain(StatusCode::FORBIDDEN, &reason);
            }
            let bytes = match std::fs::read(path) {
                Ok(b) => b,
                Err(e) => return plain(StatusCode::NOT_FOUND, &format!("cannot read file: {e}")),
            };
            if is_html(path) {
                let html = String::from_utf8_lossy(&bytes).to_string();
                let body = inject_bridge(&repoint_root_refs(&html, handle), &src);
                return (
                    StatusCode::OK,
                    content_headers("text/html; charset=utf-8", "no-store", kind),
                    body,
                )
                    .into_response();
            }
            let mime = mime_for(path);
            (StatusCode::OK, content_headers(mime, "no-cache", kind), bytes).into_response()
        }
        HandleKind::Proxy { url } => {
            let fetched = match fetch_following(url).await {
                Ok(f) => f,
                Err(e) => return plain(StatusCode::BAD_GATEWAY, &e),
            };
            proxy_body(kind, handle, &origin, &fetched)
        }
    }
}

/// A sibling resource of a local document.
///
/// The document's own folder is the entire readable surface: `..` is refused,
/// the canonical result must still be inside that folder, and the private-state
/// guard runs again on the final path.
fn serve_file(state: &Arc<ServerState>, handle: &str, dir: &Path, rel: &str) -> Response {
    let kind = HandleKind::File {
        path: PathBuf::new(),
        dir: dir.to_path_buf(),
    };
    // v1.0.108: a root-relative reference (`<script src="/app.js">`) in a
    // *local* HTML document used to be refused outright, which left such pages
    // rendering without their own assets. The document's folder is already the
    // entire readable surface, so `/` simply means "that folder": the
    // traversal, canonicalise and private-state guards below still apply.
    let rel = rel.strip_prefix("__root/").unwrap_or(rel);
    if rel.split('/').any(|c| c == "..") {
        return plain(StatusCode::FORBIDDEN, "refused: parent-directory traversal");
    }
    let candidate = dir.join(rel);
    let real = match std::fs::canonicalize(&candidate) {
        Ok(p) => p,
        Err(_) => return plain(StatusCode::NOT_FOUND, &format!("not found: {rel}")),
    };
    let root = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !real.starts_with(&root) {
        return plain(StatusCode::FORBIDDEN, "refused: outside the document's folder");
    }
    if real.is_dir() {
        return plain(StatusCode::FORBIDDEN, "folders are browsed in the Files view");
    }
    if let Some(reason) = content_denied(&real) {
        return plain(StatusCode::FORBIDDEN, &reason);
    }
    let bytes = match std::fs::read(&real) {
        Ok(b) => b,
        Err(e) => return plain(StatusCode::NOT_FOUND, &format!("cannot read file: {e}")),
    };
    if is_html(&real) {
        let origin = state.workspace.origin();
        let html = String::from_utf8_lossy(&bytes).to_string();
        let body = inject_bridge(
            &repoint_root_refs(&html, handle),
            &bridge_src(&origin, handle),
        );
        return (
            StatusCode::OK,
            content_headers("text/html; charset=utf-8", "no-store", &kind),
            body,
        )
            .into_response();
    }
    let mime = mime_for(&real);
    (StatusCode::OK, content_headers(mime, "no-cache", &kind), bytes).into_response()
}

/// Resolve one relative reference of a proxied document **without ever leaving
/// that document's host** — otherwise the proxy would be an open relay the page
/// itself can steer.
fn resolve_remote_ref(base: &reqwest::Url, rel: &str, origin_root: bool) -> Result<reqwest::Url, String> {
    if rel.is_empty() {
        return Ok(base.clone());
    }
    let joined = if origin_root {
        // v3.1.2 (audit P2 #19): keep the base port in the origin root; dropping
        // it turned https://host:8443/__root/x into https://host/x (port 443).
        let root = match base.port() {
            Some(port) => format!("{}://{}:{}/", base.scheme(), base.host_str().unwrap_or_default(), port),
            None => format!("{}://{}/", base.scheme(), base.host_str().unwrap_or_default()),
        };
        let mut o = reqwest::Url::parse(&root).map_err(|e| format!("bad origin: {e}"))?;
        o = o.join(&format!("/{}", rel.trim_start_matches('/'))).map_err(|e| format!("bad path: {e}"))?;
        o
    } else {
        base.join(rel).map_err(|e| format!("bad path: {e}"))?
    };
    // v1.0.108: this used to carry an empty `if rel.split('/').any(|c| c == "..")`
    // block whose body was a comment — a guard that looked present and did
    // nothing, one edit away from silently opening traversal the day someone
    // relaxes the host check. Guard what is actually load-bearing, explicitly:
    //
    //  * scheme — only http(s). `data:`, `file:`, `blob:` and friends have no
    //    host to compare, so they are refused before the comparison matters.
    //  * host — a proxied document may only reach its own origin. This is what
    //    stops the proxy from becoming an open relay.
    //  * path — after normalisation no `..` segment may survive. `Url::join`
    //    already resolves them, so this only catches inputs the parser keeps
    //    verbatim; it is defence in depth, and it is now a real statement rather
    //    than a comment.
    if joined.scheme() != "http" && joined.scheme() != "https" {
        return Err("refused: only http(s) subresources are proxied".to_string());
    }
    // v3.1.2 (audit P2 #19): compare the full ORIGIN including the effective
    // port (default ports normalised by port_or_known_default): https://host:8443
    // is NOT the same origin as https://host (443).
    let same_origin = joined.host_str() == base.host_str()
        && joined.scheme() == base.scheme()
        && joined.port_or_known_default() == base.port_or_known_default();
    if !same_origin {
        return Err("refused: cross-origin subresources are not proxied".to_string());
    }
    let escapes = joined
        .path_segments()
        .map(|seg| seg.into_iter().any(|c| c == ".."))
        .unwrap_or(true);
    if escapes {
        return Err("refused: a subresource may not climb out of its path".to_string());
    }
    Ok(joined)
}

/// A subresource of a proxied page.
async fn serve_proxy_ref(handle: &str, base: &reqwest::Url, rel: &str) -> Response {
    let origin_root = rel.starts_with("__root/");
    let rest = rel.strip_prefix("__root/").unwrap_or(rel);
    let target = match resolve_remote_ref(base, rest, origin_root) {
        Ok(u) => u,
        Err(e) => return plain(StatusCode::FORBIDDEN, &e),
    };
    let fetched = match fetch_following(&target).await {
        Ok(f) => f,
        Err(e) => return plain(StatusCode::BAD_GATEWAY, &e),
    };
    let kind = HandleKind::Proxy { url: target };
    proxy_body(&kind, handle, "", &fetched)
}

/// Turn a fetched remote response into a content-origin response.
fn proxy_body(kind: &HandleKind, handle: &str, origin: &str, fetched: &Fetched) -> Response {
    let ctype = fetched.ctype.clone();
    if ctype.to_ascii_lowercase().contains("text/html") {
        let html = String::from_utf8_lossy(&fetched.bytes).to_string();
        let base_href = if origin.is_empty() {
            format!("/d/{handle}/")
        } else {
            format!("{origin}/d/{handle}/")
        };
        let rewritten = rewrite_remote_html(&html, handle, &base_href);
        let src = if origin.is_empty() {
            format!("/d/{handle}/__bridge.js")
        } else {
            format!("{origin}/d/{handle}/__bridge.js")
        };
        let body = inject_bridge(&rewritten, &src);
        return (
            StatusCode::OK,
            content_headers("text/html; charset=utf-8", "no-store", kind),
            body,
        )
            .into_response();
    }
    let mime = if ctype.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        ctype
    };
    (StatusCode::OK, content_headers(&mime, "no-store", kind), fetched.bytes.clone()).into_response()
}

/// Point a proxied page's relative URLs at its own handle, and its
/// root-relative ones at the handle's `__root/` escape (which the server
/// resolves against the real origin — never against another host).
fn rewrite_remote_html(html: &str, handle: &str, base_href: &str) -> String {
    let mut out = String::with_capacity(html.len() + 96);
    let lower = html.to_ascii_lowercase();
    if !lower.contains("<base ") {
        let tag = format!("<base href=\"{base_href}\">");
        if let Some(head) = lower.find("<head") {
            if let Some(gt) = html[head..].find('>') {
                let at = head + gt + 1;
                out.push_str(&html[..at]);
                out.push_str(&tag);
                out.push_str(&html[at..]);
            } else {
                out.push_str(&tag);
                out.push_str(html);
            }
        } else {
            out.push_str(&tag);
            out.push_str(html);
        }
    } else {
        out.push_str(html);
    }
    repoint_root_refs(&out, handle)
}

/// Prefix every `attr="/…` with `/d/<handle>/__root`.
///
/// A root-relative reference otherwise resolves against the *content origin's*
/// own root (`/app.js` → `http://content:port/app.js`), which no handle owns.
/// Rewriting it into the handle's namespace keeps the page's asset graph inside
/// the same document scope. Byte-wise is safe: all needles are ASCII, and
/// untouched bytes are copied verbatim.
fn repoint_root_refs(html: &str, handle: &str) -> String {
    let prefixes: Vec<String> = ["src", "href", "action", "poster", "data-src"]
        .iter()
        .flat_map(|a| [format!("{a}=\"/"), format!("{a}='/")])
        .collect();
    let src = html.as_bytes();
    let mut result: Vec<u8> = Vec::with_capacity(src.len() + 64);
    let mut i = 0usize;
    while i < src.len() {
        let mut handled = false;
        for p in &prefixes {
            if !src[i..].starts_with(p.as_bytes()) {
                continue;
            }
            let prev_ok = i == 0 || {
                let c = src[i - 1];
                !(c.is_ascii_alphanumeric() || c == b'-' || c == b':' || c == b'_')
            };
            let after = &src[i + p.len()..];
            let already = after.starts_with(format!("d/{handle}/__root/").as_bytes());
            // `//cdn…` is scheme-relative: leave it to the host check.
            if prev_ok && !already && !after.starts_with(b"/") {
                result.extend_from_slice(p.as_bytes());
                result.extend_from_slice(format!("d/{handle}/__root/").as_bytes());
                i += p.len();
                handled = true;
                break;
            }
        }
        if handled {
            continue;
        }
        result.push(src[i]);
        i += 1;
    }
    String::from_utf8_lossy(&result).to_string()
}

// ---------------------------------------------------------------------------
// SSRF guard
// ---------------------------------------------------------------------------

fn ip_is_private(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_documentation()
                || o[0] == 0
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return ip_is_private(std::net::IpAddr::V4(v4));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || (v6.segments()[0] & 0xffc0) == 0xfec0
        }
    }
}

/// True for hosts a proxy must never reach (SSRF guard, literal form).
fn host_is_private(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h.is_empty()
        || h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h == "metadata.google.internal"
    {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return ip_is_private(ip);
    }
    false
}

/// Vet a URL **including its DNS answer**, so a public name that resolves to
/// `127.0.0.1` (or to a cloud metadata address) is refused like the literal.
pub async fn guard_url(url: &reqwest::Url) -> Result<(), String> {
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!("refused: only http/https can be proxied, not {scheme}"));
    }
    let host = url.host_str().unwrap_or("").trim_matches(['[', ']']).to_string();
    if host.is_empty() {
        return Err("refused: url has no host".to_string());
    }
    if host_is_private(&host) {
        // v3.0 R14-F (D-12): say what to do instead. The proxy is not the tool
        // for a page on this machine (that guard is the SSRF boundary), and a
        // message that only states the refusal leaves the user with no next
        // step and a Retry button that cannot ever work.
        return Err(format!(
            "refused: {host} is a local/private address, which this proxy does not fetch. \
             To look at a local page, open the file itself (Workbench -> Files -> Browse) instead of its URL."
        ));
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok(());
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "refused: url has no usable port".to_string())?;
    let host_lower = host.to_ascii_lowercase();
    let addrs = tokio::net::lookup_host((host_lower.as_str(), port))
        .await
        .map_err(|e| format!("cannot resolve {host}: {e}"))?;
    let mut seen = 0usize;
    for addr in addrs {
        seen += 1;
        if ip_is_private(addr.ip()) {
            return Err(format!(
                "refused: {host} resolves to a private address ({})",
                addr.ip()
            ));
        }
    }
    if seen == 0 {
        return Err(format!("cannot resolve {host}"));
    }
    Ok(())
}

struct Fetched {
    status: u16,
    ctype: String,
    bytes: Vec<u8>,
    final_url: reqwest::Url,
    /// v3.1.2 (audit P2 #20): framing-relevant response headers.
    x_frame_options: Option<String>,
    content_security_policies: Vec<String>,
}

/// v3.1.2 (audit P2 #20): may a cross-origin embedded browser frame this
/// response? CSP frame-ancestors (when present) supersedes X-Frame-Options.
fn frame_headers_allow_framing(x_frame_options: Option<&str>, csp_headers: &[String]) -> bool {
    let mut csp_saw_frame_ancestors = false;
    for csp in csp_headers {
        if let Some(sources) = csp_frame_ancestors(csp) {
            csp_saw_frame_ancestors = true;
            if !frame_ancestors_allow_local(&sources) {
                return false;
            }
        }
    }
    if csp_saw_frame_ancestors {
        return true;
    }
    match x_frame_options {
        Some(v) => {
            let up = v.to_ascii_uppercase();
            !(up.contains("DENY") || up.contains("SAMEORIGIN"))
        }
        None => true,
    }
}

/// All source tokens of the frame-ancestors directive (None if absent).
fn csp_frame_ancestors(csp: &str) -> Option<Vec<String>> {
    for directive in csp.split(';') {
        let mut parts = directive.split_whitespace();
        let Some(name) = parts.next() else { continue };
        if name.eq_ignore_ascii_case("frame-ancestors") {
            return Some(parts.map(|s| s.to_ascii_lowercase()).collect());
        }
    }
    None
}

/// The embedded app is a local origin (localhost / 127.0.0.1 / tauri), so a
/// frame-ancestors list only allows framing if it names * or a local source.
fn frame_ancestors_allow_local(sources: &[String]) -> bool {
    if sources.is_empty() {
        return false;
    }
    if sources.iter().any(|s| s == "'none'") {
        return false;
    }
    for s in sources {
        if s == "*" {
            return true;
        }
        let host = s
            .split("://")
            .nth(1)
            .unwrap_or(s.as_str())
            .trim_start_matches("*.");
        let host_only = host.split('/').next().unwrap_or(host);
        if host_only.starts_with("localhost")
            || host_only.starts_with("127.0.0.1")
            || host_only.starts_with("tauri.localhost")
            || s.starts_with("tauri://")
        {
            return true;
        }
    }
    false
}

fn fetched_is_framable(f: &Fetched) -> bool {
    frame_headers_allow_framing(f.x_frame_options.as_deref(), &f.content_security_policies)
}

/// Fetch a URL, following redirects **manually** so every hop is re-vetted
/// (a `302` to `http://127.0.0.1` must not sneak past the first check).
async fn fetch_following(url: &reqwest::Url) -> Result<Fetched, String> {
    fetch_following_inner(url, true).await
}

/// `guard` is false only for unit tests that fetch a loopback fixture.
async fn fetch_following_inner(url: &reqwest::Url, guard: bool) -> Result<Fetched, String> {
    let client = close_core::net::async_builder_for("tool:workspace_fetch", url.as_str())
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("CloseAgent/1.0 (+embedded workspace)")
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let mut current = url.clone();
    for _hop in 0..=MAX_REDIRECTS {
        if guard {
            guard_url(&current).await?;
        }
        let resp = client
            .get(current.clone())
            .send()
            .await
            .map_err(|e| format!("fetch failed: {e}"))?;
        let status = resp.status();
        if status.is_redirection() {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "redirect without a Location header".to_string())?
                .to_string();
            let next = current
                .join(&location)
                .map_err(|e| format!("bad redirect target: {e}"))?;
            current = next;
            continue;
        }
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let x_frame_options = resp
            .headers()
            .get(reqwest::header::HeaderName::from_static("x-frame-options"))
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let content_security_policies: Vec<String> = resp
            .headers()
            .get_all(reqwest::header::HeaderName::from_static("content-security-policy"))
            .iter()
            .filter_map(|v| v.to_str().ok().map(|s| s.to_string()))
            .collect();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("body failed: {e}"))?
            .to_vec();
        if bytes.len() > 16 * 1024 * 1024 {
            return Err("response too large to preview".to_string());
        }
        return Ok(Fetched {
            status: status.as_u16(),
            ctype,
            bytes,
            final_url: current,
            x_frame_options,
            content_security_policies,
        });
    }
    Err("too many redirects".to_string())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Start the content origin on a random free port **synchronously** (the caller
/// needs the port before the window opens) and return it.
pub fn start_content_server(state: Arc<ServerState>) -> u16 {
    let (tx, rx) = std::sync::mpsc::channel::<u16>();
    let app = content_router(state.clone());
    let port_slot = state.workspace.content_port.clone();
    std::thread::Builder::new()
        .name("close-workspace-content".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::error!(error = %e, "workspace content runtime failed");
                    let _ = tx.send(0);
                    return;
                }
            };
            let _ = rt.block_on(async move {
                let addr: SocketAddr = match "127.0.0.1:0".parse() {
                    Ok(a) => a,
                    Err(_) => {
                        let _ = tx.send(0);
                        return;
                    }
                };
                match tokio::net::TcpListener::bind(addr).await {
                    Ok(listener) => {
                        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
                        *port_slot.lock() = port;
                        let _ = tx.send(port);
                        tracing::info!(port, "workspace content origin started");
                        let _ = axum::serve(listener, app).await;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "workspace content origin could not bind");
                        let _ = tx.send(0);
                    }
                }
            });
        })
        .ok();
    rx.recv_timeout(Duration::from_secs(10)).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Tool → UI bridge
// ---------------------------------------------------------------------------

/// Route one tool call to the UI and block for its answer.
///
/// Shared by [`install_bridge`] and by the tests, which drive it directly. The
/// caller is a *blocking* thread on purpose: `workspace_*` tools run inside the
/// agent worker, exactly like `ask_user`, and the panel answers over HTTP.
pub fn route_call(
    state: &Arc<ServerState>,
    call: close_core::workspace::WorkspaceCall,
) -> Result<serde_json::Value, String> {
    let request_id = uuid::Uuid::new_v4().to_string();
    let kind_name = call.kind.as_str().to_string();
    let request_json = serde_json::json!({
        "kind": kind_name,
        "payload": call.payload.clone(),
        "timeout_ms": call.timeout_ms,
    });
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    state.workspace.pending.lock().insert(
        request_id.clone(),
        PendingCall {
            sender: tx,
            kind: kind_name.clone(),
            payload: call.payload.clone(),
            timeout_ms: call.timeout_ms,
            created: std::time::Instant::now(),
            owner: None,
            claimed_at: None,
        },
    );
    // v1.0.109-C: the log is the record of truth a page can replay.
    state
        .workspace
        .log_item(close_core::workspace::WorkspaceItem::Request {
            seq: 0,
            request_id: request_id.clone(),
            kind: kind_name.clone(),
            payload: call.payload.clone(),
            timeout_ms: call.timeout_ms,
            arrived_ms: 0,
        });

    let send_event = |state: &Arc<ServerState>| {
        state.broadcast_critical(AgentEvent::WorkspaceRequest {
            task_id: None,
            request_id: request_id.clone(),
            request: request_json.clone(),
        });
    };
    send_event(state);

    // v1.0.109: the budget is bounded by whether a panel can answer at all.
    //
    // A panel that missed its heartbeat is a page whose timers are frozen
    // (occluded window) or whose JS died. Waiting the whole 12 s budget there
    // produces a timeout the model will retry into the same wall. Probing for
    // 2.5 s is enough to catch a slow-but-alive page, and then the error can
    // name the real state instead of guessing.
    let alive_at_start = state.workspace.panel_alive();
    let budget = Duration::from_millis(call.timeout_ms.max(1000));
    // `open` stays short: it is idempotent, so the desired-state slot is the
    // better channel when the event is not answered promptly.
    let fast = if matches!(call.kind, close_core::workspace::CallKind::Open) {
        budget.min(Duration::from_millis(3500))
    } else {
        budget
    };
    let wait = if alive_at_start {
        fast + Duration::from_millis(250)
    } else {
        fast.min(Duration::from_millis(2_500))
    };

    let started = std::time::Instant::now();
    let deadline = started + wait;
    let mut retried = 0usize;
    let answer = loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break None;
        }
        match rx.recv_timeout(left.min(Duration::from_millis(200))) {
            Ok(raw) => break Some(raw),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break None,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // Re-send the same id: the page ignores an id it already owns,
                // so a retry can only ever help a panel that missed the frame.
                while retried < RETRY_AT_MS.len()
                    && started.elapsed().as_millis() as u64 >= RETRY_AT_MS[retried]
                {
                    retried += 1;
                    send_event(state);
                    tracing::warn!(
                        attempt = retried,
                        kind = %kind_name,
                        "workspace request re-sent (no answer yet)"
                    );
                }
            }
        }
    };
    state.workspace.pending.lock().remove(&request_id);

    match answer {
        Some(raw) => {
            // An answer proves the page is running right now.
            state.workspace.panel_touch();
            let parsed = serde_json::from_str::<serde_json::Value>(&raw);
            let (ok, result) = match &parsed {
                Ok(v) => (
                    v.get("ok").and_then(|x| x.as_bool()).unwrap_or(true),
                    v.clone(),
                ),
                Err(e) => (
                    false,
                    serde_json::json!({ "ok": false, "error": format!("unreadable JSON: {e}") }),
                ),
            };
            state
                .workspace
                .log_item(close_core::workspace::WorkspaceItem::Answered {
                    seq: 0,
                    request_id,
                    ok,
                    result,
                });
            parsed.map_err(|e| {
                format!(
                    "workspace_{}: the UI answered with unreadable JSON: {e}",
                    call.kind.as_str()
                )
            })
        }
        // `open` is idempotent: fall back to the desired-state slot so a lost
        // frame still lands the page, and say plainly which channel was used.
        None => match call.kind {
            close_core::workspace::CallKind::Open => {
                let seq = {
                    let mut slot = state.workspace.desired.lock();
                    slot.0 += 1;
                    let seq = slot.0;
                    slot.1 = Some(serde_json::json!({
                        "path": call.payload.get("path").cloned().unwrap_or(serde_json::Value::Null),
                        "url": call.payload.get("url").cloned().unwrap_or(serde_json::Value::Null),
                        "view": call.payload.get("view").cloned().unwrap_or(serde_json::Value::Null),
                    }));
                    seq
                };
                state
                    .workspace
                    .log_item(close_core::workspace::WorkspaceItem::Deferred {
                        seq: 0,
                        request_id,
                    });
                let age = state.workspace.panel_age_ms();
                tracing::warn!(
                    seq,
                    waited_ms = wait.as_millis() as u64,
                    panel_age_ms = ?age,
                    "workspace_open: panel silent, queued as desired state"
                );
                Ok(serde_json::json!({
                    "ok": true,
                    "via": "state-sync",
                    "queued": seq,
                    "panel_alive": alive_at_start,
                    "panel_last_seen_ms": age,
                    "note": "the panel did not answer on the event channel, so the open request was \
                             queued; a live panel applies it within ~1.5 s. \
                             Call workspace_read to confirm before acting on the page.",
                }))
            }
            _ => {
                let reason = format!(
                    "workspace_{}: the workspace panel did not answer within {} ms.{}",
                    call.kind.as_str(),
                    wait.as_millis(),
                    panel_state_hint(state.workspace.panel_age_ms())
                );
                state
                    .workspace
                    .log_item(close_core::workspace::WorkspaceItem::Expired {
                        seq: 0,
                        request_id,
                        reason: reason.clone(),
                    });
                Err(reason)
            }
        },
    }
}

/// The "why" of a silent panel, phrased so the model knows what to do next.
fn panel_state_hint(age: Option<u64>) -> String {
    match age {
        None => " No panel has ever connected in this process: the window is probably showing a \
                 page from an older build. Open the Workspace panel (or reopen the app window) \
                 and retry once."
            .to_string(),
        Some(ms) if ms > PANEL_ALIVE_MS => format!(
            " The panel's last heartbeat was {ms} ms ago, so its page is frozen — the window is \
             occluded/hidden, or its JavaScript died. Bring Close Agent to the front (and reopen \
             the app window if it stays quiet), then retry once."
        ),
        Some(ms) => format!(
            " The panel is connected (last heartbeat {ms} ms ago) but skipped this request even \
             after two re-sends. Run workspace_read to see the panel state before retrying; if it \
             stays silent, reopen the app window."
        ),
    }
}

/// Install the process-wide router the `workspace_open/act/read` tools call.
///
/// Mirrors the `ask_user` channel exactly: mint a request id, park a one-shot
/// sender in `pending`, broadcast the request, block for the answer. A timeout
/// becomes an actionable tool error instead of a hung agent loop.
pub fn install_bridge(state: Arc<ServerState>) {
    let router: close_core::workspace::WorkspaceRouter = Arc::new(move |call| {
        route_call(&state, call)
    });
    close_core::workspace::set_router(Some(router));
}

// ---------------------------------------------------------------------------
// Main-server API handlers (registered by server.rs)
// ---------------------------------------------------------------------------

/// `GET /api/workspace/config`
pub async fn api_config(State(state): State<Arc<ServerState>>) -> Response {
    let ws = &state.workspace;
    Json(serde_json::json!({
        "ok": true,
        "origin": ws.origin(),
        "port": ws.port(),
        "roots": ws.roots_snapshot(),
        "cwd": std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "home": home_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "max_text_bytes": MAX_TEXT_BYTES,
    }))
    .into_response()
}

fn q_get<'a>(q: &'a HashMap<String, String>, k: &str) -> String {
    q.get(k).cloned().unwrap_or_default()
}

/// `GET /api/workspace/tree?path=` — one directory listing.
pub async fn api_tree(
    State(state): State<Arc<ServerState>>,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let roots = state.workspace.roots.lock().clone();
    let target = q_get(&q, "path");
    let dir = if target.trim().is_empty() {
        roots.first().cloned().unwrap_or_else(|| PathBuf::from("/"))
    } else {
        match resolve_path(&target, &roots) {
            Ok(p) => p,
            Err(e) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "ok": false, "error": e })),
                )
                    .into_response()
            }
        }
    };
    if !dir.is_dir() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "not a directory" })),
        )
            .into_response();
    }
    let mut entries: Vec<serde_json::Value> = Vec::new();
    let read = std::fs::read_dir(&dir);
    let mut truncated = false;
    if let Ok(rd) = read {
        let mut rows: Vec<(bool, String, PathBuf, u64)> = Vec::new();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name == ".DS_Store" {
                continue;
            }
            let path = e.path();
            let meta = match e.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            if close_core::path_policy::refusal(&path).is_some() {
                continue;
            }
            rows.push((meta.is_dir(), name, path, meta.len()));
        }
        rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.to_lowercase().cmp(&b.1.to_lowercase())));
        if rows.len() > MAX_TREE_ENTRIES {
            rows.truncate(MAX_TREE_ENTRIES);
            truncated = true;
        }
        for (is_dir, name, path, size) in rows {
            entries.push(serde_json::json!({
                "name": name,
                "path": path.to_string_lossy(),
                "dir": is_dir,
                "size": if is_dir { 0 } else { size },
                "ext": path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase(),
            }));
        }
    }
    Json(serde_json::json!({
        "ok": true,
        "path": dir.to_string_lossy(),
        "parent": dir.parent().map(|p| p.to_string_lossy().to_string()),
        "entries": entries,
        "truncated": truncated,
    }))
    .into_response()
}

/// `GET /api/workspace/meta?path=`
pub async fn api_meta(
    State(state): State<Arc<ServerState>>,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let roots = state.workspace.roots.lock().clone();
    let path = match resolve_path(&q_get(&q, "path"), &roots) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "ok": false, "error": e })),
            )
                .into_response()
        }
    };
    // v1.0.131 (review): the text/meta routes used to stop at resolve_path, so
    // a credential file that path_policy does not name could still be read
    // here even when /d/ refused it. Same gate as the content origin.
    if let Some(reason) = content_denied(&path) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "error": reason })),
        )
            .into_response();
    }
    let meta = std::fs::metadata(&path);
    let (size, dir, mtime) = match meta {
        Ok(m) => (
            m.len(),
            m.is_dir(),
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0),
        ),
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "ok": false, "error": format!("{e}") })),
            )
                .into_response()
        }
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let kind = if dir {
        "dir"
    } else if is_html(&path) {
        "html"
    } else if mime_for(&path).starts_with("image/") {
        "image"
    } else if ext == "pdf" {
        "pdf"
    } else if mime_for(&path).starts_with("text/") || mime_for(&path) == "application/json; charset=utf-8" {
        "text"
    } else {
        "binary"
    };
    // v1.0.109: never hand the UI an empty URL.
    //
    // `file_url` collapsed every refusal (protected path, private state, dead
    // content origin) into `""`, and the preview then rendered `<img src="">` /
    // `<iframe src="">` — a blank rectangle with no explanation, which is
    // indistinguishable from "the feature is broken". The reason travels with
    // the URL now so the panel can print it.
    let (url, url_error) = match state.workspace.url_for_path(&path) {
        Ok(u) => (u, serde_json::Value::Null),
        Err(e) => (String::new(), serde_json::Value::String(e)),
    };
    Json(serde_json::json!({
        "ok": true,
        "path": path.to_string_lossy(),
        "name": path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
        "size": size,
        "dir": dir,
        "mtime": mtime,
        "ext": ext,
        "kind": kind,
        "url": url,
        "url_error": url_error,
    }))
    .into_response()
}

/// `GET /api/workspace/text?path=&max=` — text preview (code, markdown, logs).
pub async fn api_text(
    State(state): State<Arc<ServerState>>,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let roots = state.workspace.roots.lock().clone();
    let path = match resolve_path(&q_get(&q, "path"), &roots) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "ok": false, "error": e })),
            )
                .into_response()
        }
    };
    // v1.0.131 (review): see api_meta — one gate for every read route.
    if let Some(reason) = content_denied(&path) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "error": reason })),
        )
            .into_response();
    }
    let max = q_get(&q, "max")
        .parse::<usize>()
        .unwrap_or(MAX_TEXT_BYTES)
        .clamp(1_000, MAX_TEXT_BYTES);
    // v3.0.6 (I-36): read at most `max + 1` bytes. The old code read the WHOLE
    // file into memory and then sliced it, so previewing a 2 GB log allocated
    // 2 GB — the render limit protected the response size and nothing else.
    let bytes = {
        use std::io::Read;
        let Ok(file) = std::fs::File::open(&path) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "ok": false, "error": "file not found" })),
            )
                .into_response();
        };
        let mut buf = Vec::with_capacity(8 * 1024);
        match file.take(max as u64 + 1).read_to_end(&mut buf) {
            Ok(_) => buf,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "ok": false, "error": format!("{e}") })),
                )
                    .into_response()
            }
        }
    };
    let truncated = bytes.len() > max;
    let slice = if truncated { &bytes[..max] } else { &bytes[..] };
    let text = String::from_utf8_lossy(slice).to_string();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    Json(serde_json::json!({
        "ok": true,
        "path": path.to_string_lossy(),
        "ext": ext,
        "size": bytes.len(),
        "truncated": truncated,
        "content": text,
        "lines": text.lines().count(),
    }))
    .into_response()
}

/// `GET /api/workspace/desired?since=<seq>&claim=<panel>&wait_ms=<n>` — the
/// panel's single channel (v1.0.109-B).
///
/// This is the authority now, not a fallback. A tool call parks its request and
/// the page *pulls* it here, which is why delivery no longer depends on a
/// broadcast frame arriving, on the page being foreground, or on a timer firing
/// (the steady state is a held request, not `setInterval`).
///
/// * `claim=<panel>` — take ownership of what is offered. Exactly one page owns
///   a request at a time; see [`claim_decision`] for the release rules.
/// * `wait_ms` — hold the call open until something appears, so an idle panel
///   costs one request per `wait_ms` instead of one per timer tick.
/// * without `claim` — a read-only snapshot (diagnostics and older clients).
pub async fn api_desired(
    State(state): State<Arc<ServerState>>,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    state.workspace.panel_touch();
    let owner = q_get(&q, "claim");
    let since: u64 = q_get(&q, "since").parse().unwrap_or(0);
    let wait_ms = q_get(&q, "wait_ms")
        .parse::<u64>()
        .unwrap_or(0)
        .min(MAX_POLL_WAIT_MS);

    let mut requests = if owner.is_empty() {
        Vec::new()
    } else {
        take_offers(&state, &owner)
    };
    if requests.is_empty() && !owner.is_empty() && wait_ms > 0 {
        let deadline = std::time::Instant::now() + Duration::from_millis(wait_ms);
        while std::time::Instant::now() < deadline {
            // 60 ms granularity: a local round trip, and coarse enough that a
            // held request costs nothing while it waits.
            tokio::time::sleep(Duration::from_millis(60)).await;
            // Holding the call *is* the heartbeat: a page blocked here is alive
            // (tick, not beat — a 10 s hold must not look like 160 requests).
            state.workspace.panel_tick();
            requests = take_offers(&state, &owner);
            if !requests.is_empty() {
                break;
            }
        }
    }
    if owner.is_empty() {
        requests = snapshot_pending(&state);
    }

    let (seq, item) = {
        let slot = state.workspace.desired.lock();
        (slot.0, slot.1.clone())
    };
    let item = if seq > since { item } else { None };
    Json(serde_json::json!({
        "ok": true,
        "seq": seq,
        "item": item.unwrap_or(serde_json::Value::Null),
        "pending": requests,
        "panel_alive": true,
        "claimed_by": owner,
    }))
    .into_response()
}

/// Longest a single poll may be held open.
const MAX_POLL_WAIT_MS: u64 = 10_000;

/// Offer whatever `owner` may claim right now, recording the claim.
fn take_offers(state: &Arc<ServerState>, owner: &str) -> Vec<serde_json::Value> {
    let now = std::time::Instant::now();
    let mut out: Vec<serde_json::Value> = Vec::new();
    {
        let mut pending = state.workspace.pending.lock();
        for (id, p) in pending.iter_mut() {
            let age = p
                .claimed_at
                .map(|t| now.duration_since(t).as_millis() as u64);
            let decision = claim_decision(p.owner.as_deref(), age, owner);
            if decision == Claim::Skip {
                continue;
            }
            p.owner = Some(owner.to_string());
            p.claimed_at = Some(now);
            out.push(pending_json(id, p, Some(decision.as_str())));
        }
    }
    out.sort_by_key(|v| v.get("age_ms").and_then(|a| a.as_u64()).unwrap_or(0));
    out
}

/// Everything parked, without touching ownership (diagnostics / older clients).
fn snapshot_pending(state: &Arc<ServerState>) -> Vec<serde_json::Value> {
    let mut out: Vec<serde_json::Value> = {
        let pending = state.workspace.pending.lock();
        pending
            .iter()
            .map(|(id, p)| pending_json(id, p, None))
            .collect()
    };
    out.sort_by_key(|v| v.get("age_ms").and_then(|a| a.as_u64()).unwrap_or(0));
    out
}

fn pending_json(id: &str, p: &PendingCall, claim: Option<&str>) -> serde_json::Value {
    let mut v = serde_json::json!({
        "id": id,
        "kind": p.kind,
        "payload": p.payload,
        "timeout_ms": p.timeout_ms,
        "age_ms": p.created.elapsed().as_millis() as u64,
    });
    if let Some(c) = claim {
        v["claim"] = serde_json::Value::String(c.to_string());
    }
    v
}

/// `GET /api/workspace/stream?since=<cursor>&claim=<panel>&wait_ms=<n>` — the
/// protocol channel (v1.0.109-C).
///
/// Two things in one reply, deliberately kept apart:
///
/// * `items` — the sequenced log after `since`. This is what the page
///   **renders**: a reloaded or reconnected client replays it and lands in the
///   same state, including the outcome of calls it never got to execute.
/// * `pending` — the work this panel may **claim** right now. Execution is gated
///   on ownership, so replaying a log can never re-run an action.
pub async fn api_stream(
    State(state): State<Arc<ServerState>>,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let owner = q_get(&q, "claim");
    state.workspace.panel_touch_owner(&owner);
    let since: u64 = q_get(&q, "since").parse().unwrap_or(0);
    let wait_ms = q_get(&q, "wait_ms")
        .parse::<u64>()
        .unwrap_or(0)
        .min(MAX_POLL_WAIT_MS);

    let mut requests = if owner.is_empty() {
        Vec::new()
    } else {
        take_offers(&state, &owner)
    };
    let (mut items, mut truncated) = state.workspace.journal.lock().since(since);

    if items.is_empty() && requests.is_empty() && !owner.is_empty() && wait_ms > 0 {
        let deadline = std::time::Instant::now() + Duration::from_millis(wait_ms);
        while std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(60)).await;
            // tick, not beat: a held call must not look like 20 requests.
            state.workspace.panel_tick();
            requests = take_offers(&state, &owner);
            let (next, cut) = state.workspace.journal.lock().since(since);
            items = next;
            truncated = cut;
            if !items.is_empty() || !requests.is_empty() {
                break;
            }
        }
    }
    if owner.is_empty() {
        requests = snapshot_pending(&state);
    }

    // The desired-state slot travels on the same channel: one poll, one story.
    let (desired_seq, desired) = {
        let slot = state.workspace.desired.lock();
        (slot.0, slot.1.clone())
    };
    Json(serde_json::json!({
        "ok": true,
        "protocol": close_core::workspace::PROTOCOL_VERSION,
        "since": since,
        "cursor": state.workspace.cursor(),
        "truncated": truncated,
        "items": items,
        "pending": requests,
        "claimed_by": owner,
        "desired_seq": desired_seq,
        "desired": desired.unwrap_or(serde_json::Value::Null),
        "panel_alive": true,
    }))
    .into_response()
}

/// `GET /api/workspace/hello` — the panel's explicit check-in (v1.0.109).
///
/// The poll above already refreshes liveness; this exists so a page that is not
/// polling yet (cold start, or its poll timer was just throttled) can announce
/// itself before the first tool call, and so `tool_help`-driven diagnostics can
/// ask "is a panel attached?" without side effects.
pub async fn api_hello(State(state): State<Arc<ServerState>>) -> Response {
    // Measure first, then touch: reporting the age after touching would always
    // say "0 ms ago" and hide whether anything was actually polling.
    let age = state.workspace.panel_age_ms();
    let owner = state.workspace.panel_owner();
    let beats = state.workspace.panel_beats();
    state.workspace.panel_touch();
    Json(serde_json::json!({
        "ok": true,
        "port": state.workspace.port(),
        "origin": state.workspace.origin(),
        "alive_ms": age.unwrap_or(0),
        "panel_owner": owner,
        "panel_beats": beats,
        // v1.0.109-C: the handshake. A page refuses to drive a panel whose
        // protocol it cannot read, instead of guessing at item shapes.
        "protocol": close_core::workspace::PROTOCOL_VERSION,
        "capabilities": close_core::workspace::CAPABILITIES,
        "cursor": state.workspace.cursor(),
    }))
    .into_response()
}

pub async fn api_result(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let id = body
        .get("request_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "missing request_id" })),
        )
            .into_response();
    }
    let result = body
        .get("result")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({ "ok": false, "error": "empty result" }));
    let raw = result.to_string();
    let answerer = body
        .get("owner")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let parked = state.workspace.pending.lock().remove(&id);
    match parked {
        Some(p) => {
            // One owner per request is enforced at claim time; an answer from a
            // panel that never claimed it means two pages are racing (two app
            // windows). Say so in the log instead of silently letting the loser
            // win — the first answer is still the one the tool sees.
            if !answerer.is_empty() {
                if let Some(owner) = p.owner.as_deref() {
                    if owner != answerer {
                        tracing::warn!(
                            request_id = %id,
                            owner,
                            answerer,
                            "workspace: a request was answered by a panel that did not claim it"
                        );
                    }
                }
            }
            // The page answered: whatever it was doing, it is running now.
            state.workspace.panel_touch();
            // v3.0.6 (I-36): a closed receiver means the tool already gave up
            // (its own deadline passed). Reporting ok:true told the panel its
            // answer was delivered when nobody was listening; the honest answer
            // is "the waiter is gone", which the panel can ignore or show.
            if p.sender.send(raw).is_err() {
                tracing::warn!(request_id = %id, "workspace: the answer arrived after the tool stopped waiting");
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "ok": false,
                        "error": "the request is no longer waiting (its deadline passed)",
                    })),
                )
                    .into_response();
            }
            Json(serde_json::json!({ "ok": true })).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "request not found or already answered" })),
        )
            .into_response(),
    }
}

/// v4.0.0 (N1): resolve the cwd for `/api/workspace/exec`. An explicit cwd
/// must stay inside the workspace roots. An empty cwd NEVER falls back to the
/// process current_dir (a Finder-launched app runs in "/"): prefer the
/// configured workspace / `tools.allowed_dirs`, then the first usable workspace
/// root, and refuse when no root exists.
fn resolve_exec_cwd(
    cwd_raw: &str,
    roots: &[PathBuf],
) -> Result<PathBuf, (StatusCode, String)> {
    if !cwd_raw.trim().is_empty() {
        return match resolve_path(cwd_raw, roots) {
            Ok(p) if p.is_dir() => Ok(p),
            Ok(_) => Err((StatusCode::BAD_REQUEST, "cwd is not a directory".into())),
            Err(e) => Err((StatusCode::FORBIDDEN, e)),
        };
    }
    let configured = close_core::config::Config::load_auto().tools.allowed_dirs;
    let mut candidates: Vec<PathBuf> = configured
        .into_iter()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    candidates.extend(roots.iter().cloned());
    for cand in candidates {
        let raw = cand.to_string_lossy().to_string();
        if raw.trim().is_empty() {
            continue;
        }
        if let Ok(p) = resolve_path(&raw, roots) {
            // A filesystem root is never a workspace boundary.
            if p.is_dir() && p.parent().is_some() {
                return Ok(p);
            }
        }
    }
    Err((
        StatusCode::FORBIDDEN,
        "no workspace directory is available for exec; configure a workspace root first".into(),
    ))
}

/// v4.0.0 (N1): resolve the effective sandbox policy for exec through the SAME
/// per-call policy resolver every tool uses (`Policy::current` ->
/// `sandbox_policy::resolve_current`): session mode override > deployment
/// default, session cwd as workspace root, session writable-root grants and
/// configured extra roots. The old code read only the global
/// `Config.tools.sandbox` string and ignored session overrides.
fn resolve_exec_policy(
    session_id: &str,
    cwd: &Path,
) -> Result<close_core::sandbox::Policy, String> {
    let cfg = close_core::config::Config::load_auto();
    let default_mode = close_core::sandbox::SandboxMode::parse(&cfg.tools.sandbox);
    let cwd_str = cwd.to_string_lossy().to_string();
    let request = close_core::sandbox_policy::PolicyRequest {
        session_id: if session_id.trim().is_empty() {
            None
        } else {
            Some(session_id.to_string())
        },
        mode: None,
        session_cwd: Some(cwd_str.clone()),
        default_mode,
        fallback_root: cwd_str,
        configured_additional_roots: cfg
            .tools
            .sandbox_writable_roots
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
    };
    let exec = close_core::sandbox_policy::resolve(&request).map_err(|e| format!("{e}"))?;
    Ok(exec.to_policy())
}

/// Build the `/api/workspace/exec` child under the resolved sandbox policy
/// (P2-5). Non-Danger modes go through `close_core::sandbox::command` — the
/// same choke point every tool uses (read-only refusal, program allowlist,
/// shell-script screen, kernel confinement). Danger keeps the plain shell.
fn build_exec_command(
    policy: &close_core::sandbox::Policy,
    _cwd: &Path,
    cmd: &str,
) -> Result<tokio::process::Command, String> {
    let (program, args): (&str, Vec<String>) = if cfg!(windows) {
        ("cmd", vec!["/C".to_string(), cmd.to_string()])
    } else {
        ("/bin/sh", vec!["-c".to_string(), cmd.to_string()])
    };
    if policy.mode() == close_core::sandbox::SandboxMode::Danger {
        let mut c = tokio::process::Command::new(program);
        c.args(&args);
        return Ok(c);
    }
    close_core::sandbox::command(policy, program, &args)
        .map(tokio::process::Command::from)
        .map_err(|e| format!("{e}"))
}

/// `POST /api/workspace/exec` — run a command in the *user's* terminal view and
/// stream its output as SSE.
///
/// This is a real execution path (not a fake console): `sh -c`/`cmd /C` with a
/// merged stdout+stderr pipe, a 120s timeout, an output cap, and a cwd that must
/// live inside the workspace roots.
pub async fn api_exec(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let cmd = body
        .get("cmd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if cmd.is_empty() {
        return plain(StatusCode::BAD_REQUEST, "missing cmd");
    }
    let roots = state.workspace.roots.lock().clone();
    let cwd_raw = body
        .get("cwd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let cwd = match resolve_exec_cwd(&cwd_raw, &roots) {
        Ok(p) => p,
        Err((status, msg)) => return plain(status, &msg),
    };
    // P2-5 + N1: /api/workspace/exec is a real command runner, but it must not
    // be a sandbox bypass. Resolve the effective per-session policy through the
    // same resolver tools use, then build the child through
    // `sandbox::command` unless the effective policy is Danger.
    let session_id = state.active_session_id();
    let policy = match resolve_exec_policy(&session_id, &cwd) {
        Ok(p) => p,
        Err(e) => return plain(StatusCode::FORBIDDEN, &format!("sandbox refused the command: {e}")),
    };
    let mut command = match build_exec_command(&policy, &cwd, &cmd) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "workspace exec refused by sandbox policy");
            return plain(StatusCode::FORBIDDEN, &format!("sandbox refused the command: {e}"));
        }
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<Event, std::convert::Infallible>>();
    let running = state.workspace.running_commands.clone();
    tokio::spawn(async move {
        // v3.1.2 (audit P2 #18): make the shell a process-group leader so
        // kill_process_tree(-pid) on timeout/kill reaches its descendants,
        // not just the shell (api_kill already used kill_process_tree).
        #[cfg(unix)]
        {
            command.process_group(0);
        }
        command
            .current_dir(&cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdin(std::process::Stdio::null())
            .env("TERM", "dumb")
            .env("CLICOLOR", "0");
        let started = std::time::Instant::now();
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(Ok(Event::default().data(
                    serde_json::json!({ "type": "error", "text": format!("spawn failed: {e}") })
                        .to_string(),
                )));
                let _ = tx.send(Ok(Event::default().data(
                    serde_json::json!({ "type": "exit", "code": -1 }).to_string(),
                )));
                return;
            }
        };
        let child_pid = child.id();
        if let Some(pid) = child_pid {
            running.lock().insert(pid, cmd.clone());
        }
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let mut emitted = 0usize;
        let mut truncated = false;
        // Read both pipes concurrently into the same channel.
        let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        for pipe in [stdout.map(ChannelPipe::Out), stderr.map(ChannelPipe::Err)] {
            if let Some(pipe) = pipe {
                let line_tx = line_tx.clone();
                tokio::spawn(async move {
                    use tokio::io::AsyncBufReadExt;
                    match pipe {
                        ChannelPipe::Out(s) => {
                            let mut r = tokio::io::BufReader::new(s).lines();
                            while let Ok(Some(line)) = r.next_line().await {
                                let _ = line_tx.send(line);
                            }
                        }
                        ChannelPipe::Err(s) => {
                            let mut r = tokio::io::BufReader::new(s).lines();
                            while let Ok(Some(line)) = r.next_line().await {
                                let _ = line_tx.send(format!("!{line}"));
                            }
                        }
                    }
                });
            }
        }
        drop(line_tx);
        let deadline = tokio::time::Instant::now() + exec_timeout();
        loop {
            tokio::select! {
                line = line_rx.recv() => {
                    match line {
                        Some(l) => {
                            let is_err = l.starts_with('!');
                            let text = if is_err { l[1..].to_string() } else { l };
                            if truncated {
                                // Already told the user once; drop the rest so a
                                // flooding command cannot keep the WebView busy.
                                continue;
                            }
                            emitted += text.len() + 1;
                            if emitted > MAX_EXEC_OUTPUT {
                                truncated = true;
                                let _ = tx.send(Ok(Event::default().data(
                                    serde_json::json!({ "type": "out", "text": "[output truncated by Close Agent]" }).to_string()
                                )));
                            } else {
                                let _ = tx.send(Ok(Event::default().data(
                                    serde_json::json!({ "type": "out", "text": text, "err": is_err }).to_string()
                                )));
                            }
                        }
                        None => break,
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    // v3.1.2 (audit P2 #18): kill the whole process TREE, not
                    // only the shell — "sh -c 'sleep 30' &" kept sleeping.
                    if let Some(pid) = child_pid {
                        close_core::process_registry::kill_process_tree(pid);
                    }
                    let _ = child.kill().await;
                    let _ = tx.send(Ok(Event::default().data(
                        serde_json::json!({ "type": "error", "text": "[timed out after 120s — process killed]" }).to_string()
                    )));
                    break;
                }
            }
        }
        // v1.0.126: stdout/stderr can hit EOF a few microseconds before the
        // child is reaped. `try_wait()` then returns None and the UI showed
        // exit code -1 for a command that really exited 3 (the
        // workspace_v107 flake, reproduced 1/20 under load). `wait()` reaps the
        // status instead of guessing.
        let code = child
            .wait()
            .await
            .ok()
            .and_then(|s| s.code())
            .unwrap_or(-1);
        if let Some(pid) = child_pid {
            running.lock().remove(&pid);
        }
        let _ = tx.send(Ok(Event::default().data(
            serde_json::json!({
                "type": "exit",
                "code": code,
                "ms": started.elapsed().as_millis() as u64,
                "cwd": cwd.to_string_lossy(),
            })
            .to_string(),
        )));
    });
    Sse::new(UnboundedReceiverStream::new(rx)).into_response()
}

enum ChannelPipe {
    Out(tokio::process::ChildStdout),
    Err(tokio::process::ChildStderr),
}

/// `GET /api/workspace/file-url?path=` — the content-origin URL for a file.
pub async fn api_file_url(
    State(state): State<Arc<ServerState>>,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let roots = state.workspace.roots.lock().clone();
    match resolve_path(&q_get(&q, "path"), &roots) {
        Ok(p) => match state.workspace.url_for_path(&p) {
            Ok(url) => Json(serde_json::json!({
                "ok": true,
                "url": url,
                "path": p.to_string_lossy(),
            }))
            .into_response(),
            Err(e) => (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "ok": false, "error": e })),
            )
                .into_response(),
        },
        Err(e) => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

/// `POST /api/workspace/kill` — stop every streaming terminal command.
pub async fn api_kill(State(state): State<Arc<ServerState>>) -> Response {
    let pids: Vec<u32> = state.workspace.running_commands.lock().keys().cloned().collect();
    for pid in &pids {
        close_core::process_registry::kill_process_tree(*pid);
    }
    state.workspace.running_commands.lock().clear();
    Json(serde_json::json!({ "ok": true, "killed": pids.len() })).into_response()
}

/// `POST /api/workspace/roots` — update the allowed roots from settings.
pub async fn api_set_roots(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(arr) = body.get("roots").and_then(|v| v.as_array()) {
        for r in arr {
            if let Some(s) = r.as_str() {
                if let Ok(p) = std::fs::canonicalize(expand_tilde(s)) {
                    roots.push(p);
                }
            }
        }
    }
    if roots.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "no valid roots" })),
        )
            .into_response();
    }
    // v3.0.6 (I-36): a root is a READ SURFACE. Accepting `/` (or a system tree)
    // from the request body let any caller cancel the workspace boundary in one
    // call, which is exactly the boundary the rest of this module enforces on
    // every path it serves. A root must be a normal directory that the path
    // policy already allows.
    for root in &roots {
        if root.parent().is_none() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "ok": false,
                    "error": "the filesystem root cannot be a workspace root",
                })),
            )
                .into_response();
        }
        if close_core::path_policy::is_refused(root) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "ok": false,
                    "error": format!("{} is not allowed as a workspace root", root.display()),
                })),
            )
                .into_response();
        }
    }
    *state.workspace.roots.lock() = roots;
    Json(serde_json::json!({ "ok": true, "roots": state.workspace.roots_snapshot() })).into_response()
}

/// `POST /api/workspace/probe` — may this URL be framed, and does it answer?
///
/// The embedded browser is cross-origin, so the page cannot report its own HTTP
/// status to us. Probing server-side (where CORS does not apply) lets the UI
/// show a real error card instead of a silent blank frame.
pub async fn api_probe(Json(body): Json<serde_json::Value>) -> Response {
    let url = body
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if url.is_empty() {
        return plain(StatusCode::BAD_REQUEST, "missing url");
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return plain(StatusCode::BAD_REQUEST, "only http/https urls can be probed");
    }
    let parsed = match reqwest::Url::parse(&url) {
        Ok(u) => u,
        Err(e) => {
            return Json(serde_json::json!({ "ok": false, "error": format!("bad url: {e}") }))
                .into_response()
        }
    };
    if let Err(e) = guard_url(&parsed).await {
        return Json(serde_json::json!({
            "ok": false,
            "error": e,
            "blocked": "private_host"
        }))
        .into_response();
    }
    match fetch_following(&parsed).await {
        Ok(f) => Json(serde_json::json!({
            "ok": f.status < 400,
            "status": f.status,
            "content_type": f.ctype,
            "final_url": f.final_url.to_string(),
            // v3.1.2 (audit P2 #20): respect X-Frame-Options / CSP
            // frame-ancestors instead of always claiming framable.
            "framable": fetched_is_framable(&f),
            "bytes": f.bytes.len(),
        }))
        .into_response(),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e })).into_response(),
    }
}

/// `POST /api/workspace/doc` — mint a capability URL for a file **or** a remote
/// page. This is the only door into the content origin, and it needs the API
/// token, so a page inside the panel can never mint one for itself.
pub async fn api_doc(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let path = body.get("path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let url = body.get("url").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if !path.is_empty() {
        let roots = state.workspace.roots.lock().clone();
        return match resolve_path(&path, &roots) {
            Ok(p) if !p.is_file() => (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "ok": false,
                    "error": format!("no such file: {}", p.to_string_lossy()),
                    "code": "enoent",
                })),
            )
                .into_response(),
            Ok(p) => match state.workspace.url_for_path(&p) {
                Ok(doc) => Json(serde_json::json!({
                    "ok": true, "kind": "file", "url": doc,
                    "path": p.to_string_lossy(),
                }))
                .into_response(),
                Err(e) => (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "ok": false, "error": e })),
                )
                    .into_response(),
            },
            Err(e) => (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "ok": false, "error": e })),
            )
                .into_response(),
        };
    }
    if url.is_empty() {
        return plain(StatusCode::BAD_REQUEST, "pass `path` or `url`");
    }
    let parsed = match reqwest::Url::parse(&url) {
        Ok(u) => u,
        Err(e) => return plain(StatusCode::BAD_REQUEST, &format!("bad url: {e}")),
    };
    if let Err(e) = guard_url(&parsed).await {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "error": e, "blocked": "private_host" })),
        )
            .into_response();
    }
    Json(serde_json::json!({
        "ok": true, "kind": "remote", "url": state.workspace.url_for_remote(parsed.clone()),
        "target": parsed.to_string(),
    }))
    .into_response()
}

/// `GET /api/workspace/blank` — the "nothing open yet" document's URL.
pub async fn api_blank(State(state): State<Arc<ServerState>>) -> Response {
    Json(serde_json::json!({ "ok": true, "url": state.workspace.blank_url() })).into_response()
}

/// Keep the router's routes discoverable from one place (used by tests).
pub fn api_routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/workspace/config", get(api_config))
        .route("/api/workspace/tree", get(api_tree))
        .route("/api/workspace/meta", get(api_meta))
        .route("/api/workspace/text", get(api_text))
        .route("/api/workspace/file-url", get(api_file_url))
        .route("/api/workspace/doc", post(api_doc))
        .route("/api/workspace/blank", get(api_blank))
        .route("/api/workspace/probe", post(api_probe))
        .route("/api/workspace/result", post(api_result))
        .route("/api/workspace/desired", get(api_desired))
        .route("/api/workspace/hello", get(api_hello).post(api_hello))
        .route("/api/workspace/stream", get(api_stream))
        .route("/api/workspace/exec", post(api_exec))
        .route("/api/workspace/kill", post(api_kill))
        .route("/api/workspace/roots", post(api_set_roots))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_injection_is_idempotent_and_body_scoped() {
        let html = "<html><body><h1>hi</h1></body></html>";
        let out = inject_bridge(html, "/t/x/__bridge.js");
        assert!(out.contains("workspace_bridge") || out.contains("__bridge.js"));
        assert!(out.find("__bridge.js").unwrap() < out.find("</body>").unwrap());
        let twice = inject_bridge(&out, "/t/x/__bridge.js");
        assert_eq!(twice, out, "injection must not stack");
    }

    #[test]
    fn bridge_injection_without_body_appends() {
        let out = inject_bridge("<div>bare</div>", "/t/x/__bridge.js");
        assert!(out.ends_with("</script>") || out.contains("__bridge.js"));
        assert!(out.starts_with("<div>bare</div>"));
    }

    #[test]
    fn mime_and_html_detection() {
        assert_eq!(mime_for(Path::new("/a/b.html")), "text/html; charset=utf-8");
        assert_eq!(mime_for(Path::new("/a/b.PNG")), "image/png");
        assert_eq!(mime_for(Path::new("/a/b.unknownext")), "application/octet-stream");
        assert!(is_html(Path::new("/a/x.HTM")));
        assert!(!is_html(Path::new("/a/x.md")));
    }

    #[test]
    fn private_hosts_are_refused() {
        for h in ["localhost", "127.0.0.1", "192.168.1.4", "10.0.0.1", "::1", "foo.local"] {
            assert!(host_is_private(h), "{h} must be refused");
        }
        assert!(!host_is_private("example.com"));
        assert!(!host_is_private("1.1.1.1"));
    }

    #[cfg(unix)]
    #[test]
    fn path_outside_roots_is_refused() {
        let roots = vec![PathBuf::from("/tmp")];
        let err = resolve_path("/etc/hosts", &roots).unwrap_err();
        assert!(err.contains("outside the workspace roots") || err.contains("protected"), "{err}");
    }

    #[test]
    fn tilde_expands() {
        let home = home_dir().unwrap();
        let got = expand_tilde("~/Desktop");
        assert!(got.starts_with(&home.to_string_lossy().to_string()), "{got}");
    }

    #[test]
    fn content_url_carries_only_an_opaque_handle() {
        let rt = WorkspaceRuntime {
            content_port: Arc::new(Mutex::new(40404)),
            roots: Arc::new(Mutex::new(vec![])),
            handles: Arc::new(Mutex::new(Handles::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            panel: Arc::new(Mutex::new(PanelLiveness::default())),
            journal: Arc::new(Mutex::new(Journal::default())),
            running_commands: Arc::new(Mutex::new(HashMap::new())),
            desired: Arc::new(Mutex::new((0, None))),
        };
        let dir = std::env::temp_dir().join("close_ws_unit_url");
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("a b.html");
        std::fs::write(&f, "<html></html>").unwrap();
        let u = rt.url_for_path(&f).unwrap();
        assert!(u.starts_with("http://127.0.0.1:40404/d/"), "{u}");
        assert!(u.ends_with('/'), "{u}");
        assert!(!u.contains("a b") && !u.contains("a%20b"), "no path in the URL: {u}");
        assert_eq!(rt.origin(), "http://127.0.0.1:40404");
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn a_handle_is_single_use_per_document_and_expires_from_the_table() {
        let rt = WorkspaceRuntime::new();
        assert!(rt.blank_url().is_empty(), "no port means no URL yet");
        *rt.content_port.lock() = 12345;
        let a = rt.blank_url();
        let b = rt.blank_url();
        assert_ne!(a, b, "each minting is a fresh capability");
        let handle = a.trim_end_matches('/').rsplit('/').next().unwrap().to_string();
        assert!(rt.handle_get(&handle).is_some());
        assert!(rt.handle_get("nope").is_none());
    }

    #[test]
    fn private_names_are_refused_by_the_content_origin() {
        let dir = std::env::temp_dir().join("close_ws_unit_private");
        let _ = std::fs::create_dir_all(dir.join(".ssh"));
        for (name, must_refuse) in [
            (".env", true),
            ("k.pem", true),
            ("k.p12", true),
            ("app.db", true),
            ("app.sqlite3", true),
            ("monkey.css", false),
            ("keyboard.js", false),
            ("data.json", false),
        ] {
            let p = dir.join(name);
            let denied = content_denied(&p);
            assert_eq!(denied.is_some(), must_refuse, "{name}: {denied:?}");
        }
        assert!(content_denied(&dir.join(".ssh").join("id_ed25519")).is_some());
    }

    #[test]
    fn ssrf_literals_and_resolved_private_ranges_are_blocked() {
        for ip in [
            "127.0.0.1", "10.1.2.3", "192.168.0.9", "172.16.5.5", "169.254.169.254",
            "0.0.0.0", "100.64.0.1", "::1", "fd00::1", "fe80::1", "::ffff:127.0.0.1",
        ] {
            assert!(ip_is_private(ip.parse().unwrap()), "{ip} must count as private");
        }
        for ip in ["1.1.1.1", "93.184.216.34", "2606:4700:4700::1111"] {
            assert!(!ip_is_private(ip.parse().unwrap()), "{ip} is public");
        }
        for host in [
            "localhost", "LOCALHOST", "x.local", "svc.internal", "metadata.google.internal",
            "127.0.0.1", "[::1]",
        ] {
            assert!(host_is_private(host), "{host} must be refused");
        }
        assert!(!host_is_private("example.com"));
    }

    #[test]
    fn proxied_html_is_repointed_at_its_own_handle() {
        let html = r#"<html><head><title>t</title></head><body>
            <img src="/img/a.png"><link href="style.css"><a href="/next">n</a>
            <img src="//cdn.example.com/b.png"><script src='app.js'></script>
        </body></html>"#;
        let out = rewrite_remote_html(html, "HANDLE", "http://127.0.0.1:1/d/HANDLE/");
        assert!(out.contains("<base href=\"http://127.0.0.1:1/d/HANDLE/\">"), "{out}");
        assert!(out.contains("src=\"/d/HANDLE/__root/img/a.png\""), "{out}");
        assert!(out.contains("href=\"style.css\""), "relative refs must stay relative: {out}");
        assert!(out.contains("href=\"/d/HANDLE/__root/next\""), "{out}");
        assert!(out.contains("src='app.js'"), "relative refs must stay relative: {out}");
        assert!(
            out.contains("src=\"//cdn.example.com/b.png\""),
            "scheme-relative refs must be left alone: {out}"
        );
        // Idempotent enough to survive a page that already has a <base>.
        let twice = rewrite_remote_html(&out, "HANDLE", "http://127.0.0.1:1/d/HANDLE/");
        assert_eq!(twice.matches("<base ").count(), 1, "no stacked <base> tags");
        assert_eq!(twice, out, "a rewritten document must not be rewritten again");
    }

    #[test]
    fn relative_references_never_leave_the_documents_host() {
        let base = reqwest::Url::parse("https://site.example/dir/page.html").unwrap();
        let ok = resolve_remote_ref(&base, "a.css", false).unwrap();
        assert_eq!(ok.as_str(), "https://site.example/dir/a.css");
        let root = resolve_remote_ref(&base, "img/x.png", true).unwrap();
        assert_eq!(root.as_str(), "https://site.example/img/x.png");
        let cross = resolve_remote_ref(&base, "//evil.example/x", false);
        assert!(cross.is_err() || cross.unwrap().host_str() == Some("site.example"));
        let abs = resolve_remote_ref(&base, "https://evil.example/x", false);
        assert!(abs.is_err(), "absolute cross-host refs must be refused");
    }

    #[test]
    fn percent_decode_handles_encoded_urls() {
        assert_eq!(percent_decode("https%3A%2F%2Fexample.com%2Fa%3Fb%3D1"), "https://example.com/a?b=1");
        assert_eq!(percent_decode("plain"), "plain");
    }

    // ---------------------------------------------------------- v1.0.108 ---

    /// `..` is normal for a remote site (it walks its own tree) and the URL
    /// parser resolves it; what must never survive is a host change, a non-http
    /// scheme, or a path that still climbs. The old code had an `if` whose only
    /// body was a comment — these assertions exist so nobody reintroduces that.
    #[test]
    fn remote_refs_never_leave_their_origin() {
        let base = reqwest::Url::parse("https://site.test/a/b/doc.html").unwrap();
        let ok = resolve_remote_ref(&base, "../img/a.png", false).unwrap();
        assert_eq!(ok.as_str(), "https://site.test/a/img/a.png");
        assert_eq!(ok.host_str(), base.host_str());

        for bad in [
            "//evil.test/a.png",
            "https://evil.test/a.png",
            "http://site.test/a.png",
            "data:text/html,<b>x</b>",
            "file:///etc/hosts",
            "javascript:alert(1)",
        ] {
            assert!(
                resolve_remote_ref(&base, bad, false).is_err(),
                "{bad} must be refused"
            );
        }

        // Origin-root form is the same host, at the root.
        let rooted = resolve_remote_ref(&base, "img/a.png", true).unwrap();
        assert_eq!(rooted.as_str(), "https://site.test/img/a.png");
    }

    /// v1.0.131: the configured directory scopes the AGENT, not the read-only
    /// panel. The panel must still show the user's own home — that is what
    /// makes `workspace_open` on `~/Desktop` / `~/workspace` work while the
    /// agent works in `~/Desktop/工作`. The process cwd is still NOT added.
    /// v1.0.131 (review): adding $HOME to the readable roots made a second
    /// text channel reachable; these are the credential locations the reviewer
    /// proved were readable through /api/workspace/text. content_denied now
    /// rejects them, and api_meta/api_text run the same gate as /d/.
    #[cfg(unix)]
    #[test]
    fn credential_paths_are_denied_in_the_text_channel() {
        for p in [
            ".kube/config",
            ".npmrc",
            ".pypirc",
            ".vault-token",
            ".config/gcloud/application_default_credentials.json",
            ".terraform.d/credentials.tfrc.json",
            ".ssh/id_ed25519",
            ".aws/credentials",
        ] {
            let path = std::path::Path::new("/tmp/neutral-home").join(p);
            assert!(content_denied(&path).is_some(), "{p} must be refused");
        }
    }

    #[test]
    fn configured_roots_keep_home_readable_but_not_the_process_cwd() {
        let tmp = std::env::temp_dir();
        let configured = vec![PathBuf::from("/tmp/projects")];
        let roots = roots_from(
            &configured,
            Some(PathBuf::from("/tmp/elsewhere")),
            Some(PathBuf::from("/tmp/home")),
            tmp.clone(),
        );
        assert!(roots.iter().any(|r| r.ends_with("projects")), "{roots:?}");
        assert!(roots.iter().any(|r| r.ends_with("home")), "{roots:?}");
        assert!(!roots.iter().any(|r| r.ends_with("elsewhere")), "{roots:?}");
        // The scratch dir always stays: screenshots and artefacts live there.
        assert!(
            roots.iter().any(|r| r == &std::fs::canonicalize(&tmp).unwrap_or(tmp.clone())),
            "{roots:?}"
        );

        // No configuration → the documented default.
        let roots = roots_from(
            &[],
            Some(PathBuf::from("/tmp/elsewhere")),
            Some(PathBuf::from("/tmp/home")),
            std::env::temp_dir(),
        );
        assert!(roots.iter().any(|r| r.ends_with("home")), "{roots:?}");
        assert!(roots.iter().any(|r| r.ends_with("elsewhere")), "{roots:?}");

        // A blank entry is not a configuration.
        let roots = roots_from(
            &[PathBuf::from("")],
            None,
            Some(PathBuf::from("/tmp/home")),
            std::env::temp_dir(),
        );
        assert!(roots.iter().any(|r| r.ends_with("home")), "{roots:?}");
    }

    /// A local document gets the same root-relative repointing as a proxied one.
    #[test]
    fn local_html_gets_its_root_relative_refs_repointed() {
        let html = r#"<script src="/app.js"></script><link href='/s.css'><img src="//cdn.test/x.png">"#;
        let out = repoint_root_refs(html, "H");
        assert!(out.contains(r#"src="/d/H/__root/app.js""#), "{out}");
        assert!(out.contains(r#"href='/d/H/__root/s.css'"#), "{out}");
        assert!(out.contains(r#"src="//cdn.test/x.png""#), "scheme-relative refs stay: {out}");
        // Already-rewritten HTML is left alone.
        assert_eq!(repoint_root_refs(&out, "H"), out);
    }

    /// v3.1.2 (audit P2 #19): same-origin comparison must include the port
    /// (default ports normalised).
    #[test]
    fn remote_origin_includes_the_effective_port() {
        let base = reqwest::Url::parse("https://site.test:8443/a/doc.html").unwrap();
        // A different port on the same scheme+host is a DIFFERENT origin.
        assert!(resolve_remote_ref(&base, "https://site.test/x.png", false).is_err());
        assert!(resolve_remote_ref(&base, "https://site.test:443/x.png", false).is_err());
        // The same port is allowed, and origin-root keeps the port.
        let ok = resolve_remote_ref(&base, "../img/a.png", false).unwrap();
        assert_eq!(ok.port_or_known_default(), Some(8443));
        let rooted = resolve_remote_ref(&base, "img/a.png", true).unwrap();
        assert_eq!(rooted.as_str(), "https://site.test:8443/img/a.png");
        // Default port equivalence: https://host:443 == https://host.
        let plain = reqwest::Url::parse("https://site.test/a/doc.html").unwrap();
        assert!(resolve_remote_ref(&plain, "https://site.test:443/x.png", false).is_ok());
        assert!(resolve_remote_ref(&plain, "https://site.test:8443/x.png", false).is_err());
    }

    /// v3.1.2 (audit P2 #20): framing verdict follows X-Frame-Options / CSP.
    #[test]
    fn framing_headers_decide_the_probe_verdict() {
        assert!(frame_headers_allow_framing(None, &[]));
        assert!(!frame_headers_allow_framing(Some("DENY"), &[]));
        assert!(!frame_headers_allow_framing(Some("SAMEORIGIN"), &[]));
        assert!(frame_headers_allow_framing(Some("ALLOWALL"), &[]));
        assert!(!frame_headers_allow_framing(None, &["frame-ancestors 'none'".to_string()]));
        assert!(!frame_headers_allow_framing(None, &["default-src 'self'; frame-ancestors 'self'".to_string()]));
        assert!(frame_headers_allow_framing(None, &["frame-ancestors *".to_string()]));
        assert!(frame_headers_allow_framing(
            None,
            &["frame-ancestors http://localhost:1420 https://example.com".to_string()]
        ));
        // frame-ancestors supersedes X-Frame-Options.
        assert!(frame_headers_allow_framing(Some("DENY"), &["frame-ancestors *".to_string()]));
    }

    fn spawn_header_server(headers: &'static str) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read, Write};
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\nConnection: close\r\n{headers}\r\nok"
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn loopback_probe_reads_framing_headers_from_a_real_response() {
        let (addr, h) = spawn_header_server("X-Frame-Options: DENY\r\n");
        let url = reqwest::Url::parse(&format!("http://{addr}/page")).unwrap();
        let fetched = fetch_following_inner(&url, false).await.unwrap();
        let _ = h.join();
        assert!(!fetched_is_framable(&fetched), "X-Frame-Options: DENY must not be framable");

        let (addr, h) = spawn_header_server("Content-Security-Policy: frame-ancestors 'none'\r\n");
        let url = reqwest::Url::parse(&format!("http://{addr}/page")).unwrap();
        let fetched = fetch_following_inner(&url, false).await.unwrap();
        let _ = h.join();
        assert!(!fetched_is_framable(&fetched), "frame-ancestors 'none' must not be framable");

        let (addr, h) = spawn_header_server("");
        let url = reqwest::Url::parse(&format!("http://{addr}/page")).unwrap();
        let fetched = fetch_following_inner(&url, false).await.unwrap();
        let _ = h.join();
        assert!(fetched_is_framable(&fetched), "no framing restrictions is framable");
    }

    #[test]
    fn workspace_exec_is_confined_in_non_danger_modes() {
        use close_core::sandbox::{Policy, SandboxMode};
        let dir = std::env::temp_dir().join(format!("close_exec_policy_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Read-only: the same policy refuses to start child processes at all.
        let ro = Policy::new(SandboxMode::ReadOnly, &dir);
        let err = build_exec_command(&ro, &dir, "echo hi").expect_err("read-only must refuse");
        assert!(err.contains("read-only"), "{err}");
        // Workspace: allowed, but wrapped by the platform sandbox runner — the
        // program is NOT the bare /bin/sh (or cmd) of the old bypass.
        let ws = Policy::new(SandboxMode::Workspace, &dir);
        let confined = build_exec_command(&ws, &dir, "echo hi").expect("workspace shell allowed");
        let prog = confined.as_std().get_program().to_string_lossy().to_string();
        let bare = if cfg!(windows) { "cmd" } else { "/bin/sh" };
        assert_ne!(prog, bare, "workspace exec must be wrapped by the sandbox runner, got {prog}");
        // Danger: explicit opt-out keeps the plain shell.
        let danger = Policy::new(SandboxMode::Danger, &dir);
        let plain = build_exec_command(&danger, &dir, "echo hi").expect("danger plain");
        assert_eq!(plain.as_std().get_program().to_string_lossy(), bare);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exec_cwd_never_falls_back_to_the_process_cwd() {
        let dir = std::env::temp_dir().join(format!("close_exec_cwd_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let canon = std::fs::canonicalize(&dir).unwrap();
        // Empty cwd resolves to the workspace root, not std::env::current_dir().
        let resolved = resolve_exec_cwd("", std::slice::from_ref(&canon)).expect("root fallback");
        assert_eq!(resolved, canon);
        // No roots at all: refused instead of using the process cwd.
        let err = resolve_exec_cwd("", &[]).expect_err("no roots must refuse");
        assert_eq!(err.0, StatusCode::FORBIDDEN);
        // Explicit cwd outside the roots is still refused.
        let err = resolve_exec_cwd("/etc", std::slice::from_ref(&canon)).expect_err("outside roots");
        assert_eq!(err.0, StatusCode::FORBIDDEN);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exec_policy_honors_the_session_sandbox_override() {
        use close_core::sandbox::SandboxMode;
        let dir = std::env::temp_dir().join(format!("close_exec_override_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let session = format!("exec-policy-{}", std::process::id());
        close_core::sandbox_policy::set_session_mode(&session, SandboxMode::ReadOnly);
        let ro = resolve_exec_policy(&session, &dir).expect("policy resolves");
        close_core::sandbox_policy::clear_session(&session);
        assert_eq!(ro.mode(), SandboxMode::ReadOnly, "session override must win over the global config");
        assert_eq!(ro.workspace(), std::fs::canonicalize(&dir).unwrap().as_path());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
