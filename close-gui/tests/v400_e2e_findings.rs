//! v4.0.0 QA after-fix findings (B1/B2/B3/F4-R/R-F2).
//!
//! Behavioural tests execute the SHIPPED frontend functions in boa_engine
//! (dom.js is not needed for performChat/dispatch; promises are a synchronous
//! thenable so the SSE-before-HTTP-response race is deterministic), and the
//! HTTP tests drive the real axum router in an isolated data directory.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use close_gui::db::Db;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Copy one top-level / same-indent `function name(...) { ... }` out of a JS slice.
fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} not found"));
    let line_start = src[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let indent: String = src[line_start..start]
        .chars()
        .take_while(|c| *c == ' ')
        .collect();
    let closer = format!("{indent}}}");
    let mut out = String::new();
    for line in src[line_start..].lines() {
        out.push_str(line);
        out.push('\n');
        if line == closer {
            return out.trim_end().to_string();
        }
    }
    panic!("unterminated function {name}");
}

/// Synchronous thenable with real flattening: enough to drive the shipped
/// promise chains (fetch -> json -> response) without timers or a host loop.
const DEFERRED: &str = r#"
function Deferred() { this.state = "pending"; this.value = undefined; this.reason = undefined; this.handlers = []; }
Deferred.prototype.then = function (onF, onR) {
  var child = new Deferred();
  var h = { onF: onF, onR: onR, child: child };
  if (this.state === "pending") this.handlers.push(h);
  else this._run(h);
  return child;
};
Deferred.prototype.catch = function (fn) { return this.then(null, fn); };
Deferred.prototype._run = function (h) {
  var cb = this.state === "fulfilled" ? h.onF : h.onR;
  if (typeof cb !== "function") {
    if (this.state === "fulfilled") h.child.resolve(this.value);
    else h.child.reject(this.reason);
    return;
  }
  try {
    var v = cb(this.state === "fulfilled" ? this.value : this.reason);
    h.child.resolve(v);
  } catch (e) { h.child.reject(e); }
};
Deferred.prototype.resolve = function (v) {
  if (this.state !== "pending") return;
  if (v && typeof v.then === "function") {
    var self = this;
    try { v.then(function (x) { self.resolve(x); }, function (e) { self.reject(e); }); }
    catch (e) { this.reject(e); }
    return;
  }
  this.state = "fulfilled"; this.value = v;
  var hs = this.handlers.slice(); this.handlers = [];
  for (var i = 0; i < hs.length; i += 1) this._run(hs[i]);
};
Deferred.prototype.reject = function (e) {
  if (this.state !== "pending") return;
  this.state = "rejected"; this.reason = e;
  var hs = this.handlers.slice(); this.handlers = [];
  for (var i = 0; i < hs.length; i += 1) this._run(hs[i]);
};
function resolved(v) { var d = new Deferred(); d.resolve(v); return d; }
"#;

fn app_server_slice() -> String {
    let shell = web("app-shell.js");
    let start = shell
        .find("const APP_SERVER_TRACKED_TURNS = 512;")
        .expect("app-server helper block");
    let tail = &shell[start..];
    let end = tail.find("// --- SSE ---").expect("end of appServerDispatch");
    tail[..end].trim_end().to_string()
}

// ---------------------------------------------------------------------------
// B1 — pre-bind + fast SSE before /api/chat response
// ---------------------------------------------------------------------------

