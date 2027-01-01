//! v4.0.2 — Close mode does not twitch while dispatched workers run.
//!
//! These regressions compile against the 4.0.1 tree on purpose: the shipped
//! public protocol API, the shipped JS files and the DOM shim are all that is
//! used, so the same tests are RED on 1292e89 and GREEN after the fix.
//!
//! Root cause pinned here: the process-wide app-server stream sent a Close
//! worker's frames without naming the conversation that owned the turn. The
//! client treated every worker frame as an unknown turn of the visible Close
//! chat and forced a full transcript reload (with the fade/slide animation)
//! roughly once per second while tasks were dispatched, plus a rail that
//! attributed foreign plans/dots to the item and a sidebar that rebuilt itself
//! on every running-flag change.

mod common;

use std::path::PathBuf;

use close_app_server::ServerMessage;
use close_gui::server::ProtocolBridge;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Copy one top-level or nested `function name(...) { ... }` out of a file.
fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src.find(&needle).unwrap_or_else(|| panic!("{name} not found"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = open;
    let mut line_comment = false;
    let mut block_comment = false;
    while i < bytes.len() {
        let c = bytes[i];
        let next = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        // v5.0.0: comments are not code. Apostrophes in prose comments (e.g.
        // "the turn's state") used to open a string here and swallow the rest
        // of the function, so a later edit turned a valid handler into
        // "unterminated function". Skip comments before scanning quotes/braces.
        if line_comment {
            if c == b'\n' { line_comment = false; }
            i += 1;
            continue;
        }
        if block_comment {
            if c == b'*' && next == b'/' { block_comment = false; i += 2; continue; }
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if escaped { escaped = false; }
            else if c == b'\\' { escaped = true; }
            else if c == q { quote = None; }
        } else {
            if c == b'/' && next == b'/' { line_comment = true; i += 2; continue; }
            if c == b'/' && next == b'*' { block_comment = true; i += 2; continue; }
            match c {
                b'"' | b'\'' | b'`' => quote = Some(c),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 { return src[start..=i].to_string(); }
                }
                _ => {}
            }
        }
        i += 1;
    }
    panic!("unterminated function {name}");
}

fn js_function_opt(src: &str, name: &str) -> Option<String> {
    if src.contains(&format!("function {name}(")) {
        Some(js_function(src, name))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// 1. Protocol frames are stamped with the owning conversation.
// ---------------------------------------------------------------------------
#[test]
fn protocol_frames_carry_their_owning_conversation() {
    let pid = std::process::id();
    let home = std::env::temp_dir().join(format!("close_v402_jitter_home_{pid}"));
    let data = std::env::temp_dir().join(format!("close_v402_jitter_data_{pid}"));
    let _ = std::fs::create_dir_all(&home);
    let _ = std::fs::create_dir_all(&data);
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);

    close_core::journal::set_task_session("turn-close-child", "child-session-1");

    let bridge = ProtocolBridge::new();
    let mut rx = bridge.subscribe();
    assert!(
        bridge.publish_message(&ServerMessage::MessageDelta {
            turn_id: "turn-close-child".into(),
            seq: 2,
            text: "worker output".into(),
        }),
        "a subscribed bridge publishes"
    );
    let frame = rx.try_recv().expect("published frame");
    let value: serde_json::Value = serde_json::from_str(&frame).expect("valid json frame");
    assert_eq!(value["turn_id"], "turn-close-child");
    assert_eq!(
        value["session_id"], "child-session-1",
        "a worker's frame must name the conversation that owns its turn, so a client viewing another chat does not treat it as an unknown turn and reload its transcript"
    );

    assert!(bridge.publish_message(&ServerMessage::MessageDelta {
        turn_id: "turn-without-session".into(),
        seq: 1,
        text: "x".into(),
    }));
    let other = rx.try_recv().expect("second frame");
    let other_value: serde_json::Value = serde_json::from_str(&other).expect("valid json");
    assert!(
        other_value.get("session_id").is_none(),
        "a turn with no recorded conversation must not be stamped with a guessed session: {other_value}"
    );

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&data);
}

