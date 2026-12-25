//! R23-B: the workbench panel is never OPEN by itself.
//!
//! The reported behaviour: the panel was expanded on launch because the open
//! flag was part of the persisted blob and init() honoured it. What a user wants
//! back is the panel's CONTENT — which tabs exist, which one is active, how wide
//! it is, and each tab's own view — not whether it happened to be open when the
//! app quit. It opens from exactly two places: the toolbar button, and a
//! workbench tool call.
//!
//! These tests EXECUTE the shipped saveState / loadState and pin the boot call
//! graph, so re-adding the restore branch (or the auto-open in initTabs) cannot
//! pass.

mod common;

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Extract function name(...) { ... } by brace matching (strings and comments
/// respected).
fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} not found in source"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else {
            match c {
                b'"' | b'\'' => quote = Some(c),
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    i += 2;
                    while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i += 1;
                }
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return src[start..=i].to_string();
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    panic!("unterminated function {name}");
}

/// The state blob saveState writes must describe the panel's CONTENT and must
/// not describe whether it was open.
#[test]
fn the_saved_state_carries_the_content_and_not_the_open_flag() {
    let src = web("workspace.js");
    let script = format!(
        r#"
var STORE_KEY = "close.workspace.v1";
var SAVED = null;
var localStorage = {{ setItem: function (k, v) {{ SAVED = v; }}, getItem: function () {{ return null; }} }};
var STREAM = {{ cursor: 7 }};
var S = {{
  open: true, tab: "files", width: 520, zoom: 1, filesDir: "/tmp/w",
  browser: {{ url: "https://example.com/a", kind: "remote", title: "t", history: ["u"], hi: 0 }},
  previewPath: "/tmp/w/x.md", termHistory: ["ls"], subview: "term"
}};
{body}
saveState();
print(SAVED);
"#,
        body = js_function(&src, "saveState")
    );
    let out = common::eval(&script);
    let saved: serde_json::Value = serde_json::from_str(&out).expect("saveState must write JSON");
    assert!(
        saved.get("open").is_none(),
        "the panel's open state must not be persisted: {saved}"
    );
    // The content still has to come back, or this round would have deleted the
    // feature instead of the defect.
    assert_eq!(saved["tab"], "files", "the active tab is persisted: {saved}");
    assert_eq!(saved["width"], 520, "the width is persisted: {saved}");
    assert_eq!(saved["browserUrl"], "https://example.com/a", "a tab's url is persisted: {saved}");
    assert_eq!(saved["previewPath"], "/tmp/w/x.md", "a tab's path is persisted: {saved}");
    assert_eq!(saved["cursor"], 7, "and the stream position is untouched: {saved}");
}

/// A blob written by an older build still carries open: true. It must be
/// ignored — honouring it is exactly the "panel came back open" defect.
#[test]
fn a_legacy_payload_cannot_reopen_the_panel() {
    let src = web("workspace.js");
    let script = format!(
        r#"
var STORE_KEY = "close.workspace.v1";
var STORED = JSON.stringify({{
  open: true, tab: "terminal", width: 600, zoom: 1,
  browserUrl: "https://x.test/", browserKind: "remote"
}});
var localStorage = {{ setItem: function () {{}}, getItem: function () {{ return STORED; }} }};
var HEADS = {{ browser: 1, preview: 1, files: 1, terminal: 1, agents: 1 }};
var STREAM = {{ cursor: 0 }};
var S = {{
  open: false, tab: "browser", width: 520, zoom: 1, filesDir: "", previewPath: "",
  termHistory: [], subview: "term",
  browser: {{ url: "", kind: "", title: "", history: [], hi: -1, loading: false, ready: false }}
}};
{body}
loadState();
print(S.open + ":" + S.width + ":" + S.tab + ":" + S.browser.url);
"#,
        body = js_function(&src, "loadState")
    );
    let out = common::eval(&script);
    assert_eq!(
        out, "false:600:terminal:https://x.test/",
        "a legacy open:true must be ignored while the width, the active tab and its url still restore"
    );
}

/// Boot must not open the panel. Both boot functions are checked as source:
/// neither may call openPanel — init used to restore an open panel and initTabs
/// used to open one as soon as a saved tab existed.
#[test]
fn neither_boot_path_opens_the_panel() {
    let src = web("workspace.js");
    for f in ["init", "initTabs"] {
        let body = js_function(&src, f);
        assert!(
            !body.contains("openPanel("),
            "{f} must not open the panel on its own:\n{body}"
        );
    }
    // And the closed layout really is applied at boot (not merely not-opened).
    let init = js_function(&src, "init");
    assert!(
        init.contains("applyWidth(0)"),
        "the panel must start at width 0: {init}"
    );
    assert!(
        init.contains("classList.add(\"hidden\")"),
        "and hidden, so no frame of it is ever painted: {init}"
    );
}

/// Opening is the user's button, and the model's tool call. Pin both.
#[test]
fn the_panel_opens_from_the_button_and_from_a_workbench_tool_call() {
    let src = web("workspace.js");
    let wire = js_function(&src, "wireEvents");
    assert!(
        wire.contains("btnToggle.addEventListener(\"click\"")
            && wire.contains("openPanel({ focus: true })"),
        "the toolbar button must open the panel (and focus it, as a user act): {wire}"
    );
    let payload = js_function(&src, "openPayload");
    assert!(
        payload.contains("openPanel()"),
        "a workbench tool call must open the panel: {payload}"
    );
}