#[test]
fn b1_frontend_prebind_buffers_replays_and_resets_on_failure() {
    let core = web("app-core.js");
    let tools = web("app-tools.js");
    let shell = web("app-shell.js");
    let mut script = String::new();
    script.push_str(DEFERRED);
    script.push_str(
        r#"
var currentSessionId = "s1";
var taskSessionMap = {};
var taskTerminalState = {};
var sendInFlight = false;
var busy = false;
var stopping = false;
var pendingAttachments = [];
var taskInput = { value: "typed" };
var statuses = [];
var seenEvents = [];
var errors = [];
var softFails = [];
var loadHistoryCalls = [];
var fetchCalls = [];
var chatDeferred = null;
var stateStatus = "completed";
var stateActive = "s1";
var lastStatus = "";

function setStatus(s) { lastStatus = s; busy = s === "running" || s === "cancelling"; statuses.push(s); }
function apiUrl(p) { return p; }
function t(k, vars) { return vars && vars.err ? k + ":" + vars.err : k; }
function softFail(where, e) { softFails.push(where + ":" + ((e && e.message) || e)); }
function showError(m) { errors.push(String(m)); }
function scrollToBottom() {}
function syncSessionPanels() {}
function loadSessions() { return resolved({}); }
function loadHistory(sid) { loadHistoryCalls.push(sid); }
function updateContext() {}
function updateSendBtn() {}
function autoGrowTextarea() {}
function renderAttachmentChips() {}
function clearAttachments() {}
function uploadAttachments() { return resolved({ ok: [], failed: [] }); }
function appServerEmit(m) {}
function appServerHandshake(m) {}
function appServerDegrade(k) {}
function salvageToolArgs(p) { return { preview: p }; }
function renderPlanStrip() {}
function handleTurnUxEvent() {}
function addSystemLine() {}
function ctxPressureHide() {}
function handleAgentEvent(ev) {
  seenEvents.push(ev.type + ":" + (ev.text || ev.status || ev.message || ""));
  if (ev.type === "status_changed") {
    noteTaskTerminalState(ev.task_id, ev.status);
    setStatus(ev.status);
  }
}
var appServer = {
  state: "live", attempts: 0, retryTimer: null, abort: null, lastEventId: "",
  seq: {}, resumed: false, callNames: {}, watchdog: null, notice: "", noticeKey: "", noticeVars: null
};
function setTimeout(fn, ms) { fn(); return 1; }
function clearTimeout() {}
function fetch(url, opts) {
  fetchCalls.push({ url: url, opts: opts || {} });
  if (url === "/api/chat") { chatDeferred = new Deferred(); return chatDeferred; }
  if (url === "/api/state") {
    return resolved({ json: function () {
      return resolved({ status: stateStatus, active_session_id: stateActive, context_pct: 0, retained_rounds: 0, summary_text: "" });
    } });
  }
  return new Deferred();
}
"#,
    );
    script.push_str(&js_function(&core, "newClientTaskId"));
    script.push('\n');
    script.push_str(&js_function(&core, "clearTaskBinding"));
    script.push('\n');
    script.push_str(&js_function(&core, "bindTaskSession"));
    script.push('\n');
    script.push_str(&js_function(&core, "noteTaskTerminalState"));
    script.push('\n');
    script.push_str(&js_function(&tools, "performChat"));
    script.push('\n');
    script.push_str(&app_server_slice());
    script.push('\n');
    script.push_str(&js_function(&shell, "appServerFullRefresh"));
    script.push_str(
        r#"
// Scenario 1: temp id pre-bound before POST; SSE frames arrive first.
performChat("hello", "do", null, null, []);
var pendingId = Object.keys(taskSessionMap)[0];
print("S1_PREBOUND=" + (!!pendingId && taskSessionMap[pendingId] === "s1"));
var chatCall = fetchCalls.filter(function (c) { return c.url === "/api/chat"; })[0];
var body = JSON.parse(chatCall.opts.body);
print("S1_BODY_TASK=" + (body.task_id === pendingId) + "|" + body.session_id);
appServerDispatch({ type: "turn_started", turn_id: pendingId, seq: 1 });
appServerDispatch({ type: "message_delta", turn_id: pendingId, seq: 2, text: "fast reply" });
appServerDispatch({ type: "turn_finished", turn_id: pendingId, seq: 3, reason: "completed" });
var beforeResolve = statuses.slice().join(",");
chatDeferred.resolve({ json: function () {
  return resolved({ ok: true, task_id: pendingId, session_id: "s1" });
} });
print("S1_BEFORE=" + beforeResolve);
print("S1_AFTER=" + statuses.join(",") + "|" + seenEvents.join("~") + "|" + (taskSessionMap[pendingId] === "s1") + "|" + errors.length);
"#,
    );
    let out = common::eval(&script);
    let line = |prefix: &str| -> String {
        out.lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {out}"))
            .to_string()
    };
    assert_eq!(line("S1_PREBOUND="), "S1_PREBOUND=true");
    assert_eq!(line("S1_BODY_TASK="), "S1_BODY_TASK=true|s1");
    assert_eq!(line("S1_BEFORE="), "S1_BEFORE=running,completed");
    let after = line("S1_AFTER=");
    assert!(after.contains("assistant_delta:fast reply"), "SSE frames rendered: {after}");
    assert!(
        after.starts_with("S1_AFTER=running,completed,completed|"),
        "late response must not overwrite completed: {after}"
    );
    assert!(after.ends_with("|true|0"), "no send errors: {after}");

    // Scenario 2: frames arrive under a DIFFERENT server id before the response
    // (unknown ownership): buffered, resync triggered, replayed after binding.
    script = String::new();
    script.push_str(DEFERRED);
    script.push_str(
        r#"
var currentSessionId = "s2";
var taskSessionMap = {};
var taskTerminalState = {};
var sendInFlight = false;
var busy = false;
var stopping = false;
var pendingAttachments = [];
var taskInput = { value: "typed" };
var statuses = [];
var seenEvents = [];
var errors = [];
var softFails = [];
var loadHistoryCalls = [];
var fetchCalls = [];
var chatDeferred = null;
function setStatus(s) { lastStatus = s; statuses.push(s); }
function apiUrl(p) { return p; }
function t(k, vars) { return vars && vars.err ? k + ":" + vars.err : k; }
function softFail(where, e) { softFails.push(where + ":" + ((e && e.message) || e)); }
function showError(m) { errors.push(String(m)); }
function scrollToBottom() {}
function syncSessionPanels() {}
function loadSessions() { return resolved({}); }
function loadHistory(sid) { loadHistoryCalls.push(sid); }
function updateContext() {}
function updateSendBtn() {}
function autoGrowTextarea() {}
function renderAttachmentChips() {}
function clearAttachments() {}
function uploadAttachments() { return resolved({ ok: [], failed: [] }); }
function appServerEmit(m) {}
function appServerHandshake(m) {}
function appServerDegrade(k) {}
function salvageToolArgs(p) { return { preview: p }; }
function renderPlanStrip() {}
function handleTurnUxEvent() {}
function addSystemLine() {}
function ctxPressureHide() {}
function handleAgentEvent(ev) {
  seenEvents.push(ev.type + ":" + (ev.text || ev.status || ev.message || ""));
  if (ev.type === "status_changed") {
    noteTaskTerminalState(ev.task_id, ev.status);
    setStatus(ev.status);
  }
}
var appServer = {
  state: "live", attempts: 0, retryTimer: null, abort: null, lastEventId: "",
  seq: {}, resumed: false, callNames: {}, watchdog: null, notice: "", noticeKey: "", noticeVars: null
};
function setTimeout(fn, ms) { fn(); return 1; }
function clearTimeout() {}
function fetch(url, opts) {
  fetchCalls.push({ url: url, opts: opts || {} });
  if (url === "/api/chat") { chatDeferred = new Deferred(); return chatDeferred; }
  if (url === "/api/state") {
    return resolved({ json: function () {
      return resolved({ status: "completed", active_session_id: "s2", context_pct: 0, retained_rounds: 0, summary_text: "" });
    } });
  }
  return new Deferred();
}
"#,
    );
    script.push_str(&js_function(&core, "newClientTaskId"));
    script.push('\n');
    script.push_str(&js_function(&core, "clearTaskBinding"));
    script.push('\n');
    script.push_str(&js_function(&core, "bindTaskSession"));
    script.push('\n');
    script.push_str(&js_function(&core, "noteTaskTerminalState"));
    script.push('\n');
    script.push_str(&js_function(&tools, "performChat"));
    script.push('\n');
    script.push_str(&app_server_slice());
    script.push('\n');
    script.push_str(&js_function(&shell, "appServerFullRefresh"));
    script.push_str(
        r#"
performChat("second", "do", null, null, []);
var pending2 = Object.keys(taskSessionMap)[0];
appServerDispatch({ type: "turn_started", turn_id: "server-task-9", seq: 1 });
appServerDispatch({ type: "message_delta", turn_id: "server-task-9", seq: 2, text: "recovered" });
appServerDispatch({ type: "turn_finished", turn_id: "server-task-9", seq: 3, reason: "completed" });
var stateFetchN = fetchCalls.filter(function (c) { return c.url === "/api/state"; }).length;
print("S2_BEFORE=" + seenEvents.length + "|" + stateFetchN + "|" + loadHistoryCalls.join(","));
chatDeferred.resolve({ json: function () {
  return resolved({ ok: true, task_id: "server-task-9", session_id: "s2" });
} });
print("S2_AFTER=" + seenEvents.join("~") + "|" + statuses.join(",") + "|" + taskSessionMap["server-task-9"] + "|" + (taskSessionMap[pending2] === undefined));
"#,
    );
    let out = common::eval(&script);
    let line = |prefix: &str| -> String {
        out.lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {out}"))
            .to_string()
    };
    assert_eq!(
        line("S2_BEFORE="),
        "S2_BEFORE=0|1|s2",
        "unknown frames must be buffered (not dropped) and trigger state+history resync"
    );
    let after = line("S2_AFTER=");
    assert!(after.contains("assistant_delta:recovered"), "buffered frames replayed: {after}");
    assert!(after.contains("status_changed:completed"), "terminal replayed: {after}");
    assert!(after.ends_with("|s2|true"), "server id bound and temp id removed: {after}");

    // Scenario 3: out-of-order first frame (seq 2 before seq 1) triggers resync.
    script = String::new();
    script.push_str(DEFERRED);
    script.push_str(
        r#"
var currentSessionId = "s3";
var taskSessionMap = { "known-turn": "s3" };
var statuses = [];
var seenEvents = [];
var loadHistoryCalls = [];
var stateFetchN = 0;
function setStatus(s) { statuses.push(s); }
function apiUrl(p) { return p; }
function t(k, vars) { return k; }
function softFail(where, e) { seenEvents.push("soft:" + where); }
function loadHistory(sid) { loadHistoryCalls.push(sid); }
function updateContext() {}
function loadSessions() {}
function syncSessionPanels() {}
function appServerEmit(m) {}
function appServerHandshake(m) {}
function appServerDegrade(k) {}
function salvageToolArgs(p) { return { preview: p }; }
function renderPlanStrip() {}
function handleTurnUxEvent() {}
function addSystemLine() {}
function ctxPressureHide() {}
function handleAgentEvent(ev) { seenEvents.push(ev.type + ":" + (ev.text || ev.status || "")); if (ev.type === "status_changed") setStatus(ev.status); }
var appServer = {
  state: "live", attempts: 0, retryTimer: null, abort: null, lastEventId: "",
  seq: {}, resumed: false, callNames: {}, watchdog: null, notice: "", noticeKey: "", noticeVars: null
};
function setTimeout(fn, ms) { return 1; }
function clearTimeout() {}
function fetch(url, opts) {
  if (url === "/api/state") {
    stateFetchN += 1;
    return resolved({ json: function () { return resolved({ status: "running", active_session_id: "s3", context_pct: 0, retained_rounds: 0, summary_text: "" }); } });
  }
  return new Deferred();
}
"#,
    );
    script.push_str(&app_server_slice());
    script.push('\n');
    script.push_str(&js_function(&shell, "appServerFullRefresh"));
    script.push_str(
        r#"
appServerDispatch({ type: "message_delta", turn_id: "known-turn", seq: 2, text: "second first" });
print("S3=" + stateFetchN + "|" + loadHistoryCalls.join(",") + "|" + seenEvents.join("~"));
"#,
    );
    let out = common::eval(&script);
    let s3 = out.lines().find(|l| l.starts_with("S3=")).expect("S3");
    assert!(
        s3.starts_with("S3=1|s3|"),
        "an out-of-order first frame must trigger /api/state + history resync: {s3}"
    );

    // Scenario 4: fetch failure/HTTP error resets busy + removes the temp map.
    script = String::new();
    script.push_str(DEFERRED);
    script.push_str(
        r#"
var currentSessionId = "s4";
var taskSessionMap = {};
var taskTerminalState = {};
var sendInFlight = true;
var busy = false;
var pendingAttachments = [];
var taskInput = { value: "" };
var statuses = [];
var errors = [];
var softFails = [];
var chatDeferred = null;
function setStatus(s) { statuses.push(s); busy = s === "running"; }
function apiUrl(p) { return p; }
function t(k, vars) { return vars && vars.err ? k + ":" + vars.err : k; }
function softFail(where, e) { softFails.push(where); }
function showError(m) { errors.push(String(m)); }
function scrollToBottom() {}
function syncSessionPanels() {}
function autoGrowTextarea() {}
function renderAttachmentChips() {}
function clearAttachments() {}
function uploadAttachments() { return resolved({ ok: [], failed: [] }); }
function bindTaskSession(taskId, sessionId) { taskSessionMap[taskId] = sessionId || ""; }
function fetch(url, opts) { chatDeferred = new Deferred(); return chatDeferred; }
"#,
    );
    script.push_str(&js_function(&core, "newClientTaskId"));
    script.push('\n');
    script.push_str(&js_function(&core, "clearTaskBinding"));
    script.push('\n');
    script.push_str(&js_function(&tools, "performChat"));
    script.push_str(
        r#"
performChat("oops", "do", null, null, []);
var pending4 = Object.keys(taskSessionMap)[0];
var prebound = !!pending4 && taskSessionMap[pending4] === "s4";
chatDeferred.reject(new Error("network down"));
print("S4=" + prebound + "|" + statuses.join(",") + "|" + taskSessionMap[pending4] + "|" + sendInFlight + "|" + taskInput.value + "|" + errors.join("~"));
"#,
    );
    let out = common::eval(&script);
    let s4 = out.lines().find(|l| l.starts_with("S4=")).expect("S4");
    assert!(
        s4 == "S4=true|idle|undefined|false|oops|send.fail:network down",
        "fetch failure must idle the composer, drop the temp mapping and restore the draft: {s4}"
    );
}

