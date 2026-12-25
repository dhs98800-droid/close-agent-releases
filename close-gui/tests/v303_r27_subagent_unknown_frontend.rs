//! v3.0.3 R27 (front end): the 未知会话 row at the bottom of the panel.
//!
//! Criteria:
//!   * a conversation with no rows but unknown-session records still shows the
//!     chip (otherwise the row is unreachable);
//!   * the row is closed by default and lists nothing until opened;
//!   * opened, it lists the records and offers 清除;
//!   * the model text is escaped (it ends up in an attribute as well).
//!
//! The shipped functions are executed by boa; `fetch` is not called anywhere
//! in these cases.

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
                b'"' | b'\'' | b'`' => quote = Some(c),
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

const PREAMBLE: &str = r#"
var subAgentLiveItems = [];
var subAgentCache = {};
var subAgentCacheSession = "";
var subAgentRunning = 0;
var subAgentCap = 0;
var subAgentViewId = null;
var subAgentUnknownCount = 0;
var subAgentUnknownItems = [];
var subAgentUnknownOpen = false;
var subAgentUnknownLoading = false;
var currentSessionId = "A";
var reportDrawer = null;
var subagentList = { innerHTML: "" };
function closeDrawer() {}
function renderSubAgentGroupCard() {}
function renderSubAgentView() {}
function apiUrl(p) { return "http://127.0.0.1:9" + p; }
function t(key, params) { return key + (params ? ":" + JSON.stringify(params) : ""); }
function escapeHtml(s) { return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;"); }
var CHIP = { hidden: null, classList: { toggle: function (c, on) { CHIP.hidden = on; } } };
var subagentChip = CHIP;
var subagentText = { textContent: "" };
"#;

fn run(source: &str, funcs: &[&str], tail: &str) -> String {
    let mut script = String::from(PREAMBLE);
    for f in funcs {
        script.push_str(&js_function(source, f));
        script.push('\n');
    }
    script.push_str(tail);
    common::eval(&script)
}

/// The chip must stay clickable when the only thing to show is the unknown
/// row — with nothing running and no rows of this conversation.
#[test]
fn the_chip_stays_visible_while_unknown_records_exist() {
    let src = web("app-sessions.js");
    let tail = r#"
applySubAgentItems("A", 0, 0, 2);
print(CHIP.hidden + "|" + subagentText.textContent);
applySubAgentItems("A", 0, 0, 0);
print(CHIP.hidden + "|" + subagentText.textContent);
"#;
    let out = run(&src, &["subagentLabelText", "subagentChipText", "applySubAgentItems"], tail);
    let mut lines = out.lines();
    let with_unknown = lines.next().unwrap();
    assert!(
        with_unknown.starts_with("false|"),
        "the chip is the only way into the row, so it must show: {with_unknown}"
    );
    assert!(
        with_unknown.contains("subagent.label.unknown") && with_unknown.contains("\"n\":2"),
        "and it must say what it is counting: {with_unknown}"
    );
    let cleared = lines.next().unwrap();
    assert!(
        cleared.starts_with("true|"),
        "with no records and no work the chip goes away again: {cleared}"
    );
}

/// Closed by default: the row names itself and a count, and draws no records.
#[test]
fn the_unknown_row_is_closed_until_opened() {
    let src = web("app-sessions.js");
    let tail = r#"
var closed = subAgentUnknownSectionHtml(2, [{ task_id: "o1", task: "old one", status: "done" }], false, false);
var open = subAgentUnknownSectionHtml(2, [{ task_id: "o1", task: "old one", status: "done" }], true, false);
var none = subAgentUnknownSectionHtml(0, [], false, false);
var loading = subAgentUnknownSectionHtml(2, [], true, true);
print(closed);
print(open);
print("empty=" + none);
print("loading-clear=" + loading.indexOf("sa-unknown-clear") + "|has-loading=" + (loading.indexOf("common.loading") >= 0));
"#;
    let out = run(&src, &["saAttr", "subAgentUnknownSectionHtml"], tail);
    let mut lines = out.lines();
    let closed = lines.next().unwrap();
    assert!(
        closed.contains("sa-unknown-toggle") && closed.contains("subagent.unknown.row"),
        "a single row with its title: {closed}"
    );
    assert!(
        !closed.contains("sa-unknown-item") && !closed.contains("sa-unknown-clear"),
        "closed means nothing is listed and nothing can be cleared: {closed}"
    );
    let open = lines.next().unwrap();
    assert!(
        open.contains("sa-unknown-item") && open.contains("sa-unknown-clear"),
        "opened, it lists the records and offers 清除: {open}"
    );
    assert!(
        open.contains("subagent.unknown.clear") && open.contains("old one"),
        "{open}"
    );
    assert_eq!(lines.next().unwrap(), "empty=", "no records, no row");
    assert_eq!(
        lines.next().unwrap(),
        "loading-clear=-1|has-loading=true",
        "while the list loads, nothing can be cleared"
    );
}

/// The task text is model output: it must not break out of the title attribute.
#[test]
fn the_unknown_rows_escape_the_task_text() {
    let src = web("app-sessions.js");
    let tail = r#"
print(subAgentUnknownSectionHtml(1, [{ task_id: "x", task: '<script>alert(1)</script> " onmouseover="evil()', status: "done" }], true, false));
"#;
    let out = run(&src, &["saAttr", "subAgentUnknownSectionHtml"], tail);
    assert!(!out.contains("<script>"), "no raw tag anywhere: {out}");
    assert!(
        out.contains("title=\"&lt;script&gt;alert(1)&lt;/script&gt; &quot; onmouseover=&quot;evil()\""),
        "the title attribute stays quoted and intact: {out}"
    );
}

/// The required copy is in BOTH dictionaries (the R27 wording is exact).
#[test]
fn the_row_and_the_clear_action_are_translated() {
    // v4.0.0: the UI string catalogue moved from app-core.js to i18n-core.js
    // after the nine-locale split; the required wording itself is unchanged.
    let src = web("i18n-core.js");
    assert!(
        src.contains("\"subagent.unknown.row\": \"未知会话（{n} 条）\""),
        "the Chinese row must read 未知会话（N 条）"
    );
    assert!(src.contains("\"subagent.unknown.clear\": \"清除\""), "清除");
    assert!(
        src.contains("\"subagent.unknown.row\": \"Unknown session ({n})\""),
        "and the English one must exist too"
    );
    assert!(src.contains("\"subagent.unknown.clear\": \"Clear\""), "Clear");
}

/// The popover must reach the row on an empty list, and must not fetch it
/// before the user opens it.
#[test]
fn an_empty_list_still_reaches_the_row_and_nothing_is_fetched_early() {
    let src = web("app-sessions.js");
    let render = js_function(&src, "renderSubAgentDropdown");
    assert!(
        render.contains("subAgentUnknownSectionHtml("),
        "the row is part of the panel: {render}"
    );
    assert!(
        !render.contains("subAgentLiveItems.length === 0"),
        "an early return on the empty list is exactly what made the row unreachable"
    );
    assert!(
        !render.contains("fetch("),
        "opening the panel must not fetch the unknown records"
    );
    assert!(
        src.contains("fetch(subAgentsUnknownUrl())"),
        "they are fetched only when the user opens the row"
    );
    assert!(
        src.contains("method: \"POST\"") && src.contains("subAgentsUnknownClearUrl()"),
        "清除 is an explicit POST"
    );
}