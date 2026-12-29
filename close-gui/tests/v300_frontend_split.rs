//! v3.0 P1: the client is five slices of one program.
//!
//! The acceptance criterion is not "it is split" but "the page behaves the same".
//! What can be pinned without a browser is the shape: every slice under the
//! line budget, every slice served, loaded in one fixed order, and nothing
//! dropped in the cut (the pieces still add up to the original size).

const CORE: &str = include_str!("../web/app-core.js");
const CHAT: &str = include_str!("../web/app-chat.js");
const TOOLS: &str = include_str!("../web/app-tools.js");
const ACTIVITY: &str = include_str!("../web/activity.js");
const SESSIONS: &str = include_str!("../web/app-sessions.js");
const SHELL: &str = include_str!("../web/app-shell.js");
const INDEX_HTML: &str = include_str!("../web/index.html");
const SERVER_RS: &str = concat!(
    include_str!("../src/server.rs"),
    include_str!("../src/server/routing.rs")
);

const BUDGET: usize = 4000;

fn slices() -> Vec<(&'static str, &'static str)> {
    vec![
        ("core", CORE),
        ("chat", CHAT),
        ("tools", TOOLS),
        ("activity", ACTIVITY),
        ("sessions", SESSIONS),
        ("shell", SHELL),
    ]
}

#[test]
fn every_slice_is_under_the_line_budget() {
    for (name, src) in slices() {
        let lines = src.lines().count();
        assert!(lines > 100, "{name} looks truncated: {lines} lines");
        assert!(
            lines <= BUDGET,
            "{name}.js is {lines} lines; the P1 budget is {BUDGET}"
        );
    }
}

#[test]
fn the_cut_dropped_nothing() {
    // The original client was 14,871 lines. If a splice point landed one line
    // off, a statement would vanish and the page would still mostly work —
    // which is exactly the failure this guards.
    let total: usize = slices().iter().map(|(_, s)| s.lines().count()).sum();
    // The split moved the whole client (14,871 lines) into five files. Later
    // work only ADDS to it, so the guard is "never fewer than the original":
    // a splice that ate a statement would show up here as a smaller total.
    assert!(
        total >= 14_871,
        "the five slices ({total}) are smaller than the original client (14,871): a splice dropped code"
    );
}

#[test]
fn the_page_loads_the_slices_in_the_same_order() {
    let order = ["app-core.js", "app-chat.js", "app-tools.js", "activity.js", "app-sessions.js", "app-shell.js"];
    let mut at = 0;
    for name in order {
        let tag = format!("<script src=\"{name}\"></script>");
        let found = INDEX_HTML
            .find(&tag)
            .unwrap_or_else(|| panic!("{name} is not loaded by index.html"));
        assert!(found >= at, "{name} is loaded out of order");
        at = found;
    }
    assert!(
        !INDEX_HTML.contains("<script src=\"app.js\"></script>"),
        "the page still loads the deleted single file"
    );
}

#[test]
fn every_slice_is_served_without_a_token() {
    // A slice that exists on disk but is missing from the asset table is a 404
    // in the middle of the program: the page keeps running with half of its
    // functions undefined, which reads as a mysterious UI bug.
    for path in ["/app-core.js", "/app-chat.js", "/app-tools.js", "/activity.js", "/app-sessions.js", "/app-shell.js"] {
        let entry = format!("path: \"{path}\"");
        assert!(SERVER_RS.contains(&entry), "{path} is not registered in EMBEDDED_ASSETS");
    }
    // And the concatenation helper the source-pinning tests read must list them
    // in the same order the page does.
    let helper = SERVER_RS
        .find("pub fn app_js_source()")
        .expect("app_js_source is gone");
    let body = &SERVER_RS[helper..];
    let end = body.find("fn embedded_asset").expect("boundary moved");
    let body = &body[..end];
    let mut at = 0;
    for name in ["app-core.js", "app-chat.js", "app-tools.js", "activity.js", "app-sessions.js", "app-shell.js"] {
        let found = body
            .find(&format!("../web/{name}"))
            .unwrap_or_else(|| panic!("{name} missing from app_js_source"));
        assert!(found >= at, "{name} is out of order in app_js_source");
        at = found;
    }
}
