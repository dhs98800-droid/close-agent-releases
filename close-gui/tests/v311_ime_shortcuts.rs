//! v3.1.2 — IME composition must never fire a shortcut or submit half text.
//!
//! Old red / new green:
//!   * the shared IME guard (compositionstart/update/end + isComposing +
//!     keyCode 229 + Process) did not exist;
//!   * ask-input Enter and the global Esc handler ran during composition
//!     (submitted pinyin / closed the drawer behind the candidate window);
//!   * search boxes filtered on IME preedit instead of committed text;
//!   * the CLI TUI only recognised ASCII slash commands and misrouted
//!     a slash followed by CJK text to "Unknown command".

mod common;

use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("close-gui sits in the repo root")
        .to_path_buf()
}

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// Extract the balanced `{ ... }` body that starts right after `marker` (which
/// must end with the opening brace), respecting strings and // comments.
fn block_after(src: &str, marker: &str) -> String {
    let start = src
        .find(marker)
        .unwrap_or_else(|| panic!("source lost marker {marker:?}"))
        + marker.len();
    let bytes = src.as_bytes();
    let mut depth = 1i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut line_comment = false;
    let mut i = start;
    while i < bytes.len() {
        let c = bytes[i];
        if line_comment {
            if c == b'\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if quote.is_none() && c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            line_comment = true;
            i += 2;
            continue;
        }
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
                b'"' | b'\'' | b'`' => quote = Some(c),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return src[start..i].to_string();
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    panic!("unterminated block after {marker:?}");
}

#[test]
fn ime_guard_tracks_composition_before_and_after_compositionend() {
    let guard = web("ime_guard.js");
    let script = format!(
        r#"
var listeners = {{}};
var timers = [];
function setTimeout(fn, ms) {{ timers.push(fn); return timers.length; }}
function clearTimeout(id) {{ if (id > 0) timers[id - 1] = null; }}
var document = {{
  addEventListener: function (t, fn) {{
    if (!listeners[t]) listeners[t] = [];
    listeners[t].push(fn);
  }}
}};
var window = {{ addEventListener: function () {{}} }};
{guard}
function flush() {{
  var run = timers.slice();
  timers = [];
  for (var i = 0; i < run.length; i++) if (run[i]) run[i]();
}}
var ime = window.CloseIme;
var out = [];
out.push(ime.isComposing({{ isComposing: true }}));
out.push(ime.isComposing({{ keyCode: 229 }}));
out.push(ime.isComposing({{ which: 229 }}));
out.push(ime.isComposing({{ key: "Process" }}));
out.push(ime.isComposing({{ key: "a" }}));
listeners.compositionstart[0]({{}});
out.push(ime.isComposing({{ key: "a" }}));
out.push(ime.isActive());
listeners.compositionend[0]({{}});
out.push(ime.isComposing({{ key: "Enter" }}));
flush();
out.push(ime.isComposing({{ key: "Enter" }}));
out.push(ime.isActive());
listeners.compositionstart[0]({{}});
ime.reset();
out.push(ime.isComposing({{ key: "Enter" }}));
print(JSON.stringify(out));
"#,
        guard = guard
    );
    let out = common::eval(&script);
    let v: Vec<bool> = serde_json::from_str(&out).unwrap_or_else(|e| panic!("guard returned {out:?} ({e})"));
    assert_eq!(
        v,
        vec![true, true, true, true, false, true, true, true, false, false, false],
        "guard must recognise every IME signal, hold one tick after compositionend, and reset cleanly: {out}"
    );
}

#[test]
fn all_gui_keydown_handlers_guard_ime_composition() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    let mut missing: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("web dir") {
        let path = entry.expect("entry").path();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !name.ends_with(".js") || name.ends_with(".min.js") || name == "ime_guard.js" {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut at = 0usize;
        while let Some(off) = text[at..].find("keydown") {
            let pos = at + off;
            let line_start = text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let line_end = text[pos..].find('\n').map(|i| pos + i).unwrap_or(text.len());
            let line = &text[line_start..line_end];
            at = line_end.max(pos + 1);
            let is_binding = line.contains("addEventListener(\"keydown\"")
                || line.contains("\"keydown\", function")
                || (line.contains("on(") && line.contains("\"keydown\""));
            if !is_binding {
                continue;
            }
            if line.contains("stopPropagation()") && line.contains("keydown") {
                continue; // a pure propagation stop, no shortcut action
            }
            let window_end = (pos + 1400).min(text.len());
            let window = &text[pos..window_end];
            let guarded = if window.contains("isImeEvent") {
                true
            } else if let Some(fn_at) = text.find("function onDocumentKey(") {
                // Named listener: the guard sits inside the function definition.
                text[fn_at..(fn_at + 400).min(text.len())].contains("isImeEvent")
            } else {
                false
            };
            if !guarded {
                missing.push(format!("{name}:{}: {line}", line_start));
            }
        }
    }
    assert!(missing.is_empty(), "keydown handlers without IME guard:\n{}", missing.join("\n"));
    let html = web("index.html");
    let guard_at = html.find("<script src=\"ime_guard.js\">").expect("index.html must load ime_guard.js");
    for later in ["composer_state.js", "app-core.js", "app-shell.js"] {
        let at = html.find(later).unwrap_or_else(|| panic!("index.html lost {later}"));
        assert!(guard_at < at, "ime_guard.js must load before {later}");
    }
    let server = std::fs::read_to_string(repo_root().join("close-gui/src/server.rs")).expect("server.rs");
    assert!(server.contains("path: \"/ime_guard.js\""), "ime_guard.js must be a registered embedded asset");
}

#[test]
fn ask_input_and_global_escape_ignore_ime_composition() {
    let shell = web("app-shell.js");
    let helper = "function isImeEvent(e) { return !!(e && (e.isComposing === true || e.keyCode === 229 || e.which === 229)); }\n";

    let ask_body = block_after(
        &shell,
        "if (askInput) askInput.addEventListener(\"keydown\", function (e) {",
    );
    let typed = "\u{4f60}\u{597d}";
    let ask_script = format!(
        r#"
{helper}
var asks = [];
function sendAskAnswer(v) {{ asks.push(v); }}
var askInput = {{ value: "{typed}" }};
var handler = function (e) {{ {body} }};
function fire(over) {{
  var e = {{ key: "Enter", keyCode: 13, isComposing: false, preventDefault: function () {{}} }};
  for (var k in over) e[k] = over[k];
  handler(e);
}}
fire({{}});
fire({{ isComposing: true }});
fire({{ keyCode: 229 }});
print(JSON.stringify(asks));
"#,
        helper = helper,
        body = ask_body,
        typed = typed,
    );
    let asks = common::eval(&ask_script);
    assert_eq!(
        asks, "[\"\u{4f60}\u{597d}\"]",
        "Enter during IME composition must confirm the candidate, not submit the answer: {asks}"
    );

    let close_pos = shell.find("closeContentViewer();").expect("global Escape handler");
    let prefix = "document.addEventListener(\"keydown\", function (e) {";
    let open = shell[..close_pos].rfind(prefix).expect("document Escape keydown");
    let esc_body = block_after(&shell[open..], prefix);
    let esc_script = format!(
        r#"
{helper}
var modelModal = {{ classList: {{ contains: function (name) {{ return name === "hidden"; }} }} }};
var closedViewer = 0;
var closedDrawers = 0;
function closeContentViewer() {{ closedViewer++; }}
function closeDrawer(d) {{ closedDrawers++; }}
function closeSubagentDropdown() {{}}
var changesDrawer = {{}}, sessionDrawer = {{}}, settingsDrawer = {{}}, reportDrawer = null;
var handler = function (e) {{ {body} }};
function fire(over) {{
  var e = {{ key: "Escape", keyCode: 27, isComposing: false, preventDefault: function () {{}} }};
  for (var k in over) e[k] = over[k];
  handler(e);
}}
fire({{}});
fire({{ isComposing: true }});
fire({{ keyCode: 229 }});
print(JSON.stringify({{ viewer: closedViewer, drawers: closedDrawers }}));
"#,
        helper = helper,
        body = esc_body
    );
    let esc = common::eval(&esc_script);
    let v: serde_json::Value = serde_json::from_str(&esc).unwrap_or_else(|e| panic!("esc returned {esc:?} ({e})"));
    assert_eq!(v["viewer"].as_u64(), Some(1), "only the real Escape may close overlays: {esc}");
    assert_eq!(v["drawers"].as_u64(), Some(3), "only the real Escape may close the three drawers: {esc}");
}

#[test]
fn search_boxes_filter_committed_text_not_ime_preedit() {
    let shell = web("app-shell.js");
    let search_at = shell
        .find("sessionSearchEl.addEventListener(\"input\"")
        .expect("session search input handler");
    let search_block = &shell[search_at..(search_at + 2200).min(shell.len())];
    assert!(
        search_block.contains("addEventListener(\"input\", function (e)") &&
        search_block.contains("isImeEvent(e)) return;") &&
        search_block.contains("addEventListener(\"compositionend\"") &&
        search_block.contains("applySessionSearch();"),
        "session search must ignore IME preedit and re-run on compositionend"
    );
    let filter_at = shell.find("on(modelDiscoverFilter, \"input\"").expect("model filter handler");
    let filter_block = &shell[filter_at..(filter_at + 500).min(shell.len())];
    assert!(
        filter_block.contains("isImeEvent(e)) return;") &&
        filter_block.contains("renderDiscoveredModels();") &&
        filter_block.contains("on(modelDiscoverFilter, \"compositionend\""),
        "model discovery filter must ignore IME preedit and re-run on compositionend"
    );
}

#[test]
fn cli_tui_normalises_fullwidth_commands_and_keeps_slash_messages_as_text() {
    let app = std::fs::read_to_string(repo_root().join("close-cli/src/tui/app.rs"))
        .expect("close-cli/src/tui/app.rs");
    for needle in [
        "pub fn normalize_fullwidth(",
        "pub fn is_slash_command_line(",
        "pub fn normalize_paste(",
        "normalize_paste(text)",
        "if is_slash_command_line(&cmd_line)",
        "normalize_fullwidth_char(c).is_ascii_digit()",
        "normalize_fullwidth_char(c).eq_ignore_ascii_case(&'y')",
    ] {
        assert!(app.contains(needle), "close-cli TUI lost {needle:?}");
    }
    assert!(
        !app.contains("if line.starts_with('/') {"),
        "a message like /\u{4f60}\u{597d} must not be routed as a slash command"
    );
}
