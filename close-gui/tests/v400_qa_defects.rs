//! v4.0.0 QA — runtime QA defects F2 (sidebar language refresh), F3 (real
//! light/dark/system theme), F4 (SSE/polling warning noise) and F5 (GUI export).
//!
//! The frontend tests execute the SHIPPED scripts (dom.js shim + real
//! i18n-core.js / sidebar-ia.js / app-shell.js functions) in boa_engine, so a
//! regression fails behaviourally rather than by grep. The HTTP tests build the
//! real router in an isolated home/data directory and drive the new export and
//! settings routes end to end.

mod common;

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Request, StatusCode};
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

/// A tiny synchronous thenable used by the JS harnesses: enough for the real
/// shipped promise chains to run without timers or a host event loop.
const THENABLE: &str = r#"
function P(v) { this.v = v; this.state = "ok"; }
P.resolve = function (v) {
  if (v instanceof P) {
    if (v.state === "err") throw v.v;
    return v.v;
  }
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
"#;

/// Shared DOM bootstrap: a dom.js document with body, getElementById and
/// document-level dispatchEvent (the shim's element API plus the two lookups
/// the shipped IIFEs call on `document`).
fn dom_bootstrap() -> String {
    let mut s = String::new();
    s.push_str("var self = {};\n");
    s.push_str(&web("tests/dom.js"));
    s.push_str(
        r#"
var DOM = self.CloseTestDom;
// The shipped code removes entries via n.parentNode.removeChild(n); the shim
// tracks parentElement only, so mirror parentNode on append/remove.
var EP = DOM.Element.prototype;
// The shipped code uses el.id = "x" (real DOM reflects that to the attribute);
// the shim stores attributes only through setAttribute, so add the reflection.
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
var doc = DOM.createDocument();
doc.readyState = "complete";
doc.getElementById = function (id) {
  var all = doc.body.descendants();
  for (var i = 0; i < all.length; i += 1) {
    if (all[i].getAttribute && all[i].getAttribute("id") === id) return all[i];
  }
  return null;
};
doc.querySelectorAll = function (sel) { return doc.body.querySelectorAll(sel); };
doc.dispatchEvent = function (ev) { return this.dispatch(ev.type, ev); };
var document = doc;
"#,
    );
    s
}

// ---------------------------------------------------------------------------
// F2 — sidebar static entries follow a language switch
// ---------------------------------------------------------------------------

#[test]
fn f2_sidebar_rebuilds_labels_titles_and_aria_on_language_change() {
    let mut script = dom_bootstrap();
    script.push_str(
        r#"
var nav = doc.createElement("nav");
nav.setAttribute("id", "sidebar-nav");
doc.body.appendChild(nav);
var window = {
  CloseWorkspace: { open: function () {}, setTab: function () {} },
  CloseMcpPanel: { open: function () {} },
  CloseExtensionsPanel: { open: function () {} },
  CloseMissions: { open: function () {} }
};
var lang = "zh";
function t(key) {
  var d = UI_STRINGS[lang] || UI_STRINGS.en;
  if (d[key] !== undefined) return d[key];
  if (UI_STRINGS.en[key] !== undefined) return UI_STRINGS.en[key];
  return key;
}
function isImeEvent() { return false; }
function apiUrl(p) { return p; }
function fetch() { return { then: function () { return this; }, catch: function () { return this; } }; }
var localStorage = { getItem: function () { return null; }, setItem: function () {} };
"#,
    );
    script.push_str(&web("i18n-core.js"));
    script.push('\n');
    script.push_str(&web("sidebar-ia.js"));
    script.push_str(
        r#"
function labels() {
  var host = document.getElementById("sidebar-nav");
  var btns = host.querySelectorAll("[data-entry]");
  var out = [];
  for (var i = 0; i < btns.length; i += 1) {
    var btn = btns[i];
    var lab = btn.querySelector(".side-label");
    var subEl = btn.querySelector(".side-sub");
    var own = lab ? (lab._text || "") : "";
    var sub = subEl ? subEl.textContent : "";
    var text = own + sub;
    out.push(btn.getAttribute("data-entry") + ":" + btn.title + ":" + btn.getAttribute("aria-label") + ":" + text);
  }
  return out.join(" || ");
}
var zh = labels();
lang = "en";
document.dispatch("close:langchange", {});
var en = labels();
lang = "zh";
window.SidebarIA.render();
var zhAgain = labels();
print("ZH=" + zh);
print("EN=" + en);
print("AGAIN=" + zhAgain);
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
    let again = line("AGAIN=");
    let zh_body = zh.trim_start_matches("ZH=").to_string();
    let again_body = again.trim_start_matches("AGAIN=").to_string();
    // zh labels come from the real catalogue and rebuild after the locale flips.
    assert!(zh.contains("atelier:Atelier:Atelier:Atelier本地自治 · 任务"), "zh atelier entry: {zh}");
    assert!(zh.contains("本地自治 · 任务"), "zh atelier subtitle: {zh}");
    assert!(zh.contains("workspace:资料空间:资料空间:资料空间"), "zh workspace entry: {zh}");
    assert!(zh.contains("mcp:MCP 服务器:MCP 服务器:MCP 服务器"), "zh mcp entry: {zh}");
    assert!(zh.contains("extensions:扩展:扩展:扩展"), "zh extensions entry: {zh}");
    // After switching to English the same nodes carry title + aria-label + text in English.
    assert!(en.contains("atelier:Atelier:Atelier:AtelierLocal autonomy · missions"), "en atelier entry: {en}");
    assert!(en.contains("Local autonomy · missions"), "en atelier subtitle: {en}");
    assert!(en.contains("workspace:Space:Space:Space"), "en workspace entry: {en}");
    assert!(en.contains("mcp:MCP Servers:MCP Servers:MCP Servers"), "en mcp entry: {en}");
    assert!(en.contains("extensions:Extensions:Extensions:Extensions"), "en extensions entry: {en}");
    for stale in ["Close 列表", "资料空间", "查看全部 Close 会话", "本地自治 · 任务", "MCP 服务器", "扩展"] {
        assert!(!en.contains(stale), "stale zh text {stale:?} survived the switch: {en}");
    }
    assert_eq!(zh_body, again_body, "re-rendering back to zh must reproduce the zh labels");
}

#[test]
fn f2_apply_lang_rebuilds_the_sidebar_and_announces_the_change() {
    let core = web("app-core.js");
    let apply_lang = js_function(&core, "applyLang");
    let mut script = String::new();
    script.push_str(
        r#"
var currentLang = "zh";
var UI_LANG_TAGS = { zh: "zh-CN", en: "en" };
function t(k) { return k; }
function refreshDynamicStrings() {}
function updateSendBtn() {}
var renders = 0, events = [], langAttr = "";
var document = {
  querySelectorAll: function () { return []; },
  documentElement: { setAttribute: function (k, v) { if (k === "lang") langAttr = v; } },
  dispatchEvent: function (ev) { events.push(ev.type); }
};
var window = { SidebarIA: { render: function () { renders += 1; } } };
function CustomEvent(type, init) { this.type = type; this.detail = init ? init.detail : null; }
"#,
    );
    script.push_str(&apply_lang);
    script.push_str(
        r#"
currentLang = "zh";
applyLang();
var r1 = renders, e1 = events.slice().join(","), l1 = langAttr;
currentLang = "en";
applyLang();
print([r1, e1, l1, renders - r1, langAttr].join("|"));
"#,
    );
    let out = common::eval(&script);
    assert_eq!(
        out.trim(),
        "1|close:langchange|zh-CN|1|en",
        "applyLang must rebuild the sidebar and dispatch close:langchange"
    );
    // The shell also wires the event for the other static-injected panels.
    for name in ["memory-panel.js", "automation.js", "mcp-panel.js", "extensions-panel.js"] {
        let src = web(name);
        assert!(
            src.contains("close:langchange"),
            "{name} must listen for close:langchange so cached drawers refresh"
        );
    }
}

// ---------------------------------------------------------------------------
// F3 — theme preference: light / dark / auto (OS) + persistence
// ---------------------------------------------------------------------------

fn theme_region() -> String {
    let shell = web("app-shell.js");
    let start = shell
        .find("var CURRENT_THEME = \"light\";")
        .expect("CURRENT_THEME declaration");
    let tail = &shell[start..];
    let end_rel = tail
        .find("// v3.0.5 (B-14)")
        .expect("end of the theme boot block");
    tail[..end_rel].trim_end().to_string()
}

#[test]
fn f3_theme_resolves_light_dark_auto_follows_os_and_persists() {
    let mut script = String::new();
    script.push_str(
        r#"
var storage = {};
var localStorage = {
  getItem: function (k) { return storage[k] === undefined ? null : storage[k]; },
  setItem: function (k, v) { storage[k] = String(v); }
};
var mqListeners = [];
var mq = { matches: false, addEventListener: function (type, fn) { if (type === "change") mqListeners.push(fn); } };
var window = { matchMedia: function (q) { return q.indexOf("prefers-color-scheme: dark") >= 0 ? mq : null; } };
var bodyClasses = {};
var body = {
  classList: {
    toggle: function (c, on) { bodyClasses[c] = !!on; },
    contains: function (c) { return !!bodyClasses[c]; }
  }
};
var select = { value: "" };
var docEl = { attrs: {}, style: {}, setAttribute: function (k, v) { this.attrs[k] = v; } };
var document = {
  documentElement: docEl,
  body: body,
  getElementById: function (id) { return id === "set-theme" ? select : null; }
};
var fetchCalls = [];
function fetch(url, opts) {
  fetchCalls.push({ url: url, opts: opts });
  var p = new P({ ok: true, json: function () { return new P({ ok: true }); } });
  return p;
}
function t(k, vars) { return vars && vars.err ? k + ":" + vars.err : k; }
function apiUrl(p) { return p; }
function softFail() {}
function showToast() {}
function openCliTerminal() {}
"#,
    );
    script.push_str(THENABLE);
    script.push_str(&theme_region());
    script.push_str(
        r##"
function snap() {
  return [docEl.attrs["data-theme"], !!bodyClasses["theme-dark"], docEl.style.colorScheme, select.value].join(",");
}
var norm = [normalizeTheme("dark"), normalizeTheme("light"), normalizeTheme("auto"), normalizeTheme("system"), normalizeTheme("cli"), normalizeTheme("junk")].join(",");
mq.matches = false; applyThemeValue("light"); var a = snap();
applyThemeValue("dark"); var b = snap();
mq.matches = false; applyThemeValue("auto"); var c = snap();
mq.matches = true; applyThemeValue("auto"); var d = snap();
// OS flips back while the preference is auto: the live listener re-resolves.
mq.matches = false; mqListeners[0](); var e = snap();
// Preference light ignores the OS dark.
applyThemeValue("light"); mq.matches = true; mqListeners[0](); var f = snap();
persistThemePreference("dark"); var g = snap();
persistThemePreference("system"); var h = snap();
print("NORM=" + norm);
print("A=" + a); print("B=" + b); print("C=" + c); print("D=" + d); print("E=" + e); print("F=" + f);
print("G=" + g); print("H=" + h);
print("FETCH=" + fetchCalls.map(function (c) { return c.url + "#" + c.opts.method + "#" + c.opts.body; }).join(" ; "));
print("STORAGE=" + storage["close.theme"]);
"##,
    );
    let out = common::eval(&script);
    let line = |prefix: &str| -> String {
        out.lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {out}"))
            .to_string()
    };
    assert_eq!(line("NORM="), "NORM=dark,light,auto,auto,light,light");
    assert_eq!(line("A="), "A=light,false,light,light");
    assert_eq!(line("B="), "B=dark,true,dark,dark");
    assert_eq!(line("C="), "C=light,false,light,auto");
    assert_eq!(line("D="), "D=dark,true,dark,auto");
    assert_eq!(line("E="), "E=light,false,light,auto");
    assert_eq!(line("F="), "F=light,false,light,light");
    assert_eq!(line("G="), "G=dark,true,dark,dark");
    assert_eq!(line("H="), "H=dark,true,dark,auto");
    assert_eq!(
        line("FETCH="),
        r#"FETCH=/api/settings#POST#{"theme":"dark"} ; /api/settings#POST#{"theme":"auto"}"#
    );
    assert_eq!(line("STORAGE="), "STORAGE=auto");
}

#[test]
fn f3_settings_control_and_css_cover_the_dark_theme() {
    let html = web("index.html");
    let row = html
        .split("id=\"ui-theme-row\"")
        .nth(1)
        .expect("theme row missing in index.html");
    let row = &row[..row.find("set-max-tokens").unwrap_or(row.len())];
    for needle in [
        "id=\"set-theme\"",
        "value=\"light\"",
        "value=\"dark\"",
        "value=\"auto\"",
        "data-i18n=\"set.theme\"",
        "data-i18n=\"set.theme.desc\"",
        "data-i18n=\"theme.light\"",
        "data-i18n=\"theme.dark\"",
        "data-i18n=\"theme.system\"",
    ] {
        assert!(row.contains(needle), "theme control is missing {needle}: {row}");
    }
    let core = web("i18n-core.js");
    let en_at = core.find("\n  en: {").expect("en dict");
    let zh_at = core.find("\n  zh: {").expect("zh dict");
    let (en, zh) = (&core[en_at..zh_at], &core[zh_at..]);
    for key in ["set.theme", "set.theme.desc", "theme.light", "theme.dark", "theme.system"] {
        let needle = format!("\"{key}\":");
        assert!(en.contains(&needle), "en dictionary lacks {key}");
        assert!(zh.contains(&needle), "zh dictionary lacks {key}");
    }
    assert!(en.contains("\"theme.dark\": \"Dark\"") && zh.contains("\"theme.dark\": \"深色\""));
    assert!(en.contains("\"theme.system\": \"System\"") && zh.contains("\"theme.system\": \"跟随系统\""));
    // Real CSS coverage, not just the attribute: tokens and every surface the
    // QA report named are painted by the dark block.
    let css = web("style.css");
    let at = css.find("v4.0.0 QA (F3) — dark theme").expect("dark block");
    let dark = &css[at..];
    for needle in [
        "--paper: #131316;",
        "--ink: #f5f5f7;",
        "--accent: #8b85ff;",
        "--accent-tint:",
        "color-scheme: dark",
        "html[data-theme=\"dark\"] #topbar",
        "html[data-theme=\"dark\"] #session-drawer",
        "html[data-theme=\"dark\"] #settings-drawer .settings-card",
        "html[data-theme=\"dark\"] .palette-panel",
        "html[data-theme=\"dark\"] .drawer",
        "html[data-theme=\"dark\"] .tool-card",
        "html[data-theme=\"dark\"] #task-input",
        "html[data-theme=\"dark\"] ::-webkit-scrollbar-thumb",
        "html[data-theme=\"dark\"] #automation-panel",
        "html[data-theme=\"dark\"] .bubble.user",
        "html[data-theme=\"dark\"] .bubble.assistant",
    ] {
        assert!(dark.contains(needle), "dark theme block lacks {needle}");
    }
    let shell = web("app-shell.js");
    assert!(shell.contains("persistThemePreference"), "theme select must persist");
    assert!(
        shell.contains("sel.addEventListener(\"change\", function () { persistThemePreference(sel.value); })"),
        "the theme select change handler is missing"
    );
    assert!(
        shell.contains("themeSelectEl.value = CURRENT_THEME"),
        "opening settings must show the saved theme"
    );
}

// ---------------------------------------------------------------------------
// F4 — SSE / polling warning noise
// ---------------------------------------------------------------------------

#[test]
fn f4_unload_or_hidden_predicts_torn_down_requests() {
    let core = web("app-core.js");
    let helper = js_function(&core, "isPageUnloadingOrHidden");
    let mut script = String::new();
    script.push_str(
        r#"
var __closeUnloading = false;
var document = { visibilityState: "visible" };
"#,
    );
    script.push_str(&helper);
    script.push_str(
        r#"
var a = isPageUnloadingOrHidden();
document.visibilityState = "hidden";
var b = isPageUnloadingOrHidden();
__closeUnloading = true;
document.visibilityState = "visible";
var c = isPageUnloadingOrHidden();
__closeUnloading = false;
var d = isPageUnloadingOrHidden();
print([a, b, c, d].join("|"));
"#,
    );
    assert_eq!(common::eval(&script).trim(), "false|true|true|false");

    // The fetch wrapper checks both: an expected poll (quiet) and an
    // unload/hidden teardown are not reported as client failures; real visible
    // failures still go through reportClientFailure.
    for needle in [
        "const quiet = !!opts.quiet;",
        "if (quiet) delete opts.quiet;",
        "if (!quiet && !isPageUnloadingOrHidden()) {",
        "reportClientFailure(\"fetch\", String(url).slice(0, 300)",
    ] {
        assert!(core.contains(needle), "fetch wrapper lost {needle:?}");
    }
}

#[test]
fn f4_sse_onerror_is_quiet_on_unload_and_debug_otherwise() {
    let shell = web("app-shell.js");
    let connect = js_function(&shell, "connectEvents");
    let mut script = String::new();
    script.push_str(
        r#"
var __closeUnloading = false;
var console = {
  warns: [], debugs: [],
  warn: function (m) { this.warns.push(String(m)); },
  debug: function (m) { this.debugs.push(String(m)); }
};
var window = { console: console };
var sseRetryMs = 1000, sseRetryCount = 0, sseToastShown = false, sseSource = null, sseReconnectTimer = null;
var serverOffline = false, toasts = [], timers = [], closed = 0, currentEs = null;
function noteLinkTrouble() {}
function noteLinkOk() {}
function updateSendBtn() {}
function showToast(m) { toasts.push(m); }
function t(k) { return k; }
function apiUrl(p) { return p; }
function apiEventSource(p) {
  var es = { onopen: null, onerror: null, onmessage: null, close: function () { closed += 1; } };
  currentEs = es;
  return es;
}
function setTimeout(fn, ms) { timers.push(ms); return timers.length; }
function clearTimeout() {}
var toastEl = { classList: { contains: function () { return false; }, add: function () {} } };
var appServer = { state: "idle" };
var APP_SERVER_OWNED_LEGACY = [];
function handleAgentEvent() {}
function setStatus() {} function updateContext() {} function syncSessionPanels() {}
function loadSessions() {} function loadHistory() {} function softFail() {}
function fetch() { return { then: function () { return { catch: function () {} }; } }; }
var currentSessionId = null;
"#,
    );
    script.push_str(&connect);
    script.push_str(
        r#"
function fire() {
  connectEvents();
  currentEs.onerror();
  return JSON.stringify({ warns: console.warns.length, debugs: console.debugs.length, toasts: toasts.length, timers: timers.length, closed: closed });
}
__closeUnloading = true;
var unload = fire();
__closeUnloading = false;
console.debugs = []; console.warns = []; toasts = []; timers = []; closed = 0;
sseRetryMs = 1000; sseRetryCount = 0; sseToastShown = false; sseReconnectTimer = null; serverOffline = false; sseSource = null;
var normal = fire();
print("UNLOAD=" + unload);
print("NORMAL=" + normal);
print("STATE=" + serverOffline + "|" + sseRetryMs + "|" + sseRetryCount + "|" + console.debugs.join("~") + "|" + console.warns.length);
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
        line("UNLOAD="),
        r#"UNLOAD={"warns":0,"debugs":0,"toasts":0,"timers":0,"closed":1}"#,
        "an unload must close quietly with no warning, toast or reconnect"
    );
    assert_eq!(
        line("NORMAL="),
        r#"NORMAL={"warns":0,"debugs":1,"toasts":1,"timers":1,"closed":1}"#,
        "a real disconnect stays visible (toast/timer) but logs at debug, not warn"
    );
    assert_eq!(
        line("STATE="),
        "STATE=true|2000|1|SSE disconnected, retrying in 1000ms...|0"
    );
    assert!(!shell.contains("console.warn(\"SSE disconnected"));
    assert!(shell.contains("console.debug(\"SSE disconnected"));
    assert!(shell.contains("window.addEventListener(\"pagehide\", function () {"), "pagehide teardown missing");
    assert!(shell.contains("__closeUnloading = true;"), "pagehide must mark unloading");
}

#[test]
fn f4_workspace_long_poll_is_marked_quiet() {
    let ws = web("workspace.js");
    let poll = js_function(&ws, "pollChannel");
    let mut script = String::new();
    script.push_str(
        r#"
var STREAM = { busy: false, alive: true, cursor: 0, backoff_ms: 0 };
var PANEL_ID = "p-test";
function apiUrl_(p) { return p; }
var captured = null;
function jsonFetch(url, opts) {
  captured = { url: url, opts: opts };
  return { then: function () { return this; }, catch: function () { return this; } };
}
"#,
    );
    script.push_str(&poll);
    script.push_str("pollChannel();\nprint(captured.url + \"|\" + (captured.opts && captured.opts.quiet === true));");
    let out = common::eval(&script);
    assert_eq!(
        out.trim(),
        "/api/workspace/stream?since=0&claim=p-test&wait_ms=1200|true",
        "the workspace long-poll must pass quiet: true"
    );
    assert!(
        ws.contains("jsonFetch(url, { quiet: true })"),
        "pollChannel must keep quiet: true"
    );
}

// ---------------------------------------------------------------------------
// F5 — GUI export entry (palette + row menu + behaviour)
// ---------------------------------------------------------------------------

#[test]
fn f5_palette_and_row_menu_offer_export_in_en_and_zh() {
    let shell = web("app-shell.js");
    for needle in [
        "add(\"export-json\", \"palette.group.session\", t(\"palette.action.exportJson\"), t(\"palette.desc.exportJson\")",
        "add(\"export-md\", \"palette.group.session\", t(\"palette.action.exportMd\"), t(\"palette.desc.exportMd\")",
        "exportSession(currentSessionId, \"json\")",
        "exportSession(currentSessionId, \"md\")",
        "\"/api/sessions/\" + encodeURIComponent(sid) + \"/export?format=\" + fmt",
    ] {
        assert!(shell.contains(needle), "app-shell palette export wiring lost {needle:?}");
    }
    let tools = web("app-tools.js");
    for needle in [
        "add(t(\"session.export.json\"), \"rm-export-json\", function () { exportSession(session.id, \"json\"); }, t(\"session.export.title\"));",
        "add(t(\"session.export.md\"), \"rm-export-md\", function () { exportSession(session.id, \"md\"); }, t(\"session.export.title\"));",
    ] {
        assert!(tools.contains(needle), "row menu export wiring lost {needle:?}");
    }
    let core = web("i18n-core.js");
    let en_at = core.find("\n  en: {").expect("en dict");
    let zh_at = core.find("\n  zh: {").expect("zh dict");
    let (en, zh) = (&core[en_at..zh_at], &core[zh_at..]);
    for key in [
        "palette.action.exportJson", "palette.desc.exportJson", "palette.action.exportMd", "palette.desc.exportMd",
        "palette.kw.export", "session.export.json", "session.export.md", "session.export.title",
        "export.done", "export.failed", "export.noSession",
    ] {
        let needle = format!("\"{key}\":");
        assert!(en.contains(&needle), "en dictionary lacks {key}");
        assert!(zh.contains(&needle), "zh dictionary lacks {key}");
    }
    assert!(en.contains("\"palette.action.exportJson\": \"Export conversation (JSON)\""));
    assert!(zh.contains("\"palette.action.exportJson\": \"导出会话（JSON）\""));
    assert!(en.contains("\"session.export.md\": \"Export Markdown\""));
    assert!(zh.contains("\"session.export.md\": \"导出 Markdown\""));
}

#[test]
fn f5_export_session_builds_the_right_url_filename_and_toasts() {
    let shell = web("app-shell.js");
    let export_fn = js_function(&shell, "exportSession");
    let mut script = String::new();
    script.push_str(THENABLE);
    script.push_str(
        r#"
var fetchUrl = "";
function fetch(u, o) {
  fetchUrl = u;
  return new P({ ok: true, text: function () { return "hello export"; } });
}
function apiUrl(p) { return p; }
var toasts = [];
function showToast(m, ms, err) { toasts.push(String(m)); }
var dl = null;
function downloadTextFile(name, text, mime) { dl = { name: name, text: text, mime: mime }; return true; }
function t(k, vars) { return vars && vars.err ? k + ":" + vars.err : k; }
var currentSessionId = "s 1/x";
"#,
    );
    script.push_str(&export_fn);
    script.push_str(
        r#"
exportSession("s 1/x", "json");
print("JSON=" + fetchUrl + "|" + dl.name + "|" + dl.text + "|" + dl.mime + "|" + toasts.join(","));
exportSession("s-ok", "md");
print("MD=" + fetchUrl + "|" + dl.name + "|" + dl.mime);
var before = fetchUrl;
currentSessionId = "";
toasts = [];
exportSession("", "md");
print("EMPTY=" + (fetchUrl === before) + "|" + toasts.join(","));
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
        line("JSON="),
        "JSON=/api/sessions/s%201%2Fx/export?format=json|close-session-s_1_x.json|hello export|application/json|export.done"
    );
    assert_eq!(
        line("MD="),
        "MD=/api/sessions/s-ok/export?format=md|close-session-s-ok.md|text/markdown"
    );
    assert_eq!(line("EMPTY="), "EMPTY=true|export.noSession");
}

// ---------------------------------------------------------------------------
// F6 follow-up — Memory and Safety panes render without exceptions
// ---------------------------------------------------------------------------

#[test]
fn memory_panel_renders_with_the_real_dom_and_refreshes_on_language_change() {
    let mut script = dom_bootstrap();
    script.push_str(
        r#"
var host = doc.createElement("div");
host.setAttribute("id", "memory-root");
doc.body.appendChild(host);
var prefix = "T(";
var window = { t: function (k) { return prefix + k + ")"; }, apiUrl: function (p) { return p; } };
function t(k) { return prefix + k + ")"; }
function fetch(u) {
  return new P({ ok: true, json: function () { return new P({ ok: true, count: 0, entries: [], scopes: [] }); } });
}
"#,
    );
    script.push_str(THENABLE);
    script.push_str(&web("memory-panel.js"));
    script.push_str(
        r#"
var list = document.getElementById("memory-list");
var before = host.textContent;
prefix = "EN(";
window.CloseMemoryPanel.relang();
var after = host.textContent;
print("HAS_LIST=" + (list !== null));
print("BEFORE=" + before);
print("AFTER=" + after);
print("API=" + (typeof window.CloseMemoryPanel.refresh === "function") + "|" + (typeof window.CloseMemoryPanel.relang === "function"));
"#,
    );
    let out = common::eval(&script);
    let line = |prefix: &str| -> String {
        out.lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {out}"))
            .to_string()
    };
    assert_eq!(line("HAS_LIST="), "HAS_LIST=true");
    let before = line("BEFORE=");
    assert!(before.contains("T(memory.title)"), "memory hero title missing: {before}");
    assert!(before.contains("T(memory.save)"), "memory form missing: {before}");
    assert!(before.contains("T(memory.empty)"), "memory empty state missing: {before}");
    let after = line("AFTER=");
    assert!(after.contains("EN(memory.title)"), "memory relang title missing: {after}");
    assert!(after.contains("EN(memory.empty)"), "memory relang empty state missing: {after}");
    assert!(!after.contains("T(memory."), "zh labels survived relang: {after}");
    assert_eq!(line("API="), "API=true|true");

    // Safety pane: static settings HTML with its controls and i18n bindings;
    // the settings drawer opens it via data-tab / data-pane.
    let html = web("index.html");
    for needle in [
        "data-tab=\"safety\"",
        "data-pane=\"safety\"",
        "data-tab=\"memory\"",
        "data-pane=\"memory\"",
        "id=\"set-sandbox\"",
        "id=\"set-permission-panel\"",
        "id=\"set-permission-preset\"",
        "id=\"memory-root\"",
    ] {
        assert!(html.contains(needle), "settings page lacks {needle}");
    }
}

// ---------------------------------------------------------------------------
// HTTP: export route (F5) + theme persistence (F3)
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

async fn router_with_state(data: &Path) -> (axum::Router, String, std::sync::Arc<ServerState>) {
    let db = close_gui::db::Db::open_at(&data.join("close.db")).unwrap();
    let (event_tx, _) = broadcast::channel(64);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = close_gui::state::generate_api_token();
    let state = std::sync::Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    (close_gui::server::router(state.clone()), token, state)
}

async fn get_raw(
    app: &axum::Router,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::builder().uri(uri);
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
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn f5_export_route_matches_cli_payload_and_refuses_unsafe_requests() {
    let iso = isolate("export").await;
    let (app, token, state) = router_with_state(&iso.data).await;
    state
        .db
        .create_session("s-qa", "QA export", "2026-01-01T00:00:00Z")
        .unwrap();
    state
        .db
        .add_message("s-qa", "user", "hello export", None, "2026-01-01T00:00:01Z")
        .unwrap();
    let tcs = serde_json::json!([{ "name": "read_file", "status": "ok" }]);
    state
        .db
        .add_message("s-qa", "assistant", "hi back", Some(&tcs), "2026-01-01T00:00:02Z")
        .unwrap();
    // A session whose id carries a quote proves the attachment filename is
    // sanitised (no header injection) while the validated id still resolves.
    state
        .db
        .create_session("q\"id", "Quoted", "2026-01-01T00:00:00Z")
        .unwrap();

    let bundle = close_gui::export::export_session(&state.db, "s-qa").unwrap();
    let expected_json = close_gui::export::render(&bundle, "json").unwrap();
    let expected_md = close_gui::export::render(&bundle, "md").unwrap();

    // JSON (explicit format)
    let (status, headers, body) =
        get_raw(&app, "/api/sessions/s-qa/export?format=json", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(
        headers.get("content-disposition").and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"close-session-s-qa.json\"")
    );
    assert_eq!(headers.get("x-content-type-options").and_then(|v| v.to_str().ok()), Some("nosniff"));
    assert_eq!(headers.get("cache-control").and_then(|v| v.to_str().ok()), Some("no-store"));
    assert_eq!(body, expected_json, "HTTP JSON export must equal the shared/CLI renderer");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["schema"], "close.session-export/1");
    assert_eq!(parsed["session"]["id"], "s-qa");
    assert_eq!(parsed["messages"].as_array().unwrap().len(), 2);
    assert!(parsed["messages"][1]["tool_calls"].is_array());

    // Default format is json
    let (status, _, body_default) = get_raw(&app, "/api/sessions/s-qa/export", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_default, expected_json);

    // Markdown
    let (status, headers, body_md) =
        get_raw(&app, "/api/sessions/s-qa/export?format=md", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("text/markdown; charset=utf-8")
    );
    assert_eq!(
        headers.get("content-disposition").and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"close-session-s-qa.md\"")
    );
    assert_eq!(body_md, expected_md, "HTTP Markdown export must equal the shared/CLI renderer");
    assert!(body_md.starts_with("# Session export — QA export"), "{body_md}");

    // Unsupported format → readable 400
    let (status, _, body) =
        get_raw(&app, "/api/sessions/s-qa/export?format=yaml", Some(&token)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let j: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(j["error"], "unsupported_format");

    // Unknown session → 404
    let (status, _, body) =
        get_raw(&app, "/api/sessions/missing/export?format=json", Some(&token)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let j: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(j["error"], "session_not_found");

    // Unsafe id ("..") → 400 before the exporter runs
    let (status, _, body) =
        get_raw(&app, "/api/sessions/%2E%2E/export?format=json", Some(&token)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let j: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(j["error"], "invalid_session_id");

    // Quoted id resolves AND its filename is sanitized
    let (status, headers, _) =
        get_raw(&app, "/api/sessions/q%22id/export?format=json", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let cd = headers.get("content-disposition").and_then(|v| v.to_str().ok()).unwrap();
    assert_eq!(cd, "attachment; filename=\"close-session-q_id.json\"");
    assert_eq!(cd.matches('"').count(), 2, "filename header must not be injectable: {cd}");

    // No token → rejected
    let (status, _, _) = get_raw(&app, "/api/sessions/s-qa/export?format=json", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn f3_settings_api_persists_theme_and_echoes_it() {
    let iso = isolate("theme").await;
    let (app, token, _state) = router_with_state(&iso.data).await;
    async fn post_theme(app: &axum::Router, token: &str, body: &str) -> (StatusCode, serde_json::Value) {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/settings")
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
    async fn get_theme(app: &axum::Router, token: &str) -> String {
        let (status, _, body) = get_raw(app, "/api/settings", Some(token)).await;
        assert_eq!(status, StatusCode::OK);
        let j: serde_json::Value = serde_json::from_str(&body).unwrap();
        j["theme"].as_str().unwrap_or("").to_string()
    }

    assert_eq!(get_theme(&app, &token).await, "light", "default theme is light");
    let (status, j) = post_theme(&app, &token, r#"{"theme":"dark"}"#).await;
    assert_eq!(status, StatusCode::OK, "{j}");
    assert_eq!(get_theme(&app, &token).await, "dark");
    let (status, _) = post_theme(&app, &token, r#"{"theme":"auto"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get_theme(&app, &token).await, "auto", "auto (system) must persist");
    let (status, _) = post_theme(&app, &token, r#"{"theme":"light"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get_theme(&app, &token).await, "light");
    // Invalid value is ignored, never stored.
    let (status, _) = post_theme(&app, &token, r#"{"theme":"neon"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get_theme(&app, &token).await, "light");
}

// ---------------------------------------------------------------------------
// F6 (v4.0.1) — showError auto-dismisses, can be closed, never sits on approvals
// ---------------------------------------------------------------------------

#[test]
fn f6_error_toast_auto_dismisses_and_can_be_closed() {
    let core = web("app-core.js");
    assert!(core.contains("const ERROR_TOAST_MS = 6000;"), "showError must carry a finite deadline");
    assert!(core.contains("toastCloseEl.addEventListener"), "the close control must be wired");
    let mut script = String::new();
    script.push_str(
        r#"
var classes = { hidden: true };
var toastMsgEl = { textContent: "" };
var toastEl = {
  textContent: "",
  classList: {
    add: function (n) { classes[n] = true; },
    remove: function (n) { classes[n] = false; },
    toggle: function (n, on) { if (on === undefined) on = !classes[n]; classes[n] = !!on; },
    contains: function (n) { return !!classes[n]; }
  }
};
var toastTimer = null;
var timers = [];
var nextTimer = 1;
function setTimeout(fn, ms) { var id = nextTimer++; timers.push({ id: id, fn: fn, ms: ms, live: true }); return id; }
function clearTimeout(id) { timers.forEach(function (t) { if (t && t.id === id) t.live = false; }); }
var ERROR_TOAST_MS = 6000;
"#,
    );
    script.push_str(&js_function(&core, "hideToast"));
    script.push('\n');
    script.push_str(&js_function(&core, "showToast"));
    script.push('\n');
    script.push_str(&js_function(&core, "showError"));
    script.push_str(
        r#"
showError("boom");
var shownHidden = classes.hidden;
var shownErr = classes.err;
var shownMsg = toastMsgEl.textContent;
var liveAfterShow = timers.filter(function (t) { return t.live; });
var deadline = liveAfterShow.length ? liveAfterShow[liveAfterShow.length - 1].ms : -1;
liveAfterShow[liveAfterShow.length - 1].fn();
var afterFireHidden = classes.hidden;
showError("again");
var reopenHidden = classes.hidden;
hideToast();
var afterCloseHidden = classes.hidden;
var liveAfterClose = timers.filter(function (t) { return t.live; }).length;
classes.err = true;
showToast("saved", 3000);
var neutralErr = classes.err;
var liveNeutral = timers.filter(function (t) { return t.live; });
var neutralMs = liveNeutral.length ? liveNeutral[liveNeutral.length - 1].ms : -1;
print(JSON.stringify({
  shownHidden: shownHidden, shownErr: shownErr, shownMsg: shownMsg, deadline: deadline,
  afterFireHidden: afterFireHidden, reopenHidden: reopenHidden, afterCloseHidden: afterCloseHidden,
  liveAfterClose: liveAfterClose, neutralErr: neutralErr, neutralMs: neutralMs
}));
"#,
    );
    let out = common::eval(&script);
    let v: serde_json::Value = serde_json::from_str(&out).expect("json output");
    assert_eq!(v["shownHidden"], false, "the error toast is visible");
    assert_eq!(v["shownErr"], true, "error style applies");
    assert_eq!(v["shownMsg"], "boom");
    assert_eq!(v["deadline"], 6000, "error toast auto-dismiss deadline");
    assert_eq!(v["afterFireHidden"], true, "the deadline hides the toast");
    assert_eq!(v["reopenHidden"], false, "a later error shows again");
    assert_eq!(v["afterCloseHidden"], true, "hideToast dismisses immediately");
    assert_eq!(v["liveAfterClose"], 0, "dismissing cancels the timer");
    assert_eq!(v["neutralErr"], false, "a neutral success toast stays neutral");
    assert_eq!(v["neutralMs"], 3000, "caller-provided duration is honoured");

    // CSS/HTML/approval contract: the visible close button exists and the
    // stylesheet lifts the toast clear while an approval card is open.
    let html = web("index.html");
    assert!(html.contains("id=\"toast-close\""), "toast close button in markup");
    assert!(html.contains("id=\"toast-msg\""), "toast message span in markup");
    let css = web("style.css");
    assert!(css.contains("body.has-approval #toast"), "approval-safe toast position");
    let chat = web("app-chat.js");
    assert!(chat.contains("document.body.classList.add(\"has-approval\")"));
    assert!(chat.contains("document.body.classList.remove(\"has-approval\")"));
}

// ---------------------------------------------------------------------------
// F7 (v4.0.1) — a provider-failed turn reads failed, never cancelled
// ---------------------------------------------------------------------------

#[test]
fn f7_failed_turn_status_is_consistent_between_protocol_pill_and_api_state() {
    let core = web("app-core.js");
    let shell = web("app-shell.js");
    let mut script = String::new();
    script.push_str(
        r#"
var language = "zh";
function t(key) {
  var d = {
    "status.failed": language === "zh" ? "失败" : "failed",
    "status.cancelled": language === "zh" ? "已取消" : "cancelled",
    "status.running": language === "zh" ? "运行中" : "running",
    "status.idle": language === "zh" ? "空闲" : "idle"
  };
  return d[key] || key;
}
var statusTextEl = {
  attrs: {}, textContent: "", hidden: false,
  classList: { toggle: function (n, on) { if (n === "hidden") statusTextEl.hidden = !!on; } },
  setAttribute: function (k, v) { this.attrs[k] = v; }
};
var busy = false, stopping = false, askCard = null, confirmModal = null;
function updateSendBtn() {}
"#,
    );
    script.push_str(&js_function(&core, "statusLabel"));
    script.push('\n');
    script.push_str(&js_function(&core, "canonicalStatus"));
    script.push('\n');
    script.push_str(&js_function(&core, "setStatus"));
    script.push('\n');
    script.push_str(&js_function(&shell, "appServerTurnStatus"));
    script.push_str(
        r#"
setStatus("failed");
var zhFailed = statusTextEl.textContent + "|" + statusTextEl.attrs["data-status"] + "|" + statusTextEl.hidden;
language = "en";
setStatus("failed");
var enFailed = statusTextEl.textContent + "|" + statusTextEl.attrs["data-status"] + "|" + statusTextEl.hidden;
language = "zh";
setStatus("error");
var legacyError = statusTextEl.textContent + "|" + statusTextEl.attrs["data-status"];
setStatus("cancelled");
var cancelled = statusTextEl.textContent + "|" + statusTextEl.attrs["data-status"] + "|" + statusTextEl.hidden;
setStatus("running");
var running = statusTextEl.textContent + "|" + statusTextEl.attrs["data-status"] + "|" + statusTextEl.hidden;
setStatus("completed");
var completedHidden = statusTextEl.hidden;
var mapped = [appServerTurnStatus("completed"), appServerTurnStatus("cancelled"), appServerTurnStatus("error"), appServerTurnStatus("failed")].join(",");
print(JSON.stringify({
  zhFailed: zhFailed, enFailed: enFailed, legacyError: legacyError, cancelled: cancelled,
  running: running, completedHidden: completedHidden, mapped: mapped
}));
"#,
    );
    let out = common::eval(&script);
    let v: serde_json::Value = serde_json::from_str(&out).expect("json output");
    assert_eq!(v["zhFailed"], "失败|failed|false", "Chinese pill shows 失败 with canonical failed status");
    assert_eq!(v["enFailed"], "failed|failed|false", "English pill shows failed");
    assert_eq!(v["legacyError"], "失败|failed", "legacy error input lands on failed");
    assert_eq!(v["cancelled"], "已取消|cancelled|false");
    assert_eq!(v["running"], "运行中|running|false");
    assert_eq!(v["completedHidden"], true);
    assert_eq!(v["mapped"], "completed,cancelled,failed,failed", "wire error/failed reasons map to failed, not cancelled");
    assert!(shell.contains("status: appServerTurnStatus(msg.reason)"), "turn_finished uses the mapper");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn f7_provider_failure_sets_state_failed_and_never_emits_cancelled() {
    struct FailingProvider;
    impl close_core::provider::ModelProvider for FailingProvider {
        fn id(&self) -> &str { "failing-provider" }
        fn model(&self) -> &str { "failing-model" }
        fn chat(&self, _req: close_core::provider::ChatRequest) -> anyhow::Result<close_core::provider::ChatResponse> {
            Err(anyhow::anyhow!("HTTP 401 Unauthorized: invalid api key"))
        }
    }
    let iso = isolate("provider-fail").await;
    let db = close_gui::db::Db::open_at(&iso.data.join("close.db")).unwrap();
    let (event_tx, _) = broadcast::channel::<close_gui::events::AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = close_gui::state::generate_api_token();
    let state = std::sync::Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let reg = close_core::provider::ProviderRegistry::new();
    reg.register(FailingProvider);
    let tools = std::sync::Arc::new(parking_lot::RwLock::new(close_core::tool::ToolRegistry::new()));
    close_gui::runtime::spawn_runtime_with_providers(
        state.clone(),
        command_rx,
        (std::sync::Arc::new(reg), "failing-provider".to_string()),
        tools,
    );
    let app = close_gui::server::router(state.clone());
    let mut events = state.event_tx.subscribe();
    state.db.create_session("s-fail", "Failure", "2026-01-01T00:00:00Z").unwrap();
    let resp = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/chat")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"session_id":"s-fail","input":"hi","mode":"do"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let mut statuses: Vec<String> = Vec::new();
    loop {
        while let Ok(ev) = events.try_recv() {
            if let close_gui::events::AgentEvent::StatusChanged { status, .. } = ev {
                statuses.push(status);
            }
        }
        if statuses.iter().any(|s| s == "failed" || s == "cancelled" || s == "completed") {
            break;
        }
        match tokio::time::timeout(std::time::Duration::from_millis(100), events.recv()).await {
            Ok(Ok(close_gui::events::AgentEvent::StatusChanged { status, .. })) => statuses.push(status),
            _ => {}
        }
        assert!(std::time::Instant::now() < deadline, "turn never settled: {statuses:?}");
    }
    // Give the worker a beat to finish any trailing bookkeeping before reading
    // the snapshot the UI polls.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    while let Ok(ev) = events.try_recv() {
        if let close_gui::events::AgentEvent::StatusChanged { status, .. } = ev {
            statuses.push(status);
        }
    }
    let (status, _, body) = get_raw(&app, "/api/state", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let j: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(j["status"], "failed", "GET /api/state reports failed: {body}");
    assert!(
        statuses.iter().any(|s| s == "failed"),
        "status_changed must publish failed: {statuses:?}"
    );
    assert!(
        !statuses.iter().any(|s| s == "cancelled"),
        "a provider failure must never be broadcast as cancelled: {statuses:?}"
    );
}

// ---------------------------------------------------------------------------
// F8 (v4.0.1) — crossing below the sidebar breakpoint closes the drawer
// ---------------------------------------------------------------------------

#[test]
fn f8_sidebar_resize_hides_drawer_on_narrow_windows() {
    let shell = web("app-shell.js");
    let mut script = String::new();
    script.push_str(
        r#"
var wide = true;
var bodyClasses = {};
var body = { classList: {
  toggle: function (n, on) { bodyClasses[n] = !!on; },
  remove: function (n) { bodyClasses[n] = false; },
  add: function (n) { bodyClasses[n] = true; }
} };
var drawerClasses = { hidden: false, exiting: false };
var sessionDrawer = { classList: {
  add: function (n) { drawerClasses[n] = true; },
  remove: function (n) { drawerClasses[n] = false; },
  contains: function (n) { return !!drawerClasses[n]; }
} };
var document = { body: body };
var window = { matchMedia: function () { return { matches: wide }; } };
"#,
    );
    script.push_str(&js_function(&shell, "sidebarIsWide"));
    script.push('\n');
    script.push_str(&js_function(&shell, "syncSidebar"));
    script.push_str(
        r#"
syncSidebar();
var desktop = bodyClasses["has-sidebar"] === true && drawerClasses.hidden === false;
wide = false;
syncSidebar();
var narrow = bodyClasses["has-sidebar"] === false && drawerClasses.hidden === true;
print(JSON.stringify({ desktop: desktop, narrow: narrow }));
"#,
    );
    let out = common::eval(&script);
    let v: serde_json::Value = serde_json::from_str(&out).expect("json output");
    assert_eq!(v["desktop"], true, "wide window keeps the sidebar column");
    assert_eq!(v["narrow"], true, "narrow window closes the overlay drawer");
}