// ---------------------------------------------------------------------------
// 2. CloseRail: session-scoped feed, in-place updates, scroll, stop controls.
// ---------------------------------------------------------------------------
fn dom_bootstrap() -> String {
    let mut s = String::new();
    s.push_str("var self = {};\n");
    s.push_str(&web("tests/dom.js"));
    s.push_str(
        r#"
var DOM = self.CloseTestDom;
var EP = DOM.Element.prototype;
Object.defineProperty(EP, "id", {
  get: function () { return this.getAttribute("id") || ""; },
  set: function (v) { this.setAttribute("id", String(v)); }
});
var __append = EP.appendChild;
EP.appendChild = function (child) {
  var r = __append.call(this, child);
  if (child) child.parentNode = this;
  return r;
};
var __remove = EP.removeChild;
EP.removeChild = function (child) {
  var r = __remove.call(this, child);
  if (child) child.parentNode = null;
  return r;
};
EP.removeAttribute = function (name) { delete this._attrs[name]; };
var doc = DOM.createDocument();
doc.readyState = "complete";
doc.visibilityState = "visible";
doc.getElementById = function (id) {
  var all = doc.body.descendants();
  for (var i = 0; i < all.length; i += 1) {
    if (all[i].getAttribute && all[i].getAttribute("id") === id) return all[i];
  }
  return null;
};
var document = doc;
var window = { addEventListener: function () {} };
function __thenable() {
  function P(v) { this.v = v; this.state = "ok"; }
  P.resolve = function (v) {
    if (v instanceof P) { if (v.state === "err") throw v.v; return v.v; }
    return v;
  };
  P.prototype.then = function (fn) {
    if (this.state === "err") return this;
    try { return new P(P.resolve(fn(this.v))); }
    catch (e) { var p = new P(e); p.state = "err"; return p; }
  };
  P.prototype.catch = function (fn) {
    if (this.state !== "err") return this;
    try { return new P(P.resolve(fn(this.v))); }
    catch (e) { var p = new P(e); p.state = "err"; return p; }
  };
  return P;
}
var P = __thenable();
var timers = {};
var nextTimer = 1;
function setTimeout(fn, ms) { var id = nextTimer++; timers[id] = { fn: fn, ms: ms, kind: "t" }; return id; }
function clearTimeout(id) { delete timers[id]; }
function setInterval(fn, ms) { var id = nextTimer++; timers[id] = { fn: fn, ms: ms, kind: "i" }; return id; }
function clearInterval(id) { delete timers[id]; }
function flushTimers(maxMs) {
  var ids = Object.keys(timers);
  for (var i = 0; i < ids.length; i += 1) {
    var id = ids[i];
    var t = timers[id];
    if (!t || t.kind !== "t") continue;
    if (maxMs != null && t.ms > maxMs) continue;
    delete timers[id];
    t.fn();
  }
}
var LANG = "en";
var STR = {
  en: {
    "close.rail.progress": "{done}/{total}",
    "close.task.planned": "Planned", "close.task.queued": "Queued",
    "close.task.running": "Running", "close.task.reviewing": "Reviewing",
    "close.task.needs_you": "Needs you", "close.task.done": "Done",
    "close.task.stopped": "Stopped",
    "close.goal": "Goal", "close.no.goal": "No goal yet",
    "close.tasks": "Tasks", "close.no.tasks": "No tasks yet",
    "close.rail.needs": "Needs you ({n})", "close.rail.brief": "Brief",
    "close.rail.empty": "Empty", "close.rail.stopAll": "Stop all running tasks",
    "close.stop.task": "Stop", "close.task.result": "Result",
    "close.open.session": "Open session", "close.failed": "Something went wrong",
    "close.composer": "State a goal", "input.placeholder": "Message"
  },
  zh: {
    "close.rail.progress": "{done}/{total}",
    "close.task.planned": "\u5df2\u8ba1\u5212", "close.task.queued": "\u6392\u961f",
    "close.task.running": "\u6267\u884c\u4e2d", "close.task.reviewing": "\u590d\u6838\u4e2d",
    "close.task.needs_you": "\u5f85\u4f60\u51b3\u5b9a", "close.task.done": "\u5df2\u5b8c\u6210",
    "close.task.stopped": "\u5df2\u505c\u6b62",
    "close.goal": "\u76ee\u6807", "close.no.goal": "\u5c1a\u672a\u586b\u5199\u76ee\u6807",
    "close.tasks": "\u4efb\u52a1", "close.no.tasks": "\u8fd8\u6ca1\u6709\u4efb\u52a1",
    "close.rail.needs": "\u9700\u8981\u4f60\uff08{n}\uff09", "close.rail.brief": "\u4e8b\u9879\u7b80\u62a5",
    "close.rail.empty": "\u7a7a", "close.rail.stopAll": "\u505c\u6b62\u6240\u6709\u8fd0\u884c\u4e2d\u7684\u4efb\u52a1",
    "close.stop.task": "\u505c\u6b62", "close.task.result": "\u7ed3\u679c",
    "close.open.session": "\u6253\u5f00\u4f1a\u8bdd", "close.failed": "\u64cd\u4f5c\u5931\u8d25",
    "close.composer": "\u8bf4\u51fa\u76ee\u6807", "input.placeholder": "\u8f93\u5165\u6d88\u606f"
  }
};
function t(key, vars) {
  var m = STR[LANG] || {};
  var s = m[key] !== undefined ? m[key] : key;
  if (vars) {
    Object.keys(vars).forEach(function (k) { s = s.replace("{" + k + "}", String(vars[k])); });
  }
  return s;
}
var softFails = [];
function softFail(where, e) { softFails.push(where + ":" + ((e && e.message) || e)); }
var toasts = [];
function showToast(m, ms, err) { toasts.push(String(m)); }
var selected = [];
function selectSession(id) { selected.push(id); }
function apiUrl(p) { return p; }
var fetchCalls = [];
var closeState = null;
function fetch(url) {
  fetchCalls.push(url);
  return new P({ json: function () { return new P(closeState); } });
}
var railListeners = [];
window.AppServer = {
  state: function () { return "live"; },
  subscribe: function (fn) { railListeners.push(fn); }
};
var cancelCalls = [];
function cancelItemTask(itemId, sid) {
  cancelCalls.push(String(itemId) + ":" + String(sid));
  return new P({ ok: true });
}
"#,
    );
    s
}

