//! v1.5.0 — sidebar hygiene + Close as a conversation.
//!
//! The 1.4.0 sidebar carried a cloud placeholder, platform-specific glyph hints and
//! a form-shaped "items panel". None of that survives here. These contracts pin
//! the replacement:
//!   * no platform glyphs and no dead capabilities in the sidebar;
//!   * Close is ONE persistent conversation with orchestration tools;
//!   * the rail beside it is read-only (progress comes from SQLite, not the UI);
//!   * the old panel is gone from both the HTML and the asset registry.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn web(name: &str) -> String {
    // v3.0: the client is five slices now; asking for "app.js" means the whole
    // client as one document.
    if name == "app.js" {
        return close_gui::server::app_js_source();
    }
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

fn src(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name))
        .unwrap_or_else(|e| panic!("read {name}: {e}"))
}

#[test]
fn the_sidebar_has_no_platform_glyphs_or_cloud_placeholder() {
    let html = web("index.html");
    for name in ["app.js", "sidebar-ia.js", "close-rail.js", "index.html"] {
        let text = web(name);
        assert!(!text.contains('⌘'), "{name} still contains a macOS-only ⌘ glyph");
    }
    assert!(!html.contains("sidebar-scope"), "the Local/Cloud placeholder must be gone");
    assert!(!html.contains("sidebar-collapse"), "the unexplained arrow must be gone");
    assert!(!html.contains("data-scope"), "no scope control may remain");
    let app = close_gui::server::app_js_source();
    assert!(!app.contains("side.cloud"), "cloud strings must not remain");
    assert!(!app.contains("row-kbd"), "per-row shortcut badges must not remain");
    let ia = web("sidebar-ia.js");
    // Escape closes the new-task menu; that is the only key it may bind.
    assert!(!ia.contains("[1-9]"), "digit shortcuts must be gone");
    assert!(!ia.contains("metaKey") && !ia.contains("ctrlKey"), "no modifier shortcut may remain");
}

#[test]
fn the_sidebar_keeps_only_the_real_blocks() {
    let html = web("index.html");
    for id in ["session-drawer", "sidebar-nav", "sidebar-recent", "session-list"] {
        assert!(html.contains(&format!("id=\"{id}\"")), "missing #{id}");
    }
    let drawer = html
        .split("id=\"session-drawer\"")
        .nth(1)
        .and_then(|s| s.split("id=\"workbench\"").next())
        .unwrap_or("");
    assert!(!drawer.contains("drawer-head"), "the stray batch row must be gone");
    let recent = html
        .split("id=\"sidebar-recent\"")
        .nth(1)
        .expect("recent section");
    let head = recent.split("id=\"session-list\"").next().unwrap_or(recent);
    assert!(head.contains("session-multi-btn"), "batch must live in the recent header");
    assert!(!html.contains("close-panel"), "the form panel must be removed");
    assert!(html.contains("close-rail.js"), "the read-only rail must load");
}

#[test]
fn entries_remain_real_and_minimal() {
    let js = web("sidebar-ia.js");
    // v4.0.0: two real entries joined the sidebar in the ecosystem branch —
    // MCP manager (mcp) and the local extensions market (extensions). Both
    // gate on their panel object, so they are real entries, not placeholders.
    assert_eq!(js.matches("id: \"").count(), 4, "exactly four real entries");
    assert!(js.contains("id: \"atelier\""));
    assert!(js.contains("id: \"workspace\""));
    assert!(js.contains("id: \"mcp\""));
    assert!(js.contains("id: \"extensions\""));
    assert_eq!(js.matches("available: function").count(), 4);
    assert_eq!(js.matches("run: function").count(), 4);
    for fake in ["cron", "websites", "miniapp", "remote"] {
        assert!(!js.contains(&format!("id: \"{fake}\"")), "no fake entry: {fake}");
    }
    assert!(js.contains("CloseMissions") || js.contains("openAtelier"), "Atelier entry must open the mission workspace");
    assert!(!js.contains("CloseItems"), "the old panel API must be gone");
}

#[test]
fn the_collapse_arrow_is_gone() {
    let html = web("index.html");
    assert!(!html.contains("sidebar-collapse"), "the unexplained collapse arrow must not return");
    let js = web("sidebar-ia.js");
    assert!(!js.contains("toggleCollapsed"), "no collapse handler may remain");
}

#[test]
fn close_is_one_persistent_conversation() {
    let server = [src("server.rs"), src("server/routing.rs"), src("server/sessions.rs")].concat();
    assert!(server.contains("\"/api/close/session\""), "no create/open route");
    let open = server
        .split("async fn api_close_session")
        .nth(1)
        .expect("handler");
    assert!(open.contains("latest_close_session"), "must reuse the one Close chat");
    assert!(
        open.contains("create_session_kind(&id, \"Close\"") && open.contains("\"close\""),
        "a new Close chat must be created with kind=close"
    );
    let db = src("db.rs");
    assert!(db.contains("kind TEXT NOT NULL DEFAULT 'chat'"));
    assert!(db.contains("pub fn create_session_kind"));
    assert!(db.contains("pub fn latest_close_session"));
}

