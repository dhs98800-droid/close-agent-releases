//! v3.1.2 red probe (baseline-compatible): shared surface wiring and memory panel.
use std::sync::Arc;
use close_core::provider::ProviderRegistry;
use close_gui::db::Db;
use close_gui::state::ServerState;

#[test]
fn baseline_shared_surface_lacks_memory_tools_and_memory_panel() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("probe.db")).unwrap();
    let state = Arc::new(ServerState::headless(db));
    let reg = close_gui::tool_surface::build_shared_registry(state, Arc::new(ProviderRegistry::new()));
    let names: Vec<String> = reg.read().specs().into_iter().map(|s| s.name).collect();
    for wanted in ["memory_write", "memory_search", "memory_list", "memory_delete"] {
        assert!(names.iter().any(|n| n == wanted), "shared surface lacks {wanted}");
    }
    let web = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    assert!(web.join("memory-panel.js").exists(), "memory panel asset missing");
    let index = std::fs::read_to_string(web.join("index.html")).unwrap();
    assert!(index.contains("data-tab=\"memory\"") && index.contains("memory-panel.js"));
}