fn rail_html() -> &'static str {
    r#"<aside id="close-rail" class="hidden"><header class="close-rail-head"><span class="close-rail-title">Close</span><span class="spacer"></span><button id="close-rail-stop-all" class="icon-btn sm hidden" title=""></button><button id="close-rail-refresh"></button><button id="close-rail-hide"></button></header><div id="close-rail-body" class="close-rail-body"></div></aside><textarea id="task-input"></textarea>"#
}

#[test]
fn close_rail_feed_is_session_scoped_and_stops_tasks_without_rebuilding() {
    let mut script = dom_bootstrap();
    script.push_str("doc.body.innerHTML = '");
    script.push_str(rail_html());
    script.push_str("';\n");
    script.push_str(&web("close-rail.js"));
    script.push_str(
        r#"
var fails = [];
function check(cond, name) { if (!cond) fails.push(name); }
function makeItem(tasks, brief) {
  return { id: "item-1", title: "Ship", goal: "Ship it", status: "in_progress",
    created_at: "t", updated_at: "t", brief: brief || "", cwd: "", tasks: tasks };
}
function task(sid, title, status, result) {
  return { item_id: "item-1", session_id: sid, title: title, status: status,
    created_at: "t", updated_at: "t", result: result || "" };
}
closeState = { ok: true, close: true, item: makeItem([
  task("child-1", "Alpha", "running", ""),
  task("child-2", "Beta", "queued", "")
], "") };
window.CloseRail.setSession("close-1");
var bodyEl = doc.getElementById("close-rail-body");
var rows = function () { return bodyEl.querySelectorAll(".close-rail-task"); };
check(rows().length === 2, "two task rows painted");
check(doc.getElementById("close-rail-stop-all").classList.contains("hidden") === false,
  "stop-all is offered while tasks are active");
check(rows()[0].querySelectorAll(".close-rail-task-stop").length === 1,
  "running task carries a Stop control");
check(rows()[1].querySelectorAll(".close-rail-task-stop").length === 1,
  "queued task carries a Stop control");

// A worker's own plan must not overwrite the Close item's rows.
railListeners.forEach(function (fn) {
  fn({ type: "plan_updated", turn_id: "worker-turn-1", session_id: "child-1", seq: 1,
       items: [{ id: "1", title: "Alpha", status: "completed" }] });
});
check(rows()[0].getAttribute("data-status") === "running",
  "foreign plan_updated is ignored by the rail");

// The orchestrator's own plan is applied.
railListeners.forEach(function (fn) {
  fn({ type: "plan_updated", turn_id: "orch-turn", session_id: "close-1", seq: 1,
       items: [{ id: "1", title: "Beta", status: "completed" }] });
});
check(rows()[1].getAttribute("data-status") === "done",
  "the conversation's own plan is applied");

// The orchestrator turn ends: its plan overlay retires on the next snapshot.
railListeners.forEach(function (fn) {
  fn({ type: "turn_finished", turn_id: "orch-turn", seq: 2, session_id: "close-1",
       reason: "completed" });
});
check(rows()[1].getAttribute("data-status") === "queued",
  "after the orchestrator turn ends the authoritative snapshot owns the rows again");

// A tool call from one worker lights ONLY that worker's task row.
railListeners.forEach(function (fn) {
  fn({ type: "tool_call_started", turn_id: "worker-turn-1", session_id: "child-1",
       call_id: "call-1", name: "bash", args: {} });
});
check(rows()[0].classList.contains("is-live") === true, "the calling task row is live");
check(rows()[1].classList.contains("is-live") === false,
  "another task referenced only by fallback must not light up once the frame names its session");
railListeners.forEach(function (fn) {
  fn({ type: "tool_call_finished", turn_id: "worker-turn-1", session_id: "child-1",
       call_id: "call-1", name: "bash", ok: true, result: "", duration_ms: 1 });
});
check(rows()[0].classList.contains("is-live") === false, "the dot clears when the call ends");

// The legacy SSE fallback carries the same session attribution.
window.CloseRail.onStreamEvent({ type: "tool_call_started", task_id: "t-legacy",
  tool_call_id: "legacy-1", session_id: "child-2", name: "bash" });
check(rows()[1].classList.contains("is-live") === true &&
      rows()[0].classList.contains("is-live") === false,
  "the legacy stream lights the task whose session the frame names");
window.CloseRail.onStreamEvent({ type: "tool_call_finished", task_id: "t-legacy",
  tool_call_id: "legacy-1", session_id: "child-2", name: "bash", status: "ok" });
check(rows()[1].classList.contains("is-live") === false, "legacy dot clears on finish");

// Live result update patches in place: node identity, open state and scroll survive.
var firstRow = rows()[0];
var details = rows()[0].querySelector(".close-rail-task-more");
check(!details, "no result block before there is a result");
bodyEl.scrollTop = 37;
closeState = { ok: true, close: true, item: makeItem([
  task("child-1", "Alpha", "done", "alpha finished"),
  task("child-2", "Beta", "queued", "")
], "Brief body") };
window.CloseRail.refresh();
check(rows()[0] === firstRow, "a status/result update patches the existing row instead of rebuilding");
check(rows()[0].getAttribute("data-status") === "done", "row status moved to done");
var resultBox = rows()[0].querySelector(".close-rail-task-result");
check(!!resultBox && resultBox.textContent === "alpha finished", "result text appears in place");
check(!rows()[0].querySelector(".close-rail-task-stop"), "a finished task no longer offers Stop");
check(rows()[0].querySelector(".close-rail-task-more").getAttribute("data-sec") === "task:child-1",
  "result block keeps its stable data-sec");
check(!!bodyEl.querySelector(".close-rail-brief"), "the brief appears in place");
check(bodyEl.scrollTop === 37, "an in-place update keeps the rail's scroll position");

// A structural redraw still keeps scroll and the open result block.
rows()[0].querySelector(".close-rail-task-more").open = true;
closeState = { ok: true, close: true, item: makeItem([
  task("child-1", "Alpha", "done", "alpha finished"),
  task("child-2", "Beta", "queued", ""),
  task("child-3", "Gamma", "planned", "")
], "Brief body") };
window.CloseRail.refresh();
check(rows().length === 3, "a new planned row redraws the list");
check(bodyEl.scrollTop === 37, "a redraw restores the rail's scroll position");
check(rows()[0].querySelector(".close-rail-task-more").open === true,
  "an open result block stays open across a redraw");

// Per-task stop goes through the item-scoped cancel call.
cancelCalls.length = 0;
rows()[1].querySelector(".close-rail-task-stop").click();
check(cancelCalls.join(",") === "item-1:child-2", "Stop cancels the task's own session for this item");
flushTimers(1000);
check(fetchCalls.length >= 4, "a successful stop triggers a coalesced state refresh");

// Stop-all cancels every stoppable session once.
cancelCalls.length = 0;
doc.getElementById("close-rail-stop-all").click();
check(cancelCalls.join(",") === "item-1:child-2", "stop-all cancels every active task once");
flushTimers(1000);

// Language switch repaints the body labels and control titles immediately.
LANG = "zh";
window.CloseRail.relang();
check(doc.getElementById("close-rail-stop-all").title === "\u505c\u6b62\u6240\u6709\u8fd0\u884c\u4e2d\u7684\u4efb\u52a1",
  "stop-all title follows the UI language");
var zhPill = rows()[0].querySelector(".close-pill");
check(zhPill && zhPill.textContent === "\u5df2\u5b8c\u6210", "task pills follow the UI language");
check(bodyEl.querySelector(".close-rail-label").textContent === "\u76ee\u6807",
  "block labels follow the UI language");

print(fails.length === 0 ? "PASS" : ("FAIL:" + fails.join(" | ")));
"#,
    );
    let out = common::eval(&script);
    assert_eq!(out.trim(), "PASS", "close rail regression failures: {out}");
}

