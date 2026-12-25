//! v3.1.2 — the automation.js frontend module parses and registers its API in
//! the in-process JS engine (boa), and keeps user text out of innerHTML.

mod common;

use std::path::Path;

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

#[test]
fn automation_js_parses_and_registers_close_automation() {
    let src = web("automation.js");
    // Safe-DOM contract: no HTML string injection of user data anywhere.
    assert!(!src.contains("innerHTML"), "automation.js must not assign innerHTML");
    assert!(src.contains("textContent"), "it renders with textContent");
    // Source contract for the GUI/CLI parity surfaces it calls.
    for route in [
        "/api/schedule",
        "/api/goal",
        "/api/team/tasks",
        "/api/workflows",
        "/api/webhooks",
        "/hooks/",
    ] {
        assert!(src.contains(route), "automation.js must call {route}");
    }
    let program = format!(
        r#"
var API_TOKEN = "";
var currentLang = "en";
var window = {{}};
var document = {{
  readyState: "complete",
  head: {{ appendChild: function () {{}} }},
  body: {{ appendChild: function () {{}} }},
  createElement: function () {{
    return {{ style: {{}}, dataset: {{}}, classList: {{ toggle: function () {{}}, remove: function () {{}} }},
      setAttribute: function () {{}}, appendChild: function () {{}}, addEventListener: function () {{}},
      querySelectorAll: function () {{ return []; }}, querySelector: function () {{ return null; }},
      firstChild: null }};
  }},
  getElementById: function () {{ return null; }},
  addEventListener: function () {{}},
  documentElement: {{ setAttribute: function () {{}} }}
}};
{}
print(typeof window.CloseAutomation + " " + typeof window.CloseAutomation.open + " " + typeof window.CloseAutomation.tab);
"#,
        src
    );
    let out = common::eval(&program);
    assert_eq!(out, "object function function");
}