// ---------------------------------------------------------------------------
// B1 — /api/chat honors the client task id (contract, backward compatible)
// ---------------------------------------------------------------------------

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Isolated {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    home: PathBuf,
    data: PathBuf,
}

async fn isolate(tag: &str) -> Isolated {
    let guard = ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(format!("home-{tag}"));
    let data = dir.path().join(format!("data-{tag}"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    Isolated { _guard: guard, _dir: dir, home, data }
}

fn router_with_capture(
    data: &Path,
) -> (
    axum::Router,
    String,
    Arc<ServerState>,
    tokio::sync::mpsc::UnboundedReceiver<AgentCommand>,
) {
    let db = Db::open_at(&data.join("close.db")).unwrap();
    let (event_tx, _) = broadcast::channel(64);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    (router(state.clone()), token, state, command_rx)
}

async fn post_chat(
    app: &axum::Router,
    token: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chat")
                .header("host", "127.0.0.1")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})))
}

#[tokio::test]
async fn b1_api_chat_echoes_client_task_id_and_keeps_old_clients_working() {
    let iso = isolate("b1-chat").await;
    let (app, token, state, mut command_rx) = router_with_capture(&iso.data);
    state
        .db
        .create_session("sess-b1", "B1", "2026-01-01T00:00:00Z")
        .unwrap();

    let (status, json) = post_chat(
        &app,
        &token,
        r#"{"input":"hi","mode":"do","session_id":"sess-b1","task_id":"ct-client-task-1"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["ok"], true);
    assert_eq!(json["task_id"], "ct-client-task-1", "server must echo the client task id");
    assert_eq!(json["session_id"], "sess-b1");
    match command_rx.try_recv().expect("command queued") {
        AgentCommand::Chat { task_id, session_id, input, .. } => {
            assert_eq!(task_id, "ct-client-task-1");
            assert_eq!(session_id, "sess-b1");
            assert_eq!(input, "hi");
        }
        other => panic!("expected Chat command, got {other:?}"),
    }

    // Old clients (no task_id) still get a generated UUID task id.
    let (status, old) = post_chat(
        &app,
        &token,
        r#"{"input":"legacy","mode":"do","session_id":"sess-b1"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old}");
    let old_id = old["task_id"].as_str().expect("generated task id").to_string();
    assert_eq!(old_id.len(), 36, "server UUID expected: {old_id}");
    match command_rx.try_recv().expect("legacy command queued") {
        AgentCommand::Chat { task_id, .. } => assert_eq!(task_id, old_id),
        other => panic!("expected Chat command, got {other:?}"),
    }

    // Invalid client-supplied ids are rejected and replaced by a UUID.
    let (status, bad) = post_chat(
        &app,
        &token,
        r#"{"input":"bad","mode":"do","session_id":"sess-b1","task_id":"bad id!"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bad}");
    let bad_id = bad["task_id"].as_str().unwrap().to_string();
    assert_ne!(bad_id, "bad id!");
    assert_eq!(bad_id.len(), 36, "fallback UUID expected: {bad_id}");
}

// ---------------------------------------------------------------------------
// B3 — notification sounds: fixed static whitelist, Host fence stays
// ---------------------------------------------------------------------------

async fn get_with_host(
    app: &axum::Router,
    uri: &str,
    host: &str,
    token: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut req = Request::builder().uri(uri).header("host", host);
    if let Some(tok) = token {
        req = req.header("authorization", format!("Bearer {tok}"));
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

#[tokio::test]
async fn b3_sound_route_is_public_static_but_host_fenced() {
    let iso = isolate("b3-sound").await;
    let (app, token, _state, _rx) = router_with_capture(&iso.data);
    let files = close_core::sounds::ensure_sound_files();
    assert_eq!(files.len(), 3, "three sounds synthesized: {files:?}");
    assert!(iso.data.join("sounds").join("done.wav").exists());

    for name in ["ask", "done", "error"] {
        let (status, headers, bytes) =
            get_with_host(&app, &format!("/api/sound/{name}"), "127.0.0.1", None).await;
        assert_eq!(status, StatusCode::OK, "{name} must be public without a token");
        assert_eq!(
            headers.get("content-type").and_then(|v| v.to_str().ok()),
            Some("audio/wav")
        );
        assert!(bytes.starts_with(b"RIFF"), "{name} body must be a WAV file");
    }

    // Host fence still applies to the public sound path.
    let (status, _, _) =
        get_with_host(&app, "/api/sound/done", "evil.example", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "Host fence must guard /api/sound/*");

    // Anything outside the three static names stays behind auth.
    let (status, _, _) = get_with_host(&app, "/api/sound/nope", "127.0.0.1", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) =
        get_with_host(&app, "/api/sound/done?x=1", "127.0.0.1", None).await;
    // Query string does not change path; still public.
    assert_eq!(status, StatusCode::OK);

    // Authenticated access still works (Header path).
    let (status, _, _) =
        get_with_host(&app, "/api/sound/done", "127.0.0.1", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
}

#[test]
fn b3_play_sound_uses_same_origin_url_without_query_token() {
    let sessions = web("app-sessions.js");
    let play = js_function(&sessions, "playSound");
    let mut script = String::new();
    script.push_str(
        r#"
var soundsEnabled = true;
function apiUrl(p) { return p; }
var played = [];
function Audio(src) {
  this.src = src;
  this.volume = 1;
  var self = this;
  this.play = function () { played.push(src); return resolved(1); };
}
function resolved(v) { var d = { then: function () { return d; }, catch: function () { return d; } }; return d; }
"#,
    );
    script.push_str(&play);
    script.push_str(
        r#"
playSound("done");
print("PLAYED=" + played.join(",") + "|" + (new Audio("/api/sound/done").volume));
"#,
    );
    let out = common::eval(&script);
    assert!(
        out.trim().starts_with("PLAYED=/api/sound/done|1"),
        "playSound must request the public static URL directly: {out}"
    );
    assert!(!play.contains("token="), "sound URL must not carry the master API token");
}

// ---------------------------------------------------------------------------
// B2 — nested run_code calls get a real ok/error result, not cancelled/unknown
// ---------------------------------------------------------------------------

fn tool_state(data: &Path) -> Arc<ServerState> {
    let db = Db::open_at(&data.join("nested.db")).unwrap();
    let (event_tx, _) = broadcast::channel(64);
    let (command_tx, _rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "t".into(),
    ))
}

#[test]
fn b2_nested_tool_results_record_ok_error_and_only_interrupted_stays_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let state = tool_state(dir.path());
    let ts = "2026-01-01T00:00:00Z";
    state.db.create_session("s1", "Nested", ts).unwrap();
    state.db.begin_turn("s1", ts).unwrap();

    // Successful nested call (callId :sub:1).
    let args1 = serde_json::json!({"path": "qa-read.txt"}).to_string();
    let row1 = state.push_history_tool_start("s1", "read_file", &args1, "outer-1:sub:1");
    assert!(row1 > 0);
    state.finish_history_tool(
        row1,
        "s1",
        "read_file",
        "ok",
        3,
        &args1,
        "outer-1:sub:1",
        "path: qa-read.txt\ntotal_lines: 8",
        None,
    );

    // Failed nested call (callId :sub:2).
    let args2 = serde_json::json!({"command": "pwd"}).to_string();
    let row2 = state.push_history_tool_start("s1", "run_shell", &args2, "outer-1:sub:2");
    state.finish_history_tool(
        row2,
        "s1",
        "run_shell",
        "error",
        5,
        &args2,
        "outer-1:sub:2",
        "Error: exit code 1",
        Some("Error: exit code 1"),
    );

    // Truly unfinished nested call (callId :sub:3): stays running until finalize.
    let args3 = serde_json::json!({"path": "qa-unfinished.txt"}).to_string();
    let _row3 =
        state.push_history_tool_start("s1", "read_file", &args3, "outer-1:sub:3");

    state.finalize_running_tools("s1");

    let events = state.db.session_events("s1", None, None, None).unwrap();
    let result_of = |call_id: &str| -> Vec<serde_json::Value> {
        events
            .iter()
            .filter(|e| e.event_type == "tool/result" && e.data["callId"] == call_id)
            .map(|e| e.data.clone())
            .collect()
    };
    let ok_results = result_of("outer-1:sub:1");
    assert_eq!(ok_results.len(), 1, "successful nested call has one result: {ok_results:?}");
    let ok = &ok_results[0];
    assert_eq!(ok["status"], "ok");
    assert_eq!(ok["outcome"], "ok");
    assert!(ok["error"].is_null(), "ok result error must be null: {ok}");
    assert!(ok["meta"]["error"].is_null(), "meta.error must be null: {ok}");
    assert_eq!(ok["meta"]["status"], "ok");
    assert_eq!(ok["meta"]["outcome"], "ok");
    assert!(ok["meta"]["result"].as_str().unwrap_or("").contains("total_lines"));
    assert!(ok["meta"]["output_truncated"].as_str().unwrap_or("").contains("3ms"));
    assert!(!ok_results.iter().any(|e| e.get("finalize").is_some()));

    let err_results = result_of("outer-1:sub:2");
    assert_eq!(err_results.len(), 1);
    let err = &err_results[0];
    assert_eq!(err["status"], "error");
    assert_eq!(err["outcome"], "error");
    assert_eq!(err["error"], "Error: exit code 1");
    assert_eq!(err["meta"]["error"], "Error: exit code 1");
    assert_eq!(err["meta"]["status"], "error");
    assert!(!err_results.iter().any(|e| e.get("error_code") == Some(&serde_json::json!("TOOL_OUTCOME_UNKNOWN"))));

    let interrupted = result_of("outer-1:sub:3");
    assert_eq!(interrupted.len(), 1);
    let unk = &interrupted[0];
    assert_eq!(unk["status"], "cancelled");
    assert_eq!(unk["outcome"], "unknown");
    assert_eq!(unk["error_code"], "TOOL_OUTCOME_UNKNOWN");
    assert_eq!(unk["finalize"], true);

    // Projected rows follow the same truth: ok/error rows are not failed
    // "unknown"; only the unfinished row is unknown.
    let rows = state.db.list_messages("s1").unwrap();
    let meta_for = |call_id: &str| -> serde_json::Value {
        let first = |r: &close_gui::db::MessageRow| -> serde_json::Value {
            r.tool_calls
                .as_ref()
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        };
        rows.iter()
            .find(|r| r.role == "tool" && first(r)["call_id"].as_str() == Some(call_id))
            .map(first)
            .unwrap_or(serde_json::Value::Null)
    };
    assert_eq!(meta_for("outer-1:sub:1")["status"], "ok");
    assert_eq!(meta_for("outer-1:sub:1")["outcome"], "ok");
    assert!(meta_for("outer-1:sub:1")["error"].is_null());
    assert_eq!(meta_for("outer-1:sub:2")["status"], "error");
    assert_eq!(meta_for("outer-1:sub:2")["outcome"], "error");
    assert_eq!(meta_for("outer-1:sub:3")["status"], "cancelled");
    assert_eq!(meta_for("outer-1:sub:3")["outcome"], "unknown");
}

// ---------------------------------------------------------------------------
// F4-R — poll failures during download/hidden/abort stay quiet; real ones report
// ---------------------------------------------------------------------------

#[test]
fn f4r_poll_failures_are_quiet_for_transient_contexts_and_report_persistent() {
    let core = web("app-core.js");
    let tools = web("app-tools.js");
    let sessions = web("app-sessions.js");
    let mut script = String::new();
    script.push_str(
        r#"
var __closeUnloading = false;
var __pollQuietUntil = 0;
var __pollFailStreak = {};
var document = { visibilityState: "visible", hidden: false };
var fails = [];
function softFail(where, err) { fails.push(where + ":" + ((err && err.message) || err)); }
"#,
    );
    script.push_str(&js_function(&core, "isPageUnloadingOrHidden"));
    script.push('\n');
    script.push_str(&js_function(&core, "quietTransientPollWindow"));
    script.push('\n');
    script.push_str(&js_function(&core, "pollContextIsQuiet"));
    script.push('\n');
    script.push_str(&js_function(&core, "pollFetchOk"));
    script.push('\n');
    script.push_str(&js_function(&core, "pollFetchFailed"));
    script.push_str(
        r#"
// Visible transient failures: first two quiet, third reported, success resets.
pollFetchFailed("pollRunningSessions", new Error("Failed to fetch"));
pollFetchFailed("pollRunningSessions", new Error("Failed to fetch"));
var after2 = fails.length;
pollFetchFailed("pollRunningSessions", new Error("Failed to fetch"));
var after3 = fails.length;
pollFetchOk("pollRunningSessions");
pollFetchFailed("pollRunningSessions", new Error("Failed to fetch"));
var afterReset = fails.length;
// Hidden tab: always quiet.
document.visibilityState = "hidden"; document.hidden = true;
for (var i = 0; i < 5; i += 1) pollFetchFailed("pollJobs", new Error("Failed to fetch"));
document.visibilityState = "visible"; document.hidden = false;
var afterHidden = fails.length;
// Download grace window: always quiet.
quietTransientPollWindow(5000);
for (var j = 0; j < 5; j += 1) pollFetchFailed("pollJobs", new Error("Failed to fetch"));
var duringWindow = fails.length - afterHidden;
print("F4R1=" + [after2, after3, afterReset, afterHidden, duringWindow].join("|"));
"#,
    );
    let out = common::eval(&script);
    assert_eq!(
        out.trim(),
        "F4R1=0|1|1|1|0",
        "transient poll failures stay quiet until persistent; hidden/download stay quiet"
    );

    // Helper window must expire (fresh realm with Date.now mocked).
    let mut script2 = String::new();
    script2.push_str(
        r#"
var now = 1000;
var Date = { now: function () { return now; } };
var __closeUnloading = false;
var __pollQuietUntil = 0;
var __pollFailStreak = {};
var document = { visibilityState: "visible", hidden: false };
var fails = [];
function softFail(where, err) { fails.push(where); }
"#,
    );
    script2.push_str(&js_function(&core, "isPageUnloadingOrHidden"));
    script2.push('\n');
    script2.push_str(&js_function(&core, "quietTransientPollWindow"));
    script2.push('\n');
    script2.push_str(&js_function(&core, "pollContextIsQuiet"));
    script2.push('\n');
    script2.push_str(&js_function(&core, "pollFetchOk"));
    script2.push('\n');
    script2.push_str(&js_function(&core, "pollFetchFailed"));
    script2.push_str(
        r#"
quietTransientPollWindow(1000);
for (var i = 0; i < 4; i += 1) pollFetchFailed("pollJobs", new Error("boom"));
var inWindow = fails.length;
now = 2500;
for (var j = 0; j < 3; j += 1) pollFetchFailed("pollJobs", new Error("Failed to fetch"));
print("F4R2=" + inWindow + "|" + fails.length);
"#,
    );
    let out2 = common::eval(&script2);
    assert_eq!(out2.trim(), "F4R2=0|1", "window expires and persistent failure reports");

    // The two polls must request quietly and route their catches through
    // pollFetchFailed / pollFetchOk.
    for (name, src) in [
        ("pollRunningSessions", &tools),
        ("pollJobs", &sessions),
    ] {
        assert!(src.contains("quiet: true"), "{name} must mark its poll fetch quiet");
        assert!(src.contains("pollFetchFailed"), "{name} must route failures through pollFetchFailed");
        assert!(src.contains("pollFetchOk"), "{name} must reset streak on success");
    }

    // Behavioural: pollRunningSessions passes quiet:true and uses the helper.
    let poll_fn = js_function(&tools, "pollRunningSessions");
    let mut script3 = String::new();
    script3.push_str(DEFERRED);
    script3.push_str(
        r#"
var runningSessions = [];
var captured = null;
var failedCalls = [];
function apiUrl(p) { return p; }
function loadSessions() { return resolved({}); }
function softFail(w, e) { failedCalls.push("soft:" + w); }
function pollFetchOk(w) { failedCalls.push("ok:" + w); }
function pollFetchFailed(w, e) { failedCalls.push("failed:" + w + ":" + ((e && e.message) || e)); }
function fetch(url, opts) {
  captured = { url: url, opts: opts };
  var d = new Deferred();
  d.reject(new Error("Failed to fetch"));
  return d;
}
"#,
    );
    script3.push_str(&poll_fn);
    script3.push_str(
        r#"
pollRunningSessions();
print("F4R3=" + captured.url + "|" + (captured.opts && captured.opts.quiet === true) + "|" + failedCalls.join(","));
"#,
    );
    let out3 = common::eval(&script3);
    assert_eq!(
        out3.trim(),
        "F4R3=/api/sessions/running|true|failed:pollRunningSessions:Failed to fetch"
    );
}

// ---------------------------------------------------------------------------
// R-F2 — JS-injected settings hints follow language switches
// ---------------------------------------------------------------------------

#[test]
fn rf2_settings_injected_hints_refresh_on_language_change() {
    let shell = web("app-shell.js");
    let mut script = String::new();
    script.push_str(
        r#"
var lang = "zh";
function t(key, vars) {
  var s = lang + ":" + key;
  if (vars) {
    Object.keys(vars).forEach(function (k) { s += ":" + k + "=" + vars[k]; });
  }
  return s;
}
var setUpdateKeyHint = { textContent: "" };
var setMaxTurnHint = { hidden: true, textContent: "" };
var setMaxTurnMinutes = { value: "0" };
var setSandboxWarn = { textContent: "" };
var setVisionEffective = { textContent: "" };
var setVideoEffective = { textContent: "" };
var setAudioEffective = { textContent: "" };
var setContextEffective = { textContent: "" };
var setSearchKey = { placeholder: "" };
var setInterceptEffective = { textContent: "", style: {} };
var setIntercept = { value: "auto" };
var setSandbox = { value: "danger" };
function renderEffectiveIntercept(s) { setInterceptEffective.textContent = t("set.intercept.effective", { tier: s.intercept_effective || "" }); }
function updateTurnCapHint() {
  setMaxTurnHint.hidden = !(setMaxTurnMinutes.value === "0");
  setMaxTurnHint.textContent = setMaxTurnHint.hidden ? "" : t("set.turnCap.hint");
}
function renderRiskClasses() {}
function renderAllowlist(rules) { setSearchKey.placeholder = rules.length ? "rules" : t("set.allowlist.empty"); }
function renderKeyringSlots() {}
function renderConfigError() {}
function previewEffectiveIntercept() {}
var lastSettings = {
  update_trusted_keys: 0,
  sandbox: "danger",
  vision_enabled: false,
  vision_source: "off",
  video_enabled: false,
  video_source: "off",
  audio_enabled: false,
  audio_source: "off",
  context_window: 128000,
  context_window_source: "auto",
  search_key: "",
  allowlist: [],
  risk_classes: [],
  intercept_effective: "off",
  intercept_source: "sandbox"
};
"#,
    );
    script.push_str(&js_function(&shell, "updateUpdateKeyHint"));
    script.push('\n');
    script.push_str(&js_function(&shell, "mediaEffectiveText"));
    script.push('\n');
    script.push_str(&js_function(&shell, "refreshSettingsDynamicCopy"));
    script.push_str(
        r#"
refreshSettingsDynamicCopy();
var zh = [setUpdateKeyHint.textContent, setSandboxWarn.textContent, setMaxTurnHint.textContent, setSearchKey.placeholder, setInterceptEffective.textContent].join("|");
lang = "en";
refreshSettingsDynamicCopy();
var en = [setUpdateKeyHint.textContent, setSandboxWarn.textContent, setMaxTurnHint.textContent, setSearchKey.placeholder, setInterceptEffective.textContent].join("|");
print("ZH=" + zh);
print("EN=" + en);
"#,
    );
    let out = common::eval(&script);
    let line = |prefix: &str| -> String {
        out.lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {out}"))
            .to_string()
    };
    let zh = line("ZH=");
    let en = line("EN=");
    assert!(zh.contains("zh:set.updateKey.none"), "zh update key hint: {zh}");
    assert!(en.contains("en:set.updateKey.none"), "en update key hint must refresh: {en}");
    assert!(!en.trim_start_matches("EN=").contains("zh:"), "stale zh copy survived: {en}");
    assert!(zh.contains("zh:set.sandbox.warn") && en.contains("en:set.sandbox.warn"));
    assert!(en.contains("en:set.turnCap.hint") && en.contains("en:set.allowlist.empty"));
    assert!(en.contains("en:set.intercept.effective"));
    assert!(
        shell.contains("document.addEventListener(\"close:langchange\", refreshSettingsDynamicCopy)"),
        "settings refresh must be wired to close:langchange"
    );
}