// ---------------------------------------------------------------------------
// 3. appServerDispatch: a foreign worker's frame is not an unknown turn.
// ---------------------------------------------------------------------------
fn app_server_slice() -> String {
    let shell = web("app-shell.js");
    let start = shell
        .find("const APP_SERVER_TRACKED_TURNS = 512;")
        .expect("app-server helper block");
    let tail = &shell[start..];
    let end = tail.find("// --- SSE ---").expect("end of appServerDispatch");
    tail[..end].trim_end().to_string()
}

#[test]
fn app_server_dispatch_ignores_foreign_turns_without_reloading_history() {
    let mut script = String::new();
    script.push_str(
        r#"
var currentSessionId = "close-1";
var taskSessionMap = { "known-other": "other-chat" };
var resyncRequests = [];
var shownEvents = [];
var railSeen = [];
var apiStateFetches = 0;
var softFails = [];
function softFail(where, e) { softFails.push(where + ":" + String(e)); }
function appServerEmit(msg) { railSeen.push(String(msg.type) + ":" + (msg.session_id || "")); }
function handleAgentEvent(ev) { shownEvents.push(ev.type + ":" + (ev.text || "")); }
function handleTurnUxEvent() {}
function renderPlanStrip() {}
function addSystemLine() {}
function ctxPressureHide() {}
function appServerHandshake() {}
function appServerDegrade() {}
function appServerNotice() {}
function appServerRelang() {}
function t(k) { return k; }
function apiUrl(p) { return p; }
function setStatus() {}
function updateContext() {}
function loadSessions() { return { then: function () { return this; }, catch: function () { return this; } }; }
function syncSessionPanels() {}
function scheduleHistoryResync(ms) { resyncRequests.push("scheduled:" + ms); }
function loadHistory(sid) { resyncRequests.push("load:" + sid); }
function setTimeout(fn) { fn(); return 1; }
function clearTimeout() {}
var P = (function () {
  function P(v) { this.v = v; this.state = "ok"; }
  P.resolve = function (v) { return v; };
  P.prototype.then = function (fn) { try { return new P(fn(this.v)); } catch (e) { var p = new P(e); p.state = "err"; return p; } };
  P.prototype.catch = function (fn) { return this.state === "err" ? new P(fn(this.v)) : this; };
  return P;
})();
function fetch(url) {
  if (String(url).indexOf("/api/state") === 0) apiStateFetches += 1;
  return new P({ json: function () { return new P({ status: "idle", active_session_id: "close-1", context_pct: 0, retained_rounds: 0, summary_text: "" }); } });
}
var appServer = {
  state: "live", attempts: 0, retryTimer: null, abort: null, lastEventId: "",
  seq: {}, resumed: false, callNames: {}, watchdog: null, notice: "", noticeKey: "", noticeVars: null
};
"#,
    );
    script.push_str(&app_server_slice());
    script.push('\n');
    script.push_str("function appServerFullRefresh() { resyncRequests.push(\"refresh\"); }\n");
    script.push_str(
        r#"
// A dispatched worker's frames name its own session and an unknown turn id.
appServerDispatch({ type: "turn_started", turn_id: "child-turn-1", seq: 1, session_id: "child-1" });
appServerDispatch({ type: "message_delta", turn_id: "child-turn-1", seq: 2, text: "worker", session_id: "child-1" });
appServerDispatch({ type: "tool_call_started", turn_id: "child-turn-1", seq: 3, call_id: "c1", name: "bash", args: { preview: "{}" }, session_id: "child-1" });
appServerDispatch({ type: "tool_call_finished", turn_id: "child-turn-1", seq: 4, call_id: "c1", ok: true, result: "", session_id: "child-1" });
appServerDispatch({ type: "turn_finished", turn_id: "child-turn-1", seq: 5, reason: "completed", session_id: "child-1" });
var foreignResyncs = resyncRequests.length;
var foreignShown = shownEvents.length;
var foreignBuffered = Object.keys(appServerUnknownFrames).length;
var foreignRailSeen = railSeen.slice();

// A frame that names THIS conversation binds its turn and renders directly.
appServerDispatch({ type: "turn_started", turn_id: "own-turn-1", seq: 1, session_id: "close-1" });
appServerDispatch({ type: "message_delta", turn_id: "own-turn-1", seq: 2, text: "hello", session_id: "close-1" });
var ownBound = taskSessionMap["own-turn-1"] === "close-1";
var ownShown = shownEvents.slice();
var ownResyncs = resyncRequests.length;

// A frame from an older server (no session_id) keeps the buffered-resync path.
appServerDispatch({ type: "message_delta", turn_id: "legacy-unknown", seq: 1, text: "old" });
var legacyResyncs = resyncRequests.length;

// A turn known to belong elsewhere never paints here.
appServerDispatch({ type: "message_delta", turn_id: "known-other", seq: 1, text: "nope" });
var knownOtherShown = shownEvents.length;

print("PASS=" + (
  foreignResyncs === 0 &&
  foreignShown === 0 &&
  foreignBuffered === 0 &&
  foreignRailSeen.indexOf("tool_call_started:child-1") !== -1 &&
  ownBound === true &&
  ownShown.join(",").indexOf("assistant_delta:hello") !== -1 &&
  ownResyncs === 0 &&
  legacyResyncs === 1 &&
  knownOtherShown === ownShown.length
) + "|INFO=" + [foreignResyncs, foreignShown, foreignBuffered, ownBound, ownResyncs, legacyResyncs,
  foreignRailSeen.join(";"), ownShown.join(","), apiStateFetches].join("~"));
"#,
    );
    let out = common::eval(&script);
    assert!(
        out.starts_with("PASS=true|"),
        "foreign worker frames must not resync/reload the visible transcript, own frames must bind, legacy unknown frames keep the repair path: {out}"
    );
}

