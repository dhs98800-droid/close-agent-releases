//! v1.4.0 §1 — the floating todo/plan panel is PER CONVERSATION.
//!
//! The defect this pins: the panel was one singleton, so a `todo_write` in
//! conversation B overwrote A's list, and ANY session's `status_changed` end
//! event hid whatever the user was looking at. Root cause and fix are both in
//! `close-gui/web/todo-panel.js` (a store keyed by session id) plus the four
//! call sites in `app.js` (every one now names its owning session).
//!
//! Two layers of evidence:
//!   1. source contracts — cheap, CI-safe, and they fail on the exact revert
//!      that caused the bug (a zero-argument `TodoPanel.endTask()`);
//!   2. a behavioural harness driven by a real JS engine when one is present
//!      (Node on CI, JavaScriptCore on macOS). It exercises switch-away,
//!      switch-back, an empty chat, and a foreign end event.

mod common;

use std::path::{Path, PathBuf};

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// The body of a top-level `function name(...) { ... }`, brace-balanced.
fn function_body<'a>(src: &'a str, name: &str) -> &'a str {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("app.js lost `{needle}`"));
    let open = start + src[start..].find('{').expect("function body");
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open + 1..i];
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unbalanced body for {name}");
}

#[test]
fn the_store_is_keyed_by_session_and_persisted() {
    let js = web("todo-panel.js");
    assert!(
        js.contains("var bySession = Object.create(null);"),
        "the panel must own a map of per-session lists"
    );
    assert!(
        js.contains("var STORE_KEY = \"tp-store-v2\";"),
        "the store needs its own versioned localStorage key"
    );
    assert!(js.contains("localStorage.setItem(STORE_KEY"), "the store must persist");
    assert!(js.contains("localStorage.getItem(STORE_KEY"), "the store must load on boot");
    assert!(js.contains("function setSession(sid)"), "switching needs an explicit entry point");
    assert!(js.contains("function snapshot(sid)"), "tests and the UI need a per-session read");
    // A mutation without an owner is the bug, not a convenience.
    for f in ["setTodos", "setPlanSteps", "markDone", "markRunning", "endTask"] {
        let body = function_body(&js, f);
        assert!(
            body.contains("sid"),
            "{f} must take the owning session as its first argument"
        );
    }
}

#[test]
fn only_the_visible_session_may_touch_the_panel() {
    let js = web("todo-panel.js");
    // Every mutator re-renders ONLY when its owner is on screen. Five mutators.
    let guarded = js.matches("if (String(sid) === currentSession) syncPanel();").count();
    assert!(
        guarded >= 5,
        "each mutator must gate its render on the visible session (found {guarded})"
    );
    // v3.0.5 (B-14): the visibility rule CHANGED, and the old rule WAS the
    // defect. The panel is resident, so the ended flag must not decide what
    // is on screen any more - it only means "this conversation has no live
    // turn". The switch (Settings -> General) is the only thing that hides it.
    let visible = function_body(&js, "visibleItems");
    assert!(
        !visible.contains("st.ended"),
        "the ended flag must not take part in the visibility decision"
    );
    assert!(
        visible.contains("!st.items.length"),
        "an empty conversation still has no rows"
    );
    let sync = function_body(&js, "syncPanel");
    assert!(
        sync.contains("if (enabled) show();") && sync.contains("else hide();"),
        "the switch decides whether the panel is on screen"
    );
    assert!(
        js.contains("var enabled = true;"),
        "the switch defaults to ON - the FAB is resident out of the box"
    );
    // The store may not consult the visible conversation when deciding identity.
    let set_session = function_body(&js, "setSession");
    assert!(
        set_session.contains("currentSession = id;"),
        "setSession is the only writer of the visible key"
    );
}

#[test]
fn app_js_never_mutates_the_panel_without_an_owner() {
    let app = close_gui::server::app_js_source();
    // The four event call sites, each with the owner it resolved.
    for call in [
        "window.TodoPanel.setTodos(todoListOwner, event.args.items)",
        "window.TodoPanel.setPlanSteps(planOwner, lastPlanText)",
        "window.TodoPanel.markDone(stepOwner, event.step)",
        "window.TodoPanel.endTask(todoOwner)",
    ] {
        assert!(app.contains(call), "missing owner-carrying call: {call}");
    }
    // The exact zero-argument forms that caused cross-talk must be gone.
    for gone in [
        "TodoPanel.endTask()",
        "TodoPanel.setTodos(event.args.items)",
        "TodoPanel.setPlanSteps(lastPlanText)",
        "TodoPanel.markDone(event.step)",
    ] {
        assert!(!app.contains(gone), "the un-owned call `{gone}` is back");
    }
    // The end event must be resolved strictly, and only for its own session.
    let owner = function_body(&app, "todoSessionFor");
    assert!(
        !owner.contains("currentSessionId"),
        "unknown ownership must NOT fall back to the visible conversation"
    );
    assert!(owner.contains("return \"\";"), "unknown ownership returns empty");
    let handle = app
        .find("const todoOwner = todoSessionFor(event);")
        .expect("the end path must resolve an owner");
    let end = app.find("TodoPanel.endTask(todoOwner)").expect("endTask call");
    assert!(handle < end, "resolve the owner before ending");
}

#[test]
fn switching_restores_the_right_list_and_new_chats_stay_empty() {
    let app = close_gui::server::app_js_source();
    let select = function_body(&app, "selectSession");
    assert!(
        select.contains("syncSessionPanels(sessionId)"),
        "clicking a conversation must restore that conversation's list"
    );
    let new_s = function_body(&app, "newSession");
    assert!(
        new_s.contains("syncSessionPanels(currentSessionId || \"\")"),
        "a brand-new conversation must clear the panel, not inherit the previous list"
    );
    let init = function_body(&app, "initState");
    assert!(
        init.contains("syncSessionPanels(currentSessionId)"),
        "boot/reconnect must adopt the active session"
    );
    // The helper is the single place that forwards the session to the panel.
    let sync = function_body(&app, "syncSessionPanels");
    assert!(
        sync.contains("window.TodoPanel.setSession(id)"),
        "the helper must drive the todo panel"
    );
    assert!(
        sync.contains("window.CloseRail.setSession(id)"),
        "the helper must drive the Close rail too"
    );
}

/// v3.0.6 (I-74): the behavioural layer runs in the in-process engine, on every
/// platform. It used to look for `node` or `jsc` and silently return when
/// neither existed — a test that reports nothing is not a gate.
#[test]
fn behaviour_matches_the_contract_when_an_engine_exists() {
    // The harness pulls its module through a global load(), the surface both
    // jsc and node offered it; common::eval_with_modules provides the same.
    let program = web("tests/todo_scope.harness.js");
    let out = common::eval_with_modules(
        &[("module.js", &web("todo-panel.js"))],
        &program,
    );
    assert!(
        out.contains("ALL PASS"),
        "the todo-scope harness failed\n--- output ---\n{out}"
    );
}
