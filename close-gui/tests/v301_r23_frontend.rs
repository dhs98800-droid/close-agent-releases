//! R23-A (front end): a sub-agent belongs to the conversation that dispatched it.
//!
//! The backend scoping is pinned in `v301_r23_subagent_scope.rs`. This file
//! EXECUTES the shipped functions (boa, no node) and pins what the window does
//! with the answer — which is where the user saw the defect: two sub-agents
//! dispatched in conversation A were still on screen in a brand-new chat B.
//!
//! Criteria:
//!   * switching to a conversation with nothing shows nothing (and no chip);
//!   * switching back shows that conversation's rows again;
//!   * a slow answer for a conversation the user has left is never painted;
//!   * two conversations with one each see exactly their own.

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
                // An apostrophe in a comment ("A's") is not a string: skipping
                // comments is what keeps the comment text out of the count.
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

/// The globals the shipped functions touch, with just enough behaviour to
/// observe them: the chip hides/shows, the label remembers its arguments.
const PREAMBLE: &str = r#"
var subAgentLiveItems = [];
var subAgentCache = {};
// v3.0.6: the cache is bounded by an LRU key list, declared next to it in the
// slice. The harness needs the same two bindings the page has.
const subAgentCacheKeys = [];
const SUBAGENT_CACHE_KEEP = 8;
var subAgentCacheSession = "";
var subAgentRunning = 0;
var subAgentCap = 0;
var subAgentViewId = null;
// v3.0.3 R27: the unknown-session count is global (those records belong to no
// conversation), and defaults to 0 so the R23 chip criteria are unchanged.
var subAgentUnknownCount = 0;
var currentSessionId = "A";
var reportDrawer = null;
function closeDrawer() {}
function renderSubAgentGroupCard() {}
function renderSubAgentView() {}
function apiUrl(p) { return "http://127.0.0.1:9" + p; }
function t(key, params) { return key + ":" + JSON.stringify(params); }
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

/// The URL is the one place the session can be forgotten, so it is a function
/// the tests can read — and the poll must actually use it.
#[test]
fn the_poll_names_the_conversation_it_wants() {
    let src = web("app-sessions.js");
    let out = run(
        &src,
        &["subAgentsUrl"],
        r#"print(subAgentsUrl("sess-1")); print(subAgentsUrl("a b/1"));"#,
    );
    let mut lines = out.lines();
    assert_eq!(
        lines.next().unwrap(),
        "http://127.0.0.1:9/api/subagents?session=sess-1",
        "the list must be asked for BY CONVERSATION"
    );
    assert_eq!(
        lines.next().unwrap(),
        "http://127.0.0.1:9/api/subagents?session=a%20b%2F1",
        "and the id must be encoded"
    );
    assert!(
        src.contains("fetch(subAgentsUrl(session))"),
        "pollSubAgents must build its request from subAgentsUrl — a literal \"/api/subagents\" here is the global list again"
    );
}

/// Criterion 1: A has two, switch to B, B has none and the chip goes away.
#[test]
fn switching_to_another_conversation_clears_the_list_and_the_chip() {
    let src = web("app-sessions.js");
    let tail = r#"
subAgentCache["A"] = [{ task_id: "a1", status: "running" }, { task_id: "a2", status: "running" }];
applySubAgentItems("A", 2, 0);
print("A:" + subAgentLiveItems.length + ":" + CHIP.hidden + ":" + subagentText.textContent);
currentSessionId = "B";
syncSubAgentSession();
print("B:" + subAgentLiveItems.length + ":" + CHIP.hidden + ":" + subagentText.textContent + ":" + subAgentCacheSession);
"#;
    let out = run(&src, &["subagentLabelText", "subagentChipText", "applySubAgentItems", "syncSubAgentSession"], tail);
    let mut lines = out.lines();
    let a = lines.next().unwrap();
    assert!(a.starts_with("A:2:false:"), "A shows its two rows and its chip: {a}");
    assert!(a.contains("\"n\":2"), "A's chip counts 2: {a}");
    let b = lines.next().unwrap();
    assert!(
        b.starts_with("B:0:true:"),
        "a conversation that dispatched nothing shows no rows and no chip: {b}"
    );
    assert!(b.contains("\"n\":0"), "and its chip counts 0: {b}");
    assert!(b.ends_with(":B"), "the visible list is now B's: {b}");
}