// ---------------------------------------------------------------------------
// 4. Rail refresh scheduling is scoped and resyncs are coalesced & silent.
// ---------------------------------------------------------------------------
#[test]
fn close_path_resync_is_scoped_coalesced_and_silent() {
    let shell = web("app-shell.js");
    let handler = js_function(&shell, "handleAgentEvent");
    let guard = handler
        .find("if (sessionScoped && event.task_id)")
        .expect("ownership guard");
    let dot = handler
        .find("CloseRail.onStreamEvent")
        .expect("Close rail dot hook");
    assert!(
        dot < guard,
        "the Close rail dot must read worker call frames (which carry their own session id) before the transcript ownership guard"
    );
    let rail = handler
        .find("RAIL_REFRESH_EVENTS.indexOf(event.type)")
        .expect("rail refresh trigger");
    assert!(
        guard < rail,
        "rail refresh scheduling must come AFTER the session-ownership guard; otherwise every worker tool frame runs three polls every 250 ms"
    );
    assert!(
        handler.contains("case \"session_resync_needed\":"),
        "the frontend must handle the session-scoped resync event"
    );
    assert!(
        handler.contains("scheduleHistoryResync()"),
        "resync_needed must coalesce through scheduleHistoryResync"
    );
    let sessions = web("app-sessions.js");
    let sched = js_function(&sessions, "scheduleHistoryResync");
    assert!(
        sched.contains("loadHistory(want, { silent: true })"),
        "scheduled resyncs load silently"
    );
    let load = js_function(&sessions, "loadHistory");
    assert!(
        load.contains("opts && opts.silent"),
        "loadHistory must accept a silent mode"
    );
    assert!(
        load.contains("if (!silent) messageListEl.classList.add(\"transitioning\");"),
        "silent reloads must not fade the entire transcript out"
    );
    let runtime = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/runtime.rs"),
    )
    .expect("runtime.rs");
    let fold = runtime
        .find("fn fold_close_task(")
        .map(|at| &runtime[at..])
        .expect("fold_close_task");
    let fold_end = fold.find("\nfn run_one_task_blocking").unwrap_or(fold.len());
    let fold_body = &fold[..fold_end];
    assert!(
        fold_body.contains("AgentEvent::SessionResyncNeeded"),
        "a finished Close worker must resync only its owning conversation"
    );
}

