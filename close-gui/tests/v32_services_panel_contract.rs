//! v3.2 frontend contract for the Services & plugins panel.

fn web(name: &str) -> String {
    let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("web")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {name}: {e}"))
}

#[test]
fn services_panel_js_is_small_wired_and_escaped() {
    let js = web("services-panel.js");
    let lines = js.lines().count();
    assert!(lines > 20, "services-panel.js looks truncated: {lines} lines");
    assert!(lines <= 4000, "services-panel.js is {lines} lines; budget is 4000");
    assert!(js.contains("/api/services"));
    assert!(js.contains("/api/profile/reload"));
    assert!(js.contains("/api/services/plugin/toggle"));
    assert!(js.contains("svc-row-toggle"));
    assert!(js.contains("escapeHtml") && js.contains("panelEsc"), "output must be escaped");
    assert!(js.contains("window.loadServicesPanel"));
    for key in [
        "services.title",
        "services.services",
        "services.plugins",
        "services.profile",
        "services.hmr",
    ] {
        assert!(js.contains(key), "panel should use i18n key {key}");
    }
}

#[test]
fn index_html_loads_the_services_panel_and_tab() {
    let html = web("index.html");
    assert!(html.contains("data-tab=\"services\""), "settings tab missing");
    assert!(html.contains("data-pane=\"services\""), "settings pane missing");
    assert!(html.contains("data-i18n=\"settings.services\""));
    assert!(html.contains("<script src=\"services-panel.js\"></script>"));
    // services-panel loads after app-shell (which defines the shared helpers).
    let shell = html.find("src=\"app-shell.js\"").unwrap();
    let panel = html.find("src=\"services-panel.js\"").unwrap();
    assert!(panel > shell);
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let server = std::fs::read_to_string(root.join("src/server.rs")).unwrap();
    assert!(server.contains("path: \"/services-panel.js\""));
    assert!(server.contains("../web/services-panel.js"));
}

#[test]
fn services_panel_i18n_keys_exist_in_both_dictionaries() {
    // v4.0.0: the UI string catalog lives in i18n-core.js after the eng-depth
    // nine-locale split.
    let core = web("i18n-core.js");
    for key in [
        "settings.services",
        "services.title",
        "services.subtitle",
        "services.services",
        "services.plugins",
        "services.profile",
        "services.hmr",
        "services.refresh",
        "services.reload",
        "services.reloadOk",
        "services.reloadErr",
        "services.loadErr",
    ] {
        let needle = format!("\"{key}\":");
        let count = core.matches(&needle).count();
        assert!(count >= 2, "key {key} must exist in both en and zh dictionaries (found {count})");
    }
}