/// Criterion 2: switching back shows A's two rows again (the TTL is the
/// server's business — it stops serving them and the next poll empties A).
#[test]
fn switching_back_shows_the_first_conversations_rows_again() {
    let src = web("app-sessions.js");
    let tail = r#"
subAgentCache["A"] = [{ task_id: "a1", status: "running" }, { task_id: "a2", status: "running" }];
applySubAgentItems("A", 2, 0);
currentSessionId = "B";
syncSubAgentSession();
currentSessionId = "A";
syncSubAgentSession();
print(subAgentLiveItems.length + ":" + subAgentLiveItems[0].task_id + ":" + subAgentRunning + ":" + CHIP.hidden);
"#;
    let out = run(&src, &["subagentLabelText", "subagentChipText", "applySubAgentItems", "syncSubAgentSession"], tail);
    assert_eq!(
        out, "2:a1:2:false",
        "returning to A shows its two rows and counts its running work, not B's"
    );
}

/// Criterion 3 + the stale-answer guard: an answer belongs to the conversation
/// that asked. A late answer for A must not paint over B, and vice versa.
#[test]
fn an_answer_for_another_conversation_is_cached_but_never_painted() {
    let src = web("app-sessions.js");
    let tail = r#"
currentSessionId = "A";
applySubAgentItems("A", 0);
var paintedA = adoptSubAgentPoll("A", { items: [{ task_id: "a1", status: "running" }, { task_id: "a2", status: "running" }], running: 2, cap: null });
var afterA = subAgentLiveItems.length;
var paintedStaleB = adoptSubAgentPoll("B", { items: [{ task_id: "b1", status: "running" }], running: 1, cap: null });
print([paintedA, afterA, subAgentLiveItems.length, paintedStaleB, subAgentCache["B"].length].join(","));
currentSessionId = "B";
syncSubAgentSession();
print(subAgentLiveItems.length + ":" + subAgentLiveItems[0].task_id);
"#;
    // v3.0.6: the per-session cache is bounded at write time, so the binding
    // helper calls trimSubAgentCache; it is part of what these cases execute.
    let out = run(&src, &["subagentLabelText", "subagentChipText", "applySubAgentItems", "trimSubAgentCache", "adoptSubAgentPoll", "syncSubAgentSession", "fmtElapsed", "saStatusLabel"], tail);
    let mut lines = out.lines();
    assert_eq!(
        lines.next().unwrap(),
        "true,2,2,false,1",
        "A's answer paints A; B's answer is cached for B but leaves A's list alone"
    );
    assert_eq!(
        lines.next().unwrap(),
        "1:b1",
        "and when the user goes to B, B's own row is what appears"
    );
}

/// Criterion 3, the whole way round: each conversation sees exactly its own.
#[test]
fn two_conversations_each_see_only_their_own() {
    let src = web("app-sessions.js");
    let tail = r#"
currentSessionId = "A";
applySubAgentItems("A", 0);
adoptSubAgentPoll("A", { items: [{ task_id: "a1", status: "running" }], running: 1, cap: null });
adoptSubAgentPoll("B", { items: [{ task_id: "b1", status: "running" }], running: 1, cap: null });
var a = subAgentLiveItems.map(function (i) { return i.task_id; }).join("+");
currentSessionId = "B";
syncSubAgentSession();
var b = subAgentLiveItems.map(function (i) { return i.task_id; }).join("+");
print(a + "|" + b);
"#;
    // v3.0.6: the per-session cache is bounded at write time, so the binding
    // helper calls trimSubAgentCache; it is part of what these cases execute.
    let out = run(&src, &["subagentLabelText", "subagentChipText", "applySubAgentItems", "trimSubAgentCache", "adoptSubAgentPoll", "syncSubAgentSession", "fmtElapsed", "saStatusLabel"], tail);
    assert_eq!(out, "a1|b1", "A sees a1, B sees b1 — never both");
}

/// The workbench's Sub-agents pane asks the same scoped question: it used to
/// poll the process list and showed every conversation's work.
#[test]
fn the_workbench_agents_pane_asks_for_the_current_conversation() {
    let src = web("workbench.js");
    assert!(
        src.contains("/api/subagents?session="),
        "the pane must scope its request to the conversation on screen"
    );
    assert!(
        src.contains("if (!session) {"),
        "and a window with no conversation must paint an empty pane rather than the process list"
    );
}