#[test]
fn the_runtime_injects_the_orchestrator_contract_only_for_close() {
    let rt = src("runtime.rs");
    let surface = src("tool_surface.rs");
    assert!(
        surface.contains("crate::close_ops::register_tools"),
        "tools not registered on the shared surface"
    );
    assert!(
        rt.contains("tool_surface::build_shared_registry"),
        "the GUI runtime must build its tools through the shared surface"
    );
    assert!(rt.contains("set_turn_session"), "tools cannot resolve their conversation");
    assert!(
        rt.contains("map(|k| k == \"close\")"),
        "the prompt must be gated on kind=close"
    );
    assert!(rt.contains("if is_close && !is_close_summary {\n        system_prompt.push_str(crate::close_ops::CLOSE_PROMPT);"), "legacy CLOSE_PROMPT must stay gated to legacy is_close only");
    assert!(!rt.contains("close_mcp::prompt_sections()"), "MCP instructions must not be pushed into system prompts");
}

#[test]
fn close_tools_plan_dispatch_and_report_real_work() {
    let ops = src("close_ops.rs");
    for tool in ["close_plan", "close_dispatch", "close_status"] {
        assert!(ops.contains(&format!("name: \"{tool}\"")), "missing {tool}");
    }
    let dispatch = ops
        .split("name: \"close_dispatch\"")
        .nth(1)
        .expect("dispatch tool");
    // v3.1.2 (audit P2 #25): dispatch claims planned row + creates its
    // close_task session in ONE transaction (items::claim_planned_task); the
    // old separate create_session_kind/bind_dispatched calls were the race.
    assert!(
        dispatch.contains("create_session_kind(")
            || dispatch.contains("create_session(")
            || dispatch.contains("claim_planned_task("),
        "dispatch must create a session"
    );
    assert!(
        dispatch.contains("bind_dispatched") || dispatch.contains("claim_planned_task"),
        "the planned row must become the real one"
    );
    assert!(dispatch.contains("AgentCommand::Chat"), "dispatch must start the turn");
    assert!(dispatch.contains("runs in parallel"), "the model must not wait/poll");
    let plan = ops.split("name: \"close_plan\"").nth(1).expect("plan tool");
    assert!(plan.contains("ensure_session_item"));
    assert!(plan.contains("plan_tasks"));
    assert!(ops.contains("NEVER edit files"));
    assert!(ops.contains("acceptance"));
}

#[test]
fn the_rail_is_read_only_and_never_creates_work() {
    let js = web("close-rail.js");
    assert!(js.contains("/api/close/state"), "the rail must read the real state");
    assert!(!js.contains("method: \"POST\"") && !js.contains("method:\"POST\""), "the rail must not write");
    assert!(!js.contains("createElement(\"input\")"));
    assert!(!js.contains("createElement(\"textarea\")"));
    assert!(!js.contains("close_plan"), "the rail must not call orchestration tools");
    let html = web("index.html");
    let rail = html
        .split("id=\"close-rail\"")
        .nth(1)
        .expect("rail element");
    let body = rail.split("</aside>").next().unwrap_or(rail);
    assert!(!body.contains("<form"), "the rail must not contain a form");
    assert!(!body.contains("<input"), "the rail must not contain inputs");
}

#[test]
fn the_item_core_still_owns_the_data() {
    let items = src("items.rs");
    for f in ["ensure_session_item", "plan_tasks", "take_planned", "bind_dispatched", "planned_rows"] {
        assert!(items.contains(f), "items.rs lost {f}");
    }
    assert!(items.contains("TASK_PLANNED"));
}

#[test]
fn task_status_is_written_back_by_the_runtime_not_the_ui() {
    let rt = src("runtime.rs");
    for hook in [
        "crate::items::mark_task_running",
        "crate::items::mark_needs_you",
        "crate::items::clear_needs_you",
        "crate::items::settle_task",
        "crate::items::review_answer",
    ] {
        assert!(rt.contains(hook), "the runtime never calls {hook}");
    }
}

#[test]
fn every_new_string_exists_in_both_languages() {
    let app = close_gui::server::app_js_source();
    let keys = [
        // v5.0.0: Close left Beta; the close.beta key was removed from both dictionaries.
        "close.title", "close.goal", "close.tasks", "close.no.tasks",
        "close.no.goal", "close.open.session", "close.task.planned", "close.task.queued",
        "close.task.running", "close.task.reviewing", "close.task.needs_you",
        "close.task.done", "close.task.stopped", "close.rail.aria", "close.rail.empty",
        "close.rail.progress", "close.rail.needs", "close.rail.brief", "close.hide",
        "side.new", "side.close", "side.workspace", "side.projects", "side.recent",
        "side.collapse", "side.expand", "side.nav.aria",
    ];
    for key in keys {
        let n = app.matches(&format!("\"{key}\":")).count();
        assert!(n >= 2, "{key} must exist in both dictionaries (found {n})");
    }
}

#[test]
fn dictionary_keys_are_balanced() {
    let app = close_gui::server::app_js_source();
    let en_start = app.find("  en: {").expect("en dictionary");
    let zh_start = app.find("  zh: {").expect("zh dictionary");
    let end = zh_start
        + app[zh_start..]
            .find("\n};")
            .expect("dictionary end after the zh map");
    let block = |from: usize, to: usize| -> BTreeSet<String> {
        app[from..to]
            .lines()
            .filter_map(|l| {
                let l = l.trim();
                let a = l.strip_prefix('"')?;
                let (key, _) = a.split_once("\": ")?;
                Some(key.to_string())
            })
            .collect()
    };
    let en = block(en_start, zh_start);
    let zh = block(zh_start, end);
    let missing_in_zh: Vec<&String> = en.difference(&zh).collect();
    let missing_in_en: Vec<&String> = zh.difference(&en).collect();
    assert!(
        missing_in_zh.is_empty() && missing_in_en.is_empty(),
        "dictionary drift — zh missing {missing_in_zh:?}, en missing {missing_in_en:?}"
    );
}
