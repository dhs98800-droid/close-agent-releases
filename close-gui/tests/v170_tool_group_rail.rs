//! v1.7.0 — the tool-run receipt line and the Close rail that never folds
//! itself.
//!
//! Two behaviours are executed for real (`boa_engine`, `tests/common`):
//!   * `railSignature()` is key-order independent and status sensitive, which is
//!     what stops the 3s poll from rebuilding the rail under the user's cursor;
//!   * `formatGroupDuration()` renders the header's elapsed time in all three
//!     bands (sub-second, seconds, minutes+seconds).
//!
//! The rest are source contracts, because they are about DOM wiring rather than
//! a pure value: the signature gate itself, the `data-sec` identity of every
//! expandable block, the one-time auto-fold, and the replayed group that opens
//! collapsed because it has no timestamps.

mod common;

use std::path::PathBuf;

use boa_engine::{Context, Script, Source};

fn web(name: &str) -> String {
    // v3.0: the client is five slices now; asking for "app.js" means the whole
    // client as one document.
    if name == "app.js" {
        return close_gui::server::app_js_source();
    }
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Copy one top-level `function name(...) { ... }` out of a shipped file.
fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src.find(&needle).unwrap_or_else(|| panic!("{name} not found"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if escaped { escaped = false; }
            else if c == b'\\' { escaped = true; }
            else if c == q { quote = None; }
        } else {
            match c {
                b'"' | b'\'' | b'\x60' => quote = Some(c),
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

/// The rail signature must ignore key order (the backend builds its JSON in
/// whatever order is convenient) but notice a status change, which is the only
/// thing that may trigger a repaint.
#[test]
fn the_rail_signature_is_stable_across_key_order_and_sensitive_to_status() {
    let src = web("close-rail.js");
    let script = format!(
        "{}\n{}\n{}",
        js_function(&src, "stableStringify"),
        js_function(&src, "railSignature"),
        r#"
var a = { goal: "g", tasks: [{ id: "t1", status: "running" }], brief: "b" };
var b = { brief: "b", tasks: [{ status: "running", id: "t1" }], goal: "g" };
var c = { goal: "g", tasks: [{ id: "t1", status: "done" }], brief: "b" };
print([
  railSignature(a) === railSignature(b) ? "same" : "diff",
  railSignature(a) === railSignature(c) ? "same" : "diff",
  railSignature(null) === railSignature(null) ? "same" : "diff"
].join("|"));
"#
    );
    assert_eq!(
        common::eval(&script),
        "same|diff|same",
        "key order must not change the signature; a task status must"
    );
}

/// The group header's three bands, exactly as specified: `<1s` keeps one
/// decimal, `<60s` is whole seconds, and anything longer is Xm Ys.
#[test]
fn the_group_header_duration_formats_in_three_bands() {
    let src = close_gui::server::app_js_source();
    let script = format!(
        r#"
function t(key, vars) {{
  var table = {{ "tool.dur.sub": "{{s}}s", "tool.dur.sec": "{{s}}s", "tool.dur.min": "{{m}}m {{s}}s" }};
  var s = table[key] || key;
  if (vars) Object.keys(vars).forEach(function (k) {{ s = s.split("{{" + k + "}}").join(String(vars[k])); }});
  return s;
}}
{}
print([
  formatGroupDuration(400),
  formatGroupDuration(12345),
  formatGroupDuration(59000),
  formatGroupDuration(122000),
  formatGroupDuration(0)
].join("|"));
"#,
        js_function(&src, "formatGroupDuration")
    );
    assert_eq!(
        common::eval(&script),
        "0.4s|12s|59s|2m 2s|0.0s",
        "sub-second keeps one decimal, seconds are whole, minutes+seconds beyond 60s"
    );
}

/// The two UI files are large and hand-edited; a stray brace would only surface
/// in the packaged app. Parse them here, with the same engine the behaviour
/// tests use.
#[test]
fn every_touched_script_still_parses() {
    for name in ["app.js", "close-rail.js", "sidebar-ia.js", "tool_card.js"] {
        let src = web(name);
        let mut ctx = Context::default();
        Script::parse(Source::from_bytes(&src), None, &mut ctx)
            .unwrap_or_else(|e| panic!("{name} does not parse: {e}"));
    }
}

/// The rail: unchanged data must not touch the DOM, and a real redraw must carry
/// the open state of every `data-sec` block across the rebuild.
#[test]
fn the_rail_skips_unchanged_data_and_restores_open_blocks() {
    let js = web("close-rail.js");
    assert!(
        js.contains("var signature = railSignature(item);"),
        "render() must take a signature before touching the DOM"
    );
    assert!(
        js.contains("if (signature === lastSignature) return;"),
        "an unchanged signature must return without any DOM work"
    );
    assert!(
        js.contains("var openState = collectOpenSections();"),
        "the open state is collected BEFORE innerHTML is cleared"
    );
    assert!(
        js.contains("applyOpenSections(openState);"),
        "the collected open state must be applied after the rebuild"
    );
    assert!(
        js.contains("details.setAttribute(\"data-sec\", \"brief\")"),
        "the brief needs a stable data-sec id"
    );
    assert!(
        js.contains("more.setAttribute(\"data-sec\", \"task:\""),
        "each task's result needs a stable data-sec id"
    );
    // The user hiding the whole rail still wins over the poll.
    assert!(
        js.contains("if (hiddenByUser) hideRail(); else showRail();"),
        "a rail the user hid must never be re-shown by the poll"
    );
}

/// The tool-run receipt: one quiet header line for the whole run, folded once
/// when the answer starts, and never folded while the tools are still running.
#[test]
fn the_tool_group_folds_once_and_reports_its_span() {
    let app = close_gui::server::app_js_source();
    let dict = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/lang/en.json")).expect("lang/en.json");
    assert!(
        dict.contains("\"tool.group.exec\":"),
        "the header must show the run's elapsed time"
    );
    assert!(
        dict.contains("\"tool.group.count\":"),
        "a replayed run without timestamps falls back to the tool count"
    );
    assert!(
        app.contains("head.dataset.autoFolded !== \"1\""),
        "the answer folds a group exactly once; re-opening it is the user's choice"
    );
    assert!(
        app.contains("head.dataset.autoFolded = \"1\";"),
        "the header must remember that it was auto-folded"
    );
    assert!(
        app.contains("if (groupIsReplay(body)) collapseGroupNow(head, body); else ensureGroupTicker();"),
        "a replayed group opens collapsed; a live one stays open and ticks"
    );
    assert!(
        !app.contains("n >= groupFoldThreshold"),
        "a running group must not fold itself mid-run"
    );
    // Keyboard operability and the quiet style must survive.
    assert!(
        app.contains("head.setAttribute(\"aria-expanded\", \"true\");"),
        "the group header keeps its expanded state for assistive tech"
    );
    assert!(
        app.contains("head.tabIndex = 0;"),
        "the group header stays reachable by Tab"
    );
    let css = web("style.css");
    assert!(
        css.contains(".tool-group-head:focus-visible"),
        "the focus ring must stay"
    );
    assert!(
        css.contains(".tool-group-head:hover { color: var(--ink); }"),
        "the header brightens on hover only"
    );
}

/// The English catalogue carries the new strings, and the sidebar entry says it
/// is a LIST, not a new task.
#[test]
fn the_new_strings_exist_in_the_english_catalogue() {
    let app = web("lang/en.json");
    for key in [
        "tool.group.exec",
        "tool.group.count",
        "tool.dur.sub",
        "tool.dur.sec",
        "tool.dur.min",
        "close.task.result",
        "folder.new",
        "folder.rename",
        "folder.delete",
        "folder.move",
        "folder.empty",
        "folder.default",
        "side.close",
        "side.close.sub",
    ] {
        let needle = format!("\"{key}\":");
        assert_eq!(
            app.matches(&needle).count(),
            1,
            "{key} must exist in the English catalogue"
        );
    }
    assert!(
        app.contains("\"side.close\": \"Atelier\""),
        "the sidebar entry reads as a list, not as a conversation"
    );
    assert!(
        app.contains("\"side.close.sub\": \"Local autonomy \\u00b7 missions\""),
        "the subtitle says what the entry does"
    );
}
