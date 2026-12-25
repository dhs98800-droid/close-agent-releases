//! v3.2: web-standalone.js executes in the platform-neutral boa engine.
//! v4.0.1: the metadata lives in the sidebar footer's .app-meta slot (flow,
//! tokens, version-only on desktop) — never a fixed dark pill over the page.

mod common;

const HARNESS_DOC: &str = r#"
var printed = [];
var labelObj = { textContent: '' };
var dotObj = {};
var classes = {};
var badge = {
  id: 'close-web-badge',
  className: 'app-meta',
  title: '',
  classList: {
    toggle: function (name, on) { classes[name] = !!on; },
    add: function (name) { classes[name] = true; },
    remove: function (name) { classes[name] = false; }
  },
  setAttribute: function (k, v) { this[k] = v; },
  innerHTML: '',
  querySelector: function (sel) { return sel === '.label' ? labelObj : dotObj; }
};
var created = 0;
var fakeDoc = {
  readyState: 'complete',
  documentElement: { setAttribute: function (k, v) { this[k] = v; } },
  head: { appendChild: function () {} },
  body: { appendChild: function () { created += 1; } },
  createElement: function (tag) { return { id: '', className: '', innerHTML: '', querySelector: function () { return null; } }; },
  getElementById: function (id) {
    if (id === 'close-web-badge') return badge;
    return null;
  },
  addEventListener: function () {}
};
var listeners = {};
var window = {
  __TAURI__: undefined,
  __TAURI_INTERNALS__: undefined,
  __CLOSE_DESKTOP__: undefined,
  location: { origin: 'http://127.0.0.1:9999', hash: '#token=abc123', protocol: 'http:' },
  addEventListener: function (ev, fn) { listeners[ev] = fn; }
};
var navigator = { online: true };
var document = fakeDoc;
var setInterval = function () { return 1; };
var fetch = function (url, opts) {
  return Promise.resolve({ ok: true, json: function () {
    return Promise.resolve(url === '/healthz'
      ? { status: 'ok', service: 'close-gui', version: '3.2.0' }
      : { version: '3.2.0', tls: false, standalone: true });
  } });
};
"#;

#[test]
fn web_standalone_renders_version_in_the_sidebar_meta_slot_not_a_fixed_badge() {
    let src = include_str!("../web/web-standalone.js");
    assert!(!src.contains("position:fixed"), "web-standalone must not inject a fixed overlay");
    assert!(!src.contains("position: fixed"), "web-standalone must not inject a fixed overlay");
    assert!(src.contains("app-meta"), "metadata uses the shared .app-meta class");
    let encoded = serde_json::to_string(src).unwrap();
    let script = format!(
        r#"{HARNESS_DOC}
var __SRC = {encoded};
eval(__SRC);
window.CloseWeb.state.info = {{ version: '3.2.0', tls: false, standalone: true }};
window.CloseWeb.state.health = {{ status: 'ok' }};
window.CloseWeb.render();
print(JSON.stringify({{
  mode: window.CloseWeb.mode,
  endpoint: window.CloseWeb.endpoint,
  token: window.CloseWeb.token(),
  hasRefreshHealth: typeof window.CloseWeb.refreshHealth === 'function',
  hasRefreshInfo: typeof window.CloseWeb.refreshInfo === 'function',
  docMode: fakeDoc.documentElement['data-close-mode'],
  stateMode: window.CloseWeb.state.mode,
  labelExists: !!labelObj,
  label: labelObj.textContent,
  title: badge.title,
  created: created,
  offline: !!classes.offline
}}));
"#
    );
    let out = common::eval(&script);
    let v: serde_json::Value = serde_json::from_str(&out).expect("json output");
    assert_eq!(v["mode"], "web");
    assert_eq!(v["endpoint"], "http://127.0.0.1:9999");
    assert_eq!(v["token"], "abc123");
    assert_eq!(v["hasRefreshHealth"], true);
    assert_eq!(v["hasRefreshInfo"], true);
    assert_eq!(v["docMode"], "web");
    assert_eq!(v["stateMode"], "web");
    assert_eq!(v["labelExists"], true);
    assert_eq!(v["created"], 0, "the existing sidebar slot is reused, not duplicated");
    assert_eq!(v["label"], "Web · v3.2.0");
    assert_eq!(v["title"], "Close Web · v3.2.0 · ok");
    assert_eq!(v["offline"], false);
}

#[test]
fn desktop_meta_shows_only_the_version_and_marks_offline_quietly() {
    let src = include_str!("../web/web-standalone.js");
    let encoded = serde_json::to_string(src).unwrap();
    let script = format!(
        r#"{HARNESS_DOC}
window.__CLOSE_DESKTOP__ = true;
var __SRC = {encoded};
eval(__SRC);
window.CloseWeb.state.info = {{ version: '4.0.0', tls: false, standalone: false }};
window.CloseWeb.state.health = {{ status: 'ok' }};
window.CloseWeb.render();
var desktopLabel = labelObj.textContent;
var desktopTitle = badge.title;
window.CloseWeb.state.online = false;
window.CloseWeb.render();
print(JSON.stringify({{
  mode: window.CloseWeb.mode,
  desktopLabel: desktopLabel,
  desktopTitle: desktopTitle,
  offlineLabel: labelObj.textContent,
  offlineClass: !!classes.offline
}}));
"#
    );
    let out = common::eval(&script);
    let v: serde_json::Value = serde_json::from_str(&out).expect("json output");
    assert_eq!(v["mode"], "desktop");
    assert_eq!(v["desktopLabel"], "v4.0.0", "desktop shows a bare version, never a 'Desktop' badge");
    assert_eq!(v["desktopTitle"], "Close Agent · v4.0.0 · ok");
    assert_eq!(v["offlineLabel"], "v4.0.0 · offline");
    assert_eq!(v["offlineClass"], true);
}