// ---------------------------------------------------------------------------
// 5. The sidebar patches running flags instead of rebuilding on each change.
// ---------------------------------------------------------------------------
#[test]
fn running_poll_patches_rows_in_place_instead_of_rebuilding_the_sidebar() {
    let tools = web("app-tools.js");
    let sessions = web("app-sessions.js");
    let mut script = dom_bootstrap();
    script.push_str(
        r#"
var sessionListEl = doc.createElement("div");
function makeRow(id) {
  var row = doc.createElement("div");
  row.className = "row-item";
  var cb = doc.createElement("input");
  cb.className = "session-check";
  cb.setAttribute("data-id", id);
  row.appendChild(cb);
  var txt = doc.createElement("div");
  txt.className = "row-text";
  txt.textContent = id;
  row.appendChild(txt);
  sessionListEl.appendChild(row);
  return row;
}
var row1 = makeRow("s1");
var row2 = makeRow("s2");
var sessionsCache = [{ id: "s1" }, { id: "s2" }];
function findSession(id) {
  for (var i = 0; i < sessionsCache.length; i += 1) if (sessionsCache[i].id === id) return sessionsCache[i];
  return null;
}
var runningSessions = [];
var loadCalls = 0;
function loadSessions() { loadCalls += 1; return P({}); }
function pollFetchOk() {}
function pollFetchFailed() {}
function fetch() { return new P({ json: function () { return new P({ running: ["s1", "s2"] }); } }); }
"#,
    );
    if let Some(f) = js_function_opt(&sessions, "applyRunningSessionRows") {
        script.push_str(&f);
        script.push('\n');
    } else {
        script.push_str("function applyRunningSessionRows(next) { return false; }\n");
    }
    script.push_str(&js_function(&tools, "pollRunningSessions"));
    script.push_str(
        r#"
pollRunningSessions();
print("PASS=" + (
  loadCalls === 0 &&
  row1.classList.contains("running") === true &&
  row2.classList.contains("running") === true &&
  row1.querySelectorAll(".session-running-dot").length === 1
) + "|INFO=" + loadCalls + ":" + row1.className + ":" + row2.className);
"#,
    );
    let out = common::eval(&script);
    assert!(
        out.starts_with("PASS=true|"),
        "known sessions must toggle their running state in place; only a brand-new session id may trigger a list reload: {out}"
    );
}
