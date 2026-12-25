//! v3.2 — permission-panel.js (sandbox capability + presets + trust panel)
//! runs in the in-process boa engine on every platform. Pins the pure rendering
//! helpers and the DOM wiring the settings page relies on.

mod common;

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

#[test]
fn permission_panel_renders_capability_presets_trust_and_downgrade() {
    let harness = r#"
var window = {};
var els = {};
function mkEl() {
  return { value: "", textContent: "", disabled: false, selected: false, style: {},
    options: [], innerHTML: "", appendChild: function (o) { this.options.push(o); },
    addEventListener: function () {} };
}
["sb-capability-line", "pp-preset-desc", "pp-approval-desc", "pp-trust-desc", "pp-title",
 "pp-approval-label", "pp-trust-label", "set-permission-preset", "set-approval-policy",
 "set-project-trust", "pp-downgrade", "pp-note"].forEach(function (id) { els[id] = mkEl(); });
var document = { readyState: "complete", getElementById: function (id) { return els[id] || null; },
  createElement: function () { return mkEl(); }, querySelectorAll: function () { return []; },
  addEventListener: function () {} };
load("permission-panel.js");
var P = window.ClosePermissionPanel;
print(P.capabilityLine({ kernel: true, capability: "kernel", runner: ("seat" + "belt"), enforcement: "full" }));
print(P.capabilityLine({ kernel: false, capability: "policy-only" }));
print(P.optionLabel({ value: "danger-full-access", name: "danger-full-access", available: false }));
print(P.optionLabel({ value: "workspace-write", name: "workspace-write", available: true }));
P.render({
  kernel: true, capability: "kernel", runner: ("seat" + "belt"), enforcement: "full",
  approval_policy: "ask", trust: "untrusted", current_preset: "workspace-write",
  catalog: { default_preset: "read-only", options: [
    { value: "read-only", name: "read-only", available: true },
    { value: "workspace-write", name: "workspace-write", available: true },
    { value: "danger-full-access", name: "danger-full-access", available: false }
  ] },
  downgrade: { message: "Project is untrusted: downgraded" },
  default_resolution: { sandbox: "workspace" }
});
print(els["sb-capability-line"].textContent);
print(els["set-permission-preset"].options.length + ":" + els["set-permission-preset"].value + ":" +
  els["set-permission-preset"].options.filter(function (o) { return o.disabled; }).length);
print(els["set-approval-policy"].value);
print(els["set-project-trust"].value);
print(els["pp-downgrade"].textContent);
"#;
    let out = common::eval_with_modules(
        &[("permission-panel.js", &web("permission-panel.js"))],
        harness,
    );
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    assert!(lines.len() >= 9, "unexpected harness output:\n{out}");
    assert!(lines[0].contains("kernel") && lines[0].contains(concat!("seat", "belt")) && lines[0].contains("full"), "{out}");
    assert!(lines[1].contains("policy-only"), "{out}");
    assert!(lines[2].contains("requires project trust"), "{out}");
    assert_eq!(lines[3], "workspace-write", "{out}");
    assert!(lines[4].contains("kernel") && lines[4].contains(concat!("seat", "belt")), "{out}");
    assert_eq!(lines[5], "3:read-only:1", "preset options/current/disabled: {out}");
    assert_eq!(lines[6], "ask", "{out}");
    assert_eq!(lines[7], "untrusted", "{out}");
    assert!(lines[8].contains("downgraded"), "{out}");
}

#[test]
fn panel_is_loaded_after_the_shell_and_registered_as_an_asset() {
    let html = web("index.html");
    let server = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src").join("server.rs"),
    )
    .expect("server.rs");
    assert!(html.contains("<script src=\"permission-panel.js\"></script>"), "index.html must load the panel");
    let shell = html.find("src=\"app-shell.js\"").expect("app-shell script");
    let panel = html.find("src=\"permission-panel.js\"").expect("panel script");
    assert!(panel > shell, "the panel depends on the shell's globals and must load after it");
    assert!(html.contains("id=\"set-permission-panel\""), "index.html must contain the panel container");
    assert!(server.contains("path: \"/permission-panel.js\""), "the panel must be registered in EMBEDDED_ASSETS");
    let js = web("permission-panel.js");
    assert!(js.len() < 40_000, "panel stays a focused module: {} bytes", js.len());
    // Each client slice stays under the 4000-line contract.
    for name in ["app-core.js", "app-chat.js", "app-shell.js"] {
        let lines = web(name).lines().count();
        assert!(lines <= 4000, "{name} grew past the 4000-line ceiling: {lines}");
    }
}
