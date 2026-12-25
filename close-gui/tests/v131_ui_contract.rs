//! v1.0.131 contract tests — BEHAVIOURAL.
//!
//! The first draft grepped for comments and function names; the reviewer
//! reverted the behaviour while keeping the strings and every test stayed
//! green. These tests now EXECUTE the shipped functions (boa_engine) and
//! assert what they do:
//!   * a queued open is applied on the first poll (and not replayed twice);
//!   * a stalled channel is detected after 15s;
//!   * the watchdog actually calls restart() when stalled;
//!   * saveSettings' body has no autonomy_level key at all.

mod common;

use std::path::PathBuf;


fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Extract `function name(...) { ... }` by brace matching (strings respected).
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
    // v3.0.6: comments are prose. A comment may contain an apostrophe
    // ("the turn's list") or a brace; counting those as code made this extractor
    // fail on files whose only change was a sentence — it reported
    // "unterminated function" for perfectly valid JS.
    let mut line_comment = false;
    let mut block_comment = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        // A comment is not code: an apostrophe in prose ("the server's
        // validation") would otherwise open a string that never closes and the
        // extractor would report a good function as unterminated.
        if quote.is_none() && c == b'/' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'/' => {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                b'*' => {
                    i += 2;
                    while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i += 1;
                    continue;
                }
                _ => {}
            }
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
            if c == b'/' {
                match bytes.get(i + 1) {
                    Some(b'/') => {
                        line_comment = true;
                        i += 2;
                        continue;
                    }
                    Some(b'*') => {
                        block_comment = true;
                        i += 2;
                        continue;
                    }
                    _ => {}
                }
            }
            match c {
                b'"' | b'\'' | b'\x60' => quote = Some(c),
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

fn run_js(script: &str) -> String {
    common::eval(script)
}

/// R2: restoring the cold-start `return` must leave the queued open unapplied.
/// This executes the real applyDesired with stubs for STREAM/openPayload.
#[test]
fn a_queued_open_is_applied_on_the_first_poll() {
    let src = web("workspace.js");
    let body = js_function(&src, "applyDesired");
    let script = format!(
        r#"
var STREAM = {{ primed: false, desiredSeq: 0 }};
var opened = [];
function markStage() {{}}
function openPayload(p) {{ opened.push(p); return {{ catch: function () {{}} }}; }}
{body}
applyDesired({{ desired_seq: 1, desired: {{ path: "/tmp/one.html" }} }});
applyDesired({{ desired_seq: 1, desired: {{ path: "/tmp/one.html" }} }});
applyDesired({{ desired_seq: 2, desired: null }});
applyDesired({{ desired_seq: 3, desired: {{ path: "/tmp/two.html" }} }});
print(opened.length + ":" + opened[0].path + ":" + opened[opened.length - 1].path);
"#
    );
    assert_eq!(
        run_js(&script),
        "2:/tmp/one.html:/tmp/two.html",
        "the first poll must apply the queued open exactly once, and a later seq must apply"
    );
}

/// R3a: making channelStalled() always false must fail here.
#[test]
fn a_stalled_channel_is_detected_after_fifteen_seconds() {
    let src = web("workspace.js");
    let body = js_function(&src, "channelStalled");
    let script = format!(
        r#"
var S = {{ open: true }};
var STREAM = {{ alive: true, lastOkAt: Date.now() }};
{body}
var fresh = channelStalled();
STREAM.lastOkAt = Date.now() - 14900;
var justUnder = channelStalled();
STREAM.lastOkAt = Date.now() - 15100;
var justOver = channelStalled();
S.open = false;
var closed = channelStalled();
print(fresh + "," + justUnder + "," + justOver + "," + closed);
"#
    );
    assert_eq!(run_js(&script), "false,false,true,false");
}

/// R3b: deleting the restart() call (or the stalled() check) must fail here.
#[test]
fn the_watchdog_restarts_a_stalled_panel() {
    let app = close_gui::server::app_js_source();
    let body = js_function(&app, "workspaceWatchdogTick");
    let script = format!(
        r#"
var calls = 0;
var window = {{ CloseWorkspace: {{
  stalled: function () {{ return true; }},
  restart: function () {{ calls++; }}
}} }};
{body}
var restarted = workspaceWatchdogTick();
window.CloseWorkspace.stalled = function () {{ return false; }};
var idle = workspaceWatchdogTick();
print(calls + "," + restarted + "," + idle);
"#
    );
    assert_eq!(run_js(&script), "1,true,false");
    // The tick is only useful if something schedules it: pin the 6s interval.
    assert!(
        app.contains("setInterval(workspaceWatchdogTick, 6000)"),
        "the watchdog must actually be scheduled every 6s"
    );
}

/// R5: a key-level check of the actual saveSettings body. Any value — the old
/// variable or the hard-coded "balanced" — makes it red.
#[test]
fn save_settings_never_sends_an_autonomy_level() {
    let app = close_gui::server::app_js_source();
    let body = js_function_plain(&app, "saveSettings");
    assert!(
        !body.contains("autonomy_level"),
        "saveSettings must not send an autonomy_level key:\n{body}"
    );
}

/// Brace-matching extractor that works on any host (used by the key-level test).
fn js_function_plain(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} not found in source"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    // v3.0.6: comments are prose. A comment may contain an apostrophe
    // ("the turn's list") or a brace; counting those as code made this extractor
    // fail on files whose only change was a sentence — it reported
    // "unterminated function" for perfectly valid JS.
    let mut line_comment = false;
    let mut block_comment = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        // A comment is not code: an apostrophe in prose ("the server's
        // validation") would otherwise open a string that never closes and the
        // extractor would report a good function as unterminated.
        if quote.is_none() && c == b'/' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'/' => {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                b'*' => {
                    i += 2;
                    while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i += 1;
                    continue;
                }
                _ => {}
            }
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
            if c == b'/' {
                match bytes.get(i + 1) {
                    Some(b'/') => {
                        line_comment = true;
                        i += 2;
                        continue;
                    }
                    Some(b'*') => {
                        block_comment = true;
                        i += 2;
                        continue;
                    }
                    _ => {}
                }
            }
            match c {
                b'"' | b'\'' | b'\x60' => quote = Some(c),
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
